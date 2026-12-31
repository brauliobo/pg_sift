use core::cell::RefCell;
use core::ffi::{CStr, c_int};
use core::marker::PhantomData;
use core::num::NonZeroU64;
use core::ops::Deref;
use core::ptr::NonNull;

use sift_abi::HostMemCtx;
use sift_abi::bytes::Record;
use sift_abi::pg::SEEK_CUR;
use sift_host::SiftError;
use sift_pg_sys::pg::{
    BLCKSZ, BufFile, BufFileClose, BufFileCreateFileSet, BufFileCreateTemp, BufFileDeleteFileSet, BufFileExportFileSet,
    BufFileOpenFileSet, BufFileRead, BufFileSeek, BufFileTell, BufFileWrite, CurrentMemoryContext,
    CurrentResourceOwner, Datum, FileSet, RELEASE_PRIO_FIRST, ResourceOwner, ResourceOwnerDesc, ResourceOwnerEnlarge,
    ResourceOwnerForget, ResourceOwnerRemember, ResourceReleasePhase, TopTransactionContext,
    TopTransactionResourceOwner,
};

use super::{McxtOps, McxtRef, PgMemCtx, guard};

const SEEK_SET: c_int = 0;
const O_RDONLY: c_int = 0;
/// What a file holds back of small writes, or has read ahead for small reads.
const BUFFER: usize = 1024;
const ONE_RECORD: usize = 64;

/// A temporary file with one position for reads and writes. Dropping it closes the file.
///
/// PostgreSQL removes a closed file, unless it belongs to a file set, which removes its files itself. The
/// resource owner closes the file when it ends, also after an error. A value that is still
/// held then can be dropped or forgotten, and every other use is an error. Zero bytes are `None`.
#[derive(Debug)]
#[repr(transparent)]
pub struct SpillFile(NonZeroU64, PhantomData<*mut BufFile>);

#[derive(Debug)]
struct Open {
    file: *mut BufFile,
    owner: ResourceOwner,
    /// Holds what PostgreSQL allocates for the file. It ends with the file.
    memory: *mut HostMemCtx,
    unwritten: bool,
    /// How much `buffer` may hold back of small writes: nothing when the file is only read.
    room: usize,
    buffer: Vec<u8>,
    /// Whether `buffer` holds what comes next in the file, of which `used` bytes are read, or else what is still to be written.
    ahead: bool,
    used: usize,
}

#[derive(Debug, Default)]
struct FileSlot {
    uses: u32,
    open: Option<Open>,
}

crate::pg_backend_local! {
    /// The files that no owner has ended yet. A handle is the place here and how often it was used.
    static FILES: RefCell<Vec<FileSlot>> = const { RefCell::new(Vec::new()) };
}

/// Files with names that the processes of one parallel operation share. The set removes them when it ends.
#[derive(Copy, Clone, Debug)]
pub struct FileSetRef<'a>(NonNull<FileSet>, PhantomData<&'a FileSet>);

impl FileSetRef<'_> {
    /// # Safety
    /// `set` was initialized, this process is attached to it, and nobody ends or moves it during the lifetime.
    pub const unsafe fn from_raw(set: NonNull<FileSet>) -> Self {
        Self(set, PhantomData)
    }

    /// Deletes a finished file before the set does. A file that does not exist is no error.
    pub fn delete(self, name: &CStr) -> Result<(), SiftError> {
        // SAFETY: the set is valid during the call.
        Ok(guard(|| unsafe { BufFileDeleteFileSet(self.0.as_ptr(), name.as_ptr(), true) })?)
    }
}

/// A new file in a file set, which other processes can open after [`finish`](Self::finish).
///
/// Dropping it before that closes the file without a word about bytes that could not be written.
#[derive(Debug)]
#[must_use = "other processes can open the file only after finish"]
pub struct SharedSpill<'a>(SpillFile, PhantomData<FileSetRef<'a>>);

impl<'a> SharedSpill<'a> {
    /// A new file for the query or the subtransaction that runs now. No file of the set has this name yet.
    pub fn create_in(set: FileSetRef<'a>, name: &CStr) -> Result<Self, SiftError> {
        // SAFETY: the set is valid for `'a`, in which PostgreSQL adds parts to the file.
        let file = SpillFile::of_query(BUFFER, || unsafe { BufFileCreateFileSet(set.0.as_ptr(), name.as_ptr()) })?;
        Ok(Self(file, PhantomData))
    }

    /// Writes everything out and closes the file. Now others can open it.
    pub fn finish(self) -> Result<(), SiftError> {
        self.settle()?;
        let file = self.file()?;
        // SAFETY: the file is open and new. Nobody writes to it after this.
        guard(|| unsafe { BufFileExportFileSet(file) })?;
        self.open(|open| open.unwritten = false)
    }
}

