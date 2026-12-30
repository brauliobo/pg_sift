use crate::common::{MemoryContextReset, call_eb};
use crate::consts::SIFT_KEY_PLAN_FULL;
use crate::leaf::pg_req::{
    expr, f2_attr_info, f2_palloc_in, f2_slot_op, scan, sift_f2as_build_keys,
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
use sift_abi::{HostMemCtx, HostRel, HostSlot};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::manifest::core_ext_vis::{CSiftVisF2Guard, sift_vis_f2_begin};
use sift_pg_f2_storage::manifest::fm_entry::sift_vis_f2_desc;
use sift_pg_f2_storage::storage::abi::consts::VISIBILITYMAP_ALL_VISIBLE;
use sift_pg_f2_storage::storage::abi::structs::CSiftRowBuf;
use sift_pg_f2_storage::storage::derived::core::{
    sift_proj_dv_unchanged, sift_proj_part_meets_pend,
};
#[repr(C)]
struct ProjectionSeek {
    keys: sift_pg_agg_exec::f2_proj::CSiftKeySpec,
    plan: sift_pg_table::types::CSiftKeyPlan,
}
sift_pg_base::from_zeros!(ProjectionSeek);
const _: () = assert!(core::mem::size_of::<ProjectionSeek>() == 1392);
const SPS_OVERLAY: u8 = 2;
#[repr(C)]
#[derive(Debug)]
pub struct PartDead {
    pub dv_dead: *mut c_void,
    pub pend: *const c_void,
    pub guard: [u64; 13], // SiftVisF2Guard 104 bytes
}
pub(crate) unsafe fn sift_r3_pg_sort_ios_fill_slot(
    slot: *mut HostSlot,
    cs: &crate::proj::sort_ios::CSortIosCols,
    store: *const sift_pg_table::types::CSiftF2Store,
    row: *const CSiftCell,
    cx: *mut HostMemCtx,
) -> Result<bool, SiftError> {
    unsafe {
        let sinfo = call_eb(|eb| expr::read_slot_info(slot.cast(), eb).1)?;
        pg_try(|eb| f2_slot_op(slot, 0, eb))?;
        let td = sinfo.descriptor;
        let vals = sinfo.values.cast::<usize>();
        let nulls = sinfo.nulls.cast::<bool>();
        sift_pg_base::guard::opt_slice_mut(nulls, sinfo.columns.max(0) as usize).fill(true);
        for i in 0..cs.n.max(0) as usize {
            let leaf = i32::from(cs.leaf[i]);
            let at = (i32::from(cs.att[i]) - 1) as usize;
            let cell = &*row.add(leaf as usize);
            *nulls.add(at) = cell.isnull;
            if cell.isnull {
                *vals.add(at) = 0;
            } else {
                let ar = call_eb(|eb| f2_attr_info(td.cast(), at as c_int, eb).1)?;
                let mut dr = expr::F2AsScalarDatum {
                    index: leaf,
                    values: crate::common::host_arg(store),
                    nulls: ar.attribute.cast(),
                    descriptor: crate::common::host_arg(ptr::from_ref(cell)),
                    context: cx.cast(),
                    ..Default::default()
                };
                pg_try(|eb| sift_f2as_scalar_datum(&mut dr, eb))?;
                *vals.add(at) = dr.datum as usize;
            }
        }
        pg_try(|eb| f2_slot_op(slot, 1, eb))?;
        Ok(true)
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_ios_answers(
    guard: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    rel: *mut HostRel,
    addr: u64,
    vmbuf: *mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let visibility = &*guard.cast::<CSiftVisF2Guard>();
        if visibility.remapped || visibility.moved {
            return Ok(false);
        }
        let mut snr = expr::F2AsSnapshot {
            snapshot: snap.cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_snapshot(&mut snr, eb))?;
        if !snr.mvcc {
            return Ok(false);
        }
        let mut vr = expr::F2AsVisibility {
            block: (addr >> 16) as u32,
            relation: rel.cast(),
            buffer: vmbuf.cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_visibility(&mut vr, eb))?;
        if (vr.status & VISIBILITYMAP_ALL_VISIBLE as u32) == 0 {
            return Ok(false);
        }
        let mut cr_flag0 = false;
        pg_try(|eb| scan::sift_pg_f2scan_vis_f2_current(guard.cast(), &raw mut cr_flag0, eb))?;
        Ok(cr_flag0)
    }
}
pub(crate) unsafe fn sift_r3_pg_vet_cache_make_slot(
    cx: *mut HostMemCtx,
    src: *mut u8,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let sinfo = call_eb(|eb| expr::read_slot_info(src.cast(), eb).1)?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let mut mr = expr::F2AsSlotCreate {
            minimal: true,
            descriptor: sinfo.descriptor.cast(),
            ..Default::default()
        };
        let res = pg_try(|eb| sift_f2as_slot_create(&mut mr, eb));
        drop(_old_mcxt);
        res?;
        Ok(mr.slot.cast())
    }
}
pub(crate) unsafe fn sift_r3_pg_vet_cache_copy_minimal(
    cx: *mut HostMemCtx,
    src: *mut u8,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let mut r = expr::F2AsSlotCopy {
            slot: src.cast(),
            ..Default::default()
        };
        let res = pg_try(|eb| sift_f2as_slot_copy(&mut r, eb));
        drop(_old_mcxt);
        res?;
        Ok(r.tuple.cast())
    }
}
pub(crate) unsafe fn sift_r3_pg_vet_cache_copy_out(
    slot: *mut sift_abi::HostSlot,
    tup: *mut c_void,
    dst: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        let mut r = expr::F2AsSlotAction {
            action: 2,
            slot: slot.cast(),
            source: tup.cast(),
        };
        pg_try(|eb| sift_f2as_slot_action(&mut r, eb))?;
        r.action = 3; // ExecCopySlot
        r.slot = dst.cast();
        r.source = slot.cast();
        pg_try(|eb| sift_f2as_slot_action(&mut r, eb))?;
        r.action = 0; // ExecClearTuple
        r.slot = slot.cast();
        pg_try(|eb| sift_f2as_slot_action(&mut r, eb))
    }
}
pub(crate) unsafe fn sift_r3_pg_drop_slot(slot: *mut HostSlot) -> Result<(), SiftError> {
    let mut r = expr::F2AsSlotDrop { slot: slot.cast() };
    pg_try(|eb| unsafe { sift_f2as_slot_drop(&mut r, eb) })
}
pub(crate) unsafe fn sift_r3_pg_sort_bound_fixed(e: *const c_void) -> Result<bool, SiftError> {
    let mut r = expr::F2AsImmutable {
        expression: crate::common::host_arg(e),
        ..Default::default()
    };
    pg_try(|eb| unsafe { sift_f2as_immutable(&mut r, eb) })?;
    Ok(r.immutable)
}
pub(crate) unsafe fn sift_r3_pg_sort_plan_limit_vals(
    root: *mut sift_abi::HostPlannerInfo,
    q: *const c_void,
    guess: i64,
) -> Result<(i64, i64), SiftError> {
    unsafe {
        let mut qr = expr::F2AsLimits {
            query: crate::common::host_arg(q),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_limits(&mut qr, eb))?;
        let mut er = expr::F2AsEstimate {
            root: root.cast(),
            expression: qr.limit.cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_estimate(&mut er, eb))?;
        let count = er.result;
        let offset = if !qr.offset.is_null() {
            er.expression = qr.offset.cast();
            pg_try(|eb| sift_f2as_estimate(&mut er, eb))?;
            er.result
        } else {
            ptr::null_mut()
        };
        let constant = |node: *mut c_void, default| -> Result<i64, SiftError> {
            if node.is_null() {
                return Ok(default);
            }
            let info = call_eb(|eb| expr::read_node_info(node.cast(), eb).1)?;
            Ok(if info.kind == 4 && !info.is_null {
                info.datum as i64
            } else {
                default
            })
        };
        Ok((constant(count.cast(), guess)?, constant(offset.cast(), 0)?))
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_exec_limit_vals(
    limit_expr: *mut c_void,
    offset_expr: *mut c_void,
    econtext: *mut sift_abi::PgExprContext,
) -> Result<Option<(i64, i64)>, SiftError> {
    unsafe {
        let mut ir = expr::F2AsInitExpr {
            expression: limit_expr.cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_init_expr(&mut ir, eb))?;
        let mut ev = expr::F2AsEvalExpr {
            use_context: true,
            state: ir.state.cast(),
            context: econtext.cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_eval_expr(&mut ev, eb))?;
        if ev.is_null {
            return Ok(None);
        }
        let n = ev.datum as i64;
        ir.expression = offset_expr.cast();
        pg_try(|eb| sift_f2as_init_expr(&mut ir, eb))?;
        ev.state = ir.state;
        pg_try(|eb| sift_f2as_eval_expr(&mut ev, eb))?;
        let off = if ev.is_null { 0 } else { ev.datum as i64 };
        Ok(Some((n, off)))
    }
}
pub(crate) unsafe fn sift_r3_pg_phase_open_stream() {
    unsafe { sift_f2as_pg_phase(10) };
}
pub(crate) unsafe fn sift_r3_pg_phase_open_streams() {
    unsafe { sift_f2as_pg_phase(11) };
}
pub(crate) unsafe fn sift_r3_pg_sort_cursor_step(
    cur: *mut c_void,
    pps: *const c_void,
    ncols: c_int,
    row_out: *mut CSiftCell,
) -> Result<Option<u64>, SiftError> {
    unsafe {
        let part_spec = &*pps.cast::<sift_pg_agg_exec::f2_proj::CSiftProjPartSpec>();
        let mut nr = expr::F2AsCursorNext {
            cursor: cur.cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_cursor_next(&mut nr, eb))?;
        if !nr.found {
            return Ok(None);
        }
        let rows = &*nr.rows.cast::<CSiftRowBuf>();
        let r = nr.count;
        for c in 0..ncols.max(0) as usize {
            let cell = &mut *row_out.add(c);
            *cell = sift_pg_base::zero::FromZeros::new_zeroed();
            cell.isnull = true;
        }
        for i in 0..part_spec.nlay.max(0) as usize {
            let lf = i32::from(part_spec.lay[i].leaf);
            let mut cr_ptr1: *mut c_void = row_out.add(lf as usize).cast();
            pg_try(|eb| {
                scan::sift_pg_f2scan_rowbuf_cell(
                    nr.rows.cast(),
                    (&raw mut cr_ptr1).cast(),
                    i as c_int,
                    r,
                    eb,
                )
            })?;
        }
        Ok(Some(*rows.tid.add(r as usize)))
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_cursor_close(cur: *mut c_void) -> Result<(), SiftError> {
    let mut r = expr::F2AsCursorClose { cursor: cur.cast() };
    pg_try(|eb| unsafe { sift_f2as_cursor_close(&mut r, eb) })
}
pub(crate) unsafe fn sift_r3_pg_sort_row_dead(
    d: *const c_void,
    tid: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let pd = &*d.cast::<PartDead>();
        let mut r = expr::F2AsRowDead {
            scan: pd.dv_dead.cast(),
            part: crate::common::host_arg(pd.pend),
            tid,
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_row_dead(&mut r, eb))?;
        Ok(r.dead)
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_call_vet(
    vet: crate::proj::sort_exec::SiftAggSortVetFn,
    vet_arg: *mut c_void,
    guard: *mut c_void,
    tid: u64,
    quals: bool,
) -> Result<bool, SiftError> {
    let mut r = expr::F2AsVet {
        callback: vet
            .map_or(ptr::null_mut(), |f| (f as *const ()).cast_mut())
            .cast(),
        context: vet_arg.cast(),
        row: guard.cast(),
        tid,
        recheck: quals,
        ..Default::default()
    };
    pg_try(|eb| unsafe { sift_f2as_vet(&mut r, eb) })?;
    Ok(r.accepted)
}
pub(crate) unsafe fn sift_r3_pg_sort_host_view(h_p: *const c_void, out: &mut CProjHostView) {
    let h = unsafe { &*h_p.cast::<CSiftAggProjHost>() };
    let has_pred = if !h.derived.is_null() {
        call_eb(|eb| unsafe { crate::leaf::pg_req::f2_rel_fields(h.derived.cast(), false, eb).1 })
            .is_ok_and(|f| !f.predicate.is_null())
    } else {
        false
    };
    unsafe {
        let store = &*h.store;
        *out = CProjHostView {
            derived: h.derived.cast(),
            derived_has_pred: has_pred,
            rel: h.rel,
            store: h.store,
            heap: h.heap,
            preds: h.preds.cast(),
            npreds: h.npreds,
            store_ncols: store.ncols,
            time_cols: store.spec.time_cols.map(|col| col as i16),
        };
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_ctx_alloc_open(
    h: *const c_void,
    q: *const sift_pg_agg_exec::f2_proj::CSiftAggProjQuery,
    ctx_out: &mut *mut c_void,
    cv_out: &mut CProjCtxView,
    ch_out: &mut sift_pg_agg_exec::f2_proj::CSiftAggProjChoice,
    src_out: &mut *const c_void,
    sv_out: &mut CProjSrcView,
) -> Result<bool, SiftError> {
    unsafe {
        let ctx_ptr = call_eb(|eb| f2_palloc_in(ptr::null_mut(), 152, true, eb))?;
        *ctx_out = ctx_ptr;
        let ctx = &mut *ctx_ptr.cast::<crate::proj::ctx_key::CSiftAggProjCtx>();
        if !crate::proj::ctx_key::sift_r3_rs_proj_ctx_open(ctx, h, true)? {
            return Ok(false);
        }
        let mut chr = expr::F2AsProjChoose {
            context: ctx_ptr.cast(),
            spec: crate::common::host_arg(q),
            choice: ptr::from_mut(ch_out).cast(),
        };
        pg_try(|eb| sift_f2as_proj_choose(&mut chr, eb))?;
        let plan = ctx.plan;
        *cv_out = CProjCtxView {
            cols: (&raw const ctx.cols).cast(),
            plan,
            manifest_version: (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>())
                .manifest_version,
            base_parts: ctx.base.part.cast(),
            nbase: ctx.base.n,
        };
        if ch_out.cand < 0 {
            return Ok(false);
        }
        let src_ptr = ctx.src.add(ch_out.cand as usize);
        let src = &*src_ptr;
        *src_out = src_ptr.cast();
        *sv_out = CProjSrcView {
            rel: src.rel,
            name: src.name.as_ptr(),
            spec: &raw const src.spec,
            parts: &raw const src.parts,
            serve: src.serve,
        };
        Ok(true)
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_served_gens(
    ctx: *const c_void,
    src: *const u8,
) -> Result<(*mut u64, c_int), SiftError> {
    let mut r = expr::F2AsServedGens {
        context: crate::common::host_arg(ctx),
        choice: crate::common::host_arg(src),
        ..Default::default()
    };
    pg_try(|eb| unsafe { sift_f2as_served_gens(&mut r, eb) })?;
    Ok((r.generations.cast(), r.count))
}
pub(crate) unsafe fn sift_r3_pg_sort_part_spec_new(
    store: *const sift_pg_table::types::CSiftF2Store,
    spec: *const sift_pg_agg_exec::f2_proj::CSiftProjSpec,
    cols: *const sift_pg_agg_exec::f2_proj::CSiftProjColumns,
) -> Result<(*mut c_void, c_int, u32), SiftError> {
    unsafe {
        let pps = call_eb(|eb| f2_palloc_in(ptr::null_mut(), 2536, false, eb))?;
        let mut r = expr::F2AsPartSpec {
            store: crate::common::host_arg(store),
            part: crate::common::host_arg(spec),
            spec: crate::common::host_arg(cols),
            columns: pps.cast(),
        };
        pg_try(|eb| sift_f2as_part_spec(&mut r, eb))?;
        let ps = &*pps.cast::<sift_pg_agg_exec::f2_proj::CSiftProjPartSpec>();
        Ok((pps, ps.nlay, ps.kinds[0]))
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_pps_fill_want(
    pps: *const c_void,
    leaves: &[c_int],
    want: *mut bool,
) {
    unsafe {
        let part_spec = &*pps.cast::<sift_pg_agg_exec::f2_proj::CSiftProjPartSpec>();
        for i in 0..part_spec.nlay.max(0) as usize {
            let lf = i32::from(part_spec.lay[i].leaf);
            if leaves.contains(&lf) {
                *want.add(i) = true;
            }
        }
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_part_dead_new(
    ctx: *const c_void,
    i: c_int,
    serve: u8,
    link: *const sift_pg_agg_exec::f2_proj::CSiftProjLink,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    unsafe {
        let proj_ctx = &*ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>();
        let d_ptr = call_eb(|eb| f2_palloc_in(ptr::null_mut(), size_of::<PartDead>(), true, eb))?
            .cast::<PartDead>();
        let d = &mut *d_ptr;
        let h = &*proj_ctx.h.cast::<CSiftAggProjHost>();
        let base = &proj_ctx.base;
        let seg = (*base.part_seg.add(i as usize)) as usize;
        let (px, part_i) = (*base.seg_pdel.add(seg), base.part.add(i as usize));
        let mver = (*proj_ctx
            .plan
            .cast::<sift_pg_table::types::CSiftPlanSnapshot>())
        .manifest_version;
        sift_vis_f2_begin(d.guard.as_mut_ptr().cast(), h.rel, mver);
        sift_vis_f2_desc(
            d.guard.as_mut_ptr().cast(),
            if !h.heap.is_null() {
                part_i.cast()
            } else {
                ptr::null()
            },
        );
        if serve == SPS_OVERLAY {
            d.pend = if sift_proj_part_meets_pend(part_i.cast(), px.cast()) {
                px
            } else {
                ptr::null()
            };
            if !sift_proj_dv_unchanged(part_i.cast(), link.cast()) {
                d.dv_dead = call_eb(|eb| {
                    crate::proj::host::sift_r3_pg_host_dv_dead(
                        proj_ctx.h.cast(),
                        (&raw const proj_ctx.base).cast(),
                        i,
                        eb,
                    )
                })?;
            }
        }
        Ok((d_ptr.cast(), d.guard.as_mut_ptr().cast()))
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_open_read(
    src: *const u8,
    proj_gen: u64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let part = crate::proj::ctx_key::sift_r3_rs_proj_part_of(src.cast(), proj_gen)?;
        let mut r = expr::F2AsReadOpen {
            store: (*src.cast::<crate::proj::ctx_key::CSiftAggProjSource>())
                .rel
                .cast(),
            part: crate::common::host_arg(part),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_read_open(&mut r, eb))?;
        Ok(r.reader.cast())
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_cursor_on_seek(
    read: *mut c_void,
    pps: *const c_void,
    spec: *const sift_pg_agg_exec::f2_proj::CSiftProjSpec,
    preds: *const sift_pg_agg_exec::f2_proj::CSiftProjPred,
    npreds: c_int,
    seek_cx: *mut HostMemCtx,
) -> Result<(*mut c_void, bool), SiftError> {
    unsafe {
        let mut cr = expr::F2AsCursorOpen {
            reader: read.cast(),
            spec: crate::common::host_arg(pps),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_cursor_open(&mut cr, eb))?;
        let cur = cr.cursor;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(seek_cx.cast());
        let seek_res = (|| -> Result<bool, SiftError> {
            let mut seek: ProjectionSeek = sift_pg_base::zero::FromZeros::new_zeroed();
            let ks_p = &raw mut seek.keys;
            let plan_p = &raw mut seek.plan;
            let mut spr = expr::F2AsSeekPrepare {
                length: npreds,
                spec: crate::common::host_arg(pps),
                relation: crate::common::host_arg(spec),
                predicates: crate::common::host_arg(preds),
                keys: ks_p.cast(),
                ..Default::default()
            };
            pg_try(|eb| sift_f2as_seek_prepare(&mut spr, eb))?;
            if spr.count <= 0 {
                return Ok(false);
            }
            let mut kbr = expr::F2AsBuildKeys {
                count: spr.count,
                plan: ks_p.cast(),
                predicates: spr.result.cast(),
                keys: plan_p.cast(),
            };
            pg_try(|eb| sift_f2as_build_keys(&mut kbr, eb))?;
            if seek.plan.state == SIFT_KEY_PLAN_FULL {
                return Ok(false);
            }
            let mut skr = expr::F2AsCursorSeek {
                cursor: cur.cast(),
                key: ks_p.cast(),
                position: plan_p.cast(),
                ..Default::default()
            };
            pg_try(|eb| sift_f2as_cursor_seek(&mut skr, eb))?;
            Ok(skr.found)
        })();
        drop(_old_mcxt);
        MemoryContextReset(seek_cx);
        match seek_res {
            Ok(seeked) => Ok((cur.cast(), seeked)),
            Err(e) => {
                if !cur.is_null() {
                    let _ = sift_r3_pg_sort_cursor_close(cur.cast());
                }
                Err(e)
            }
        }
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_scan_rest(
    h: *const c_void,
    plan: *const sift_abi::handles::Plan,
    skip: *const u64,
    nskip: c_int,
    leaves: *const c_int,
    nleaves: c_int,
    cb: unsafe extern "C" fn(*mut c_void, u64, *const CSiftCell),
    cb_arg: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(|eb| sift_f2as_scan_gate(eb))?;
        let mut ok = false;
        pg_try(|eb| {
            crate::proj::host_store::sift_r3_rs_agg_host_scan_rest(
                h,
                plan,
                skip,
                nskip,
                leaves,
                nleaves,
                crate::common::host_arg(cb as *const ()),
                cb_arg,
                &mut ok,
                eb,
            )
        })?;
        Ok(ok)
    }
}
