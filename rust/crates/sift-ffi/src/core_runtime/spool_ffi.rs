//! Portable C-ABI FFI runtime for `src/core/spool.h` (replaces `src/core/spool.c`),
//! backed by `#![forbid(unsafe_code)]` `sift_col_am::spool` and host BufFile/SpinLock leaves.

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

use crate::c_host::{
    sift_host_alloc, sift_host_buffile_close, sift_host_buffile_read_exact, sift_host_buffile_seek,
    sift_host_buffile_write, sift_host_free, sift_host_mem_budget_bytes, sift_host_realloc,
};
use crate::core_runtime::arena_ffi::{
    StackFmt, sift_util_buffile_op, sift_util_current_mcxt, sift_util_raise,
    sift_util_spool_arena_data_off, sift_util_spool_arena_next_off, sift_util_spool_spin_op,
};

const SPOOL_SHARES: usize = 32;
const SPOOL_BLOCK_DATA: usize = SPOOL_BLOCK_BYTES - core::mem::size_of::<usize>();
const MAX_ALLOC_SIZE: usize = 0x3FFF_FFFF;
const SEEK_SET: i32 = 0;
const SEEK_CUR: i32 = 1;
const BUDGET_MAINT_MEM: u8 = 2;

/// C-ABI mirror of `SiftSpoolPool` in `src/core/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSpoolPool {
    pub budget: usize,
    pub used: usize,
}

/// C-ABI mirror of `SiftSpoolRef` in `src/core/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSpoolRef {
    pub len: u64,
    pub mem: u64,
    pub first: usize,
}

/// Layout of the fixed fields in `SiftSpoolArena` immediately after `slock_t lock`.
/// Verified against C with `StaticAssertDecl` in `src/host_pg/core_util_pg.c`.
#[repr(C)]
struct SpoolArenaTail {
    next: usize,
    free: usize,
    live: AtomicU64,
    nblocks: usize,
}

/// Opaque spool state (C callers only ever hold `SiftSpool *`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftSpool {
    mcxt: *mut c_void,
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
    // SAFETY: `sift_util_spool_arena_next_off` returns `offsetof(SiftSpoolArena, next)`.
    let off = unsafe { sift_util_spool_arena_next_off() };
    // SAFETY: `arena + off` is aligned and points to the tail fields of `SiftSpoolArena`.
    unsafe { &mut *arena.cast::<u8>().add(off).cast::<SpoolArenaTail>() }
}

#[inline]
unsafe fn arena_block_next_ptr(arena: *mut c_void, block: usize) -> *mut usize {
    // SAFETY: `sift_util_spool_arena_data_off` returns `offsetof(SiftSpoolArena, data)`.
    let data_off = unsafe { sift_util_spool_arena_data_off() };
    let byte_off = data_off + (block - 1) * SPOOL_BLOCK_BYTES;
    // SAFETY: block index is 1-based within `arena->data`.
    unsafe { arena.cast::<u8>().add(byte_off).cast::<usize>() }
}

#[inline]
unsafe fn arena_block_data_ptr(arena: *mut c_void, block: usize) -> *mut u8 {
    // SAFETY: `SpoolBlock.data` starts immediately after `Size next`.
    unsafe { arena_block_next_ptr(arena, block).add(1).cast::<u8>() }
}

unsafe fn arena_release(arena: *mut c_void, first: usize) {
    let mut last = first;
    let mut n = 1u64;
    // SAFETY: follows non-zero linked block indices within `arena`.
    unsafe {
        loop {
            let nxt = *arena_block_next_ptr(arena, last);
            if nxt == 0 {
                break;
            }
            last = nxt;
            n += 1;
        }
        sift_util_spool_spin_op(arena, 1);
        let tail = arena_tail(arena);
        *arena_block_next_ptr(arena, last) = tail.free;
        tail.free = first;
        tail.live.fetch_add(
            0u64.wrapping_sub(n.wrapping_mul(SPOOL_BLOCK_BYTES as u64)),
            Ordering::SeqCst,
        );
        sift_util_spool_spin_op(arena, 2);
    }
}

