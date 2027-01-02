use crate::common::{MemoryContextReset, call_eb, closed};
use crate::consts::SIFT_KEY_PLAN_FULL;
use crate::leaf::pg_req::{
    expr, f2_palloc_in, scan, sift_f2as_build_keys, sift_f2as_cursor_close, sift_f2as_cursor_next,
    sift_f2as_cursor_open, sift_f2as_cursor_seek, sift_f2as_immutable, sift_f2as_part_spec, sift_f2as_pg_phase,
    sift_f2as_proj_choose, sift_f2as_read_open, sift_f2as_row_dead, sift_f2as_scan_gate, sift_f2as_seek_prepare,
    sift_f2as_served_gens,
};
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::proj::ctx_key::{CSiftAggProjCtx, CSiftAggProjSource};
use crate::proj::sort_exec::{CProjCtxView, CProjHostView, CProjSrcView};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{CSiftCell, CSiftProjPartSpec};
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
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_sort_bound_fixed(e: &sift_abi::PgNode) -> Result<bool, SiftError> => {
    let mut r = expr::F2AsImmutable { expression: crate::common::host_arg(ptr::from_ref(e)), ..Default::default() };
    pg_try(|eb| { sift_f2as_immutable(&mut r, eb) })?;
    Ok(r.immutable)
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_phase_open_stream() => {
    { sift_f2as_pg_phase(10) };
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_phase_open_streams() => {
    { sift_f2as_pg_phase(11) };
    };
}
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct SortReader(*mut c_void);
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct SortCursor(*mut c_void);
impl SortCursor {
    pub(crate) const NULL: Self = Self(ptr::null_mut());
    pub(crate) fn is_null(self) -> bool {
        self.0.is_null()
    }
    pub(crate) fn as_ptr(self) -> *mut c_void {
        self.0
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_sort_cursor_step(cur: SortCursor, part_spec: &CSiftProjPartSpec, row_out: &mut [CSiftCell],) -> Result<Option<u64>, SiftError> => {
    {
        let mut nr = expr::F2AsCursorNext { cursor: cur.0.cast(), ..Default::default() };
        pg_try(|eb| sift_f2as_cursor_next(&mut nr, eb))?;
        if !nr.found {
            return Ok(None);
        }
        let rows = &*nr.rows.cast::<CSiftRowBuf>();
        let r = nr.count;
        for cell in row_out.iter_mut() {
            *cell = sift_pg_base::zero::FromZeros::new_zeroed();
            cell.isnull = true;
        }
        for i in 0..part_spec.nlay.max(0) as usize {
            let lf = i32::from(part_spec.lay[i].leaf) as usize;
            let mut cr_ptr1: *mut c_void = ptr::from_mut(&mut row_out[lf]).cast();
            pg_try(|eb| {
                scan::sift_pg_f2scan_rowbuf_cell(nr.rows.cast(), (&raw mut cr_ptr1).cast(), i as c_int, r, eb)
            })?;
        }
        Ok(Some(*rows.tid.add(r as usize)))
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_sort_cursor_close(cur: SortCursor) -> Result<(), SiftError> => {
    let mut r = expr::F2AsCursorClose { cursor: cur.0.cast() };
    pg_try(|eb| { sift_f2as_cursor_close(&mut r, eb) })
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_sort_row_dead(pd: &PartDead, tid: u64) -> Result<bool, SiftError> => {
    {
        let mut r = expr::F2AsRowDead {
            scan: pd.dv_dead.cast(),
            part: crate::common::host_arg(pd.pend),
            tid,
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_row_dead(&mut r, eb))?;
        Ok(r.dead)
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_sort_host_view(h: &CSiftAggProjHost) -> Result<CProjHostView, SiftError> => {
    // SAFETY: the caller passes a complete host.
    {
        let store = &*h.store;
        let has_pred = !h.derived.is_null()
            && !call_eb(|eb| crate::leaf::pg_req::f2_rel_fields(h.derived.cast(), false, eb).1)?.predicate.is_null();
        Ok(CProjHostView {
            derived: h.derived.cast(),
            derived_has_pred: has_pred,
            rel: h.rel,
            store: h.store,
            heap: h.heap,
            preds: sift_pg_base::abi::counted::CountedArray::from_raw(h.preds.cast(), h.npreds.max(0) as usize)?,
            store_ncols: store.ncols,
            time_cols: store.spec.time_cols.map(|col| col as i16),
        })
    }
    };
}
type OpenedSource = (*mut CSiftAggProjCtx, CProjCtxView, *const CSiftAggProjSource, CProjSrcView);
pub(crate) fn sift_r3_pg_sort_ctx_alloc_open(
    host: &CSiftAggProjHost,
    query: &sift_pg_agg_exec::f2_proj::CSiftAggProjQuery,
) -> Result<Option<OpenedSource>, SiftError> {
    unsafe {
        let ctx_ptr = call_eb(|eb| f2_palloc_in(ptr::null_mut(), 152, true, eb))?.cast::<CSiftAggProjCtx>();
        let ctx = &mut *ctx_ptr;
        if !crate::proj::ctx_key::sift_r3_rs_proj_ctx_open(ctx, host, true)? {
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
        let source =
            ptr::from_ref(&sift_pg_base::guard::opt_slice(ctx.src, ctx.nsrc.max(0) as usize)[choice.cand as usize]);
        let src = &*source;
        let view = CProjSrcView {
            rel: src.rel,
            name: src.name.as_ptr(),
            spec: &raw const src.spec,
            parts: &raw const src.parts,
            serve: src.serve,
        };
        Ok(Some((ctx_ptr, context, source, view)))
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_sort_served_gens(ctx: &CSiftAggProjCtx, src: &CSiftAggProjSource,) -> Result<(*mut u64, c_int), SiftError> => {
    let mut r = expr::F2AsServedGens {
        context: crate::common::host_arg(ptr::from_ref(ctx)),
        choice: crate::common::host_arg(ptr::from_ref(src)),
        ..Default::default()
    };
    pg_try(|eb| { sift_f2as_served_gens(&mut r, eb) })?;
    Ok((r.generations.cast(), r.count))
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_sort_part_spec_new(store: &sift_pg_table::types::CSiftF2Store, spec: &sift_pg_agg_exec::f2_proj::CSiftProjSpec, cols: &sift_pg_agg_exec::f2_proj::CSiftProjColumns,) -> Result<(*mut CSiftProjPartSpec, c_int, u32), SiftError> => {
    {
        let pps = call_eb(|eb| f2_palloc_in(ptr::null_mut(), 2536, false, eb))?.cast::<CSiftProjPartSpec>();
        let mut r = expr::F2AsPartSpec {
            store: crate::common::host_arg(ptr::from_ref(store)),
            part: crate::common::host_arg(ptr::from_ref(spec)),
            spec: crate::common::host_arg(ptr::from_ref(cols)),
            columns: pps.cast(),
        };
        pg_try(|eb| sift_f2as_part_spec(&mut r, eb))?;
        let ps = &*pps;
        Ok((pps, ps.nlay, ps.kinds[0]))
    }
    };
}
pub(crate) fn sift_r3_pg_sort_pps_fill_want(part_spec: &CSiftProjPartSpec, leaves: &[c_int], want: &mut [bool]) {
    for (i, slot) in want.iter_mut().enumerate().take(part_spec.nlay.max(0) as usize) {
        let lf = i32::from(part_spec.lay[i].leaf);
        if leaves.contains(&lf) {
            *slot = true;
        }
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_sort_part_dead_new(proj_ctx: &CSiftAggProjCtx, i: c_int, serve: u8, link: Option<&sift_pg_agg_exec::f2_proj::CSiftProjLink>,) -> Result<(*mut PartDead, *mut CSiftVisF2Guard), SiftError> => {
    {
        let d_ptr = call_eb(|eb| f2_palloc_in(ptr::null_mut(), size_of::<PartDead>(), true, eb))?.cast::<PartDead>();
        let d = &mut *d_ptr;
        let h = &*proj_ctx.h;
        let base = &proj_ctx.base;
        let (nb, nseg) = (base.n.max(0) as usize, base.nseg.max(0) as usize);
        let seg = sift_pg_base::guard::opt_slice(base.part_seg, nb)[i as usize] as usize;
        let px = sift_pg_base::guard::opt_slice(base.seg_pdel, nseg)[seg];
        let part_i = ptr::from_ref(&sift_pg_base::guard::opt_slice(base.part, nb)[i as usize]);
        let mver = (*proj_ctx.plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).manifest_version;
        sift_vis_f2_begin(&mut d.guard, h.rel.as_ref(), mver);
        sift_vis_f2_desc(
            &mut d.guard,
            if !h.heap.is_null() { part_i.cast::<sift_f2_manifest::wire::SiftPartDesc>().as_ref() } else { None },
        );
        if serve == SPS_OVERLAY {
            d.pend = if sift_proj_part_meets_pend(&*part_i.cast(), (!px.is_null()).then(|| &*px.cast())) {
                px
            } else {
                ptr::null()
            };
            if !sift_proj_dv_unchanged(&*part_i.cast(), link.map(|l| &*ptr::from_ref(l).cast())) {
                d.dv_dead = crate::proj::host::sift_r3_pg_host_dv_dead(&*proj_ctx.h, &proj_ctx.base, i)?;
            }
        }
        Ok((d_ptr, &raw mut d.guard))
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_sort_open_read(src: &CSiftAggProjSource, proj_gen: u64) -> Result<SortReader, SiftError> => {
    {
        let part = crate::proj::ctx_key::sift_r3_rs_proj_part_of(src, proj_gen)?;
        let mut r =
            expr::F2AsReadOpen { store: src.rel.cast(), part: crate::common::host_arg(part), ..Default::default() };
        pg_try(|eb| sift_f2as_read_open(&mut r, eb))?;
        Ok(SortReader(r.reader.cast()))
    }
    };
}
pub(crate) fn sift_r3_pg_sort_cursor_on_seek(
    read: SortReader,
    pps: &CSiftProjPartSpec,
    spec: &sift_pg_agg_exec::f2_proj::CSiftProjSpec,
    preds: &[sift_pg_agg_exec::f2_proj::CSiftProjPred],
    seek_cx: Option<&HostMemCtx>,
) -> Result<(SortCursor, bool), SiftError> {
    unsafe {
        let mut cr = expr::F2AsCursorOpen {
            reader: read.0.cast(),
            spec: crate::common::host_arg(ptr::from_ref(pps)),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_cursor_open(&mut cr, eb))?;
        let cur = cr.cursor;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sift_pg_base::pg::mem::context_ptr(seek_cx).cast());
        let seek_res = (|| -> Result<bool, SiftError> {
            let mut seek: ProjectionSeek = sift_pg_base::zero::FromZeros::new_zeroed();
            let ks_p = &raw mut seek.keys;
            let plan_p = &raw mut seek.plan;
            let mut spr = expr::F2AsSeekPrepare {
                length: preds.len() as c_int,
                spec: crate::common::host_arg(ptr::from_ref(pps)),
                relation: crate::common::host_arg(ptr::from_ref(spec)),
                predicates: crate::common::host_arg(preds.as_ptr()),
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
        MemoryContextReset(sift_pg_base::pg::mem::context_ptr(seek_cx));
        match seek_res {
            Ok(seeked) => Ok((SortCursor(cur.cast()), seeked)),
            Err(e) if cur.is_null() => Err(e),
            Err(e) => closed(Err(e), sift_r3_pg_sort_cursor_close(SortCursor(cur.cast()))),
        }
    }
}
pub(crate) fn sift_r3_pg_sort_scan_rest(
    h: &CSiftAggProjHost,
    plan: Option<&sift_pg_table::types::CSiftPlanSnapshot>,
    skip: &[u64],
    leaves: &[c_int],
    nleaves: c_int,
    cb: unsafe extern "C" fn(*mut c_void, u64, *const CSiftCell),
    cb_arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(|eb| sift_f2as_scan_gate(eb))?;
    }
    super::host::f2as_excl_scan_rest(h, plan, skip, leaves, nleaves, cb, cb_arg)
}
