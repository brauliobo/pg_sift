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
    block: usize,
}
impl CSiftSpool {
    fn file(&self) -> Option<&SpillFile> {
        self.file.as_ref().or(self.shared.as_deref())
    }

    fn open_file(&self) -> Result<&SpillFile, SiftError> {
        self.file().ok_or_else(|| SiftError::invariant("a spool has no file"))
    }

    fn seek_file(&self, pos: u64) -> Result<(), SiftError> {
        self.open_file()?.seek(SpillPos::after(pos - self.sref.mem))
    }
}
#[inline]
unsafe fn arena_tail<'a>(arena: *mut SiftSpoolArena) -> &'a mut SpoolArenaTail {
    unsafe {
        let off = sift_util_spool_arena_next_off();
        &mut *arena.byte_add(off).cast::<SpoolArenaTail>()
    }
}
#[inline]
unsafe fn arena_block_next_ptr(arena: *mut SiftSpoolArena, block: usize) -> *mut usize {
    unsafe {
        let data_off = sift_util_spool_arena_data_off();
        let byte_off = data_off + (block - 1) * SPOOL_BLOCK_BYTES;
        arena.byte_add(byte_off).cast::<usize>()
    }
}
#[inline]
unsafe fn arena_block_data_ptr(arena: *mut SiftSpoolArena, block: usize) -> *mut u8 {
    unsafe { arena_block_next_ptr(arena, block).add(1).cast::<u8>() }
}
unsafe fn arena_release(arena: *mut SiftSpoolArena, first: usize) {
    let (mut last, mut n) = (first, 1u64);
    unsafe {
        loop {
            let nxt = *arena_block_next_ptr(arena, last);
            if nxt == 0 {
                break;
            }
            last = nxt;
            n += 1;
        }
        sift_util_spool_spin_acquire(arena);
        let tail = arena_tail(arena);
        *arena_block_next_ptr(arena, last) = tail.free;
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
            tail.free = *arena_block_next_ptr(arena, block);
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
                if sp.block != 0 {
                    *arena_block_next_ptr(sp.arena, sp.block) = next;
                } else {
                    sp.sref.first = next;
                }
                sp.block = next;
                *arena_block_next_ptr(sp.arena, next) = 0;
            }
            let dst = arena_block_data_ptr(sp.arena, sp.block).add(step.block_off);
            sift_pg_base::guard::copy_opt(data.add(written), dst, step.chunk_len);
            sp.sref.mem += step.chunk_len as u64;
            written += step.chunk_len;
        }
        written
    }
}
#[inline]
fn raise_pair(st: SiftStatus, eb: &SiftErrBuf) -> ! {
    unsafe { sift_util_raise(ptr::null_mut(), st, eb) };
}
fn raise_if_err<T>(res: Result<T, SiftError>) -> T {
    match res {
        Ok(v) => v,
        Err(e) => {
            let mut eb = SiftErrBuf::default();
            let st = unsafe { sift_pg_base::guard::write_error(&mut eb, &e) };
            drop(e);
            raise_pair(st, &eb);
        }
    }
}
fn raise_on_err(f: impl FnOnce() -> Result<(), SiftError>) {
    raise_if_err(f());
}
fn spool_alloc_or_raise(mcxt: *mut sift_abi::HostMemCtx, buf: *mut u8, bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
    let raw = unsafe {
        if !buf.is_null() {
            sift_host_realloc(buf.cast(), ptr::null_mut(), bytes, &mut eb)
        } else {
            sift_host_alloc(mcxt, ptr::null_mut(), bytes, 0, zero, &mut eb)
        }
    };
    if raw.is_null() {
        let st = SiftStatus::from_u32(eb.status);
        raise_pair(if st.is_ok() { SiftStatus::ErrOom } else { st }, &eb);
    }
    raw
}
pub unsafe fn spool_rewind_try(sp: *mut CSiftSpool) -> Result<(), SiftError> {
    unsafe {
        let sp = &mut *sp.cast::<CSiftSpool>();
        sp.pos = 0;
        sp.block = sp.sref.first;
        sp.file().map_or(Ok(()), SpillFile::rewind)
    }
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
        while arena_len > 0 {
            let off = (sp.pos as usize) % SPOOL_BLOCK_DATA;
            let n = arena_len.min(SPOOL_BLOCK_DATA - off);
            if !dst.is_null() {
                let src = arena_block_data_ptr(sp.arena, sp.block).add(off);
                sift_pg_base::guard::copy_opt(src, dst.add(read), n);
            }
            sp.pos += n as u64;
            read += n;
            arena_len -= n;
            if off + n == SPOOL_BLOCK_DATA {
                sp.block = *arena_block_next_ptr(sp.arena, sp.block);
            }
        }
        if plan.file_len > 0 {
            if dst.is_null() {
                sp.seek_file(sp.pos + plan.file_len as u64)?;
            } else {
                sp.open_file()?.read(sift_pg_base::guard::opt_slice_mut(dst.add(read), plan.file_len))?;
            }
            sp.pos += plan.file_len as u64;
        }
        Ok(())
    }
}
pub extern "C" fn sift_spool_arena_size(budget: usize) -> usize {
    spool_arena_size(unsafe { sift_util_spool_arena_data_off() }, budget)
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
pub unsafe fn sift_spool_limit_resident(sp: *mut CSiftSpool, bytes: usize) {
    unsafe { (&mut *sp).resident_blocks = spool_limit_resident_blocks(bytes) };
}
pub unsafe extern "C" fn sift_spool_len(sp: *const SiftSpool) -> u64 {
    unsafe { (&*sp.cast::<CSiftSpool>()).sref.len }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_temp_bytes(sp: *const SiftSpool) -> u64 {
    unsafe {
        let s = &*sp.cast::<CSiftSpool>();
        s.sref.len - s.sref.mem
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_spilled(sp: *const SiftSpool) -> bool {
    unsafe { (&*sp.cast::<CSiftSpool>()).file().is_some() }
}
pub unsafe extern "C" fn sift_spool_budget(budget: usize) -> *mut SiftSpool {
    unsafe {
        let raw = spool_alloc_or_raise(ptr::null_mut(), ptr::null_mut(), core::mem::size_of::<CSiftSpool>(), true);
        let sp = &mut *raw.cast::<CSiftSpool>();
        sp.mcxt = sift_util_current_mcxt();
        sp.max = budget.min(MAX_ALLOC_SIZE);
        raw.cast()
    }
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
            let dup = spool_alloc_or_raise(ptr::null_mut(), ptr::null_mut(), bytes.len(), false);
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
pub unsafe extern "C" fn sift_spool_write(sp: *mut SiftSpool, data: *const u8, len: usize) {
    unsafe {
        if len == 0 {
            return;
        }
        let sp = &mut *sp.cast::<CSiftSpool>();
        let src = data.cast::<u8>();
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
                    let grown = spool_alloc_or_raise(sp.mcxt, sp.buf, plan.grow_cap, false);
                    sp.buf = grown.cast::<u8>();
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
                    None => sp.file = Some(raise_if_err(SpillFile::for_query())),
                    Some(fs) => {
                        let (set, name) = (FileSetRef::from_raw(fs), file_name(cstr_bytes_with_nul(sp.name)));
                        sp.shared = Some(raise_if_err(SharedSpill::create_in(set, name)));
                    }
                }
            }
            raise_if_err(sp.open_file().and_then(|file| file.write(rest)));
        }
        sp.sref.len += len as u64;
    }
}
pub unsafe extern "C" fn sift_spool_rewind(sp: *mut SiftSpool) {
    unsafe { raise_on_err(|| spool_rewind_try(sp.cast())) };
}
pub unsafe extern "C" fn sift_spool_read(sp: *mut SiftSpool, dst: *mut u8, len: usize) {
    unsafe { raise_on_err(|| spool_read_try(sp.cast(), dst.cast::<u8>(), len)) };
}
pub unsafe fn sift_spool_seek(sp: *mut CSiftSpool, pos: u64) {
    unsafe {
        let s = &mut *sp.cast::<CSiftSpool>();
        match plan_spool_seek(pos, s.pos, s.sref.len, s.sref.mem, s.file().is_some()) {
            SeekAction::OutOfBounds => {
                let mut fmt = StackFmt::<256>::new();
                let _ = write!(fmt, "sift: a spool of {} bytes sought to {pos}", s.sref.len);
                raise_on_err(|| Err(SiftError::invariant(fmt.as_str())));
            }
            SeekAction::Noop => {}
            SeekAction::FileSeek(_) => {
                raise_if_err(s.seek_file(pos));
                s.block = 0;
                s.pos = pos;
            }
            SeekAction::RewindAndSkip(skip) => {
                raise_on_err(|| spool_rewind_try(sp).and_then(|()| spool_read_try(sp, ptr::null_mut(), skip as usize)));
            }
            SeekAction::Skip(skip) => {
                raise_on_err(|| spool_read_try(sp, ptr::null_mut(), skip as usize));
            }
        }
    }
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