unsafe fn arena_take(arena: *mut c_void) -> usize {
    // SAFETY: acquires arena spinlock, pops free list or bumps `next`, releases spinlock.
    unsafe {
        sift_util_spool_spin_op(arena, 1);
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
        sift_util_spool_spin_op(arena, 2);
        block
    }
}

#[inline]
unsafe fn shared_write(sp: &mut CSiftSpool, data: *const u8, len: usize) -> usize {
    let mut written = 0usize;
    loop {
        let step = plan_shared_write_step(sp.sref.mem, sp.resident_blocks, len - written);
        if step.stop {
            break;
        }
        if step.need_alloc {
            // SAFETY: `sp.arena` is valid when shared spool writes.
            let next = unsafe { arena_take(sp.arena) };
            if next == 0 {
                break;
            }
            // SAFETY: links newly acquired block into spool's chain.
            unsafe {
                if sp.block != 0 {
                    *arena_block_next_ptr(sp.arena, sp.block) = next;
                } else {
                    sp.sref.first = next;
                }
                sp.block = next;
                *arena_block_next_ptr(sp.arena, next) = 0;
            }
        }
        // SAFETY: `step.block_off + step.chunk_len <= SPOOL_BLOCK_DATA`, `written + chunk_len <= len`.
        unsafe {
            let dst = arena_block_data_ptr(sp.arena, sp.block).add(step.block_off);
            ptr::copy_nonoverlapping(data.add(written), dst, step.chunk_len);
        }
        sp.sref.mem += step.chunk_len as u64;
        written += step.chunk_len;
    }
    written
}

#[inline]
fn fail_invariant(msg: &str) -> (SiftStatus, SiftErrBuf) {
    let mut eb = SiftErrBuf::zeroed();
    eb.set(SiftStatus::ErrInvariant, msg, "", "");
    (SiftStatus::ErrInvariant, eb)
}

#[inline]
unsafe fn raise_pair(st: SiftStatus, eb: &SiftErrBuf) -> ! {
    // SAFETY: callers drop all Rust `Drop` locals before calling `raise_pair`.
    unsafe { sift_util_raise(ptr::null_mut(), st, eb) };
}