impl Deref for SharedSpill<'_> {
    type Target = SpillFile;

    fn deref(&self) -> &SpillFile {
        &self.0
    }
}

/// A position in a file, which PostgreSQL splits into parts of 1 GB.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub struct SpillPos {
    pub part: i32,
    pub at: i64,
}

impl SpillPos {
    /// The position after `bytes` bytes of the file.
    pub const fn after(bytes: u64) -> Self {
        Self { part: 0, at: bytes as i64 }
    }
}

#[repr(transparent)]
struct OwnerKind(ResourceOwnerDesc);

// SAFETY: the record is constant and points to constants only.
unsafe impl Sync for OwnerKind {}

static SPILL_FILE: OwnerKind = OwnerKind(ResourceOwnerDesc {
    name: c"sift spill file".as_ptr(),
    release_phase: ResourceReleasePhase::RESOURCE_RELEASE_BEFORE_LOCKS,
    release_priority: RELEASE_PRIO_FIRST as _,
    ReleaseResource: Some(owner_ended),
    DebugPrint: None,
});

/// The resource owner closes the file itself in a later phase, so this only forgets it.
unsafe extern "C-unwind" fn owner_ended(key: Datum) {
    let open = NonZeroU64::new(key as u64).and_then(|key| SpillFile(key, PhantomData).take());
    // SAFETY: only the file used the memory.
    drop(open.map(|open| unsafe { PgMemCtx::from_owned(open.memory) }));
}

impl SpillFile {
    /// A file for the rest of the transaction. It survives a subtransaction that rolls back.
    pub fn for_transaction() -> Result<Self, SiftError> {
        // SAFETY: read on the backend thread, which alone changes it.
        let owner = unsafe { TopTransactionResourceOwner };
        // SAFETY: `owned_by` runs this in a transaction.
        Self::owned_by(owner, BUFFER, || unsafe { BufFileCreateTemp(false) })
    }

    /// A file for the query or the subtransaction that runs now.
    pub fn for_query() -> Result<Self, SiftError> {
        // SAFETY: `of_query` runs this in a transaction.
        Self::of_query(BUFFER, || unsafe { BufFileCreateTemp(false) })
    }

    /// Opens a [finished](SharedSpill::finish) file of a file set, only to read it.
    pub fn open_in(set: FileSetRef<'_>, name: &CStr) -> Result<Self, SiftError> {
        // SAFETY: the set is valid during the call. PostgreSQL uses it later only to write.
        Self::of_query(0, || unsafe { BufFileOpenFileSet(set.0.as_ptr(), name.as_ptr(), O_RDONLY, false) })
    }

    fn of_query(room: usize, make: impl FnOnce() -> *mut BufFile) -> Result<Self, SiftError> {
        // SAFETY: read on the backend thread, which alone changes it.
        Self::owned_by(unsafe { CurrentResourceOwner }, room, make)
    }

    fn owned_by(owner: ResourceOwner, room: usize, make: impl FnOnce() -> *mut BufFile) -> Result<Self, SiftError> {
        if owner.is_null() {
            return Err(SiftError::invariant("a spill file needs a transaction"));
        }
        // SAFETY: the context lives until the transaction ends, and its files end before it.
        let parent: McxtRef<'static> = unsafe { McxtRef::from_raw(TopTransactionContext.cast()) };
        let memory = PgMemCtx::small(parent, c"sift spill file")?;
        let cx = memory.mcxt().as_ptr();
        // SAFETY: the owner lives as long as its files. An error leaves the file with the owner, and the
        // guard restores the two globals.
        let file = guard(|| unsafe {
            let outer = (CurrentResourceOwner, CurrentMemoryContext);
            (CurrentResourceOwner, CurrentMemoryContext) = (owner, cx.cast());
            let file = make();
            (CurrentResourceOwner, CurrentMemoryContext) = outer;
            ResourceOwnerEnlarge(owner);
            file
        })?;
        let memory = memory.into_raw();
        let spill = Self::enter(Open {
            file,
            owner,
            memory,
            unwritten: false,
            room,
            buffer: Vec::new(),
            ahead: false,
            used: 0,
        });
        // SAFETY: the owner was enlarged for this, so it raises no error.
        unsafe { ResourceOwnerRemember(owner, spill.key(), &raw const SPILL_FILE.0) };
        Ok(spill)
    }

    fn enter(open: Open) -> Self {
        FILES.with_borrow_mut(|slots| {
            let at = slots.iter().position(|slot| slot.open.is_none()).unwrap_or(slots.len());
            if at == slots.len() {
                slots.push(FileSlot::default());
            }
            slots[at].open = Some(open);
            Self(NonZeroU64::MIN.saturating_add(u64::from(slots[at].uses) << 32 | at as u64), PhantomData)
        })
    }

