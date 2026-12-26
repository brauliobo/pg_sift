//! Live C-ABI cutover replacing `src/col/f2/proj/scan.c` and the build/spill/merge
//! engine of `src/col/f2/proj/am.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_f2_l0::proj_algo`.

pub mod am;
#[allow(unused_imports)]
pub use am::*;

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::proj_algo::ProjCursorState;
use sift_host::SiftError;

use crate::ffi_guard;
use crate::r3_f2_gp_ffi::{raw_slice, scope_free, write_opt};

pub(crate) unsafe fn sift_r3_proj_unown(slot: *mut c_void) {
    unsafe { sift_rs_owned_drop(slot) };
}

pub(crate) unsafe fn sift_r3_proj_rowbuf_free(rb: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::rowbuf_ffi::sift_rowbuf_free(rb.cast()) };
}

pub(crate) unsafe fn sift_r3_proj_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::c_host::sift_host_check_interrupts(err) }
}

pub(crate) unsafe fn sift_r3_proj_assert_no_arrays_try(
    spec: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sp = unsafe { &*spec.cast::<crate::r3_f2_gp_ffi::rowbuf_ffi::CPartSpec>() };
    if !sp.parent.is_null() {
        return ffi_guard!(err, {
            Err(SiftError::invariant(
                "the rows of a projection part hold no arrays",
            ))
        });
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_proj_own_try(
    cx: *mut c_void,
    ptr: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    slot_out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let target = if cx.is_null() {
        unsafe { crate::f2d_storage_ffi::abi::sift_f2d_current_mcxt().cast() }
    } else {
        cx
    };
    unsafe { *slot_out = sift_rs_own(target, ptr, drop_fn) };
    SiftStatus::Ok
}

pub(crate) use crate::f2d_storage_ffi::stor_pg::{
    sift_r3_proj_cursor_init_pg_try, sift_r3_proj_dv_dead, sift_r3_proj_load_whole_try,
    sift_r3_proj_load_window_try, sift_r3_proj_open_granule_try, sift_r3_proj_seek_try,
};
#[allow(unused_imports)]
use crate::pg::externs::sift_rs_owned_drop;

/// Rust-owned projection cursor replacing `struct SiftProjCursor` (`src/col/f2/proj/scan.c`).
#[derive(Debug)]
pub struct R3ProjCursor {
    read: *mut c_void,
    owned: *mut c_void,
    gcx: *mut c_void,
    io: *mut c_void,
    spec: *const c_void,
    want: *const bool,
    remap: *const c_void,
    one: *mut c_void,
    own_slot: *mut c_void,
    state: ProjCursorState,
}

unsafe extern "C" fn drop_proj_cursor_cb(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated with `Box::into_raw` by `create_cursor_impl`.
        let mut c = unsafe { Box::from_raw(ptr.cast::<R3ProjCursor>()) };
        if !c.one.is_null() {
            // SAFETY: `c.one` is a live `SiftRowBuf`.
            unsafe { sift_r3_proj_rowbuf_free(c.one) };
            c.one = ptr::null_mut();
        }
        c.own_slot = ptr::null_mut();
    }
}

fn create_cursor_impl(
    rel: *mut c_void,
    d: *const c_void,
    part_id: u32,
    read_in: *mut c_void,
    spec: *const c_void,
    dead_only: bool,
) -> Result<*mut R3ProjCursor, SiftError> {
    let mut read = ptr::null_mut();
    let mut owned = ptr::null_mut();
    let mut gcx = ptr::null_mut();
    let mut io = ptr::null_mut();
    let mut ng = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: initializes PG MemoryContexts and optional `SiftProjRead`.
        unsafe {
            sift_r3_proj_cursor_init_pg_try(
                rel, d, part_id, read_in, &mut read, &mut owned, &mut gcx, &mut io, &mut ng, eb,
            )
        }
    })?;
    let cur = Box::new(R3ProjCursor {
        read,
        owned,
        gcx,
        io,
        spec,
        want: ptr::null(),
        remap: ptr::null(),
        one: ptr::null_mut(),
        own_slot: ptr::null_mut(),
        state: ProjCursorState::new(ng, dead_only),
    });
    let raw = Box::into_raw(cur);
    let mut slot = ptr::null_mut();
    let own_res = crate::guard::host_try(|eb| {
        // SAFETY: registers cleanup callback on `owned` (or `CurrentMemoryContext` when null; never `gcx` which resets per granule).
        unsafe { sift_r3_proj_own_try(owned, raw.cast(), drop_proj_cursor_cb, &mut slot, eb) }
    });
    if let Err(e) = own_res {
        // SAFETY: registration failed so we drop `raw` directly.
        unsafe { drop(Box::from_raw(raw)) };
        return Err(e);
    }
    // SAFETY: `raw` is valid and uniquely owned here.
    unsafe { (*raw).own_slot = slot };
    Ok(raw)
}