pub(crate) unsafe fn spool_rewind_try(sp: *mut c_void) -> Result<(), (SiftStatus, SiftErrBuf)> {
    // SAFETY: `sp` is valid.
    let sp = unsafe { &mut *sp.cast::<CSiftSpool>() };
    sp.pos = 0;
    sp.block = sp.sref.first;
    if !sp.file.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_host_buffile_seek` runs inside `SIFT_HOST_TRY` / `SQ_TRY`.
        let st = unsafe { sift_host_buffile_seek(sp.file, 0, 0, SEEK_SET, &mut eb) };
        if !st.is_ok() {
            return Err(fail_invariant("sift: could not rewind a spool"));
        }
    }
    Ok(())
}

pub(crate) unsafe fn spool_read_try(
    sp: *mut c_void,
    dst: *mut u8,
    len: usize,
) -> Result<(), (SiftStatus, SiftErrBuf)> {
    // SAFETY: `sp` is valid.
    let sp = unsafe { &mut *sp.cast::<CSiftSpool>() };
    let plan = plan_spool_read(sp.pos, len, sp.sref.len, sp.sref.mem, !sp.buf.is_null());
    if !plan.ok {
        let mut fmt = StackFmt::<256>::new();
        let _ = write!(
            fmt,
            "sift: a spool of {} bytes read to {}",
            sp.sref.len,
            sp.pos.wrapping_add(len as u64)
        );
        return Err(fail_invariant(fmt.as_str()));
    }
    let mut read = 0usize;
    if plan.buf_len > 0 {
        if !dst.is_null() {
            // SAFETY: `plan.buf_off + plan.buf_len <= sp.sref.mem <= sp.cap`.
            unsafe { ptr::copy_nonoverlapping(sp.buf.add(plan.buf_off), dst, plan.buf_len) };
        }
        sp.pos += plan.buf_len as u64;
        read += plan.buf_len;
    }
    let mut arena_len = plan.arena_len;
    while arena_len > 0 {
        let off = (sp.pos as usize) % SPOOL_BLOCK_DATA;
        let n = arena_len.min(SPOOL_BLOCK_DATA - off);
        if !dst.is_null() {
            // SAFETY: `sp.block` is a valid 1-based block in `sp.arena`.
            unsafe {
                let src = arena_block_data_ptr(sp.arena, sp.block).add(off);
                ptr::copy_nonoverlapping(src, dst.add(read), n);
            }
        }
        sp.pos += n as u64;
        read += n;
        arena_len -= n;
        if off + n == SPOOL_BLOCK_DATA {
            // SAFETY: advances to the next block in the chain.
            sp.block = unsafe { *arena_block_next_ptr(sp.arena, sp.block) };
        }
    }
    if plan.file_len > 0 {
        let mut eb = SiftErrBuf::zeroed();
        if !dst.is_null() {
            // SAFETY: `sift_host_buffile_read_exact` runs inside `SIFT_HOST_TRY` / `SQ_TRY`.
            let st = unsafe {
                sift_host_buffile_read_exact(sp.file, dst.add(read), plan.file_len, &mut eb)
            };
            if !st.is_ok() {
                return Err((st, eb));
            }
        } else {
            // SAFETY: `sift_host_buffile_seek` runs inside `SIFT_HOST_TRY` / `SQ_TRY`.
            let st = unsafe {
                sift_host_buffile_seek(sp.file, 0, plan.file_len as i64, SEEK_CUR, &mut eb)
            };
            if !st.is_ok() {
                return Err(fail_invariant("sift: could not skip spool bytes"));
            }
        }
        sp.pos += plan.file_len as u64;
    }
    Ok(())
}

// ---- Public C-ABI exports (matching `src/core/spool.h`) ----

#[unsafe(no_mangle)]
pub extern "C" fn sift_spool_arena_size(budget: usize) -> usize {
    // SAFETY: reads `offsetof(SiftSpoolArena, data)`.
    spool_arena_size(unsafe { sift_util_spool_arena_data_off() }, budget)
}

/// # Safety
/// `arena` must point to a valid `SiftSpoolArena`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_arena_init(arena: *mut c_void, budget: usize) {
    // SAFETY: initializes spinlock and tail metadata in `arena`.
    unsafe {
        sift_util_spool_spin_op(arena, 0);
        let tail = arena_tail(arena);
        tail.next = 0;
        tail.free = 0;
        tail.live.store(0, Ordering::Relaxed);
        tail.nblocks = budget / SPOOL_BLOCK_BYTES;
    }
}

/// # Safety
/// `arena` must point to a valid `SiftSpoolArena`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_arena_used(arena: *mut c_void) -> usize {
    // SAFETY: atomic acquire load of `arena->live`.
    unsafe { arena_tail(arena).live.load(Ordering::Acquire) as usize }
}

/// # Safety
/// `arena` must point to a valid `SiftSpoolArena`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_arena_free(arena: *mut c_void) -> usize {
    // SAFETY: `arena` is valid.
    unsafe { spool_arena_free(arena_tail(arena).nblocks, sift_spool_arena_used(arena)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_spool_resident(sref: CSiftSpoolRef) -> usize {
    spool_resident_bytes(sref.mem)
}

/// # Safety
/// `sp` must point to a valid `SiftSpool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_limit_resident(sp: *mut c_void, bytes: usize) {
    // SAFETY: `sp` is valid.
    unsafe { (*sp.cast::<CSiftSpool>()).resident_blocks = spool_limit_resident_blocks(bytes) };
}

/// # Safety
/// `sp` must point to a valid `SiftSpool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_len(sp: *const c_void) -> u64 {
    // SAFETY: `sp` is valid.
    unsafe { (*sp.cast::<CSiftSpool>()).sref.len }
}

/// # Safety
/// `sp` must point to a valid `SiftSpool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_temp_bytes(sp: *const c_void) -> u64 {
    // SAFETY: `sp` is valid.
    unsafe {
        let s = &*sp.cast::<CSiftSpool>();
        s.sref.len - s.sref.mem
    }
}

/// # Safety
/// `sp` must point to a valid `SiftSpool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_spilled(sp: *const c_void) -> bool {
    // SAFETY: `sp` is valid.
    unsafe { !(*sp.cast::<CSiftSpool>()).file.is_null() }
}

