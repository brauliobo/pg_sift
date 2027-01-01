use crate::abi::sift_types::CSiftPartSpec;
use sift_pg_base::pg::frame::global as pg_global;
pub mod am;
use crate::f2::storage::common::write_opt;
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
    unsafe { crate::f2::storage::l0::rowbuf::sift_rowbuf_free(core::ptr::NonNull::new(rb.cast())) };
}
pub(crate) use crate::c::sift_host_check_interrupts as sift_r3_proj_check_interrupts_try;
pub(crate) unsafe fn sift_r3_proj_assert_no_arrays_try(spec: *const CSiftPartSpec) -> Result<(), sift_host::SiftError> {
    let sp = unsafe { &*spec.cast::<crate::abi::sift_types::CSiftPartSpec>() };
    if !sp.parent.is_null() {
        return Err(SiftError::invariant("the rows of a projection part hold no arrays"));
    }
    Ok(())
}
use crate::f2::storage::root::stor::{
    ProjIo, ProjSource, open_proj_cursor, sift_r3_proj_dv_dead, sift_r3_proj_open_granule_try, sift_r3_proj_seek_try,
};
use crate::pg::externs::sift_rs_owned_drop;
#[derive(Debug)]
pub struct ProjCursor {
    read: *mut c_void,
    owned: *mut HostMemCtx,
    gcx: *mut HostMemCtx,
    io: ProjIo,
    spec: *const c_void,
    want: *const bool,
    remap: *const c_void,
    one: *mut c_void,
    own_slot: *mut c_void,
    max_window: u16,
    win_lo: u16,
    state: ProjCursorState,
}
fn create_cursor_impl(
    source: ProjSource<'_>,
    spec: *const sift_abi::handles::SiftAggSpec,
    dead_only: bool,
) -> Result<*mut ProjCursor, SiftError> {
    unsafe {
        let parent = &*sift_pg_base::pg::mcxt_current();
        let (read, owner, ng) = open_proj_cursor(source, parent)?;
        let base = owner.as_ref().map_or(parent, sift_pg_base::pg::PgMemCtx::mcxt);
        let gcx = crate::f2::storage::root::stor::stor_mcxt_create(Some(base), c"sift proj granule", 0)?.into_raw();
        let owned = owner.map_or(ptr::null_mut(), sift_pg_base::pg::PgMemCtx::into_raw);
        let (raw, slot) = sift_pg_base::pg::mcxt::pg_own_box(
            owned,
            ProjCursor {
                read: ptr::from_mut(read).cast(),
                owned,
                gcx,
                io: ProjIo::new(),
                spec: spec.cast(),
                want: ptr::null(),
                remap: ptr::null(),
                one: ptr::null_mut(),
                own_slot: ptr::null_mut(),
                max_window: 0,
                win_lo: 0,
                state: ProjCursorState::new(ng, dead_only),
            },
        )?;
        (*raw).own_slot = slot.cast();
        Ok(raw)
    }
}
fn load_next_impl(c: &mut ProjCursor) -> Result<bool, SiftError> {
    unsafe {
        host_result!(sift_r3_proj_check_interrupts_try())?;
        let spec = &*c.spec.cast::<CSiftPartSpec>();
        let want = (!c.want.is_null()).then(|| crate::storage::common::raw_slice(c.want, spec.ncols as usize));
        let remap = c.remap.cast::<crate::storage::abi::structs::CSiftColRemap>().as_ref();
        if c.max_window > 0 && !c.state.progressive && !c.state.keyed {
            if c.win_lo >= c.state.gn {
                let Some(g) = c.state.spans.next_granule() else {
                    return Ok(false);
                };
                let gn = sift_r3_proj_open_granule_try(&*c.read.cast(), &*c.gcx, &mut c.io, want, g)?;
                c.state.note_granule_opened(g, gn);
                c.win_lo = 0;
            }
            let lo = c.win_lo;
            let hi = lo.saturating_add(c.max_window).min(c.state.gn);
            let rb = c.io.load(
                &*c.gcx,
                &*c.spec.cast(),
                remap,
                want,
                c_int::from(lo)..c_int::from(hi),
                false,
                hi >= c.state.gn,
            )?;
            c.win_lo = hi;
            c.state.note_whole_loaded(c_int::from(lo), rb.n);
            c.one = core::ptr::from_mut(rb.leak()).cast();
            return Ok(true);
        }
        if c.state.needs_new_granule() {
            let Some(g) = c.state.next_granule_to_open() else {
                return Ok(false);
            };
            let gn = sift_r3_proj_open_granule_try(&*c.read.cast(), &*c.gcx, &mut c.io, want, g)?;
            c.state.note_granule_opened(g, gn);
        }

        let gn = c_int::from(c.state.gn);
        let rb = if c.state.progressive && !c.state.keyed {
            let (lo, hi, use_point) = c.state.begin_next_window();
            let rows = if use_point { c_int::from(lo)..c_int::from(hi) } else { 0..gn };
            let rb = c.io.load(&*c.gcx, spec, remap, want, rows, use_point, false)?;
            c.state.note_window_loaded(lo, hi, use_point, rb.n);
            rb
        } else {
            let (r0, r1) = if c.state.keyed { c.io.key_window(spec, c.state.key_lo, c.state.key_hi)? } else { (0, gn) };
            let rb = c.io.load(&*c.gcx, spec, remap, want, r0..r1, false, true)?;
            c.state.note_whole_loaded(r0, rb.n);
            rb
        };
        c.one = core::ptr::from_mut(rb.leak()).cast();
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_proj_cursor_on(
    p_0: *mut sift_abi::handles::SiftProjRead,
    p_1: *const c_void,
    p_2: bool,
) -> *mut ProjCursor {
    unsafe {
        pg_global::result_out(core::ptr::null_mut(), |out| sift_rs_proj_cursor_on(p_0.cast(), p_1.cast(), p_2, out))
    }
}
pub unsafe fn sift_rs_proj_cursor_on(
    read: *mut c_void,
    spec: *const sift_abi::handles::SiftAggSpec,
    dead_only: bool,
    out: *mut *mut ProjCursor,
) -> Result<(), SiftError> {
    let read = ptr::NonNull::new(read.cast()).ok_or_else(|| SiftError::invariant("Missing projection reader"))?;
    let cur = create_cursor_impl(ProjSource::Reader(read), spec, dead_only)?;
    unsafe { write_opt(out, cur) };
    Ok(())
}
pub unsafe fn sift_rs_proj_cursor_open(
    rel: &HostRel,
    d: *const c_void,
    part_id: u32,
    spec: *const sift_abi::handles::SiftAggSpec,
    dead_only: bool,
    out: &mut *mut ProjCursor,
) -> Result<(), SiftError> {
    let source = unsafe { ProjSource::Part(rel, &*d.cast(), part_id) };
    *out = create_cursor_impl(source, spec, dead_only)?;
    Ok(())
}
pub unsafe extern "C" fn sift_proj_cursor_seek(
    p_0: *mut ProjCursor,
    p_1: *const sift_abi::handles::SiftKeySpec,
    p_2: *const sift_abi::handles::SiftKeyPlan,
) -> bool {
    unsafe { pg_global::result_out(false, |out| sift_rs_proj_cursor_seek(p_0.cast(), p_1.cast(), p_2.cast(), out)) }
}
pub unsafe fn sift_rs_proj_cursor_seek(
    c: *mut ProjCursor,
    ks: *const c_void,
    plan: *const sift_pg_sys::pg::Plan,
    found_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let cur = &mut *c;
        let result = sift_r3_proj_seek_try(
            &mut *cur.read.cast(),
            &*ks.cast(),
            plan.cast::<crate::storage::meta::key_plan::SiftKeyPlanC>().as_ref(),
        )?;
        write_opt(found_out, result.is_some());
        if let Some((spans, ng)) = result {
            cur.state.spans.set(&spans, ng);
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_proj_cursor_progressive(c: *mut ProjCursor) {
    unsafe { pg_global::result(|| sift_rs_proj_cursor_progressive(&mut *c)) };
}
pub(crate) unsafe fn sift_rs_proj_cursor_progressive(cur: &mut ProjCursor) -> Result<(), SiftError> {
    unsafe {
        sift_r3_proj_assert_no_arrays_try(cur.spec.cast())?;
        cur.state.progressive = true;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_proj_cursor_next(p_0: *mut ProjCursor, p_1: *mut *const c_void, p_2: *mut c_int) -> bool {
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
                let dead = sift_r3_proj_dv_dead(&mut cur.io, row, cur.state.backward);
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
    cur.one.is_null() || cur.state.one_n <= 0 || cur.state.r < 0 || cur.state.r >= cur.state.one_n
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
    let done_granule = if cur.max_window > 0 { cur.win_lo >= cur.state.gn } else { cur.state.needs_new_granule() };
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
        if !own_slot.is_null() {
            sift_r3_proj_unown(own_slot.cast());
        }
        if !owned.is_null() {
            crate::f2::storage::common::pg_mcxt_delete(owned);
        } else {
            crate::f2::storage::common::pg_mcxt_delete(gcx);
        }
    }
}