fn load_next_impl(c: &mut R3ProjCursor) -> Result<bool, SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: PG interrupt check inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_proj_check_interrupts_try(eb) }
    })?;
    if c.state.needs_new_granule() {
        let Some(g) = c.state.next_granule_to_open() else {
            return Ok(false);
        };
        let mut gn = 0u16;
        crate::guard::host_try(|eb| {
            // SAFETY: opens granule `g` into `c.gcx` / `c.io`.
            unsafe { sift_r3_proj_open_granule_try(c.read, c.gcx, c.io, c.want, g, &mut gn, eb) }
        })?;
        c.state.note_granule_opened(g, gn);
    }
    let windows = c.state.progressive && !c.state.keyed;
    if !windows {
        let mut rb = ptr::null_mut();
        let mut r0 = 0;
        let mut one_n = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: decodes whole granule (or key window) into `c.gcx`.
            unsafe {
                sift_r3_proj_load_whole_try(
                    c.gcx,
                    c.io,
                    c.spec,
                    c.remap,
                    c.want,
                    c.state.keyed,
                    c.state.key_lo,
                    c.state.key_hi,
                    c.state.gn,
                    &mut rb,
                    &mut r0,
                    &mut one_n,
                    eb,
                )
            }
        })?;
        c.one = rb;
        c.state.note_whole_loaded(r0, one_n);
    } else {
        let (lo, hi, use_point) = c.state.begin_next_window();
        let mut rb = ptr::null_mut();
        let mut one_n = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: decodes progressive window `[lo, hi)` into `c.gcx`.
            unsafe {
                sift_r3_proj_load_window_try(
                    c.gcx, c.io, c.spec, c.remap, c.want, lo, hi, c.state.gn, use_point, &mut rb,
                    &mut one_n, eb,
                )
            }
        })?;
        c.one = rb;
        c.state.note_window_loaded(lo, hi, use_point, one_n);
    }
    Ok(true)
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime contracts.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_proj_cursor_on`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_on(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: bool,
) -> *mut R3ProjCursor {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            |out, eb| sift_rs_proj_cursor_on(p_0, p_1, p_2, out, eb),
        )
    }
}

pub unsafe extern "C" fn sift_rs_proj_cursor_on(
    read: *mut c_void,
    spec: *const c_void,
    dead_only: bool,
    out: *mut *mut R3ProjCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cur = create_cursor_impl(ptr::null_mut(), ptr::null(), 0, read, spec, dead_only)?;
        // SAFETY: `out` is null-checked by `write_opt`.
        unsafe { write_opt(out, cur) };
        Ok(())
    })
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime contracts.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_proj_cursor_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_open(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: u32,
    p_3: *const c_void,
    p_4: bool,
) -> *mut R3ProjCursor {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_proj_cursor_open(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_proj_cursor_open(
    rel: *mut c_void,
    d: *const c_void,
    part_id: u32,
    spec: *const c_void,
    dead_only: bool,
    out: *mut *mut R3ProjCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cur = create_cursor_impl(rel, d, part_id, ptr::null_mut(), spec, dead_only)?;
        // SAFETY: `out` is null-checked by `write_opt`.
        unsafe { write_opt(out, cur) };
        Ok(())
    })
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime contracts.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_proj_cursor_seek`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_seek(
    p_0: *mut R3ProjCursor,
    p_1: *const c_void,
    p_2: *const c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), false, |out, eb| {
            sift_rs_proj_cursor_seek(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_proj_cursor_seek(
    c: *mut R3ProjCursor,
    ks: *const c_void,
    plan: *const c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is a live `R3ProjCursor`.
        let cur = unsafe { &mut *c };
        let mut spans_ptr: *mut [u32; 2] = ptr::null_mut();
        let mut nspans: c_int = 0;
        let mut ng: u32 = 0;
        let mut found = false;
        crate::guard::host_try(|eb| {
            // SAFETY: reads key marks and computes granule spans via host hook.
            unsafe {
                sift_r3_proj_seek_try(
                    cur.read,
                    ks,
                    plan,
                    &mut spans_ptr,
                    &mut nspans,
                    &mut ng,
                    &mut found,
                    eb,
                )
            }
        })?;
        if found {
            // SAFETY: `spans_ptr` holds `nspans` entries allocated in PG context.
            let spans = unsafe { raw_slice(spans_ptr, nspans.max(0) as usize) };
            cur.state.spans.set(spans, ng);
            if !spans_ptr.is_null() {
                // SAFETY: `spans_ptr` was `palloc`'d by `sift_r3_proj_seek_try`.
                unsafe { scope_free(spans_ptr.cast()) };
            }
        }
        // SAFETY: `found_out` is null-checked by `write_opt`.
        unsafe { write_opt(found_out, found) };
        Ok(())
    })
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime contracts.
/// Direct C-ABI entrypoint replacing `sift_proj_cursor_progressive`.
///
/// # Safety
/// Caller upholds C-ABI invariants for `sift_proj_cursor_progressive`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_progressive(c: *mut R3ProjCursor) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_proj_cursor_progressive(c, eb)
        });
    }
}