/// # Safety
/// Must be called with a valid host memory context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_budget(budget: usize) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` runs inside `SIFT_HOST_TRY` / `SQ_TRY`.
    let raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            core::mem::size_of::<CSiftSpool>(),
            0,
            true,
            &mut eb,
        )
    };
    if raw.is_null() {
        let st = SiftStatus::from_u32(eb.status);
        let eff = if st.is_ok() { SiftStatus::ErrOom } else { st };
        // SAFETY: zero live `Drop` locals.
        unsafe { raise_pair(eff, &eb) };
    }
    let sp = raw.cast::<CSiftSpool>();
    // SAFETY: `sp` was just zero-allocated.
    unsafe {
        (*sp).mcxt = sift_util_current_mcxt();
        (*sp).max = budget.min(MAX_ALLOC_SIZE);
    }
    raw
}

/// # Safety
/// Must be called with a valid host memory context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_begin() -> *mut c_void {
    // SAFETY: queries maintenance memory budget and creates a spool with 1/32 share.
    unsafe { sift_spool_budget(sift_host_mem_budget_bytes(BUDGET_MAINT_MEM, 1, 1) / SPOOL_SHARES) }
}

/// # Safety
/// `pool` must point to a valid `SiftSpoolPool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_pool(pool: *mut CSiftSpoolPool) -> *mut c_void {
    // SAFETY: `pool` is valid.
    unsafe {
        let raw = sift_spool_budget((*pool).budget);
        (*raw.cast::<CSiftSpool>()).pool = pool;
        raw
    }
}

/// # Safety
/// `arena`, `fs`, and optional `name` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_shared(
    arena: *mut c_void,
    fs: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // SAFETY: allocates spool and optionally copies `name` into current memory context.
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
            ptr::copy_nonoverlapping(bytes.as_ptr(), dup.cast::<u8>(), bytes.len());
            (*sp).name = dup.cast::<c_char>();
        }
        raw
    }
}

/// # Safety
/// `arena`, `fs`, and `name` must be valid when `sref.mem < sref.len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_open(
    arena: *mut c_void,
    fs: *mut c_void,
    name: *const c_char,
    sref: CSiftSpoolRef,
) -> *mut c_void {
    // SAFETY: allocates spool and opens backing fileset when spilled.
    unsafe {
        let raw = sift_spool_budget(0);
        let sp = raw.cast::<CSiftSpool>();
        (*sp).arena = arena;
        (*sp).sref = sref;
        (*sp).block = sref.first;
        if sref.mem < sref.len {
            let mut eb = SiftErrBuf::zeroed();
            let mut f: *mut HostBufFile = ptr::null_mut();
            let st = sift_util_buffile_op(1, fs, ptr::null_mut(), name, &mut f, &mut eb);
            if !st.is_ok() {
                raise_pair(st, &eb);
            }
            (*sp).file = f;
        }
        raw
    }
}

/// # Safety
/// `sp` must point to a valid `SiftSpool`; consumes and frees `sp`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_export(sp: *mut c_void) -> CSiftSpoolRef {
    let sp_t = sp.cast::<CSiftSpool>();
    // SAFETY: exports backing fileset (if any), disowns arena chain, and closes `sp`.
    unsafe {
        let sref = (*sp_t).sref;
        if !(*sp_t).file.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_util_buffile_op(
                2,
                (*sp_t).file.cast(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut(),
                &mut eb,
            );
            if !st.is_ok() {
                raise_pair(st, &eb);
            }
        }
        (*sp_t).owned = false;
        sift_spool_close(sp);
        sref
    }
}

/// # Safety
/// `arena`, `fs`, and `name` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_delete(
    arena: *mut c_void,
    fs: *mut c_void,
    name: *const c_char,
    sref: CSiftSpoolRef,
) {
    // SAFETY: deletes backing fileset (if spilled) and returns arena blocks.
    unsafe {
        if sref.mem < sref.len {
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_util_buffile_op(3, fs, ptr::null_mut(), name, ptr::null_mut(), &mut eb);
            if !st.is_ok() {
                raise_pair(st, &eb);
            }
        }
        if sref.first != 0 {
            arena_release(arena, sref.first);
        }
    }
}

