use crate::abi::consts::{MAX_ALLOC_SIZE, SEEK_SET};
use crate::c::{
    sift_host_alloc, sift_host_buffile_close, sift_host_buffile_read_exact, sift_host_buffile_seek,
    sift_host_buffile_write, sift_host_free, sift_host_mem_budget_bytes, sift_host_realloc,
};
use crate::sys::runtime::arena::{
    StackFmt, sift_util_buffile_create, sift_util_buffile_delete, sift_util_buffile_export,
    sift_util_buffile_open, sift_util_current_mcxt, sift_util_raise,
    sift_util_spool_arena_data_off, sift_util_spool_arena_next_off, sift_util_spool_spin_acquire,
    sift_util_spool_spin_init, sift_util_spool_spin_release,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::fmt::Write as _;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_col_am::spool::{
    SPOOL_BLOCK_BYTES, SeekAction, cpu_level_from_flags, cpu_parse_level, cpu_pdep_is_slow,
    plan_local_write, plan_shared_write_step, plan_spool_read, plan_spool_seek, spool_arena_free,
    spool_arena_size, spool_limit_resident_blocks, spool_resident_bytes,
};
const SPOOL_SHARES: usize = 32;
const SPOOL_BLOCK_DATA: usize = SPOOL_BLOCK_BYTES - core::mem::size_of::<usize>();
use sift_abi::pg::SEEK_CUR;
const BUDGET_MAINT_MEM: u8 = 2;
pub use sift_pg_base::abi::engine::{CSiftSpoolPool, CSiftSpoolRef};
#[repr(C)]
struct SpoolArenaTail {
    next: usize,
    free: usize,
    live: AtomicU64,
    nblocks: usize,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftSpool {
    mcxt: *mut sift_abi::HostMemCtx,
    file: *mut HostBufFile,
    buf: *mut u8,
    cap: usize,
    max: usize,
    resident_blocks: usize,
    pos: u64,
    sref: CSiftSpoolRef,
    arena: *mut c_void,
    pool: *mut CSiftSpoolPool,
    fs: *mut c_void,
    owned: bool,
    name: *mut c_char,
    block: usize,
}
#[inline]
unsafe fn arena_tail<'a>(arena: *mut c_void) -> &'a mut SpoolArenaTail {
    unsafe {
        let off = sift_util_spool_arena_next_off();
        &mut *arena.byte_add(off).cast::<SpoolArenaTail>()
    }
}
#[inline]
unsafe fn arena_block_next_ptr(arena: *mut c_void, block: usize) -> *mut usize {
    unsafe {
        let data_off = sift_util_spool_arena_data_off();
        let byte_off = data_off + (block - 1) * SPOOL_BLOCK_BYTES;
        arena.byte_add(byte_off).cast::<usize>()
    }
}
#[inline]
unsafe fn arena_block_data_ptr(arena: *mut c_void, block: usize) -> *mut u8 {
    unsafe { arena_block_next_ptr(arena, block).add(1).cast::<u8>() }
}
unsafe fn arena_release(arena: *mut c_void, first: usize) {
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
        tail.live.fetch_add(
            0u64.wrapping_sub(n.wrapping_mul(SPOOL_BLOCK_BYTES as u64)),
            Ordering::SeqCst,
        );
        sift_util_spool_spin_release(arena);
    }
}
unsafe fn arena_take(arena: *mut c_void) -> usize {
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
            tail.live
                .fetch_add(SPOOL_BLOCK_BYTES as u64, Ordering::SeqCst);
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
            ptr::copy_nonoverlapping(data.add(written), dst, step.chunk_len);
            sp.sref.mem += step.chunk_len as u64;
            written += step.chunk_len;
        }
        written
    }
}
#[inline]
fn fail_invariant(eb: &mut SiftErrBuf, msg: &str) -> SiftStatus {
    eb.set(SiftStatus::ErrInvariant, msg, "", "");
    SiftStatus::ErrInvariant
}
#[inline]
fn raise_pair(st: SiftStatus, eb: &SiftErrBuf) -> ! {
    unsafe { sift_util_raise(ptr::null_mut(), st, eb) };
}
fn raise_on_err(f: impl FnOnce(&mut SiftErrBuf) -> Result<(), SiftStatus>) {
    let mut eb = SiftErrBuf::zeroed();
    if let Err(st) = f(&mut eb) {
        raise_pair(st, &eb);
    }
}
pub unsafe fn spool_rewind_try(sp: *mut c_void, eb: &mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe {
        let sp = &mut *sp.cast::<CSiftSpool>();
        sp.pos = 0;
        sp.block = sp.sref.first;
        if !sp.file.is_null() {
            let st = sift_host_buffile_seek(sp.file, 0, 0, SEEK_SET, eb);
            if !st.is_ok() {
                return Err(fail_invariant(eb, "sift: could not rewind a spool"));
            }
        }
        Ok(())
    }
}
pub unsafe fn spool_read_try(
    sp: *mut c_void,
    dst: *mut u8,
    len: usize,
    eb: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let sp = &mut *sp.cast::<CSiftSpool>();
        let plan = plan_spool_read(sp.pos, len, sp.sref.len, sp.sref.mem, !sp.buf.is_null());
        if !plan.ok {
            let mut fmt = StackFmt::<256>::new();
            let _ = write!(
                fmt,
                "sift: a spool of {} bytes read to {}",
                sp.sref.len,
                sp.pos.wrapping_add(len as u64)
            );
            return Err(fail_invariant(eb, fmt.as_str()));
        }
        let mut read = 0usize;
        if plan.buf_len > 0 {
            if !dst.is_null() {
                ptr::copy_nonoverlapping(sp.buf.add(plan.buf_off), dst, plan.buf_len);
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
                ptr::copy_nonoverlapping(src, dst.add(read), n);
            }
            sp.pos += n as u64;
            read += n;
            arena_len -= n;
            if off + n == SPOOL_BLOCK_DATA {
                sp.block = *arena_block_next_ptr(sp.arena, sp.block);
            }
        }
        if plan.file_len > 0 {
            if !dst.is_null() {
                let st = sift_host_buffile_read_exact(sp.file, dst.add(read), plan.file_len, eb);
                if !st.is_ok() {
                    return Err(st);
                }
            } else {
                let st = sift_host_buffile_seek(sp.file, 0, plan.file_len as i64, SEEK_CUR, eb);
                if !st.is_ok() {
                    return Err(fail_invariant(eb, "sift: could not skip spool bytes"));
                }
            }
            sp.pos += plan.file_len as u64;
        }
        Ok(())
    }
}
pub extern "C" fn sift_spool_arena_size(budget: usize) -> usize {
    spool_arena_size(unsafe { sift_util_spool_arena_data_off() }, budget)
}
pub unsafe extern "C" fn sift_spool_arena_init(arena: *mut c_void, budget: usize) {
    unsafe {
        sift_util_spool_spin_init(arena);
        let tail = arena_tail(arena);
        tail.next = 0;
        tail.free = 0;
        tail.live.store(0, Ordering::Relaxed);
        tail.nblocks = budget / SPOOL_BLOCK_BYTES;
    }
}
pub unsafe extern "C" fn sift_spool_arena_used(arena: *mut c_void) -> usize {
    unsafe { arena_tail(arena).live.load(Ordering::Acquire) as usize }
}
pub unsafe fn sift_spool_arena_free(arena: *mut c_void) -> usize {
    unsafe { spool_arena_free(arena_tail(arena).nblocks, sift_spool_arena_used(arena)) }
}
pub fn sift_spool_resident(sref: CSiftSpoolRef) -> usize {
    spool_resident_bytes(sref.mem)
}
pub unsafe fn sift_spool_limit_resident(sp: *mut c_void, bytes: usize) {
    unsafe { (*sp.cast::<CSiftSpool>()).resident_blocks = spool_limit_resident_blocks(bytes) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_len(sp: *const c_void) -> u64 {
    unsafe { (*sp.cast::<CSiftSpool>()).sref.len }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_temp_bytes(sp: *const c_void) -> u64 {
    unsafe {
        let s = &*sp.cast::<CSiftSpool>();
        s.sref.len - s.sref.mem
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_spilled(sp: *const c_void) -> bool {
    unsafe { !(*sp.cast::<CSiftSpool>()).file.is_null() }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_budget(budget: usize) -> *mut c_void {
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let raw = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            core::mem::size_of::<CSiftSpool>(),
            0,
            true,
            &mut eb,
        );
        if raw.is_null() {
            let st = SiftStatus::from_u32(eb.status);
            let eff = if st.is_ok() { SiftStatus::ErrOom } else { st };
            raise_pair(eff, &eb);
        }
        let sp = raw.cast::<CSiftSpool>();
        (*sp).mcxt = sift_util_current_mcxt();
        (*sp).max = budget.min(MAX_ALLOC_SIZE);
        raw
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_begin() -> *mut c_void {
    unsafe { sift_spool_budget(sift_host_mem_budget_bytes(BUDGET_MAINT_MEM, 1, 1) / SPOOL_SHARES) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_pool(pool: *mut CSiftSpoolPool) -> *mut c_void {
    unsafe {
        let raw = sift_spool_budget((*pool).budget);
        (*raw.cast::<CSiftSpool>()).pool = pool;
        raw
    }
}
pub unsafe extern "C" fn sift_spool_shared(
    arena: *mut c_void,
    fs: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    unsafe {
        let raw = sift_spool_budget(0);
        let sp = raw.cast::<CSiftSpool>();
        (*sp).arena = arena;
        (*sp).resident_blocks = usize::MAX;
        (*sp).fs = fs;
        (*sp).owned = true;
        if !name.is_null() {
            let bytes = CStr::from_ptr(name).to_bytes_with_nul();
            let mut eb = SiftErrBuf::zeroed();
            let dup = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                bytes.len(),
                0,
                false,
                &mut eb,
            );
            if dup.is_null() {
                let st = SiftStatus::from_u32(eb.status);
                raise_pair(if st.is_ok() { SiftStatus::ErrOom } else { st }, &eb);
            }
            sift_pg_base::guard::write_slice(dup.cast::<u8>(), bytes.as_ref());
            (*sp).name = dup.cast::<c_char>();
        }
        raw
    }
}
pub unsafe extern "C" fn sift_spool_open(
    arena: *mut c_void,
    fs: *mut c_void,
    name: *const c_char,
    sref: CSiftSpoolRef,
) -> *mut c_void {
    unsafe {
        let raw = sift_spool_budget(0);
        let sp = raw.cast::<CSiftSpool>();
        (*sp).arena = arena;
        (*sp).sref = sref;
        (*sp).block = sref.first;
        if sref.mem < sref.len {
            let mut eb = SiftErrBuf::zeroed();
            let mut f: *mut HostBufFile = ptr::null_mut();
            let st = sift_util_buffile_open(fs, name, &mut f, &mut eb);
            if !st.is_ok() {
                raise_pair(st, &eb);
            }
            (*sp).file = f;
        }
        raw
    }
}
pub unsafe fn sift_spool_export(sp: *mut c_void) -> CSiftSpoolRef {
    let sp_t = sp.cast::<CSiftSpool>();
    unsafe {
        let sref = (*sp_t).sref;
        if !(*sp_t).file.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_util_buffile_export((*sp_t).file, &mut eb);
            if !st.is_ok() {
                raise_pair(st, &eb);
            }
        }
        (*sp_t).owned = false;
        sift_spool_close(sp);
        sref
    }
}
pub unsafe extern "C" fn sift_spool_delete(
    arena: *mut c_void,
    fs: *mut c_void,
    name: *const c_char,
    sref: CSiftSpoolRef,
) {
    unsafe {
        if sref.mem < sref.len {
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_util_buffile_delete(fs, name, &mut eb);
            if !st.is_ok() {
                raise_pair(st, &eb);
            }
        }
        if sref.first != 0 {
            arena_release(arena, sref.first);
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_write(sp: *mut c_void, data: *const c_void, len: usize) {
    unsafe {
        if len == 0 {
            return;
        }
        let sp = &mut *sp.cast::<CSiftSpool>();
        let src = data.cast::<u8>();
        let mut mem = 0usize;
        if sp.file.is_null() {
            if !sp.arena.is_null() {
                mem = shared_write(sp, src, len);
            } else {
                let (has_pool, pool_budget, pool_used) = if sp.pool.is_null() {
                    (false, 0, 0)
                } else {
                    let p = &*sp.pool;
                    (true, p.budget, p.used)
                };
                let plan = plan_local_write(
                    sp.max,
                    sp.cap,
                    has_pool,
                    pool_budget,
                    pool_used,
                    sp.sref.mem,
                    len,
                );
                mem = plan.to_mem;
                if plan.grow_cap > 0 {
                    let mut eb = SiftErrBuf::zeroed();
                    let grown = if !sp.buf.is_null() {
                        sift_host_realloc(sp.buf.cast(), ptr::null_mut(), plan.grow_cap, &mut eb)
                    } else {
                        sift_host_alloc(sp.mcxt, ptr::null_mut(), plan.grow_cap, 0, false, &mut eb)
                    };
                    if grown.is_null() {
                        let st = SiftStatus::from_u32(eb.status);
                        raise_pair(if st.is_ok() { SiftStatus::ErrOom } else { st }, &eb);
                    }
                    sp.buf = grown.cast::<u8>();
                    if !sp.pool.is_null() {
                        (*sp.pool).used += plan.pool_delta;
                    }
                    sp.cap = plan.grow_cap;
                }
                if mem > 0 {
                    ptr::copy_nonoverlapping(src, sp.buf.add(sp.sref.mem as usize), mem);
                    sp.sref.mem += mem as u64;
                }
            }
        }
        if mem < len {
            let mut eb = SiftErrBuf::zeroed();
            if sp.file.is_null() {
                let mut f: *mut HostBufFile = ptr::null_mut();
                let st = sift_util_buffile_create(sp.mcxt, sp.fs, sp.name, &mut f, &mut eb);
                if !st.is_ok() {
                    raise_pair(st, &eb);
                }
                sp.file = f;
            }
            let st = sift_host_buffile_write(sp.file, src.add(mem), len - mem, &mut eb);
            if !st.is_ok() {
                raise_pair(st, &eb);
            }
        }
        sp.sref.len += len as u64;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_rewind(sp: *mut c_void) {
    unsafe { raise_on_err(|eb| spool_rewind_try(sp, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_read(sp: *mut c_void, dst: *mut c_void, len: usize) {
    unsafe { raise_on_err(|eb| spool_read_try(sp, dst.cast::<u8>(), len, eb)) };
}
pub unsafe fn sift_spool_seek(sp: *mut c_void, pos: u64) {
    unsafe {
        let s = &mut *sp.cast::<CSiftSpool>();
        match plan_spool_seek(pos, s.pos, s.sref.len, s.sref.mem, !s.file.is_null()) {
            SeekAction::OutOfBounds => {
                let mut fmt = StackFmt::<256>::new();
                let _ = write!(fmt, "sift: a spool of {} bytes sought to {pos}", s.sref.len);
                raise_on_err(|eb| Err(fail_invariant(eb, fmt.as_str())));
            }
            SeekAction::Noop => {}
            SeekAction::FileSeek(off) => {
                let mut eb = SiftErrBuf::zeroed();
                let st = sift_host_buffile_seek(s.file, 0, off as i64, SEEK_SET, &mut eb);
                if !st.is_ok() {
                    raise_on_err(|eb| Err(fail_invariant(eb, "sift: could not seek spool bytes")));
                }
                s.block = 0;
                s.pos = pos;
            }
            SeekAction::RewindAndSkip(skip) => {
                raise_on_err(|eb| {
                    spool_rewind_try(sp, eb)
                        .and_then(|()| spool_read_try(sp, ptr::null_mut(), skip as usize, eb))
                });
            }
            SeekAction::Skip(skip) => {
                raise_on_err(|eb| spool_read_try(sp, ptr::null_mut(), skip as usize, eb));
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_close(sp: *mut c_void) {
    let sp_t = sp.cast::<CSiftSpool>();
    unsafe {
        if (*sp_t).owned && (*sp_t).sref.first != 0 {
            arena_release((*sp_t).arena, (*sp_t).sref.first);
        }
        if !(*sp_t).file.is_null() {
            sift_host_buffile_close((*sp_t).file);
        }
        if !(*sp_t).buf.is_null() {
            if !(*sp_t).pool.is_null() {
                (*(*sp_t).pool).used -= (*sp_t).cap;
            }
            sift_host_free((*sp_t).buf);
        }
        if !(*sp_t).name.is_null() {
            sift_host_free((*sp_t).name);
        }
        sift_host_free(sp);
    }
}
pub(crate) extern "C" fn sift_rs_cpu_pdep_slow(cpuid_eax: u32) -> bool {
    cpu_pdep_is_slow(cpuid_eax)
}
pub(crate) fn sift_rs_cpu_level_from_flags(flags: u32, have_neon: bool) -> c_int {
    cpu_level_from_flags(flags, have_neon)
}
pub(crate) unsafe fn sift_rs_cpu_parse_level(name: *const c_char, have_neon: bool) -> c_int {
    let opt = if name.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(name) }.to_str().unwrap_or(""))
    };
    cpu_parse_level(opt, have_neon)
}
#[unsafe(no_mangle)]
pub static sift_vtbl_core_sys_runtime_spool: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    sift_spool_arena_init as *const ::core::ffi::c_void,
    sift_spool_arena_size as *const ::core::ffi::c_void,
    sift_spool_arena_used as *const ::core::ffi::c_void,
    sift_spool_begin as *const ::core::ffi::c_void,
    sift_spool_delete as *const ::core::ffi::c_void,
    sift_spool_open as *const ::core::ffi::c_void,
    sift_spool_shared as *const ::core::ffi::c_void,
]);
