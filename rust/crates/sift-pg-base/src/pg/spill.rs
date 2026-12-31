use core::cell::Cell;
use core::ffi::c_int;
use core::ptr::{self, NonNull};

use sift_host::SiftError;
use sift_pg_sys::pg::{
    BufFile, BufFileClose, BufFileCreateTemp, BufFileReadExact, BufFileSeekBlock, BufFileWrite, CurrentMemoryContext,
    CurrentResourceOwner, Datum, RELEASE_PRIO_FIRST, ResourceOwner, ResourceOwnerDesc, ResourceOwnerEnlarge,
    ResourceOwnerForget, ResourceOwnerRemember, ResourceReleasePhase, TopTransactionContext,
    TopTransactionResourceOwner,
};

use super::{PgError, guard};

/// A temporary file of the current transaction. Dropping it removes the file.
///
/// The file survives a subtransaction that rolls back. PostgreSQL removes it at the end of the
/// transaction. A value that is still held then can be dropped safely, and every other use is an error.
#[derive(Debug)]
pub struct SpillFile {
    state: NonNull<State>,
    blocks: i64,
    unwritten: bool,
}

#[derive(Debug)]
struct State {
    /// Null once the transaction has ended.
    file: Cell<*mut BufFile>,
    owner: ResourceOwner,
}

#[repr(transparent)]
struct OwnerKind(ResourceOwnerDesc);

// SAFETY: the record is constant and points to constants only.
unsafe impl Sync for OwnerKind {}

static SPILL_FILE: OwnerKind = OwnerKind(ResourceOwnerDesc {
    name: c"sift spill file".as_ptr(),
    release_phase: ResourceReleasePhase::RESOURCE_RELEASE_BEFORE_LOCKS,
    release_priority: RELEASE_PRIO_FIRST as _,
    ReleaseResource: Some(transaction_ended),
    DebugPrint: None,
});

/// The resource owner closes the file itself in a later phase, so this only forgets it.
unsafe extern "C-unwind" fn transaction_ended(state: Datum) {
    // SAFETY: a state stays registered until its `SpillFile` is dropped.
    unsafe { &*ptr::with_exposed_provenance::<State>(state as usize) }.file.set(ptr::null_mut());
}

impl SpillFile {
    pub fn create() -> Result<Self, PgError> {
        // SAFETY: read on the backend thread, which alone changes it.
        let owner = unsafe { TopTransactionResourceOwner };
        if owner.is_null() {
            return Err(SiftError::invariant("a spill file needs a transaction").into());
        }
        let state = NonNull::from(Box::leak(Box::new(State { file: Cell::new(ptr::null_mut()), owner })));
        let spill = Self { state, blocks: 0, unwritten: true };
        guard(|| {
            // SAFETY: the owner and the context live until the transaction ends. An error leaves the
            // file with the owner, and the guard restores the two globals.
            unsafe {
                let outer = (CurrentResourceOwner, CurrentMemoryContext);
                (CurrentResourceOwner, CurrentMemoryContext) = (owner, TopTransactionContext);
                let file = BufFileCreateTemp(false);
                (CurrentResourceOwner, CurrentMemoryContext) = outer;
                ResourceOwnerEnlarge(owner);
                ResourceOwnerRemember(owner, spill.key(), &raw const SPILL_FILE.0);
                (*state.as_ptr()).file.set(file);
            }
        })?;
        Ok(spill)
    }

    fn key(&self) -> Datum {
        self.state.as_ptr().expose_provenance() as Datum
    }

    fn file(&self) -> Result<*mut BufFile, PgError> {
        // SAFETY: the state lives as long as this value.
        let file = unsafe { self.state.as_ref() }.file.get();
        if file.is_null() {
            return Err(SiftError::invariant("a spill file was used after its transaction").into());
        }
        Ok(file)
    }

    /// Appends a block of `BLCKSZ` bytes. Do not append after [`finish`](Self::finish).
    pub fn append(&mut self, block: &[u8]) -> Result<(), PgError> {
        let file = self.file()?;
        self.unwritten = true;
        self.blocks += 1;
        // SAFETY: the file is open.
        guard(|| unsafe { BufFileWrite(file, block.as_ptr().cast(), block.len()) })
    }

    /// Writes out what PostgreSQL still buffers, so that closing the file later cannot fail.
    pub fn finish(&mut self) -> Result<(), PgError> {
        let (file, past_end) = (self.file()?, self.blocks + 1);
        // SAFETY: the file is open. PostgreSQL writes its buffer when the new position is outside of it.
        guard(|| unsafe { BufFileSeekBlock(file, past_end) })?;
        self.unwritten = false;
        Ok(())
    }

    /// Fills `dst` from the start of `block`.
    pub fn read(&self, block: u32, dst: &mut [u8]) -> Result<(), PgError> {
        let file = self.file()?;
        // SAFETY: the file is open and `dst` has room for its length.
        let sought = guard(|| unsafe {
            let sought: c_int = BufFileSeekBlock(file, i64::from(block));
            if sought == 0 {
                BufFileReadExact(file, dst.as_mut_ptr().cast(), dst.len());
            }
            sought
        })?;
        if sought == 0 { Ok(()) } else { Err(SiftError::invariant("a spill file is too short").into()) }
    }
}

impl Drop for SpillFile {
    fn drop(&mut self) {
        // SAFETY: only this value refers to the state, once the owner has forgotten it.
        let state = unsafe { crate::guard::take_raw_box(self.state.as_ptr()) };
        let Some(state) = state.filter(|state| !state.file.get().is_null()) else {
            return;
        };
        let (file, owner) = (state.file.get(), state.owner);
        // SAFETY: the transaction still runs, so its owner knows the state and the file is open.
        let close = || unsafe { BufFileClose(file) };
        // SAFETY: as above; the owner forgets the state before it is freed.
        unsafe { ResourceOwnerForget(owner, self.key(), &raw const SPILL_FILE.0) };
        if self.unwritten {
            // The file is of no use after a failed write, so a second failure is not reported.
            // The resource owner then removes it.
            drop(guard(close));
        } else {
            // Without buffered data PostgreSQL only logs what fails here. No guard: this also runs
            // while a memory context is reset.
            close();
        }
    }
}