/// # Safety
/// `sp` must be valid and `data` must hold `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_write(sp: *mut c_void, data: *const c_void, len: usize) {
    if len == 0 {
        return;
    }
    // SAFETY: `sp` is valid; `data` holds `len` readable bytes.
    let sp = unsafe { &mut *sp.cast::<CSiftSpool>() };
    let src = data.cast::<u8>();
    let mut mem = 0usize;
    if sp.file.is_null() {
        if !sp.arena.is_null() {
            // SAFETY: shared arena write.
            mem = unsafe { shared_write(sp, src, len) };
        } else {
            let (has_pool, pool_budget, pool_used) = if sp.pool.is_null() {
                (false, 0, 0)
            } else {
                // SAFETY: `sp.pool` is valid.
                let p = unsafe { &*sp.pool };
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
                // SAFETY: grows or allocates `sp.buf` inside `SIFT_HOST_TRY` / `SQ_TRY`.
                let grown = unsafe {
                    if !sp.buf.is_null() {
                        sift_host_realloc(sp.buf.cast(), ptr::null_mut(), plan.grow_cap, &mut eb)
                    } else {
                        sift_host_alloc(
                            sp.mcxt.cast(),
                            ptr::null_mut(),
                            plan.grow_cap,
                            0,
                            false,
                            &mut eb,
                        )
                    }
                };
                if grown.is_null() {
                    let st = SiftStatus::from_u32(eb.status);
                    // SAFETY: zero live `Drop` locals.
                    unsafe { raise_pair(if st.is_ok() { SiftStatus::ErrOom } else { st }, &eb) };
                }
                sp.buf = grown.cast::<u8>();
                if !sp.pool.is_null() {
                    // SAFETY: `sp.pool` is valid.
                    unsafe { (*sp.pool).used += plan.pool_delta };
                }
                sp.cap = plan.grow_cap;
            }
            if mem > 0 {
                // SAFETY: `sp.sref.mem + mem <= sp.cap`.
                unsafe { ptr::copy_nonoverlapping(src, sp.buf.add(sp.sref.mem as usize), mem) };
                sp.sref.mem += mem as u64;
            }
        }
    }
    if mem < len {
        let mut eb = SiftErrBuf::zeroed();
        if sp.file.is_null() {
            let mut f: *mut HostBufFile = ptr::null_mut();
            // SAFETY: switches to `sp.mcxt` and creates temp/fileset BufFile under `UTIL_TRY`.
            let st = unsafe { sift_util_buffile_op(0, sp.mcxt, sp.fs, sp.name, &mut f, &mut eb) };
            if !st.is_ok() {
                // SAFETY: zero live `Drop` locals.
                unsafe { raise_pair(st, &eb) };
            }
            sp.file = f;
        }
        // SAFETY: writes remaining tail bytes to `sp.file` under `SIFT_HOST_TRY` / `SQ_TRY`.
        let st = unsafe { sift_host_buffile_write(sp.file, src.add(mem), len - mem, &mut eb) };
        if !st.is_ok() {
            // SAFETY: zero live `Drop` locals.
            unsafe { raise_pair(st, &eb) };
        }
    }
    sp.sref.len += len as u64;
}

/// # Safety
/// `sp` must point to a valid `SiftSpool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_rewind(sp: *mut c_void) {
    // SAFETY: `spool_rewind_try` drops any locals before returning `Err`.
    if let Err((st, eb)) = unsafe { spool_rewind_try(sp) } {
        // SAFETY: zero live `Drop` locals.
        unsafe { raise_pair(st, &eb) };
    }
}

/// # Safety
/// `sp` must be valid and `dst` must hold `len` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_read(sp: *mut c_void, dst: *mut c_void, len: usize) {
    // SAFETY: `spool_read_try` never longjmps.
    if let Err((st, eb)) = unsafe { spool_read_try(sp, dst.cast::<u8>(), len) } {
        // SAFETY: zero live `Drop` locals.
        unsafe { raise_pair(st, &eb) };
    }
}

/// # Safety
/// `sp` must point to a valid `SiftSpool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_skip(sp: *mut c_void, len: usize) {
    // SAFETY: `spool_read_try` with null `dst` skips `len` bytes.
    if let Err((st, eb)) = unsafe { spool_read_try(sp, ptr::null_mut(), len) } {
        // SAFETY: zero live `Drop` locals.
        unsafe { raise_pair(st, &eb) };
    }
}

