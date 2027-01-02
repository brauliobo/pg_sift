use crate::abi::consts::MAX_ALLOC_SIZE;
use crate::c::{sift_host_alloc, sift_host_free, sift_host_mem_budget_bytes, sift_host_realloc};
use crate::sys::runtime::arena::{
    StackFmt, sift_util_current_mcxt, sift_util_raise, sift_util_spool_arena_data_off, sift_util_spool_arena_next_off,
    sift_util_spool_spin_acquire, sift_util_spool_spin_init, sift_util_spool_spin_release,
};
use core::cell::{Cell, UnsafeCell};
use core::ffi::{CStr, c_char, c_void};
use core::fmt::Write as _;
use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::handles::{SiftSpool, SiftSpoolArena};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::spool::{
    SPOOL_BLOCK_BYTES, SeekAction, plan_local_write, plan_shared_write_step, plan_spool_read, plan_spool_seek,
    spool_arena_free, spool_arena_size, spool_limit_resident_blocks, spool_resident_bytes,
};
use sift_host::SiftError;
const SPOOL_SHARES: usize = 32;
const SPOOL_BLOCK_DATA: usize = SPOOL_BLOCK_BYTES - core::mem::size_of::<usize>();
const BUDGET_MAINT_MEM: u8 = 2;
pub use sift_pg_base::abi::engine::{CSiftSpoolPool, CSiftSpoolRef};
use sift_pg_base::cstr::cstr_bytes_with_nul;
use sift_pg_base::pg::{FileSetRef, SharedSpill, SpillFile, SpillPos};
#[repr(C)]
struct SpoolArenaTail {
    next: UnsafeCell<usize>,
    free: UnsafeCell<usize>,
    live: AtomicU64,
    nblocks: usize,
}
#[derive(Debug)]
pub struct CSiftSpool<'a> {
    mcxt: *mut sift_abi::HostMemCtx,
    /// Holds what has no room in memory. A shared spool that is written has `shared` instead.
    file: Option<SpillFile>,
    shared: Option<SharedSpill<'a>>,
    buf: *mut u8,
    cap: usize,
    max: usize,
    resident_blocks: usize,
    pos: u64,
    sref: CSiftSpoolRef,
    arena: Option<SpoolArena<'a>>,
    pool: *mut CSiftSpoolPool,
    fs: *mut sift_pg_base::sys::pg::FileSet,
    owned: bool,
    name: *mut c_char,
    /// The block of `arena` that the next read starts in, or 0 until a read finds it.
    block: usize,
    /// The block of `arena` that the next write goes to.
    last: usize,
    /// Whether `file` stands at its end, where writes go, and not where the next read starts.
    file_at_end: bool,
}
impl<'a> CSiftSpool<'a> {
    fn seek_file(&mut self, at: u64, at_end: bool) -> Result<(), SiftError> {
        self.open_file()?.seek(SpillPos::after(at))?;
        self.file_at_end = at_end;
        Ok(())
    }
    fn file(&self) -> Option<&SpillFile> {
        self.file.as_ref().or(self.shared.as_deref())
    }

    fn open_file(&self) -> Result<&SpillFile, SiftError> {
        self.file().ok_or_else(|| SiftError::invariant("a spool has no file"))
    }
    fn open_arena(&self) -> Result<SpoolArena<'a>, SiftError> {
        self.arena.ok_or_else(|| SiftError::invariant("a shared spool has no arena"))
    }
}

#[repr(C)]
struct SpoolBlock {
    next: Cell<usize>,
    data: UnsafeCell<[MaybeUninit<u8>; SPOOL_BLOCK_DATA]>,
}

