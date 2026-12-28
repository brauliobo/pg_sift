use sift_pg_f2_storage::manifest::core_ext_vis::CSiftVisF2Guard;
#[repr(C)]
struct ProjectionSeek {
    keys: sift_pg_agg_exec::f2_proj::CSiftKeySpec,
    plan: sift_pg_table::types::CSiftKeyPlan,
}
const _: () = assert!(core::mem::size_of::<ProjectionSeek>() == 1392);
use crate::leaf::pg_req::{
    expr, f2_mcxt_switch, f2_palloc_in, scan, sift_f2as_attr_info, sift_f2as_build_keys,
    sift_f2as_cursor_close, sift_f2as_cursor_next, sift_f2as_cursor_open, sift_f2as_cursor_seek,
    sift_f2as_estimate, sift_f2as_eval_expr, sift_f2as_immutable, sift_f2as_init_expr,
    sift_f2as_limits, sift_f2as_part_spec, sift_f2as_pg_phase, sift_f2as_proj_choose,
    sift_f2as_read_open, sift_f2as_row_dead, sift_f2as_scalar_datum, sift_f2as_scan_gate,
    sift_f2as_seek_prepare, sift_f2as_served_gens, sift_f2as_slot_action, sift_f2as_slot_copy,
    sift_f2as_slot_create, sift_f2as_slot_drop, sift_f2as_snapshot, sift_f2as_vet,
    sift_f2as_visibility,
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
    let (status, sinfo) = unsafe { expr::read_slot_info(slot.cast(), err) };
    let mut clr = sift_pg_base::req!(expr::F2AsSlotAction; action: 0, slot: (slot).cast());
    if status != SiftStatus::Ok || unsafe { sift_f2as_slot_action(&mut clr, err) } != SiftStatus::Ok
    {
        return false;
    }
    let td = sinfo.descriptor;
    let vals = sinfo.values.cast::<usize>();
    let nulls = sinfo.nulls.cast::<bool>();
    let natts = sinfo.columns.max(0) as usize;
    unsafe { ptr::write_bytes(nulls, 1, natts) };
    let cs = unsafe { &*cols };
    for i in 0..cs.n.max(0) as usize {
        let leaf = i32::from(cs.leaf[i]);
        let at = (i32::from(cs.att[i]) - 1) as usize;
        let cell = unsafe { &*row.add(leaf as usize) };
        unsafe { *nulls.add(at) = cell.isnull };
        if cell.isnull {
            unsafe { *vals.add(at) = 0 };
        } else {
            let mut ar =
                sift_pg_base::req!(expr::F2AsAttrInfo; index: at as c_int, descriptor: (td).cast());
            if unsafe { sift_f2as_attr_info(&mut ar, err) } != SiftStatus::Ok {
                return false;
            }
            let mut dr = sift_pg_base::req!(expr::F2AsScalarDatum; index: leaf, values: (store.cast_mut()).cast(), nulls: (ar.attribute).cast(), descriptor: (core::ptr::from_ref(cell).cast_mut()).cast(), context: (cx).cast());
            if unsafe { sift_f2as_scalar_datum(&mut dr, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *vals.add(at) = dr.datum as usize };
        }
    }
    clr.action = 1; // ExecStoreVirtualTuple
    unsafe { sift_f2as_slot_action(&mut clr, err) == SiftStatus::Ok }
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
        let mut snr = sift_pg_base::req!(expr::F2AsSnapshot; snapshot: snap.cast());
        if sift_f2as_snapshot(&mut snr, err) != SiftStatus::Ok || !snr.mvcc {
            return false;
        }
    }
    let mut vr = sift_pg_base::req!(expr::F2AsVisibility; block: (addr >> 16) as u32, relation: (rel).cast(), buffer: (vmbuf).cast());
    if unsafe { sift_f2as_visibility(&mut vr, err) } != SiftStatus::Ok
        || (vr.status & VISIBILITYMAP_ALL_VISIBLE as u32) == 0
    {
        return false;
    }
    let mut cr_flag0: bool = Default::default();
    if unsafe { scan::sift_pg_f2scan_vis_f2_current(guard.cast(), &raw mut cr_flag0, err) }
        != SiftStatus::Ok
    {
        return false;
    }
    cr_flag0
}
pub unsafe fn sift_r3_pg_vet_cache_make_slot(
    cx: *mut HostMemCtx,
    src: *mut u8,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let (status, sinfo) = unsafe { expr::read_slot_info(src.cast(), err) };
    if status != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let old = unsafe { f2_mcxt_switch(cx.cast()) };
    let mut mr = sift_pg_base::req!(expr::F2AsSlotCreate; minimal: true, descriptor: (sinfo.descriptor).cast());
    let _ = unsafe { sift_f2as_slot_create(&mut mr, err) };
    let _ = unsafe { f2_mcxt_switch(old) };
    if crate::common::err_failed(err) {
        ptr::null_mut()
    } else {
        mr.slot.cast()
    }
}
pub unsafe fn sift_r3_pg_vet_cache_copy_minimal(
    cx: *mut HostMemCtx,
    src: *mut u8,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let old = unsafe { f2_mcxt_switch(cx.cast()) };
    let mut r = sift_pg_base::req!(expr::F2AsSlotCopy; slot: (src).cast());
    let _ = unsafe { sift_f2as_slot_copy(&mut r, err) };
    let _ = unsafe { f2_mcxt_switch(old) };
    if crate::common::err_failed(err) {
        ptr::null_mut()
    } else {
        r.tuple.cast()
    }
}
pub unsafe fn sift_r3_pg_vet_cache_copy_out(
    slot: *mut sift_abi::HostSlot,
    tup: *mut c_void,
    dst: *mut u8,
    err: &mut SiftErrBuf,
) {
    let mut r = expr::F2AsSlotAction {
        action: 2,
        slot: (slot).cast(),
        source: (tup).cast(),
    };
    if unsafe { sift_f2as_slot_action(&mut r, err) } != SiftStatus::Ok {
        return;
    }
    r.action = 3; // ExecCopySlot
    r.slot = dst.cast();
    r.source = slot.cast();
    if unsafe { sift_f2as_slot_action(&mut r, err) } != SiftStatus::Ok {
        return;
    }
    r.action = 0; // ExecClearTuple
    r.slot = slot.cast();
    let _ = unsafe { sift_f2as_slot_action(&mut r, err) };
}
pub unsafe fn sift_r3_pg_drop_slot(slot: *mut HostSlot, err: &mut SiftErrBuf) {
    let mut r = expr::F2AsSlotDrop {
        slot: (slot).cast(),
    };
    let _ = unsafe { sift_f2as_slot_drop(&mut r, err) };
}
pub unsafe fn sift_r3_pg_sort_bound_fixed(e: *const c_void, err: &mut SiftErrBuf) -> bool {
    let mut r = sift_pg_base::req!(expr::F2AsImmutable; expression: (e.cast_mut()).cast());
    unsafe { sift_f2as_immutable(&mut r, err) == SiftStatus::Ok && r.immutable }
}
pub unsafe fn sift_r3_pg_sort_plan_limit_vals(
    root: *mut sift_abi::HostPlannerInfo,
    q: *const c_void,
    guess: i64,
    n_out: &mut i64,
    off_out: &mut i64,
    err: &mut SiftErrBuf,
) {
    let mut qr = sift_pg_base::req!(expr::F2AsLimits; query: (q.cast_mut()).cast());
    if unsafe { sift_f2as_limits(&mut qr, err) } != SiftStatus::Ok {
        return;
    }
    let mut er =
        sift_pg_base::req!(expr::F2AsEstimate; root: (root).cast(), expression: (qr.limit).cast());
    if unsafe { sift_f2as_estimate(&mut er, err) } != SiftStatus::Ok {
        return;
    }
    let count = er.result;
    let offset = if !qr.offset.is_null() {
        er.expression = qr.offset.cast();
        if unsafe { sift_f2as_estimate(&mut er, err) } != SiftStatus::Ok {
            return;
        }
        er.result
    } else {
        ptr::null_mut()
    };
    let mut constant = |node: *mut c_void, default| {
        if node.is_null() {
            return default;
        }
        let (status, info) = unsafe { expr::read_node_info(node.cast(), err) };
        if status == SiftStatus::Ok && info.kind == 4 && !info.is_null {
            info.datum as i64
        } else {
            default
        }
    };
    *n_out = constant(count.cast(), guess);
    *off_out = constant(offset.cast(), 0);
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
    let mut ir = sift_pg_base::req!(expr::F2AsInitExpr; expression: (limit_expr).cast());
    if unsafe { sift_f2as_init_expr(&mut ir, err) } != SiftStatus::Ok {
        return;
    }
    let mut ev = sift_pg_base::req!(expr::F2AsEvalExpr; use_context: true, state: (ir.state).cast(), context: (econtext).cast());
    if unsafe { sift_f2as_eval_expr(&mut ev, err) } != SiftStatus::Ok {
        return;
    }
    *has_limit_out = !ev.is_null;
    if !ev.is_null {
        *n_out = ev.datum as i64;
        ir.expression = offset_expr.cast();
        if unsafe { sift_f2as_init_expr(&mut ir, err) } != SiftStatus::Ok {
            return;
        }
        ev.state = ir.state;
        if unsafe { sift_f2as_eval_expr(&mut ev, err) } != SiftStatus::Ok {
            return;
        }
        *off_out = if ev.is_null { 0 } else { ev.datum as i64 };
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
        let mut nr = sift_pg_base::req!(expr::F2AsCursorNext; cursor: cur.cast());
        if sift_f2as_cursor_next(&mut nr, err) != SiftStatus::Ok || !nr.found {
            return false;
        }
        let rows = nr.rows.cast::<CSiftRowBuf>();
        let r = nr.count;
        for c in 0..ncols.max(0) as usize {
            ptr::write_bytes(row_out.add(c).cast::<u8>(), 0, size_of::<CSiftCell>());
            (*row_out.add(c)).isnull = true;
        }
        let nlay: c_int = (*part_spec).nlay;
        for i in 0..nlay.max(0) as usize {
            let lf: c_int = i32::from((*part_spec).lay[i].leaf);
            let mut cr_ptr1: *mut core::ffi::c_void = row_out.add(lf as usize).cast();
            if scan::sift_pg_f2scan_rowbuf_cell(
                rows.cast(),
                (&raw mut cr_ptr1).cast(),
                i as c_int,
                r,
                err,
            ) != SiftStatus::Ok
            {
                return false;
            }
        }
        *tid_out = *(*rows).tid.add(r as usize);
    }
    true
}
pub unsafe fn sift_r3_pg_sort_cursor_close(cur: *mut c_void, err: &mut SiftErrBuf) {
    let mut r = expr::F2AsCursorClose {
        cursor: (cur).cast(),
    };
    let _ = unsafe { sift_f2as_cursor_close(&mut r, err) };
}
pub unsafe fn sift_r3_pg_sort_row_dead(d: *const c_void, tid: u64, err: &mut SiftErrBuf) -> bool {
    let mut r = expr::F2AsRowDead {
        scan: (unsafe { (*d.cast::<PartDead>()).dv_dead }).cast(),
        part: (unsafe { (*d.cast::<PartDead>()).pend.cast_mut() }).cast(),
        tid: tid,
        ..Default::default()
    };
    unsafe { sift_f2as_row_dead(&mut r, err) == SiftStatus::Ok && r.dead }
}
pub unsafe fn sift_r3_pg_sort_call_vet(
    vet: crate::proj::sort_exec::SiftAggSortVetFn,
    vet_arg: *mut c_void,
    guard: *mut c_void,
    tid: u64,
    quals: bool,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = sift_pg_base::req!(expr::F2AsVet; callback: (vet.map_or(ptr::null_mut(), |f| (f as *const ()).cast_mut())).cast(), context: (vet_arg).cast(), row: (guard).cast(), tid: tid, recheck: quals);
    unsafe { sift_f2as_vet(&mut r, err) == SiftStatus::Ok && r.accepted }
}
pub(crate) unsafe fn sift_r3_pg_sort_host_view(h_p: *const c_void, out: &mut CProjHostView) {
    let h = unsafe { &*h_p.cast::<CSiftAggProjHost>() };
    let mut has_pred = false;
    if !h.derived.is_null() {
        let mut eb = SiftErrBuf::zero();
        let (_, r_fields) =
            unsafe { crate::leaf::pg_req::f2_rel_fields(h.derived.cast(), false, &mut eb) };
        has_pred = !r_fields.predicate.is_null();
    }
    unsafe {
        *out = CProjHostView {
            derived: h.derived.cast(),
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
    let ctx = unsafe { f2_palloc_in(ptr::null_mut(), 152, true, err) };
    if crate::common::err_failed(err) {
        return false;
    }
    *ctx_out = ctx;
    let mut opened = false;
    let st = unsafe {
        crate::proj::ctx_key::sift_r3_rs_proj_ctx_open(ctx.cast(), h, true, &mut opened, err)
    };
    if st != SiftStatus::Ok || !opened {
        return false;
    }
    let mut chr = expr::F2AsProjChoose {
        context: (ctx).cast(),
        spec: (q.cast_mut()).cast(),
        choice: core::ptr::from_mut(ch_out).cast(),
    };
    if unsafe { sift_f2as_proj_choose(&mut chr, err) } != SiftStatus::Ok {
        return false;
    }
    let plan = unsafe { (*ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>()).plan };
    unsafe {
        *cv_out = CProjCtxView {
            cols: (&raw const (*ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>()).cols).cast(),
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
    }
    true
}
pub unsafe fn sift_r3_pg_sort_served_gens(
    ctx: *const c_void,
    src: *const u8,
    nskip: &mut c_int,
    err: &mut SiftErrBuf,
) -> *mut u64 {
    let mut r = sift_pg_base::req!(expr::F2AsServedGens; context: (ctx.cast_mut()).cast(), choice: (src.cast_mut()).cast());
    if unsafe { sift_f2as_served_gens(&mut r, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    *nskip = r.count;
    r.generations.cast()
}
pub unsafe fn sift_r3_pg_sort_part_spec_new(
    store: *const sift_pg_table::types::CSiftF2Store,
    spec: *const sift_pg_agg_exec::f2_proj::CSiftProjSpec,
    cols: *const sift_pg_agg_exec::f2_proj::CSiftProjColumns,
    nlay_out: &mut c_int,
    first_kind_out: &mut u32,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let pps = unsafe { f2_palloc_in(ptr::null_mut(), 2536, false, err) };
    if crate::common::err_failed(err) {
        return ptr::null_mut();
    }
    let mut r = expr::F2AsPartSpec {
        store: (store.cast_mut()).cast(),
        part: (spec.cast_mut()).cast(),
        spec: (cols.cast_mut()).cast(),
        columns: (pps).cast(),
    };
    if unsafe { sift_f2as_part_spec(&mut r, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    unsafe {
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
        let plan = (*proj_ctx).plan;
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
        }
        *guard_out = (*d).guard.as_mut_ptr().cast();
        if crate::common::err_failed(err) {
            ptr::null_mut()
        } else {
            d.cast()
        }
    }
}
pub unsafe fn sift_r3_pg_sort_open_read(
    src: *const u8,
    proj_gen: u64,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let mut part = ptr::null();
    if unsafe {
        crate::proj::ctx_key::sift_r3_rs_proj_part_of(src.cast(), proj_gen, &mut part, err)
    } != SiftStatus::Ok
    {
        return ptr::null_mut();
    }
    let mut r = expr::F2AsReadOpen {
        store: unsafe {
            (*src.cast::<crate::proj::ctx_key::CSiftAggProjSource>())
                .rel
                .cast()
        },
        part: (part.cast_mut()).cast(),
        ..Default::default()
    };
    if unsafe { sift_f2as_read_open(&mut r, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    r.reader.cast()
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
        let mut cr = sift_pg_base::req!(expr::F2AsCursorOpen; reader: read.cast(), spec: pps.cast_mut().cast());
        if sift_f2as_cursor_open(&mut cr, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let cur = cr.cursor;
        let old = f2_mcxt_switch(seek_cx.cast());
        let mut seek: ProjectionSeek = core::mem::zeroed();
        let ks_p = &raw mut seek.keys;
        let plan_p = &raw mut seek.plan;
        let mut spr = sift_pg_base::req!(expr::F2AsSeekPrepare; length: npreds, spec: pps.cast_mut().cast(), relation: spec.cast_mut().cast(), predicates: preds.cast_mut().cast(), keys: ks_p.cast());
        let st = sift_f2as_seek_prepare(&mut spr, err);
        let mut seeked = false;
        if st == SiftStatus::Ok && spr.count > 0 {
            let mut kbr = expr::F2AsBuildKeys {
                count: spr.count,
                plan: ks_p.cast(),
                predicates: spr.result.cast(),
                keys: plan_p.cast(),
            };
            if sift_f2as_build_keys(&mut kbr, err) == SiftStatus::Ok {
                let pstate: c_int = seek.plan.state;
                if pstate != SIFT_KEY_PLAN_FULL {
                    let mut skr = sift_pg_base::req!(expr::F2AsCursorSeek; cursor: cur.cast(), key: ks_p.cast(), position: plan_p.cast());
                    if sift_f2as_cursor_seek(&mut skr, err) == SiftStatus::Ok {
                        seeked = skr.found;
                    }
                }
            }
        }
        *seeked_out = seeked;
        let _ = f2_mcxt_switch(old);
        MemoryContextReset(seek_cx);
        if crate::common::err_failed(err) {
            if !cur.is_null() {
                let mut clean_err = SiftErrBuf::default();
                let mut cr = expr::F2AsCursorClose { cursor: cur.cast() };
                let _ = sift_f2as_cursor_close(&mut cr, &mut clean_err);
            }
            ptr::null_mut()
        } else {
            cur.cast()
        }
    }
}
pub struct SiftR3PgSortScanRestArgs<'a0> {
    pub h: *const c_void,
    pub plan: *const sift_abi::handles::Plan,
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
    if unsafe { sift_f2as_scan_gate(err) } != SiftStatus::Ok {
        return false;
    }
    let mut ok = false;
    let st = unsafe {
        crate::proj::host_store::sift_r3_rs_agg_host_scan_rest(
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
        )
    };
    st == SiftStatus::Ok && ok
}