pub(crate) unsafe fn sift_rs_proj_cursor_progressive(
    c: *mut R3ProjCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is a live `R3ProjCursor`.
        let cur = unsafe { &mut *c };
        crate::guard::host_try(|eb| {
            // SAFETY: verifies projection part spec has no arrays.
            unsafe { sift_r3_proj_assert_no_arrays_try(cur.spec, eb) }
        })?;
        cur.state.progressive = true;
        Ok(())
    })
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime contracts.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_proj_cursor_next`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_next(
    p_0: *mut R3ProjCursor,
    p_1: *mut *const c_void,
    p_2: *mut c_int,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), false, |out, eb| {
            sift_rs_proj_cursor_next(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_proj_cursor_next(
    c: *mut R3ProjCursor,
    rows_out: *mut *const c_void,
    r_out: *mut c_int,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is a live `R3ProjCursor`.
        let cur = unsafe { &mut *c };
        loop {
            while !cur.one.is_null() {
                let Some((at, row)) = cur.state.step_row() else {
                    break;
                };
                // SAFETY: checks DV liveness for `row` in active granule.
                let dead = unsafe { sift_r3_proj_dv_dead(cur.io, row, cur.state.backward) };
                if dead == cur.state.dead_only {
                    // SAFETY: output pointers are null-checked by `write_opt`.
                    unsafe {
                        write_opt(rows_out, cur.one.cast_const());
                        write_opt(r_out, at);
                        write_opt(has_out, true);
                    }
                    return Ok(());
                }
            }
            if !cur.one.is_null() {
                // SAFETY: frees exhausted `SiftRowBuf`.
                unsafe { sift_r3_proj_rowbuf_free(cur.one) };
                cur.one = ptr::null_mut();
                cur.state.clear_buf();
            }
            if !load_next_impl(cur)? {
                // SAFETY: `has_out` is null-checked by `write_opt`.
                unsafe { write_opt(has_out, false) };
                return Ok(());
            }
        }
    })
}

/// # Safety
/// `c` must be a valid `R3ProjCursor` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_stats(
    c: *const R3ProjCursor,
    skipped: *mut u32,
    read: *mut u32,
) {
    // SAFETY: pointers are null-checked.
    unsafe {
        let Some(cur) = c.as_ref() else {
            return;
        };
        write_opt(skipped, cur.state.spans.skipped());
        write_opt(read, cur.state.nread);
    }
}

/// # Safety
/// `c` must be a valid `R3ProjCursor` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_window(c: *mut R3ProjCursor, lo: i64, hi: i64) {
    // SAFETY: `c` is null-checked.
    if let Some(cur) = unsafe { c.as_mut() } {
        cur.state.set_window(lo, hi);
    }
}

/// # Safety
/// `c` must be a valid `R3ProjCursor` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_reverse(c: *mut R3ProjCursor) {
    // SAFETY: `c` is null-checked.
    if let Some(cur) = unsafe { c.as_mut() } {
        cur.state.set_reverse();
    }
}

/// # Safety
/// `c` must be a valid `R3ProjCursor` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_columns(c: *mut R3ProjCursor, want: *const bool) {
    // SAFETY: `c` is null-checked.
    if let Some(cur) = unsafe { c.as_mut() } {
        cur.want = want;
    }
}

/// # Safety
/// `c` must be a valid `R3ProjCursor` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_remap(c: *mut R3ProjCursor, remap: *const c_void) {
    // SAFETY: `c` is null-checked.
    if let Some(cur) = unsafe { c.as_mut() } {
        cur.remap = remap;
    }
}

/// # Safety
/// `c` must be a valid `R3ProjCursor` pointer not used again after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_cursor_close(c: *mut R3ProjCursor) {
    if c.is_null() {
        return;
    }
    // SAFETY: reads PG context handles before dropping `R3ProjCursor` exactly once.
    unsafe {
        let own_slot = (*c).own_slot;
        let owned = (*c).owned;
        let gcx = (*c).gcx;
        let io = (*c).io;
        if !own_slot.is_null() {
            // `sift_r3_proj_unown` invokes `drop_proj_cursor_cb(c)` which frees `one` and drops `Box<R3ProjCursor>`.
            sift_r3_proj_unown(own_slot);
        } else {
            drop_proj_cursor_cb(c.cast());
        }
        if !owned.is_null() {
            crate::r3_f2_pc_ffi::pg_mcxt_delete(owned);
        } else {
            crate::r3_f2_pc_ffi::pg_mcxt_delete(gcx);
            if !io.is_null() {
                scope_free(io);
            }
        }
    }
}

#[inline]
unsafe fn sift_rs_own(
    cx: *mut c_void,
    ptr: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> *mut c_void {
    unsafe { crate::agg_pwt_ffi::sift_externs::sift_rs_own(cx.cast(), ptr, drop_fn) }
}