#[derive(Clone, Copy)]
pub struct SpoolArena<'a> {
    lock: NonNull<SiftSpoolArena>,
    tail: &'a SpoolArenaTail,
    blocks: &'a [UnsafeCell<MaybeUninit<SpoolBlock>>],
}
impl core::fmt::Debug for SpoolArena<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SpoolArena").field("blocks", &self.blocks.len()).finish()
    }
}
impl<'a> SpoolArena<'a> {
    /// # Safety
    /// A non-null arena is initialized and remains mapped for `'a`. Only the owner writes a block chain.
    pub unsafe fn from_raw(arena: *mut SiftSpoolArena) -> Option<Self> {
        let lock = NonNull::new(arena)?;
        unsafe {
            let tail = &*arena.byte_add(sift_util_spool_arena_next_off()).cast::<SpoolArenaTail>();
            let data = arena.byte_add(sift_util_spool_arena_data_off()).cast::<UnsafeCell<MaybeUninit<SpoolBlock>>>();
            let blocks = sift_pg_base::guard::opt_slice(data, tail.nblocks);
            Some(Self { lock, tail, blocks })
        }
    }
    fn block(self, id: usize) -> &'a SpoolBlock {
        // Only linked blocks are reachable. take initializes the link before publication.
        unsafe { &*self.blocks[id - 1].get().cast::<SpoolBlock>() }
    }
    fn next_of(self, id: usize) -> usize {
        self.block(id).next.get()
    }
    fn used(self) -> usize {
        self.tail.live.load(Ordering::Acquire) as usize
    }
    pub fn free(self) -> usize {
        spool_arena_free(self.blocks.len(), self.used())
    }
    fn release(self, first: usize) {
        let (mut last, mut n) = (first, 1u64);
        loop {
            let next = self.next_of(last);
            if next == 0 {
                break;
            }
            last = next;
            n += 1;
        }
        let link = &self.block(last).next;
        unsafe {
            sift_util_spool_spin_acquire(self.lock.as_ptr());
            link.set(*self.tail.free.get());
            *self.tail.free.get() = first;
            self.tail.live.fetch_sub(n * SPOOL_BLOCK_BYTES as u64, Ordering::SeqCst);
            sift_util_spool_spin_release(self.lock.as_ptr());
        }
    }
    fn take(self) -> usize {
        unsafe {
            sift_util_spool_spin_acquire(self.lock.as_ptr());
            let free = &mut *self.tail.free.get();
            let next = &mut *self.tail.next.get();
            let mut id = *free;
            if id != 0 {
                *free = self.block(id).next.get();
            } else if *next < self.blocks.len() {
                *next += 1;
                id = *next;
                let block = self.blocks[id - 1].get().cast::<SpoolBlock>();
                (&raw mut (*block).next).write(Cell::new(0));
            }
            if id != 0 {
                self.tail.live.fetch_add(SPOOL_BLOCK_BYTES as u64, Ordering::SeqCst);
            }
            sift_util_spool_spin_release(self.lock.as_ptr());
            id
        }
    }
    fn write(self, sp: &mut CSiftSpool<'_>, data: &[u8]) -> usize {
        let mut written = 0;
        loop {
            let step = plan_shared_write_step(sp.sref.mem, sp.resident_blocks, data.len() - written);
            if step.stop {
                break;
            }
            if step.need_alloc {
                let next = self.take();
                if next == 0 {
                    break;
                }
                if sp.last != 0 {
                    self.block(sp.last).next.set(next);
                } else {
                    sp.sref.first = next;
                }
                sp.last = next;
                self.block(next).next.set(0);
            }
            let src = &data[written..written + step.chunk_len];
            unsafe {
                let dst = &mut *self.block(sp.last).data.get();
                dst[step.block_off..step.block_off + src.len()].write_copy_of_slice(src);
            }
            sp.sref.mem += step.chunk_len as u64;
            written += step.chunk_len;
        }
        written
    }
}
fn raise_if_err<T>(res: Result<T, SiftError>) -> T {
    match res {
        Ok(v) => v,
        Err(e) => {
            let mut eb = SiftErrBuf::default();
            unsafe {
                let st = sift_pg_base::guard::write_error(&mut eb, &e);
                drop(e);
                sift_util_raise(ptr::null_mut(), st, &eb);
            }
        }
    }
}
fn allocation(buf: *mut u8, eb: &SiftErrBuf) -> Result<*mut u8, SiftError> {
    if buf.is_null() {
        let st = SiftStatus::from_u32(eb.status);
        return Err(sift_pg_base::guard::err_from_buf(if st.is_ok() { SiftStatus::ErrOom } else { st }, eb));
    }
    Ok(buf)
}
pub fn spool_rewind_try(sp: &mut CSiftSpool<'_>) -> Result<(), SiftError> {
    sp.pos = 0;
    sp.block = sp.sref.first;
    if let Some(file) = sp.file() {
        file.rewind()?;
        sp.file_at_end = false;
    }
    Ok(())
}
pub fn spool_read_try(sp: &mut CSiftSpool<'_>, dst: &mut [u8]) -> Result<(), SiftError> {
    read_or_skip(sp, dst.len(), Some(dst))
}
fn read_or_skip(sp: &mut CSiftSpool<'_>, len: usize, mut dst: Option<&mut [u8]>) -> Result<(), SiftError> {
    unsafe {
        let plan = plan_spool_read(sp.pos, len, sp.sref.len, sp.sref.mem, !sp.buf.is_null());
        if !plan.ok {
            let mut fmt = StackFmt::<256>::new();
            let _ = write!(fmt, "sift: a spool of {} bytes read to {}", sp.sref.len, sp.pos.wrapping_add(len as u64));
            return Err(SiftError::invariant(fmt.as_str()));
        }
        let mut read = 0usize;
        if plan.buf_len > 0 {
            if let Some(dst) = dst.as_deref_mut() {
                let src = &sift_pg_base::guard::opt_slice(sp.buf, sp.sref.mem as usize)[plan.buf_off..][..plan.buf_len];
                dst[..plan.buf_len].copy_from_slice(src);
            }
            sp.pos += plan.buf_len as u64;
            read += plan.buf_len;
        }
        let mut arena_len = plan.arena_len;
        if arena_len > 0 {
            let arena = sp.open_arena()?;
            if sp.block == 0 {
                sp.block = sp.sref.first;
                for _ in 0..sp.pos as usize / SPOOL_BLOCK_DATA {
                    sp.block = arena.next_of(sp.block);
                }
            }
            while arena_len > 0 {
                let off = (sp.pos as usize) % SPOOL_BLOCK_DATA;
                let n = arena_len.min(SPOOL_BLOCK_DATA - off);
                let block = arena.block(sp.block);
                if let Some(dst) = dst.as_deref_mut() {
                    let src =
                        &sift_pg_base::guard::opt_slice(block.data.get().cast::<u8>(), SPOOL_BLOCK_DATA)[off..off + n];
                    dst[read..read + n].copy_from_slice(src);
                }
                sp.pos += n as u64;
                read += n;
                arena_len -= n;
                if off + n == SPOOL_BLOCK_DATA {
                    sp.block = arena.next_of(sp.block);
                }
            }
        }
        if plan.file_len > 0 {
            if let Some(dst) = dst {
                if sp.file_at_end {
                    sp.seek_file(sp.pos - sp.sref.mem, false)?;
                }
                sp.open_file()?.read(&mut dst[read..read + plan.file_len])?;
            } else {
                sp.seek_file(sp.pos - sp.sref.mem + plan.file_len as u64, false)?;
            }
            sp.pos += plan.file_len as u64;
        }
        Ok(())
    }
}
pub extern "C" fn sift_spool_arena_size(budget: usize) -> usize {
    spool_arena_size(sift_util_spool_arena_data_off(), budget)
}
/// # Safety
/// The caller owns a fresh aligned mapping of `sift_spool_arena_size(budget)` bytes.
pub unsafe fn sift_spool_arena_init(arena: *mut SiftSpoolArena, budget: usize) {
    unsafe {
        sift_util_spool_spin_init(arena);
        arena.byte_add(sift_util_spool_arena_next_off()).cast::<SpoolArenaTail>().write(SpoolArenaTail {
            next: UnsafeCell::new(0),
            free: UnsafeCell::new(0),
            live: AtomicU64::new(0),
            nblocks: budget / SPOOL_BLOCK_BYTES,
        });
    }
}
pub extern "C" fn sift_spool_arena_used(arena: Option<&SiftSpoolArena>) -> usize {
    let arena = arena.map_or(core::ptr::null_mut(), |a| core::ptr::from_ref(a).cast_mut());
    unsafe { SpoolArena::from_raw(arena) }.map_or(0, SpoolArena::used)
}
pub fn sift_spool_resident(sref: CSiftSpoolRef) -> usize {
    spool_resident_bytes(sref.mem)
}
pub fn sift_spool_limit_resident(sp: &mut CSiftSpool<'_>, bytes: usize) {
    sp.resident_blocks = spool_limit_resident_blocks(bytes);
}
pub unsafe extern "C" fn sift_spool_len(sp: *const SiftSpool) -> u64 {
    unsafe { (&*sp.cast::<CSiftSpool<'_>>()).sref.len }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_spool_temp_bytes(sp: &CSiftSpool<'_>) -> u64 {
    sp.sref.len - sp.sref.mem
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_spool_spilled(sp: &CSiftSpool<'_>) -> bool {
    sp.file().is_some()
}
fn spool_begin_try<'a>(budget: usize) -> Result<*mut CSiftSpool<'a>, SiftError> {
    // SAFETY: the allocation has room for a spool, and nothing else refers to it.
    unsafe {
        let mut eb = SiftErrBuf::default();
        let raw = allocation(
            sift_host_alloc(ptr::null_mut(), ptr::null_mut(), size_of::<CSiftSpool<'a>>(), 0, false, &mut eb),
            &eb,
        )?
        .cast::<CSiftSpool<'a>>();
        raw.write(CSiftSpool {
            mcxt: sift_util_current_mcxt(),
            file: None,
            shared: None,
            buf: ptr::null_mut(),
            cap: 0,
            max: budget.min(MAX_ALLOC_SIZE),
            resident_blocks: 0,
            pos: 0,
            sref: CSiftSpoolRef::default(),
            arena: None,
            pool: ptr::null_mut(),
            fs: ptr::null_mut(),
            owned: false,
            name: ptr::null_mut(),
            block: 0,
            last: 0,
            file_at_end: false,
        });
        Ok(raw)
    }
}
pub extern "C" fn sift_spool_budget(budget: usize) -> *mut SiftSpool {
    raise_if_err(spool_begin_try(budget)).cast()
}
pub extern "C" fn sift_spool_begin() -> *mut c_void {
    unsafe { sift_spool_budget(sift_host_mem_budget_bytes(BUDGET_MAINT_MEM, 1, 1) / SPOOL_SHARES).cast() }
}
pub unsafe extern "C" fn sift_spool_pool(pool: *mut CSiftSpoolPool) -> *mut SiftSpool {
    unsafe {
        let raw = sift_spool_budget((&*pool).budget);
        (&mut *raw.cast::<CSiftSpool<'_>>()).pool = pool;
        raw
    }
}
pub unsafe extern "C" fn sift_spool_shared(
    arena: *mut SiftSpoolArena,
    fs: *mut sift_pg_base::sys::pg::FileSet,
    name: *const c_char,
) -> *mut SiftSpool {
    unsafe {
        let raw = sift_spool_budget(0);
        let sp = &mut *raw.cast::<CSiftSpool<'_>>();
        sp.arena = SpoolArena::from_raw(arena);
        sp.resident_blocks = usize::MAX;
        sp.fs = fs;
        sp.owned = true;
        if !name.is_null() {
            let bytes = CStr::from_ptr(name).to_bytes_with_nul();
            let mut eb = SiftErrBuf::default();
            let dup = raise_if_err(allocation(
                sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes.len(), 0, false, &mut eb),
                &eb,
            ));
            sift_pg_base::guard::write_slice(dup.cast::<u8>(), bytes.as_ref());
            sp.name = dup.cast::<c_char>();
        }
        raw
    }
}
fn file_name(name: &[u8]) -> &CStr {
    CStr::from_bytes_until_nul(name).unwrap_or_default()
}
fn no_file_set() -> SiftError {
    SiftError::invariant("a shared spool has no file set")
}
pub unsafe extern "C" fn sift_spool_open(
    arena: *mut SiftSpoolArena,
    fs: *mut sift_pg_base::sys::pg::FileSet,
    name: *const c_char,
    sref: CSiftSpoolRef,
) -> *mut SiftSpool {
    unsafe {
        let raw = sift_spool_budget(0);
        let sp = &mut *raw.cast::<CSiftSpool<'_>>();
        sp.arena = SpoolArena::from_raw(arena);
        sp.sref = sref;
        sp.block = sref.first;
        if sref.mem < sref.len {
            let set = NonNull::new(fs).ok_or_else(no_file_set).map(|fs| FileSetRef::from_raw(fs));
            sp.file =
                Some(raise_if_err(set.and_then(|set| SpillFile::open_in(set, file_name(cstr_bytes_with_nul(name))))));
        }
        raw
    }
}
#[derive(Debug)]
pub struct SpoolOwner<'a>(NonNull<CSiftSpool<'a>>);
impl<'a> SpoolOwner<'a> {
    /// # Safety
    /// Transfer the only live handle to this spool. Its context and mapping must outlive `'a`.
    pub unsafe fn from_raw(sp: *mut SiftSpool) -> Self {
        Self(unsafe { NonNull::new_unchecked(sp.cast()) })
    }
    pub fn export(mut self) -> CSiftSpoolRef {
        let spool = unsafe { self.0.as_mut() };
        spool.owned = false;
        raise_if_err(spool.shared.take().map_or(Ok(()), SharedSpill::finish));
        spool.sref
    }
}
impl Drop for SpoolOwner<'_> {
    fn drop(&mut self) {
        unsafe {
            let (owned, first, arena, buf, pool, cap, name) = {
                let s = self.0.as_mut();
                (s.file, s.shared) = (None, None);
                (s.owned, s.sref.first, s.arena, s.buf, s.pool, s.cap, s.name)
            };
            if let Some(arena) = arena.filter(|_| owned && first != 0) {
                arena.release(first);
            }
            if !buf.is_null() {
                if !pool.is_null() {
                    (&mut *pool).used -= cap;
                }
                sift_host_free(buf);
            }
            if !name.is_null() {
                sift_host_free(name);
            }
            sift_host_free(self.0.as_ptr());
        }
    }
}
pub unsafe extern "C" fn sift_spool_delete(
    arena: *mut SiftSpoolArena,
    fs: *mut sift_pg_base::sys::pg::FileSet,
    name: *const c_char,
    sref: CSiftSpoolRef,
) {
    unsafe {
        if sref.mem < sref.len {
            let set = NonNull::new(fs).ok_or_else(no_file_set).map(|fs| FileSetRef::from_raw(fs));
            raise_if_err(set.and_then(|set| set.delete(file_name(cstr_bytes_with_nul(name)))));
        }
        if let Some(arena) = SpoolArena::from_raw(arena).filter(|_| sref.first != 0) {
            arena.release(sref.first);
        }
    }
}
pub fn spool_write_try(sp: &mut CSiftSpool<'_>, src: &[u8]) -> Result<(), SiftError> {
    unsafe {
        let len = src.len();
        if len == 0 {
            return Ok(());
        }
        let mut mem = 0usize;
        if sp.file().is_none() {
            if let Some(arena) = sp.arena {
                mem = arena.write(sp, src);
            } else {
                let (has_pool, pool_budget, pool_used) = match sp.pool.as_ref() {
                    None => (false, 0, 0),
                    Some(p) => (true, p.budget, p.used),
                };
                let plan = plan_local_write(sp.max, sp.cap, has_pool, pool_budget, pool_used, sp.sref.mem, len);
                mem = plan.to_mem;
                if plan.grow_cap > 0 {
                    let mut eb = SiftErrBuf::default();
                    let buf = if sp.buf.is_null() {
                        sift_host_alloc(sp.mcxt, ptr::null_mut(), plan.grow_cap, 0, false, &mut eb)
                    } else {
                        sift_host_realloc(sp.buf.cast(), ptr::null_mut(), plan.grow_cap, &mut eb)
                    };
                    sp.buf = allocation(buf, &eb)?;
                    if let Some(pool) = sp.pool.as_mut() {
                        pool.used += plan.pool_delta;
                    }
                    sp.cap = plan.grow_cap;
                }
                if mem > 0 {
                    let at = sp.sref.mem as usize;
                    sift_pg_base::guard::opt_slice_mut(sp.buf, sp.cap)[at..at + mem].copy_from_slice(&src[..mem]);
                    sp.sref.mem += mem as u64;
                }
            }
        }
        if mem < len {
            let rest = &src[mem..];
            if sp.file().is_none() {
                match NonNull::new(sp.fs) {
                    None => sp.file = Some(SpillFile::for_query()?),
                    Some(fs) => {
                        let set = FileSetRef::from_raw(fs);
                        let name = file_name(cstr_bytes_with_nul(sp.name));
                        sp.shared = Some(SharedSpill::create_in(set, name)?);
                    }
                }
                sp.file_at_end = true;
            } else if !sp.file_at_end {
                sp.seek_file(sp.sref.len - sp.sref.mem, true)?;
            }
            sp.open_file()?.write(rest)?;
        }
        sp.sref.len += len as u64;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_spool_write(sp: *mut SiftSpool, data: *const u8, len: usize) {
    unsafe {
        let spool = sift_pg_base::view::require_mut(sp.cast(), "spool");
        raise_if_err(spool.and_then(|s| spool_write_try(s, sift_pg_base::guard::opt_slice(data, len))));
    }
}
pub unsafe extern "C" fn sift_spool_rewind(sp: *mut SiftSpool) {
    unsafe { raise_if_err(spool_rewind_try(&mut *sp.cast())) };
}
pub unsafe extern "C" fn sift_spool_read(sp: *mut SiftSpool, dst: *mut u8, len: usize) {
    unsafe {
        raise_if_err(read_or_skip(
            &mut *sp.cast(),
            len,
            (!dst.is_null()).then(|| sift_pg_base::guard::opt_slice_mut(dst, len)),
        ))
    };
}
fn spool_seek_try(s: &mut CSiftSpool<'_>, pos: u64) -> Result<(), SiftError> {
    match plan_spool_seek(pos, s.pos, s.sref.len, s.sref.mem, s.file().is_some()) {
        SeekAction::OutOfBounds => {
            let mut fmt = StackFmt::<256>::new();
            let _ = write!(fmt, "sift: a spool of {} bytes sought to {pos}", s.sref.len);
            Err(SiftError::invariant(fmt.as_str()))
        }
        SeekAction::Noop => Ok(()),
        SeekAction::FileSeek(off) => {
            s.seek_file(off, false)?;
            s.block = 0;
            s.pos = pos;
            Ok(())
        }
        SeekAction::RewindAndSkip(skip) => {
            spool_rewind_try(s)?;
            read_or_skip(s, skip as usize, None)
        }
        SeekAction::Skip(skip) => read_or_skip(s, skip as usize, None),
    }
}
pub fn sift_spool_seek(s: &mut CSiftSpool<'_>, pos: u64) {
    raise_if_err(spool_seek_try(s, pos));
}
pub unsafe extern "C" fn sift_spool_close(sp: *mut SiftSpool) {
    drop(unsafe { SpoolOwner::from_raw(sp) });
}
/// A spool that holds items of one type: in memory up to its budget, then in a temporary file.
///
/// Copies are the same spool, and share the place where the next read starts.
#[repr(transparent)]
#[derive(Debug)]
pub struct RecordSpool<T> {
    spool: ptr::NonNull<CSiftSpool<'static>>,
    items: core::marker::PhantomData<fn(T) -> T>,
}
impl<T> Clone for RecordSpool<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for RecordSpool<T> {}
impl<T> PartialEq for RecordSpool<T> {
    fn eq(&self, other: &Self) -> bool {
        self.spool == other.spool
    }
}
enum RecordBatch<'a, T> {
    Append(&'a [T]),
    Read(&'a mut [T]),
}
impl<T: Copy> RecordSpool<T> {
    /// # Safety
    /// The current memory context must live for as long as a copy of the result is used.
    pub fn begin(budget: usize) -> Result<Self, sift_host::SiftError> {
        // SAFETY: the caller keeps the context, and the new spool is empty.
        unsafe { spool_begin_try(budget).map(|spool| Self::from_raw(spool)) }
    }
    /// # Safety
    /// `spool` must be live for as long as a copy of the result is used, and hold whole items of type `T` alone.
    pub unsafe fn from_raw(spool: *mut CSiftSpool<'static>) -> Self {
        // SAFETY: the caller passes a live spool.
        Self { spool: unsafe { ptr::NonNull::new_unchecked(spool) }, items: core::marker::PhantomData }
    }
    pub fn as_ptr(self) -> *mut SiftSpool {
        self.spool.as_ptr().cast()
    }
    /// Appends an item. The next read starts where it would have.
    pub fn push(self, item: &T) -> Result<(), sift_host::SiftError> {
        self.extend(core::slice::from_ref(item))
    }
    pub fn read(self) -> Result<T, sift_host::SiftError>
    where
        T: sift_pg_base::zero::FromZeros,
    {
        let mut item = T::new_zeroed();
        self.read_into(core::slice::from_mut(&mut item))?;
        Ok(item)
    }
    fn transfer(self, batch: RecordBatch<'_, T>) -> Result<(), SiftError> {
        self.with_spool(|sp| {
            // SAFETY: the byte count comes from the same slice, and the spool holds whole records of T.
            unsafe {
                match batch {
                    RecordBatch::Append(src) => {
                        spool_write_try(sp, sift_pg_base::guard::opt_slice(src.as_ptr().cast(), size_of_val(src)))
                    }
                    RecordBatch::Read(dst) => spool_read_try(
                        sp,
                        sift_pg_base::guard::opt_slice_mut(dst.as_mut_ptr().cast(), size_of_val(dst)),
                    ),
                }
            }
        })
    }
    pub fn extend(self, items: &[T]) -> Result<(), SiftError> {
        self.transfer(RecordBatch::Append(items))
    }
    pub fn read_into(self, items: &mut [T]) -> Result<(), SiftError> {
        self.transfer(RecordBatch::Read(items))
    }
    pub fn read_at(self, at: usize) -> Result<T, sift_host::SiftError>
    where
        T: sift_pg_base::zero::FromZeros,
    {
        self.with_spool(|sp| spool_seek_try(sp, at as u64 * size_of::<T>() as u64))?;
        self.read()
    }
    fn with_spool<R>(mut self, op: impl FnOnce(&mut CSiftSpool<'static>) -> R) -> R {
        // SAFETY: the spool is live, and these operations use the cursor exclusively until they return.
        op(unsafe { self.spool.as_mut() })
    }
    pub fn rewind(self) -> Result<(), sift_host::SiftError> {
        self.with_spool(spool_rewind_try)
    }
    pub fn count(self) -> usize {
        self.with_spool(|sp| sp.sref.len as usize / size_of::<T>())
    }
    pub fn temp_bytes(self) -> u64 {
        self.with_spool(|sp| sift_spool_temp_bytes(sp))
    }
    /// # Safety
    /// No copy of the spool may be used afterwards.
    pub unsafe fn close(self) {
        // SAFETY: the caller gives up the spool.
        unsafe { sift_spool_close(self.as_ptr()) };
    }
}
