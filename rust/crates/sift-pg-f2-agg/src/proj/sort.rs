use crate::common::{MemoryContextReset, call_eb, closed};
use crate::consts::SIFT_KEY_PLAN_FULL;
use crate::leaf::pg_req::{
    expr, f2_palloc_in, scan, sift_f2as_build_keys, sift_f2as_cursor_close, sift_f2as_cursor_next,
    sift_f2as_cursor_open, sift_f2as_cursor_seek, sift_f2as_estimate, sift_f2as_immutable, sift_f2as_limits,
    sift_f2as_part_spec, sift_f2as_pg_phase, sift_f2as_proj_choose, sift_f2as_read_open, sift_f2as_row_dead,
    sift_f2as_scan_gate, sift_f2as_seek_prepare, sift_f2as_served_gens,
};
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::proj::sort_exec::{CProjCtxView, CProjHostView, CProjSrcView};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::manifest::core_ext_vis::{CSiftVisF2Guard, sift_vis_f2_begin};
use sift_pg_f2_storage::manifest::fm_entry::sift_vis_f2_desc;
use sift_pg_f2_storage::storage::abi::structs::CSiftRowBuf;
use sift_pg_f2_storage::storage::derived::core::{sift_proj_dv_unchanged, sift_proj_part_meets_pend};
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
    pub guard: CSiftVisF2Guard,
}
pub(crate) unsafe fn sift_r3_pg_sort_bound_fixed(e: *const c_void) -> Result<bool, SiftError> {
    let mut r = expr::F2AsImmutable { expression: crate::common::host_arg(e), ..Default::default() };
    pg_try(|eb| unsafe { sift_f2as_immutable(&mut r, eb) })?;
    Ok(r.immutable)
}
pub(crate) unsafe fn sift_r3_pg_sort_plan_limit_vals(
    root: *mut sift_abi::HostPlannerInfo,
    q: *const c_void,
    guess: i64,
) -> Result<(i64, i64), SiftError> {
    unsafe {
        let mut qr = expr::F2AsLimits { query: crate::common::host_arg(q), ..Default::default() };
        pg_try(|eb| sift_f2as_limits(&mut qr, eb))?;
        let mut er = expr::F2AsEstimate { root: root.cast(), expression: qr.limit.cast(), ..Default::default() };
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
            Ok(if info.kind == 4 && !info.is_null { info.datum as i64 } else { default })
        };
        Ok((constant(count.cast(), guess)?, constant(offset.cast(), 0)?))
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
        let mut nr = expr::F2AsCursorNext { cursor: cur.cast(), ..Default::default() };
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
                scan::sift_pg_f2scan_rowbuf_cell(nr.rows.cast(), (&raw mut cr_ptr1).cast(), i as c_int, r, eb)
            })?;
        }
        Ok(Some(*rows.tid.add(r as usize)))
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_cursor_close(cur: *mut c_void) -> Result<(), SiftError> {
    let mut r = expr::F2AsCursorClose { cursor: cur.cast() };
    pg_try(|eb| unsafe { sift_f2as_cursor_close(&mut r, eb) })
}
pub(crate) unsafe fn sift_r3_pg_sort_row_dead(d: *const c_void, tid: u64) -> Result<bool, SiftError> {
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
pub(crate) unsafe fn sift_r3_pg_sort_host_view(host: *const CSiftAggProjHost) -> Result<CProjHostView, SiftError> {
    // SAFETY: the caller passes a complete host.
    let (h, store) = unsafe { (&*host, &*(*host).store) };
    let has_pred = !h.derived.is_null()
        && !call_eb(|eb| unsafe { crate::leaf::pg_req::f2_rel_fields(h.derived.cast(), false, eb).1 })?
            .predicate
            .is_null();
    Ok(CProjHostView {
        derived: h.derived.cast(),
        derived_has_pred: has_pred,
        rel: h.rel,
        store: h.store,
        heap: h.heap,
        preds: h.preds.cast(),
        npreds: h.npreds,
        store_ncols: store.ncols,
        time_cols: store.spec.time_cols.map(|col| col as i16),
    })
}
type OpenedSource = (*mut c_void, CProjCtxView, *const c_void, CProjSrcView);
pub(crate) unsafe fn sift_r3_pg_sort_ctx_alloc_open(
    host: *const CSiftAggProjHost,
    query: &sift_pg_agg_exec::f2_proj::CSiftAggProjQuery,
) -> Result<Option<OpenedSource>, SiftError> {
    unsafe {
        let ctx_ptr = call_eb(|eb| f2_palloc_in(ptr::null_mut(), 152, true, eb))?;
        let ctx = &mut *ctx_ptr.cast::<crate::proj::ctx_key::CSiftAggProjCtx>();
        if !crate::proj::ctx_key::sift_r3_rs_proj_ctx_open(ctx, host.cast(), true)? {
            return Ok(None);
        }
        let mut choice = sift_pg_agg_exec::f2_proj::CSiftAggProjChoice::default();
        let mut chr = expr::F2AsProjChoose {
            context: ctx_ptr.cast(),
            spec: crate::common::host_arg(ptr::from_ref(query)),
            choice: ptr::from_mut(&mut choice).cast(),
        };
        pg_try(|eb| sift_f2as_proj_choose(&mut chr, eb))?;
        if choice.cand < 0 {
            return Ok(None);
        }
        let plan = ctx.plan;
        let context = CProjCtxView {
            cols: (&raw const ctx.cols).cast(),
            plan,
            manifest_version: (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).manifest_version,
            base_parts: ctx.base.part.cast(),
            nbase: ctx.base.n,
        };
        let source = ctx.src.add(choice.cand as usize);
        let src = &*source;
        let view = CProjSrcView {
            rel: src.rel,
            name: src.name.as_ptr(),
            spec: &raw const src.spec,
            parts: &raw const src.parts,
            serve: src.serve,
        };
        Ok(Some((ctx_ptr, context, source.cast(), view)))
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
pub(crate) unsafe fn sift_r3_pg_sort_pps_fill_want(pps: *const c_void, leaves: &[c_int], want: *mut bool) {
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
) -> Result<(*mut c_void, *mut CSiftVisF2Guard), SiftError> {
    unsafe {
        let proj_ctx = &*ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>();
        let d_ptr = call_eb(|eb| f2_palloc_in(ptr::null_mut(), size_of::<PartDead>(), true, eb))?.cast::<PartDead>();
        let d = &mut *d_ptr;
        let h = &*proj_ctx.h.cast::<CSiftAggProjHost>();
        let base = &proj_ctx.base;
        let seg = (*base.part_seg.add(i as usize)) as usize;
        let (px, part_i) = (*base.seg_pdel.add(seg), base.part.add(i as usize));
        let mver = (*proj_ctx.plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).manifest_version;
        sift_vis_f2_begin(&raw mut d.guard, h.rel, mver);
        sift_vis_f2_desc(&raw mut d.guard, if !h.heap.is_null() { part_i.cast() } else { ptr::null() });
        if serve == SPS_OVERLAY {
            d.pend = if sift_proj_part_meets_pend(part_i.cast(), px.cast()) { px } else { ptr::null() };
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
        Ok((d_ptr.cast(), &raw mut d.guard))
    }
}
pub(crate) unsafe fn sift_r3_pg_sort_open_read(src: *const u8, proj_gen: u64) -> Result<*mut c_void, SiftError> {
    unsafe {
        let part = crate::proj::ctx_key::sift_r3_rs_proj_part_of(src.cast(), proj_gen)?;
        let mut r = expr::F2AsReadOpen {
            store: (*src.cast::<crate::proj::ctx_key::CSiftAggProjSource>()).rel.cast(),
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
        let mut cr =
            expr::F2AsCursorOpen { reader: read.cast(), spec: crate::common::host_arg(pps), ..Default::default() };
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
            Err(e) if cur.is_null() => Err(e),
            Err(e) => closed(Err(e), sift_r3_pg_sort_cursor_close(cur.cast())),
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
