use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::manifest::core_ext_vis::CSiftVisF2Guard;
#[repr(C)]
struct ProjectionSeek {
    keys: sift_pg_agg_exec::f2_proj::CSiftKeySpec,
    plan: sift_pg_table::types::CSiftKeyPlan,
}
sift_pg_base::from_zeros!(ProjectionSeek);
const _: () = assert!(core::mem::size_of::<ProjectionSeek>() == 1392);
use crate::leaf::pg_req::{
    SiftF2AsPgReq, f2_mcxt_switch, f2_op_err, f2_palloc_in, sift_f2as_attr_info,
    sift_f2as_build_keys, sift_f2as_cursor_close, sift_f2as_cursor_next, sift_f2as_cursor_open,
    sift_f2as_cursor_seek, sift_f2as_estimate, sift_f2as_eval_expr, sift_f2as_immutable,
    sift_f2as_init_expr, sift_f2as_limits, sift_f2as_node_info, sift_f2as_part_spec,
    sift_f2as_pg_phase, sift_f2as_proj_choose, sift_f2as_read_open, sift_f2as_row_dead,
    sift_f2as_scalar_datum, sift_f2as_scan_gate, sift_f2as_seek_prepare, sift_f2as_served_gens,
    sift_f2as_slot_action, sift_f2as_slot_copy, sift_f2as_slot_create, sift_f2as_slot_drop,
    sift_f2as_slot_info, sift_f2as_snapshot, sift_f2as_vet, sift_f2as_visibility,
};
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::proj::sort_exec::{CProjCtxView, CProjHostView, CProjSrcView};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSlot, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_f2_storage::manifest::core_ext_vis::sift_vis_f2_begin;
use sift_pg_f2_storage::manifest::fm_entry::sift_vis_f2_desc;
use sift_pg_f2_storage::storage::abi::consts::VISIBILITYMAP_ALL_VISIBLE;
use sift_pg_f2_storage::storage::abi::structs::CSiftRowBuf;
use sift_pg_f2_storage::storage::derived::core::{
    sift_proj_dv_unchanged, sift_proj_part_meets_pend,
};
const SPS_OVERLAY: u8 = 2;
use crate::common::MemoryContextReset;
use crate::consts::SIFT_KEY_PLAN_FULL;
#[repr(C)]
#[derive(Debug)]
pub struct PartDead {
    pub dv_dead: *mut c_void,
    pub pend: *const c_void,
    pub guard: [u64; 13], // SiftVisF2Guard 104 bytes
}
pub unsafe fn sift_r3_pg_sort_ios_fill_slot(
    slot: *mut HostSlot,
    cols: *const crate::proj::sort_ios::CSortIosCols,
    store: *const sift_pg_table::types::CSiftF2Store,
    row: *const CSiftCell,
    cx: *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut sinfo = SiftF2AsPgReq::default().p(0, slot);
        let mut clr = SiftF2AsPgReq::default().i(1, 0).p(0, slot);
        if sift_f2as_slot_info(&mut sinfo, err) != SiftStatus::Ok || {
            sift_f2as_slot_action(&mut clr, err)
        } != SiftStatus::Ok
        {
            return false;
        }
        let td = sinfo.p[1];
        let vals = sinfo.p[2].cast::<usize>();
        let nulls = sinfo.p[3].cast::<bool>();
        let natts = sinfo.i32s[1].max(0) as usize;
        ptr::write_bytes(nulls, 1, natts);
        let cs = &*cols;
        for i in 0..cs.n.max(0) as usize {
            let leaf = i32::from(cs.leaf[i]);
            let at = (i32::from(cs.att[i]) - 1) as usize;
            let cell = &*row.add(leaf as usize);
            *nulls.add(at) = cell.isnull;
            if cell.isnull {
                *vals.add(at) = 0;
            } else {
                let mut ar = SiftF2AsPgReq::default().i(1, at as i32).p(0, td);
                if sift_f2as_attr_info(&mut ar, err) != SiftStatus::Ok {
                    return false;
                }
                let mut dr = SiftF2AsPgReq::default()
                    .i(1, leaf)
                    .p(0, store.cast_mut())
                    .p(1, ar.p[2])
                    .p(2, core::ptr::from_ref(cell).cast_mut())
                    .p(3, cx);
                if sift_f2as_scalar_datum(&mut dr, err) != SiftStatus::Ok {
                    return false;
                }
                *vals.add(at) = dr.u64s[0] as usize;
            }
        }
        clr.i32s[1] = 1; // ExecStoreVirtualTuple
        sift_f2as_slot_action(&mut clr, err) == SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_pg_sort_ios_answers(
    guard: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    rel: *mut HostRel,
    addr: u64,
    vmbuf: *mut c_int,
    err: &mut SiftErrBuf,
) -> bool {
    let visibility = guard.cast::<CSiftVisF2Guard>();

    unsafe {
        let remapped: bool = (*visibility).remapped;
        let moved: bool = (*visibility).moved;
        if remapped || moved {
            return false;
        }
        let mut snr = SiftF2AsPgReq::default().p(0, snap);
        if sift_f2as_snapshot(&mut snr, err) != SiftStatus::Ok || !snr.b[0] {
            return false;
        }
        let mut vr = SiftF2AsPgReq::default()
            .u(0, (addr >> 16) as u32)
            .p(0, rel)
            .p(1, vmbuf);
        if sift_f2as_visibility(&mut vr, err) != SiftStatus::Ok
            || (vr.u32s[1] & VISIBILITYMAP_ALL_VISIBLE as u32) == 0
        {
            return false;
        }
        let mut cr = SiftF2AsPgReq::sub(10).p(0, guard);
        if f2_op_err(10, &mut cr, err) != SiftStatus::Ok {
            return false;
        }
        cr.b[0]
    }
}
pub unsafe fn sift_r3_pg_vet_cache_make_slot(
    cx: *mut HostMemCtx,
    src: *mut c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let mut sinfo = SiftF2AsPgReq::default().p(0, src);
        if sift_f2as_slot_info(&mut sinfo, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let old = f2_mcxt_switch(cx);
        let mut mr = SiftF2AsPgReq::default().b(0, true).p(0, sinfo.p[1]);
        let _ = sift_f2as_slot_create(&mut mr, err);
        let _ = f2_mcxt_switch(old);
        if crate::common::err_failed(err) {
            ptr::null_mut()
        } else {
            mr.p[1]
        }
    }
}
pub unsafe fn sift_r3_pg_vet_cache_copy_minimal(
    cx: *mut HostMemCtx,
    src: *mut c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let old = f2_mcxt_switch(cx);
        let mut r = SiftF2AsPgReq::default().p(0, src);
        let _ = sift_f2as_slot_copy(&mut r, err);
        let _ = f2_mcxt_switch(old);
        if crate::common::err_failed(err) {
            ptr::null_mut()
        } else {
            r.p[1]
        }
    }
}
pub unsafe fn sift_r3_pg_vet_cache_copy_out(
    slot: *mut c_void,
    tup: *mut c_void,
    dst: *mut c_void,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut r = SiftF2AsPgReq::default().i(1, 2).p(0, slot).p(1, tup);
        if sift_f2as_slot_action(&mut r, err) != SiftStatus::Ok {
            return;
        }
        r.i32s[1] = 3; // ExecCopySlot
        r.p[0] = dst;
        r.p[1] = slot;
        if sift_f2as_slot_action(&mut r, err) != SiftStatus::Ok {
            return;
        }
        r.i32s[1] = 0; // ExecClearTuple
        r.p[0] = slot;
        let _ = sift_f2as_slot_action(&mut r, err);
    }
}
pub unsafe fn sift_r3_pg_drop_slot(slot: *mut HostSlot, err: &mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::default().p(0, slot);
    let _ = unsafe { sift_f2as_slot_drop(&mut r, err) };
}
pub unsafe fn sift_r3_pg_sort_bound_fixed(e: *const c_void, err: &mut SiftErrBuf) -> bool {
    let mut r = SiftF2AsPgReq::default().p(0, e.cast_mut());
    unsafe { sift_f2as_immutable(&mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_r3_pg_sort_plan_limit_vals(
    root: *mut sift_abi::HostPlannerInfo,
    q: *const c_void,
    guess: i64,
    n_out: &mut i64,
    off_out: &mut i64,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut qr = SiftF2AsPgReq::default().p(0, q.cast_mut());
        if sift_f2as_limits(&mut qr, err) != SiftStatus::Ok {
            return;
        }
        let mut er = SiftF2AsPgReq::default().p(0, root).p(1, qr.p[1]);
        if sift_f2as_estimate(&mut er, err) != SiftStatus::Ok {
            return;
        }
        let count = er.p[2];
        let offset = if !qr.p[2].is_null() {
            er.p[1] = qr.p[2];
            if sift_f2as_estimate(&mut er, err) != SiftStatus::Ok {
                return;
            }
            er.p[2]
        } else {
            ptr::null_mut()
        };
        let mut nv = guess;
        if !count.is_null() {
            let mut nr = SiftF2AsPgReq::default().p(0, count);
            if sift_f2as_node_info(&mut nr, err) == SiftStatus::Ok && nr.i32s[1] == 4 && !nr.b[0] {
                nv = nr.u64s[0] as i64;
            }
        }
        let mut ov = 0i64;
        if !offset.is_null() {
            let mut nr = SiftF2AsPgReq::default().p(0, offset);
            if sift_f2as_node_info(&mut nr, err) == SiftStatus::Ok && nr.i32s[1] == 4 && !nr.b[0] {
                ov = nr.u64s[0] as i64;
            }
        }
        *n_out = nv;
        *off_out = ov;
    }
}
pub unsafe fn sift_r3_pg_sort_exec_limit_vals(
    limit_expr: *mut c_void,
    offset_expr: *mut c_void,
    econtext: *mut sift_abi::PgExprContext,
    has_limit_out: &mut bool,
    n_out: &mut i64,
    off_out: &mut i64,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut ir = SiftF2AsPgReq::default().p(0, limit_expr);
        if sift_f2as_init_expr(&mut ir, err) != SiftStatus::Ok {
            return;
        }
        let mut ev = SiftF2AsPgReq::default()
            .b(1, true)
            .p(0, ir.p[1])
            .p(1, econtext);
        if sift_f2as_eval_expr(&mut ev, err) != SiftStatus::Ok {
            return;
        }
        *has_limit_out = !ev.b[0];
        if !ev.b[0] {
            *n_out = ev.u64s[0] as i64;
            ir.p[0] = offset_expr;
            if sift_f2as_init_expr(&mut ir, err) != SiftStatus::Ok {
                return;
            }
            ev.p[0] = ir.p[1];
            if sift_f2as_eval_expr(&mut ev, err) != SiftStatus::Ok {
                return;
            }
            *off_out = if ev.b[0] { 0 } else { ev.u64s[0] as i64 };
        }
    }
}
pub unsafe fn sift_r3_pg_phase_open_stream() {
    unsafe { sift_f2as_pg_phase(10) };
}
pub unsafe fn sift_r3_pg_phase_open_streams() {
    unsafe { sift_f2as_pg_phase(11) };
}
pub unsafe fn sift_r3_pg_sort_cursor_step(
    cur: *mut c_void,
    pps: *const c_void,
    ncols: c_int,
    row_out: *mut CSiftCell,
    tid_out: &mut u64,
    err: &mut SiftErrBuf,
) -> bool {
    let part_spec = pps.cast::<sift_pg_agg_exec::f2_proj::CSiftProjPartSpec>();

    unsafe {
        let mut nr = SiftF2AsPgReq::default().p(0, cur);
        if sift_f2as_cursor_next(&mut nr, err) != SiftStatus::Ok || !nr.b[0] {
            return false;
        }
        let rows = nr.p[1].cast::<CSiftRowBuf>();
        let r = nr.i32s[1];
        for c in 0..ncols.max(0) as usize {
            ptr::write_bytes(row_out.add(c).cast::<u8>(), 0, size_of::<CSiftCell>());
            (*row_out.add(c)).isnull = true;
        }
        let nlay: c_int = (*part_spec).nlay;
        for i in 0..nlay.max(0) as usize {
            let lf: c_int = i32::from((*part_spec).lay[i].leaf);
            let mut cr = SiftF2AsPgReq::sub(3)
                .i(1, i as i32)
                .i(2, r)
                .ptrs((rows, row_out.add(lf as usize)));
            if f2_op_err(8, &mut cr, err) != SiftStatus::Ok {
                return false;
            }
        }
        *tid_out = *(*rows).tid.add(r as usize);
        true
    }
}
pub unsafe fn sift_r3_pg_sort_cursor_close(cur: *mut c_void, err: &mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::default().p(0, cur);
    let _ = unsafe { sift_f2as_cursor_close(&mut r, err) };
}
pub unsafe fn sift_r3_pg_sort_row_dead(d: *const c_void, tid: u64, err: &mut SiftErrBuf) -> bool {
    let part_dead = d.cast::<PartDead>();
    unsafe {
        let mut r = SiftF2AsPgReq::default()
            .p(0, (*part_dead).dv_dead)
            .p(1, (*part_dead).pend.cast_mut())
            .u64v(0, tid);
        sift_f2as_row_dead(&mut r, err) == SiftStatus::Ok && r.b[0]
    }
}
pub unsafe fn sift_r3_pg_sort_call_vet(
    vet: crate::proj::sort_exec::SiftAggSortVetFn,
    vet_arg: *mut c_void,
    guard: *mut c_void,
    tid: u64,
    quals: bool,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::default()
        .p(
            0,
            vet.map_or(ptr::null_mut(), |f| (f as *const ()).cast_mut()),
        )
        .p(1, vet_arg)
        .p(2, guard)
        .u64v(0, tid)
        .b(1, quals);
    unsafe { sift_f2as_vet(&mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub(crate) unsafe fn sift_r3_pg_sort_host_view(h_p: *const c_void, out: &mut CProjHostView) {
    unsafe {
        let h = &*h_p.cast::<CSiftAggProjHost>();
        let mut has_pred = false;
        if !h.derived.is_null() {
            let mut r = SiftF2AsPgReq::default();
            let mut eb = SiftErrBuf::default();
            r.i32s[0] = 3;
            r.p[0] = h.derived;
            let _ = f2_op_err(2, &mut r, &mut eb);
            has_pred = !r.p[2].is_null();
        }
        *out = CProjHostView {
            derived: h.derived,
            derived_has_pred: has_pred,
            rel: h.rel,
            store: h.store,
            heap: h.heap,
            preds: h.preds.cast(),
            npreds: h.npreds,
            store_ncols: (*h.store).ncols,
            time_cols: (*h.store).spec.time_cols.map(|col| col as i16),
        };
    }
}
pub(crate) struct SiftR3PgSortCtxAllocOpenArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) h: *const c_void,
    pub(crate) q: *const sift_pg_agg_exec::f2_proj::CSiftAggProjQuery,
    pub(crate) ctx_out: &'a0 mut *mut c_void,
    pub(crate) cv_out: &'a1 mut CProjCtxView,
    pub(crate) ch_out: &'a2 mut sift_pg_agg_exec::f2_proj::CSiftAggProjChoice,
    pub(crate) src_out: &'a3 mut *const c_void,
    pub(crate) sv_out: &'a4 mut CProjSrcView,
    pub(crate) err: &'a5 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_pg_sort_ctx_alloc_open(
    SiftR3PgSortCtxAllocOpenArgs {
        h,
        q,
        ctx_out,
        cv_out,
        ch_out,
        src_out,
        sv_out,
        err,
    }: SiftR3PgSortCtxAllocOpenArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let ctx = f2_palloc_in(ptr::null_mut(), 152, true, err);
        if crate::common::err_failed(err) {
            return false;
        }
        *ctx_out = ctx;
        let mut opened = false;
        let st =
            crate::proj::ctx_key::sift_r3_rs_proj_ctx_open(ctx.cast(), h, true, &mut opened, err);
        if st != SiftStatus::Ok || !opened {
            return false;
        }
        let mut chr = SiftF2AsPgReq::default()
            .p(0, ctx)
            .p(1, q.cast_mut())
            .p(2, ch_out);
        if sift_f2as_proj_choose(&mut chr, err) != SiftStatus::Ok {
            return false;
        }
        let plan: *const c_void = (*ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>()).plan;
        *cv_out = CProjCtxView {
            cols: &raw const (*ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>()).cols,
            plan,
            manifest_version: (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>())
                .manifest_version,
            base_parts: (*ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>())
                .base
                .part
                .cast(),
            nbase: (*ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>())
                .base
                .n,
        };
        let cand: c_int = ch_out.cand;
        if cand < 0 {
            return false;
        }
        let src_arr = (*ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>()).src;
        let src = src_arr.add(cand as usize);
        *src_out = src.cast();
        *sv_out = CProjSrcView {
            rel: (*src).rel,
            name: (*src).name.as_ptr(),
            spec: &raw const (*src).spec,
            parts: &raw const (*src).parts,
            serve: (*src).serve,
        };
        true
    }
}
pub unsafe fn sift_r3_pg_sort_served_gens(
    ctx: *const c_void,
    src: *const c_void,
    nskip: &mut c_int,
    err: &mut SiftErrBuf,
) -> *mut u64 {
    let mut r = SiftF2AsPgReq::default()
        .p(0, ctx.cast_mut())
        .p(1, src.cast_mut());
    if unsafe { sift_f2as_served_gens(&mut r, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    *nskip = r.i32s[1];
    r.p[2].cast()
}
pub unsafe fn sift_r3_pg_sort_part_spec_new(
    store: *const sift_pg_table::types::CSiftF2Store,
    spec: *const sift_pg_agg_exec::f2_proj::CSiftProjSpec,
    cols: *const sift_pg_agg_exec::f2_proj::CSiftProjColumns,
    nlay_out: &mut c_int,
    first_kind_out: &mut u32,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let pps = f2_palloc_in(ptr::null_mut(), 2536, false, err);
        if crate::common::err_failed(err) {
            return ptr::null_mut();
        }
        let mut r = SiftF2AsPgReq::default()
            .p(0, store.cast_mut())
            .p(1, spec.cast_mut())
            .p(2, cols.cast_mut())
            .p(3, pps);
        if sift_f2as_part_spec(&mut r, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        *nlay_out = (*pps.cast::<sift_pg_agg_exec::f2_proj::CSiftProjPartSpec>()).nlay;
        *first_kind_out = (*pps.cast::<sift_pg_agg_exec::f2_proj::CSiftProjPartSpec>()).kinds[0];
        pps
    }
}
pub unsafe fn sift_r3_pg_sort_pps_fill_want(
    pps: *const c_void,
    leaves: *const c_int,
    nleaves: c_int,
    want: *mut bool,
) {
    let part_spec = pps.cast::<sift_pg_agg_exec::f2_proj::CSiftProjPartSpec>();

    unsafe {
        let nlay: c_int = (*part_spec).nlay;
        for i in 0..nlay.max(0) as usize {
            let lf: c_int = i32::from((*part_spec).lay[i].leaf);
            for j in 0..nleaves.max(0) as usize {
                if lf == *leaves.add(j) {
                    *want.add(i) = true;
                }
            }
        }
    }
}
pub unsafe fn sift_r3_pg_sort_part_dead_new(
    ctx: *const c_void,
    i: c_int,
    serve: u8,
    link: *const sift_pg_agg_exec::f2_proj::CSiftProjLink,
    guard_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let proj_ctx = ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>();

    unsafe {
        let d =
            (f2_palloc_in(ptr::null_mut(), size_of::<PartDead>(), true, err)).cast::<PartDead>();
        if crate::common::err_failed(err) {
            return ptr::null_mut();
        }
        let h: *const CSiftAggProjHost = (*proj_ctx).h.cast();
        let plan: *const c_void = (*proj_ctx).plan;
        let base = &(*proj_ctx).base;
        let seg = (*base.part_seg.add(i as usize)) as usize;
        let (px, part_i) = (*base.seg_pdel.add(seg), base.part.add(i as usize));
        {
            let mver: u64 =
                (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).manifest_version;
            sift_vis_f2_begin((*d).guard.as_mut_ptr().cast(), (*h).rel, mver);
            sift_vis_f2_desc(
                (*d).guard.as_mut_ptr().cast(),
                if !(*h).heap.is_null() {
                    part_i.cast()
                } else {
                    ptr::null()
                },
            );
            if serve == SPS_OVERLAY {
                (*d).pend = if sift_proj_part_meets_pend(part_i.cast(), px.cast()) {
                    px
                } else {
                    ptr::null()
                };
                if !sift_proj_dv_unchanged(part_i.cast(), link.cast()) {
                    (*d).dv_dead = crate::proj::host::sift_r3_pg_host_dv_dead(
                        h.cast(),
                        (&raw const (*proj_ctx).base).cast(),
                        i,
                        err,
                    );
                }
            }
            *guard_out = (*d).guard.as_mut_ptr().cast();
        }
        if crate::common::err_failed(err) {
            ptr::null_mut()
        } else {
            d.cast()
        }
    }
}
pub unsafe fn sift_r3_pg_sort_open_read(
    src: *const c_void,
    proj_gen: u64,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let mut part = ptr::null();
        if crate::proj::ctx_key::sift_r3_rs_proj_part_of(src.cast(), proj_gen, &mut part, err)
            != SiftStatus::Ok
        {
            return ptr::null_mut();
        }
        let mut r = SiftF2AsPgReq::default()
            .p(
                0,
                (*src.cast::<crate::proj::ctx_key::CSiftAggProjSource>()).rel,
            )
            .p(1, part.cast_mut());
        if sift_f2as_read_open(&mut r, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        r.p[2]
    }
}
#[derive(Debug)]
pub struct SiftR3PgSortCursorOnSeekArgs<'a0, 'a1> {
    pub read: *mut c_void,
    pub pps: *const c_void,
    pub spec: *const sift_pg_agg_exec::f2_proj::CSiftProjSpec,
    pub preds: *const sift_pg_agg_exec::f2_proj::CSiftProjPred,
    pub npreds: c_int,
    pub seek_cx: *mut HostMemCtx,
    pub seeked_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_r3_pg_sort_cursor_on_seek(
    SiftR3PgSortCursorOnSeekArgs {
        read,
        pps,
        spec,
        preds,
        npreds,
        seek_cx,
        seeked_out,
        err,
    }: SiftR3PgSortCursorOnSeekArgs<'_, '_>,
) -> *mut c_void {
    unsafe {
        let mut cr = SiftF2AsPgReq::default().p(0, read).p(1, pps.cast_mut());
        if sift_f2as_cursor_open(&mut cr, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let cur = cr.p[2];
        let old = f2_mcxt_switch(seek_cx);
        let mut seek: ProjectionSeek = FromZeros::new_zeroed();
        let ks_p = &raw mut seek.keys;
        let plan_p = &raw mut seek.plan;
        let mut spr = SiftF2AsPgReq::default()
            .i(1, npreds)
            .p(0, pps.cast_mut())
            .p(1, spec.cast_mut())
            .p(2, preds.cast_mut())
            .p(3, ks_p);
        let st = sift_f2as_seek_prepare(&mut spr, err);
        let mut seeked = false;
        if st == SiftStatus::Ok && spr.i32s[2] > 0 {
            let mut kbr = SiftF2AsPgReq::default()
                .i(1, spr.i32s[2])
                .p(0, ks_p)
                .p(1, spr.p[4])
                .p(2, plan_p);
            if sift_f2as_build_keys(&mut kbr, err) == SiftStatus::Ok {
                let pstate: c_int = seek.plan.state;
                if pstate != SIFT_KEY_PLAN_FULL {
                    let mut skr = SiftF2AsPgReq::default().p(0, cur).p(1, ks_p).p(2, plan_p);
                    if sift_f2as_cursor_seek(&mut skr, err) == SiftStatus::Ok {
                        seeked = skr.b[0];
                    }
                }
            }
        }
        {
            *seeked_out = seeked;
            let _ = f2_mcxt_switch(old);
            MemoryContextReset(seek_cx);
        }
        if crate::common::err_failed(err) {
            if !cur.is_null() {
                let mut clean_err = SiftErrBuf::default();
                let mut cr = SiftF2AsPgReq::default().p(0, cur);
                let _ = sift_f2as_cursor_close(&mut cr, &mut clean_err);
            }
            ptr::null_mut()
        } else {
            cur
        }
    }
}
pub struct SiftR3PgSortScanRestArgs<'a0> {
    pub h: *const c_void,
    pub plan: *const c_void,
    pub skip: *const u64,
    pub nskip: c_int,
    pub leaves: *const c_int,
    pub nleaves: c_int,
    pub cb: unsafe extern "C" fn(*mut c_void, u64, *const CSiftCell),
    pub cb_arg: *mut c_void,
    pub err: &'a0 mut SiftErrBuf,
}
impl core::fmt::Debug for SiftR3PgSortScanRestArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftR3PgSortScanRestArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_r3_pg_sort_scan_rest(
    SiftR3PgSortScanRestArgs {
        h,
        plan,
        skip,
        nskip,
        leaves,
        nleaves,
        cb,
        cb_arg,
        err,
    }: SiftR3PgSortScanRestArgs<'_>,
) -> bool {
    unsafe {
        let mut gr = SiftF2AsPgReq::default();
        if sift_f2as_scan_gate(&mut gr, err) != SiftStatus::Ok {
            return false;
        }
        let mut ok = false;
        let st = crate::proj::host_store::sift_r3_rs_agg_host_scan_rest(
            crate::proj::host_store::SiftR3RsAggHostScanRestArgs {
                h,
                plan,
                skip,
                nskip,
                leaves,
                nleaves,
                fn_cb: (cb as *const ()).cast(),
                arg: cb_arg,
                out: &mut ok,
                err,
            },
        );
        st == SiftStatus::Ok && ok
    }
}