    fn key(&self) -> Datum {
        self.0.get() as Datum
    }

    fn slot<R>(&self, f: impl FnOnce(&mut FileSlot) -> R) -> Option<R> {
        let key = self.0.get() - 1;
        let (at, uses) = (key as u32 as usize, (key >> 32) as u32);
        FILES.with_borrow_mut(|slots| slots.get_mut(at).filter(|slot| slot.uses == uses).map(f))
    }

    fn take(&self) -> Option<Open> {
        self.slot(|slot| {
            slot.uses = slot.uses.wrapping_add(1);
            slot.open.take()
        })?
    }

    fn open<R>(&self, f: impl FnOnce(&mut Open) -> R) -> Result<R, SiftError> {
        let done = self.slot(|slot| slot.open.as_mut().map(f)).flatten();
        done.ok_or_else(|| SiftError::invariant("a spill file was used after its transaction"))
    }

    fn file(&self) -> Result<*mut BufFile, SiftError> {
        self.open(|open| open.file)
    }

    /// Lets `add` append `len` bytes to the buffer. False when they do not fit there now.
    #[inline]
    fn hold(&self, len: usize, add: impl FnOnce(&mut Vec<u8>)) -> Result<bool, SiftError> {
        self.open(|open| {
            let fits = !open.ahead && open.buffer.len() + len <= open.room;
            if fits {
                open.buffer.reserve_exact(BUFFER - open.buffer.len());
                add(&mut open.buffer);
            }
            fits
        })
    }

    /// Empties the buffer. PostgreSQL is then at the position of this file.
    fn settle(&self) -> Result<(), SiftError> {
        let (file, mut buffer, ahead, used) = self.open(|open| {
            let (ahead, used) = (core::mem::take(&mut open.ahead), core::mem::take(&mut open.used));
            (open.file, core::mem::take(&mut open.buffer), ahead, used)
        })?;
        if !ahead {
            self.write_out(file, &buffer)?;
        } else if used < buffer.len() {
            // SAFETY: the file is open, and that many bytes were read before.
            guard(|| unsafe { BufFileSeek(file, 0, -((buffer.len() - used) as i64), SEEK_CUR) })?;
        }
        buffer.clear();
        self.open(|open| open.buffer = buffer)
    }

