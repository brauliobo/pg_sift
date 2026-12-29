use sift_pg_base::pg::frame::global as pg_global;
pub mod am;
use crate::f2::storage::common::{raw_slice, scope_free, write_opt};
use crate::storage::l0::rowbuf::CPartSpec;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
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
) -> Result<(), sift_host::SiftError> {
    let sp = unsafe { &*spec.cast::<crate::f2::storage::l0::rowbuf::CPartSpec>() };
    if !sp.parent.is_null() {
        return Err(SiftError::invariant(
            "the rows of a projection part hold no arrays",
        ));
    }
    Ok(())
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
    sift_r3_proj_cursor_init_pg_try, sift_r3_proj_dv_dead, sift_r3_proj_load_slice_try,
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
    max_window: u16,
    win_lo: u16,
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
        sift_r3_proj_cursor_init_pg_try(
            rel, d, part_id, read_in, &mut read, &mut owned, &mut gcx, &mut io, &mut ng,
        )?;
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
            max_window: 0,
            win_lo: 0,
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
        if c.max_window > 0 && !c.state.progressive && !c.state.keyed {
            if c.win_lo >= c.state.gn {
                let Some(g) = c.state.spans.next_granule() else {
                    return Ok(false);
                };
                let mut gn = 0u16;
                sift_r3_proj_open_granule_try(c.read, c.gcx, c.io, c.want, g, &mut gn)?;
                c.state.note_granule_opened(g, gn);
                c.win_lo = 0;
            }
            let lo = c.win_lo;
            let hi = lo.saturating_add(c.max_window).min(c.state.gn);
            let mut rb = ptr::null_mut();
            let mut one_n = 0;
            sift_r3_proj_load_slice_try(
                c.gcx,
                c.io.cast(),
                c.spec.cast(),
                c.remap.cast(),
                c.want,
                lo,
                hi,
                hi >= c.state.gn,
                &mut rb,
                &mut one_n,
            )?;
            c.one = rb.cast();
            c.win_lo = hi;
            c.state.note_whole_loaded(c_int::from(lo), one_n);
            return Ok(true);
        }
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
            )?;
            c.one = rb;
            c.state.note_whole_loaded(r0, one_n);
        } else {
            let (lo, hi, use_point) = c.state.begin_next_window();
            let mut rb = ptr::null_mut();
            let one_n = sift_pg_base::guard::host_out(0, |output, eb| {
                sift_r3_proj_load_window_try(
                    c.gcx, c.io, c.spec, c.remap, c.want, lo, hi, c.state.gn, use_point, &mut rb,
                    output, eb,
                )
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
            sift_r3_proj_seek_try(
                cur.read,
                ks,
                plan,
                &mut spans_ptr,
                &mut nspans,
                &mut ng,
                output,
                eb,
            )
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
        sift_r3_proj_assert_no_arrays_try(cur.spec.cast())?;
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
pub(crate) unsafe fn sift_proj_cursor_max_window(c: *mut ProjCursor, max_window: u16) {
    if let Some(cur) = unsafe { c.as_mut() } {
        cur.max_window = max_window;
        cur.win_lo = cur.state.gn;
    }
}
pub(crate) unsafe fn sift_proj_cursor_at_granule_end(c: *const ProjCursor) -> bool {
    let Some(cur) = (unsafe { c.as_ref() }) else {
        return true;
    };
    cur.one.is_null()
        || cur.state.one_n <= 0
        || cur.state.r < 0
        || cur.state.r >= cur.state.one_n
}
pub(crate) unsafe fn sift_proj_cursor_release_buf(c: *mut ProjCursor) {
    let Some(cur) = (unsafe { c.as_mut() }) else {
        return;
    };
    if !cur.one.is_null() {
        unsafe { sift_r3_proj_rowbuf_free(cur.one) };
        cur.one = ptr::null_mut();
        cur.state.clear_buf();
    }
    let done_granule = if cur.max_window > 0 {
        cur.win_lo >= cur.state.gn
    } else {
        cur.state.needs_new_granule()
    };
    if done_granule && !cur.gcx.is_null() {
        unsafe { crate::f2::storage::build::du::reset_mcxt(cur.gcx) };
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