/// # Safety
/// `sp` must point to a valid `SiftSpool`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_seek(sp: *mut c_void, pos: u64) {
    // SAFETY: `sp` is valid.
    let s = unsafe { &mut *sp.cast::<CSiftSpool>() };
    match plan_spool_seek(pos, s.pos, s.sref.len, s.sref.mem, !s.file.is_null()) {
        SeekAction::OutOfBounds => {
            let mut fmt = StackFmt::<256>::new();
            let _ = write!(fmt, "sift: a spool of {} bytes sought to {pos}", s.sref.len);
            let (st, eb) = fail_invariant(fmt.as_str());
            // SAFETY: zero live `Drop` locals.
            unsafe { raise_pair(st, &eb) };
        }
        SeekAction::Noop => {}
        SeekAction::FileSeek(off) => {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: `sift_host_buffile_seek` runs inside `SIFT_HOST_TRY` / `SQ_TRY`.
            let st = unsafe { sift_host_buffile_seek(s.file, 0, off as i64, SEEK_SET, &mut eb) };
            if !st.is_ok() {
                let (st2, eb2) = fail_invariant("sift: could not seek spool bytes");
                // SAFETY: zero live `Drop` locals.
                unsafe { raise_pair(st2, &eb2) };
            }
            s.block = 0;
            s.pos = pos;
        }
        SeekAction::RewindAndSkip(skip) => {
            // SAFETY: rewinds then skips; any error raises with zero live `Drop` locals.
            let res = unsafe {
                spool_rewind_try(sp)
                    .and_then(|()| spool_read_try(sp, ptr::null_mut(), skip as usize))
            };
            if let Err((st, eb)) = res {
                // SAFETY: zero live `Drop` locals.
                unsafe { raise_pair(st, &eb) };
            }
        }
        SeekAction::Skip(skip) => {
            // SAFETY: skips forward; any error raises with zero live `Drop` locals.
            if let Err((st, eb)) = unsafe { spool_read_try(sp, ptr::null_mut(), skip as usize) } {
                // SAFETY: zero live `Drop` locals.
                unsafe { raise_pair(st, &eb) };
            }
        }
    }
}

/// # Safety
/// `sp` must point to a valid `SiftSpool` and must not be used afterward.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spool_close(sp: *mut c_void) {
    let sp_t = sp.cast::<CSiftSpool>();
    // SAFETY: releases arena blocks, BufFile, local buffer, name, and `sp` itself.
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
            sift_host_free((*sp_t).buf.cast());
        }
        if !(*sp_t).name.is_null() {
            sift_host_free((*sp_t).name.cast());
        }
        sift_host_free(sp);
    }
}

// ---- Internal CPU level helpers consumed by `core_runtime/cpu_api.rs` ----

pub(crate) extern "C" fn sift_rs_cpu_pdep_slow(cpuid_eax: u32) -> bool {
    cpu_pdep_is_slow(cpuid_eax)
}

pub(crate) extern "C" fn sift_rs_cpu_level_from_flags(flags: u32, have_neon: bool) -> c_int {
    cpu_level_from_flags(flags, have_neon)
}

/// Parses a `sift.simd` level name (`NULL` returns top level).
///
/// # Safety
/// `name` must be NULL or a valid NUL-terminated C string.
pub(crate) unsafe extern "C" fn sift_rs_cpu_parse_level(
    name: *const c_char,
    have_neon: bool,
) -> c_int {
    let opt = if name.is_null() {
        None
    } else {
        // SAFETY: caller passes valid NUL-terminated C string.
        Some(unsafe { CStr::from_ptr(name) }.to_str().unwrap_or(""))
    };
    cpu_parse_level(opt, have_neon)
}

pub(crate) extern "C" fn sift_rs_cpu_level_name(level: c_int, have_neon: bool) -> *const c_char {
    if have_neon {
        if level <= 0 {
            c"scalar".as_ptr()
        } else {
            c"neon".as_ptr()
        }
    } else {
        match level {
            ..=0 => c"scalar".as_ptr(),
            1 => c"avx2".as_ptr(),
            _ => c"avx512".as_ptr(),
        }
    }
}