    fn write_out(&self, file: *mut BufFile, bytes: &[u8]) -> Result<(), SiftError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.open(|open| open.room)? == 0 {
            return Err(SiftError::invariant("a spill file that was opened to be read cannot be written"));
        }
        self.open(|open| open.unwritten = true)?;
        // SAFETY: the file is open.
        Ok(guard(|| unsafe { BufFileWrite(file, bytes.as_ptr().cast(), bytes.len()) })?)
    }

    fn read_in(&self, file: *mut BufFile, dst: &mut [u8]) -> Result<usize, SiftError> {
        // SAFETY: the file is open and `dst` has room for its length.
        let got = guard(|| unsafe { BufFileRead(file, dst.as_mut_ptr().cast(), dst.len()) })?;
        self.open(|open| open.unwritten = false)?;
        Ok(got)
    }

    /// Copies what was read ahead to `dst`, as far as it goes.
    #[inline]
    fn read_held(&self, dst: &mut [u8]) -> Result<usize, SiftError> {
        self.open(|open| {
            let held = if open.ahead { &open.buffer[open.used..] } else { &[] };
            let len = held.len().min(dst.len());
            dst[..len].copy_from_slice(&held[..len]);
            open.used += len;
            len
        })
    }

    /// Fills `dst` as far as the file goes.
    #[inline]
    fn read_some(&self, dst: &mut [u8]) -> Result<usize, SiftError> {
        let held = self.read_held(dst)?;
        if held == dst.len() { Ok(held) } else { Ok(held + self.read_more(&mut dst[held..])?) }
    }

    #[cold]
    fn read_more(&self, dst: &mut [u8]) -> Result<usize, SiftError> {
        self.settle()?;
        let file = self.file()?;
        if dst.len() >= BUFFER / 2 {
            return self.read_in(file, dst);
        }
        let mut buffer = self.open(|open| core::mem::take(&mut open.buffer))?;
        buffer.resize(BUFFER, 0);
        let got = self.read_in(file, &mut buffer)?;
        buffer.truncate(got);
        self.open(|open| (open.buffer, open.ahead) = (buffer, true))?;
        self.read_held(dst)
    }

    /// Writes at the position and moves it.
    #[inline]
    pub fn write(&self, bytes: &[u8]) -> Result<(), SiftError> {
        if self.hold(bytes.len(), |buffer| buffer.extend_from_slice(bytes))? { Ok(()) } else { self.write_more(bytes) }
    }

    #[cold]
    fn write_more(&self, bytes: &[u8]) -> Result<(), SiftError> {
        self.settle()?;
        if bytes.len() >= BUFFER / 2 || !self.hold(bytes.len(), |buffer| buffer.extend_from_slice(bytes))? {
            self.write_out(self.file()?, bytes)?;
        }
        Ok(())
    }

    /// Fills `dst` from the position and moves it. A file that ends before is an error.
    #[inline]
    pub fn read(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if self.read_some(dst)? == dst.len() { Ok(()) } else { Err(too_short()) }
    }

    /// Like [`read`](Self::read), but false when the file ends at the position.
    #[inline]
    pub fn read_unless_end(&self, dst: &mut [u8]) -> Result<bool, SiftError> {
        match self.read_some(dst)? {
            got if got == dst.len() => Ok(true),
            0 => Ok(false),
            _ => Err(too_short()),
        }
    }

    /// Writes the bytes of `records`.
    pub fn write_all<R: Record>(&self, records: &[R]) -> Result<(), SiftError> {
        let append = |bytes: &mut Vec<u8>| records.iter().for_each(|record| record.append_to(bytes));
        let len = records.len() * R::LEN;
        if self.hold(len, append)? {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(len);
        append(&mut bytes);
        self.write_more(&bytes)
    }

    /// Reads what `write_all` wrote.
    pub fn read_all<R: Record>(&self, records: &mut [R]) -> Result<(), SiftError> {
        let mut bytes = [0; BUFFER];
        records.chunks_mut(const { BUFFER / R::LEN }).try_for_each(|records| {
            let bytes = &mut bytes[..records.len() * R::LEN];
            self.read(bytes)?;
            records.iter_mut().zip(bytes.chunks_exact(R::LEN)).for_each(|(record, from)| *record = R::get(from));
            Ok(())
        })
    }

    /// Reads one record.
    pub fn read_one<R: Record>(&self) -> Result<R, SiftError> {
        const { assert!(R::LEN <= ONE_RECORD, "read a long record with read_all") }
        let mut bytes = [0; ONE_RECORD];
        self.read(&mut bytes[..R::LEN])?;
        Ok(R::get(&bytes[..R::LEN]))
    }

    pub fn seek(&self, to: SpillPos) -> Result<(), SiftError> {
        self.open(|open| {
            if core::mem::take(&mut open.ahead) {
                open.buffer.clear();
                open.used = 0;
            }
        })?;
        self.settle()?;
        let file = self.file()?;
        // SAFETY: the file is open.
        let sought = guard(|| unsafe { BufFileSeek(file, to.part, to.at, SEEK_SET) })?;
        if sought == 0 { Ok(()) } else { Err(too_short()) }
    }

    pub fn rewind(&self) -> Result<(), SiftError> {
        self.seek(SpillPos::default())
    }

    pub fn position(&self) -> Result<SpillPos, SiftError> {
        let (file, held) = self.open(|open| {
            let held = open.buffer.len() as i64;
            (open.file, if open.ahead { open.used as i64 - held } else { held })
        })?;
        let mut pos = SpillPos::default();
        // SAFETY: the file is open. The function only reads its fields.
        unsafe { BufFileTell(file, &raw mut pos.part, &raw mut pos.at) };
        Ok(SpillPos { at: pos.at + held, ..pos })
    }

    /// Writes out what PostgreSQL still buffers, so that closing the file later cannot fail. The position is lost.
    pub fn finish(&self) -> Result<(), SiftError> {
        self.settle()?;
        let (file, end) = (self.file()?, self.position()?);
        // SAFETY: the file is open. PostgreSQL writes its buffer when the new position is outside of it.
        guard(|| unsafe { BufFileSeek(file, end.part, end.at + i64::from(BLCKSZ) + 1, SEEK_SET) })?;
        self.open(|open| open.unwritten = false)
    }
}

#[cold]
fn too_short() -> SiftError {
    SiftError::invariant("a spill file is too short")
}

impl Drop for SpillFile {
    fn drop(&mut self) {
        let Some(Open { file, owner, memory, unwritten, .. }) = self.take() else { return };
        // SAFETY: the owner has not ended, so it knows this key and the file is open.
        let close = || unsafe { BufFileClose(file) };
        // SAFETY: as above, and only the file used the memory, which goes after it.
        let memory = unsafe {
            ResourceOwnerForget(owner, self.key(), &raw const SPILL_FILE.0);
            PgMemCtx::from_owned(memory)
        };
        if unwritten {
            // The file is of no use any more, so a failure to write its last bytes is not reported.
            // The resource owner then closes it.
            drop(guard(close));
        } else {
            // Without buffered data PostgreSQL only logs what fails here. No guard: this also runs
            // while a memory context is reset.
            close();
        }
        drop(memory);
    }
}
