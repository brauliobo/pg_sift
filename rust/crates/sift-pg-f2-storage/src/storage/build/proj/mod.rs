use sift_pg_base::pg::frame::global as pg_global;
pub mod am;
use crate::f2::storage::common::{raw_slice, scope_free, write_opt};
use crate::storage::l0::rowbuf::CPartSpec;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::proj_algo::ProjCursorState;
use sift_host::SiftError;
use sift_pg_base::host_result;
pub(crate) unsafe fn sift_r3_proj_unown(slot: *mut sift_abi::HostSlot) {
    unsafe { sift_rs_owned_drop(slot.cast()) };
}
pub(crate) unsafe fn sift_r3_proj_rowbuf_free(rb: *mut c_void) {
    unsafe { crate::f2::storage::l0::rowbuf::sift_rowbuf_free(rb.cast()) };
}
pub(crate) use crate::c::sift_host_check_interrupts as sift_r3_proj_check_interrupts_try;
pub(crate) unsafe fn sift_r3_proj_assert_no_arrays_try(
    spec: *const CPartSpec,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let sp = unsafe { &*spec.cast::<crate::f2::storage::l0::rowbuf::CPartSpec>() };
    if !sp.parent.is_null() {
        return unsafe {
            crate::guard::run_ffi(err, || {
                Err(SiftError::invariant(
                    "the rows of a projection part hold no arrays",
                ))
            })
        };
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_r3_proj_own_try(
    cx: *mut HostMemCtx,
    ptr: *mut u8,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    slot_out: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let target = if cx.is_null() {
            crate::f2::storage::abi::base::sift_f2d_current_mcxt()
        } else {
            cx
        };
        *slot_out = sift_rs_own(target, ptr.cast(), drop_fn);
        Ok(())
    }
}
pub(crate) use crate::f2::storage::root::stor::{
    SiftR3ProjCursorInitPgTryArgs, SiftR3ProjLoadWholeTryArgs, SiftR3ProjLoadWindowTryArgs,
    SiftR3ProjSeekTryArgs, sift_r3_proj_cursor_init_pg_try, sift_r3_proj_dv_dead,
    sift_r3_proj_load_whole_try, sift_r3_proj_load_window_try, sift_r3_proj_open_granule_try,
    sift_r3_proj_seek_try,
};
use crate::pg::externs::sift_rs_owned_drop;
#[derive(Debug)]
pub struct ProjCursor {
    read: *mut c_void,
    owned: *mut HostMemCtx,
    gcx: *mut HostMemCtx,
    io: *mut c_void,
    spec: *const c_void,
    want: *const bool,
    remap: *const c_void,
    one: *mut c_void,
    own_slot: *mut c_void,
    state: ProjCursorState,
}
unsafe extern "C" fn drop_proj_cursor_cb(ptr: *mut c_void) {
    unsafe {
        if !ptr.is_null() {
            let mut c = Box::from_raw(ptr.cast::<ProjCursor>());
            if !c.one.is_null() {
                sift_r3_proj_rowbuf_free(c.one);
                c.one = ptr::null_mut();
            }
            c.own_slot = ptr::null_mut();
        }
    }
}
fn create_cursor_impl(
    rel: *mut HostRel,
    d: *const c_void,
    part_id: u32,
    read_in: *mut c_void,
    spec: *const sift_abi::handles::SiftAggSpec,
    dead_only: bool,
) -> Result<*mut ProjCursor, SiftError> {
    unsafe {
        let (mut read, mut owned, mut gcx) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let (mut io, mut ng) = (ptr::null_mut(), 0u32);
        sift_r3_proj_cursor_init_pg_try(SiftR3ProjCursorInitPgTryArgs {
            rel,
            d,
            part_id,
            read_in,
            read_out: &mut read,
            owned_out: &mut owned,
            gcx_out: &mut gcx,
            io_out: &mut io,
            ng_out: &mut ng,
        })?;
        let cur = Box::new(ProjCursor {
            read,
            owned,
            gcx,
            io,
            spec: spec.cast(),
            want: ptr::null(),
            remap: ptr::null(),
            one: ptr::null_mut(),
            own_slot: ptr::null_mut(),
            state: ProjCursorState::new(ng, dead_only),
        });
        let raw = Box::into_raw(cur);
        let mut slot = ptr::null_mut();
        let own_res = sift_r3_proj_own_try(owned, raw.cast(), drop_proj_cursor_cb, &mut slot);
        if let Err(e) = own_res {
            drop(Box::from_raw(raw));
            return Err(e);
        }
        (*raw).own_slot = slot;
        Ok(raw)
    }
}
fn load_next_impl(c: &mut ProjCursor) -> Result<bool, SiftError> {
    unsafe {
        host_result!(sift_r3_proj_check_interrupts_try())?;
        if c.state.needs_new_granule() {
            let Some(g) = c.state.next_granule_to_open() else {
                return Ok(false);
            };
            let mut gn = 0u16;
            sift_r3_proj_open_granule_try(c.read, c.gcx, c.io, c.want, g, &mut gn)?;
            c.state.note_granule_opened(g, gn);
        }
        let windows = c.state.progressive && !c.state.keyed;
        if !windows {
            let (mut rb, mut r0, mut one_n) = (ptr::null_mut(), 0, 0);
            sift_r3_proj_load_whole_try(SiftR3ProjLoadWholeTryArgs {
                gcx: c.gcx,
                io_ptr: c.io,
                spec_ptr: c.spec,
                remap: c.remap,
                want: c.want,
                keyed: c.state.keyed,
                key_lo: c.state.key_lo,
                key_hi: c.state.key_hi,
                gn: c.state.gn,
                rb_out: &mut rb,
                r0_out: &mut r0,
                n_out: &mut one_n,
            })?;
            c.one = rb;
            c.state.note_whole_loaded(r0, one_n);
        } else {
            let (lo, hi, use_point) = c.state.begin_next_window();
            let mut rb = ptr::null_mut();
            let one_n = sift_pg_base::guard::host_out(0, |output, eb| {
                sift_r3_proj_load_window_try(SiftR3ProjLoadWindowTryArgs {
                    gcx: c.gcx,
                    io_ptr: c.io,
                    spec_ptr: c.spec,
                    remap: c.remap,
                    want: c.want,
                    lo,
                    hi,
                    gn: c.state.gn,
                    use_point,
                    rb_out: &mut rb,
                    n_out: output,
                    err: eb,
                })
            })?;
            c.one = rb;
            c.state.note_window_loaded(lo, hi, use_point, one_n);
        }
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_proj_cursor_on(
    p_0: *mut sift_abi::handles::SiftProjRead,
    p_1: *const c_void,
    p_2: bool,
) -> *mut ProjCursor {
    unsafe {
        pg_global::result_out(core::ptr::null_mut(), |out| {
            sift_rs_proj_cursor_on(p_0.cast(), p_1.cast(), p_2, out)
        })
    }
}
pub unsafe fn sift_rs_proj_cursor_on(
    read: *mut c_void,
    spec: *const sift_abi::handles::SiftAggSpec,
    dead_only: bool,
    out: *mut *mut ProjCursor,
) -> Result<(), SiftError> {
    let cur = create_cursor_impl(ptr::null_mut(), ptr::null(), 0, read, spec, dead_only)?;
    unsafe { write_opt(out, cur) };
    Ok(())
}
pub unsafe fn sift_rs_proj_cursor_open(
    rel: *mut HostRel,
    d: *const c_void,
    part_id: u32,
    spec: *const sift_abi::handles::SiftAggSpec,
    dead_only: bool,
    out: &mut *mut ProjCursor,
) -> Result<(), SiftError> {
    let cur = create_cursor_impl(rel, d, part_id, ptr::null_mut(), spec, dead_only)?;
    unsafe { write_opt(out, cur) };
    Ok(())
}
pub unsafe extern "C" fn sift_proj_cursor_seek(
    p_0: *mut ProjCursor,
    p_1: *const sift_abi::handles::SiftKeySpec,
    p_2: *const sift_abi::handles::SiftKeyPlan,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_proj_cursor_seek(p_0.cast(), p_1.cast(), p_2.cast(), out)
        })
    }
}
pub unsafe fn sift_rs_proj_cursor_seek(
    c: *mut ProjCursor,
    ks: *const c_void,
    plan: *const sift_abi::handles::Plan,
    found_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let cur = &mut *c;
        let mut spans_ptr: *mut [u32; 2] = ptr::null_mut();
        let mut nspans: c_int = 0;
        let mut ng = 0u32;
        let found = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_proj_seek_try(SiftR3ProjSeekTryArgs {
                read_ptr: cur.read,
                ks,
                plan,
                spans_out: &mut spans_ptr,
                nspans_out: &mut nspans,
                ng_out: &mut ng,
                found_out: output,
                err: eb,
            })
        })?;
        if found {
            let spans = raw_slice(spans_ptr, nspans.max(0) as usize);
            cur.state.spans.set(spans, ng);
            if !spans_ptr.is_null() {
                scope_free(spans_ptr);
            }
        }
        write_opt(found_out, found);
        Ok(())
    }
}
pub unsafe extern "C" fn sift_proj_cursor_progressive(c: *mut ProjCursor) {
    unsafe { pg_global::result(|| sift_rs_proj_cursor_progressive(&mut *c)) };
}
pub(crate) unsafe fn sift_rs_proj_cursor_progressive(
    cur: &mut ProjCursor,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(sift_r3_proj_assert_no_arrays_try(cur.spec.cast()))?;
        cur.state.progressive = true;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_proj_cursor_next(
    p_0: *mut ProjCursor,
    p_1: *mut *const c_void,
    p_2: *mut c_int,
) -> bool {
    unsafe { pg_global::result_out(false, |out| sift_rs_proj_cursor_next(p_0, p_1, p_2, out)) }
}
pub unsafe fn sift_rs_proj_cursor_next(
    c: *mut ProjCursor,
    rows_out: *mut *const c_void,
    r_out: *mut c_int,
    has_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let cur = &mut *c;
        loop {
            while !cur.one.is_null() {
                let Some((at, row)) = cur.state.step_row() else {
                    break;
                };
                let dead = sift_r3_proj_dv_dead(cur.io, row, cur.state.backward);
                if dead == cur.state.dead_only {
                    write_opt(rows_out, cur.one.cast_const());
                    write_opt(r_out, at);
                    write_opt(has_out, true);
                    return Ok(());
                }
            }
            if !cur.one.is_null() {
                sift_r3_proj_rowbuf_free(cur.one);
                cur.one = ptr::null_mut();
                cur.state.clear_buf();
            }
            if !load_next_impl(cur)? {
                write_opt(has_out, false);
                return Ok(());
            }
        }
    }
}
pub unsafe fn sift_proj_cursor_stats(c: *const ProjCursor, skipped: &mut u32, read: &mut u32) {
    unsafe {
        let Some(cur) = c.as_ref() else {
            return;
        };
        write_opt(skipped, cur.state.spans.skipped());
        write_opt(read, cur.state.nread);
    }
}
pub unsafe fn sift_proj_cursor_window(c: *mut ProjCursor, lo: i64, hi: i64) {
    if let Some(cur) = unsafe { c.as_mut() } {
        cur.state.set_window(lo, hi);
    }
}
pub unsafe fn sift_proj_cursor_reverse(c: *mut ProjCursor) {
    if let Some(cur) = unsafe { c.as_mut() } {
        cur.state.set_reverse();
    }
}
pub unsafe fn sift_proj_cursor_columns(c: *mut ProjCursor, want: *const bool) {
    if let Some(cur) = unsafe { c.as_mut() } {
        cur.want = want;
    }
}
pub unsafe fn sift_proj_cursor_remap(c: *mut ProjCursor, remap: *const c_void) {
    if let Some(cur) = unsafe { c.as_mut() } {
        cur.remap = remap;
    }
}
pub unsafe extern "C" fn sift_proj_cursor_close(c: *mut ProjCursor) {
    if c.is_null() {
        return;
    }
    unsafe {
        let own_slot = (*c).own_slot;
        let owned = (*c).owned;
        let gcx = (*c).gcx;
        let io = (*c).io;
        if !own_slot.is_null() {
            sift_r3_proj_unown(own_slot.cast());
        } else {
            drop_proj_cursor_cb(c.cast());
        }
        if !owned.is_null() {
            crate::f2::storage::common::pg_mcxt_delete(owned);
        } else {
            crate::f2::storage::common::pg_mcxt_delete(gcx);
            if !io.is_null() {
                scope_free(io);
            }
        }
    }
}
use crate::host::sift_rs_own;
