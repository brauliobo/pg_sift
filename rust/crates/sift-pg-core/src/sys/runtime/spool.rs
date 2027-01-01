use crate::abi::consts::MAX_ALLOC_SIZE;
use crate::c::{sift_host_alloc, sift_host_free, sift_host_mem_budget_bytes, sift_host_realloc};
use crate::sys::runtime::arena::{
    StackFmt, sift_util_current_mcxt, sift_util_raise, sift_util_spool_arena_data_off, sift_util_spool_arena_next_off,
    sift_util_spool_spin_acquire, sift_util_spool_spin_init, sift_util_spool_spin_release,
};
use core::ffi::{CStr, c_char, c_void};
use core::fmt::Write as _;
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
    next: usize,
    free: usize,
    live: AtomicU64,
    nblocks: usize,
}
/// Zero bytes are an empty spool.
#[derive(Debug)]
pub struct CSiftSpool {
    mcxt: *mut sift_abi::HostMemCtx,
    /// Holds what has no room in memory. A shared spool that is written has `shared` instead.
    file: Option<SpillFile>,
    shared: Option<SharedSpill<'static>>,
    buf: *mut u8,
    cap: usize,
    max: usize,
    resident_blocks: usize,
    pos: u64,
    sref: CSiftSpoolRef,
    arena: *mut SiftSpoolArena,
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
impl CSiftSpool {
    fn seek_file(&mut self, at: u64, at_end: bool) -> Result<(), sift_host::SiftError> {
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
}
#[inline]
unsafe fn arena_tail<'a>(arena: *mut SiftSpoolArena) -> &'a mut SpoolArenaTail {
    unsafe {
        let off = sift_util_spool_arena_next_off();
        &mut *arena.byte_add(off).cast::<SpoolArenaTail>()
    }
}
#[repr(C)]
struct ArenaBlock {
    next: usize,
    data: [core::mem::MaybeUninit<u8>; SPOOL_BLOCK_DATA],
}
fn arena_block(arena: *mut SiftSpoolArena, block: usize) -> *mut ArenaBlock {
    arena.wrapping_byte_add(sift_util_spool_arena_data_off()).cast::<ArenaBlock>().wrapping_add(block - 1)
}
unsafe fn arena_release(arena: *mut SiftSpoolArena, first: usize) {
    let (mut last, mut n) = (first, 1u64);
    unsafe {
        loop {
            let nxt = (*arena_block(arena, last)).next;
            if nxt == 0 {
                break;
            }
            last = nxt;
            n += 1;
        }
        sift_util_spool_spin_acquire(arena);
        let tail = arena_tail(arena);
        (*arena_block(arena, last)).next = tail.free;
        tail.free = first;
        tail.live.fetch_add(0u64.wrapping_sub(n.wrapping_mul(SPOOL_BLOCK_BYTES as u64)), Ordering::SeqCst);
        sift_util_spool_spin_release(arena);
    }
}
unsafe fn arena_take(arena: *mut SiftSpoolArena) -> usize {
    unsafe {
        sift_util_spool_spin_acquire(arena);
        let tail = arena_tail(arena);
        let mut block = tail.free;
        if block != 0 {
            tail.free = (*arena_block(arena, block)).next;
        } else if tail.next < tail.nblocks {
            tail.next += 1;
            block = tail.next;
        }
        if block != 0 {
            tail.live.fetch_add(SPOOL_BLOCK_BYTES as u64, Ordering::SeqCst);
        }
        sift_util_spool_spin_release(arena);
        block
    }
}
#[inline]
unsafe fn shared_write(sp: &mut CSiftSpool, data: *const u8, len: usize) -> usize {
    unsafe {
        let mut written = 0usize;
        loop {
            let step = plan_shared_write_step(sp.sref.mem, sp.resident_blocks, len - written);
            if step.stop {
                break;
            }
            if step.need_alloc {
                let next = arena_take(sp.arena);
                if next == 0 {
                    break;
                }
                if sp.last != 0 {
                    (*arena_block(sp.arena, sp.last)).next = next;
                } else {
                    sp.sref.first = next;
                }
                sp.last = next;
                (*arena_block(sp.arena, next)).next = 0;
            }
            let dst = (&raw mut (*arena_block(sp.arena, sp.last)).data).cast::<u8>().add(step.block_off);
            sift_pg_base::guard::copy_opt(data.add(written), dst, step.chunk_len);
            sp.sref.mem += step.chunk_len as u64;
            written += step.chunk_len;
        }
        written
    }
}
fn raise_if_err<T>(res: Result<T, sift_host::SiftError>) -> T {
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
fn allocation(buf: *mut u8, eb: &SiftErrBuf) -> Result<*mut u8, sift_host::SiftError> {
    if buf.is_null() {
        let st = SiftStatus::from_u32(eb.status);
        return Err(sift_pg_base::guard::err_from_buf(if st.is_ok() { SiftStatus::ErrOom } else { st }, eb));
    }
    Ok(buf)
}
pub fn spool_rewind_try(sp: &mut CSiftSpool) -> Result<(), sift_host::SiftError> {
    sp.pos = 0;
    sp.block = sp.sref.first;
    if let Some(file) = sp.file() {
        file.rewind()?;
        sp.file_at_end = false;
    }
    Ok(())
}
pub unsafe fn spool_read_try(sp: *mut CSiftSpool, dst: *mut u8, len: usize) -> Result<(), SiftError> {
    unsafe {
        let sp = &mut *sp.cast::<CSiftSpool>();
        let plan = plan_spool_read(sp.pos, len, sp.sref.len, sp.sref.mem, !sp.buf.is_null());
        if !plan.ok {
            let mut fmt = StackFmt::<256>::new();
            let _ = write!(fmt, "sift: a spool of {} bytes read to {}", sp.sref.len, sp.pos.wrapping_add(len as u64));
            return Err(SiftError::invariant(fmt.as_str()));
        }
        let mut read = 0usize;
        if plan.buf_len > 0 {
            if !dst.is_null() {
                sift_pg_base::guard::copy_opt(sp.buf.add(plan.buf_off), dst, plan.buf_len);
            }
            sp.pos += plan.buf_len as u64;
            read += plan.buf_len;
        }
        let mut arena_len = plan.arena_len;
        if arena_len > 0 && sp.block == 0 {
            sp.block = sp.sref.first;
            for _ in 0..sp.pos as usize / SPOOL_BLOCK_DATA {
                sp.block = (*arena_block(sp.arena, sp.block)).next;
            }
        }
        while arena_len > 0 {
            let off = (sp.pos as usize) % SPOOL_BLOCK_DATA;
            let n = arena_len.min(SPOOL_BLOCK_DATA - off);
            if !dst.is_null() {
                let src = (&raw mut (*arena_block(sp.arena, sp.block)).data).cast::<u8>().add(off);
                sift_pg_base::guard::copy_opt(src, dst.add(read), n);
            }
            sp.pos += n as u64;
            read += n;
            arena_len -= n;
            if off + n == SPOOL_BLOCK_DATA {
                sp.block = (*arena_block(sp.arena, sp.block)).next;
            }
        }
        if plan.file_len > 0 {
            if sp.file_at_end && !dst.is_null() {
                sp.seek_file(sp.pos - sp.sref.mem, false)?;
            }
            if dst.is_null() {
                sp.seek_file(sp.pos - sp.sref.mem + plan.file_len as u64, false)?;
            } else {
                sp.open_file()?.read(sift_pg_base::guard::opt_slice_mut(dst.add(read), plan.file_len))?;
            }
            sp.pos += plan.file_len as u64;
        }
        Ok(())
    }
}
pub extern "C" fn sift_spool_arena_size(budget: usize) -> usize {
    spool_arena_size(sift_util_spool_arena_data_off(), budget)
}
pub unsafe fn sift_spool_arena_init(arena: *mut SiftSpoolArena, budget: usize) {
    unsafe {
        sift_util_spool_spin_init(arena.cast());
        let tail = arena_tail(arena.cast());
        tail.next = 0;
        tail.free = 0;
        tail.live.store(0, Ordering::Relaxed);
        tail.nblocks = budget / SPOOL_BLOCK_BYTES;
    }
}
pub unsafe extern "C" fn sift_spool_arena_used(arena: *mut SiftSpoolArena) -> usize {
    unsafe { arena_tail(arena.cast()).live.load(Ordering::Acquire) as usize }
}
pub unsafe fn sift_spool_arena_free(arena: *mut SiftSpoolArena) -> usize {
    unsafe { spool_arena_free(arena_tail(arena).nblocks, sift_spool_arena_used(arena.cast())) }
}
pub fn sift_spool_resident(sref: CSiftSpoolRef) -> usize {
    spool_resident_bytes(sref.mem)
}
pub fn sift_spool_limit_resident(sp: &mut CSiftSpool, bytes: usize) {
    sp.resident_blocks = spool_limit_resident_blocks(bytes);
}
pub unsafe extern "C" fn sift_spool_len(sp: *const SiftSpool) -> u64 {
    unsafe { (&*sp.cast::<CSiftSpool>()).sref.len }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_spool_temp_bytes(sp: &CSiftSpool) -> u64 {
    sp.sref.len - sp.sref.mem
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_spool_spilled(sp: &CSiftSpool) -> bool {
    sp.file().is_some()
}
fn spool_begin_try(budget: usize) -> Result<*mut CSiftSpool, sift_host::SiftError> {
    // SAFETY: a zeroed spool is an empty one, and nothing else refers to it.
    unsafe {
        let mut eb = SiftErrBuf::default();
        let raw = allocation(
            sift_host_alloc(ptr::null_mut(), ptr::null_mut(), size_of::<CSiftSpool>(), 0, true, &mut eb),
            &eb,
        )?;
        let sp = &mut *raw.cast::<CSiftSpool>();
        sp.mcxt = sift_util_current_mcxt();
        sp.max = budget.min(MAX_ALLOC_SIZE);
        Ok(sp)
    }
}
pub unsafe extern "C" fn sift_spool_budget(budget: usize) -> *mut SiftSpool {
    raise_if_err(spool_begin_try(budget)).cast()
}
pub unsafe extern "C" fn sift_spool_begin() -> *mut c_void {
    unsafe { sift_spool_budget(sift_host_mem_budget_bytes(BUDGET_MAINT_MEM, 1, 1) / SPOOL_SHARES).cast() }
}
pub unsafe extern "C" fn sift_spool_pool(pool: *mut CSiftSpoolPool) -> *mut SiftSpool {
    unsafe {
        let raw = sift_spool_budget((&*pool).budget);
        (&mut *raw.cast::<CSiftSpool>()).pool = pool;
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
        let sp = &mut *raw.cast::<CSiftSpool>();
        sp.arena = arena.cast();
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
        let sp = &mut *raw.cast::<CSiftSpool>();
        sp.arena = arena.cast();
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
pub unsafe fn sift_spool_export(sp: *mut sift_abi::handles::SiftAggSpec) -> CSiftSpoolRef {
    unsafe {
        let spool = &mut *sp.cast::<CSiftSpool>();
        spool.owned = false;
        let sref = spool.sref;
        raise_if_err(spool.shared.take().map_or(Ok(()), SharedSpill::finish));
        sift_spool_close(sp.cast());
        sref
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
        if sref.first != 0 {
            arena_release(arena.cast(), sref.first);
        }
    }
}
unsafe fn spool_write_try(sp: *mut CSiftSpool, data: *const u8, len: usize) -> Result<(), sift_host::SiftError> {
    unsafe {
        if len == 0 {
            return Ok(());
        }
        let sp = &mut *sp;
        let src = data;
        let mut mem = 0usize;
        if sp.file().is_none() {
            if !sp.arena.is_null() {
                mem = shared_write(sp, src, len);
            } else {
                let (has_pool, pool_budget, pool_used) = if sp.pool.is_null() {
                    (false, 0, 0)
                } else {
                    let p = &*sp.pool;
                    (true, p.budget, p.used)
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
                    if !sp.pool.is_null() {
                        (&mut *sp.pool).used += plan.pool_delta;
                    }
                    sp.cap = plan.grow_cap;
                }
                if mem > 0 {
                    sift_pg_base::guard::copy_opt(src, sp.buf.add(sp.sref.mem as usize), mem);
                    sp.sref.mem += mem as u64;
                }
            }
        }
        if mem < len {
            let rest = sift_pg_base::guard::opt_slice(src.add(mem), len - mem);
            if sp.file().is_none() {
                match NonNull::new(sp.fs) {
                    None => sp.file = Some(SpillFile::for_query()?),
                    Some(fs) => {
                        let (set, name) = (FileSetRef::from_raw(fs), file_name(cstr_bytes_with_nul(sp.name)));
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
    unsafe { raise_if_err(spool_write_try(sp.cast(), data, len)) };
}
pub unsafe extern "C" fn sift_spool_rewind(sp: *mut SiftSpool) {
    unsafe { raise_if_err(spool_rewind_try(&mut *sp.cast())) };
}
pub unsafe extern "C" fn sift_spool_read(sp: *mut SiftSpool, dst: *mut u8, len: usize) {
    unsafe { raise_if_err(spool_read_try(sp.cast(), dst, len)) };
}
fn spool_seek_try(s: &mut CSiftSpool, pos: u64) -> Result<(), sift_host::SiftError> {
    // SAFETY: the caller has the only use of the spool during the call.
    unsafe {
        match plan_spool_seek(pos, s.pos, s.sref.len, s.sref.mem, s.file().is_some()) {
            SeekAction::OutOfBounds => {
                let mut fmt = StackFmt::<256>::new();
                let _ = write!(fmt, "sift: a spool of {} bytes sought to {pos}", s.sref.len);
                Err(sift_host::SiftError::invariant(fmt.as_str()))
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
                spool_read_try(s, ptr::null_mut(), skip as usize)
            }
            SeekAction::Skip(skip) => spool_read_try(s, ptr::null_mut(), skip as usize),
        }
    }
}
pub unsafe fn sift_spool_seek(sp: *mut CSiftSpool, pos: u64) {
    unsafe { raise_if_err(spool_seek_try(&mut *sp, pos)) };
}
pub unsafe extern "C" fn sift_spool_close(sp: *mut SiftSpool) {
    unsafe {
        let (owned, first, arena, buf, pool, cap, name) = {
            let s = &mut *sp.cast::<CSiftSpool>();
            (s.file, s.shared) = (None, None);
            (s.owned, s.sref.first, s.arena, s.buf, s.pool, s.cap, s.name)
        };
        if owned && first != 0 {
            arena_release(arena, first);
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
        sift_host_free(sp);
    }
}
/// A spool that holds items of one type: in memory up to its budget, then in a temporary file.
///
/// Copies are the same spool, and share the place where the next read starts.
#[repr(transparent)]
#[derive(Debug)]
pub struct RecordSpool<T> {
    spool: ptr::NonNull<CSiftSpool>,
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
impl<T: Copy> RecordSpool<T> {
    /// # Safety
    /// The current memory context must live for as long as a copy of the result is used.
    pub unsafe fn begin(budget: usize) -> Result<Self, sift_host::SiftError> {
        // SAFETY: the caller keeps the context, and the new spool is empty.
        unsafe { spool_begin_try(budget).map(|spool| Self::from_raw(spool)) }
    }
    /// # Safety
    /// `spool` must be live for as long as a copy of the result is used, and hold whole items of type `T` alone.
    pub unsafe fn from_raw(spool: *mut CSiftSpool) -> Self {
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
    /// Appends the bytes of all items.
    pub fn extend(self, items: &[T]) -> Result<(), sift_host::SiftError> {
        // SAFETY: as in `push`.
        unsafe { spool_write_try(self.spool.as_ptr(), items.as_ptr().cast(), size_of_val(items)) }
    }
    /// Reads as many items as `items` has room for.
    pub fn read_into(self, items: &mut [T]) -> Result<(), sift_host::SiftError> {
        // SAFETY: as in `read`.
        unsafe { spool_read_try(self.spool.as_ptr(), items.as_mut_ptr().cast(), size_of_val(items)) }
    }
    pub fn read_at(self, at: usize) -> Result<T, sift_host::SiftError>
    where
        T: sift_pg_base::zero::FromZeros,
    {
        self.with_spool(|sp| spool_seek_try(sp, at as u64 * size_of::<T>() as u64))?;
        self.read()
    }
    fn with_spool<R>(mut self, op: impl FnOnce(&mut CSiftSpool) -> R) -> R {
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
