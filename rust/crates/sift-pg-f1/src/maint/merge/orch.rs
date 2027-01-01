use crate::abi::F1SchemaView;
use crate::abi::bm::{SIFT_CPOINT_BUILD_ROWS, SIFT_SCOPE_JOURNALS, SiftConnStampC};
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::SIFT_SEG_DIRTY;
use crate::col::pg_prim::{sift_cpg_mcxt_create, sift_cpg_mem_assert, sift_cpg_store_new_gen};
use crate::common::host_out;
use crate::conn::pg::dispatch::StaleParents;

use crate::consts::{SIFT_COL_CUT_MAX, SIFT_SEG_UNIT, SIFT_SEG_VERS, SIFT_SLICE_SLACK_PCT};
use crate::core::SiftColBatchC;
use crate::core::batch::sift_cbatch_create;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::core::rows::{RowBatch, Scoped};
use crate::leaf::helpers::create_context;
use crate::leaf::pg;
use crate::maint::maintenance_hooks::segment_bound;
use crate::maint::merge::exec::roll_write_segments;
use crate::maint::merge::hooks::seg_spans_rs;
use crate::maint::merge::{sift_rs_col_view_key_overlap, sift_rs_col_view_overlays};
use crate::maint::orch::sift_rs_maint_view_match_parts;
use crate::maint::pick_orch::{RewriteViewC, RollStepC, sift_rs_maint_seg_key_range};
use crate::maint::{
    MAINT_PART_KB, maint_after_build, sift_rs_maint_is_partition, sift_rs_maint_part_count, sift_rs_maint_part_kb_for,
};
use crate::order::sift_rs_colk_write;
use crate::order::sort::MergeSorter;
use crate::pagg::build::sift_cpagg_spec_keep;
use crate::pagg::types::SiftCPaggSpecC;
use crate::pg::mcxt::host_mcxt_reset;
use crate::root::verify_orch::SiftDirPartC;
use crate::scope::fill::ScopeFillState;
use crate::scope::fill::sift_scope_cut;
use crate::scope::fill_expand::{SiftRsScopeFillExpandArgs, sift_rs_scope_fill_expand};
use crate::seg::core::cseg_open_impl;
use crate::seg::core_exports::live_rows;
use crate::seg::maint::decode_unit;
use crate::seg::segment::Segment;
use crate::seg::zone_prune::kinds_exact;
use crate::seg::{SiftColSegmentC, with_open_seg};
use crate::seg_write::begin::sift_rs_colw_begin;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{ColSegWriter, sift_colw_held, sift_colw_rows, sift_colw_set_index_rows};
use crate::seg_write::{sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use crate::table::col::api::SiftColSchema;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_SEG_IMMUTABLE};
use sift_abi::handles::SiftScopeStale;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_clear, sift_bound_pack};
const SCOPE_RUN_SLICE: u32 = 1024;
pub unsafe fn sift_rs_maint_set_unordered(
    sp: &mut SiftCPaggSpecC,
    sc: &SiftColSchema,
    overlay_rows: u64,
    index_rows: u64,
) {
    unsafe {
        let mut cap = u64::MAX;
        for (c, col) in sc.cols().iter().enumerate() {
            if sp.gorder[c] {
                cap = cap.min(crate::leaf::scan_visibility::cgord_free_cap(col.store != SIFT_COLS_INT));
            }
        }
        sp.unordered = sp.lean && sp.gorderauto && overlay_rows.saturating_mul(10) <= index_rows && overlay_rows <= cap;
    }
}
pub fn sift_rs_maint_use_partitions(segs: &[SiftSegEntry], vac_cap: u64, vac_limit_mb: c_int, maint_mem_bytes: usize) {
    let bytes: u64 = segs.iter().filter(|e| e.kind == SIFT_SEG_IMMUTABLE).map(|e| e.bytes).sum();
    MAINT_PART_KB.store(sift_rs_maint_part_kb_for(bytes, vac_cap, vac_limit_mb, maint_mem_bytes), Ordering::Relaxed);
}
pub(crate) fn maint_out_full(
    w: &mut ColSegWriter,
    budget: usize,
    held: usize,
    done: u64,
    live: u64,
    open: bool,
) -> bool {
    let (r, w_held) = (sift_colw_rows(w), unsafe { sift_colw_held(w) as u64 });
    if r >= SIFT_CPOINT_BUILD_ROWS {
        return true;
    }
    let target = budget.saturating_sub(held.min(budget / 2)) as u64;
    let near = crate::core::order_bound::sift_colk_cut_near(w_held, target, SIFT_SLICE_SLACK_PCT, open);
    near && (live as i64 - (done + r) as i64) * 100 > (r as i64) * i64::from(SIFT_SLICE_SLACK_PCT)
}
#[inline]
fn is_ov(e: &SiftSegEntry) -> bool {
    e.kind == SIFT_SEG_IMMUTABLE && (e.flags & (SIFT_SEG_SCOPE | SIFT_SEG_UNIT)) == 0 && !sift_rs_maint_is_partition(e)
}
pub(crate) unsafe fn sift_rs_maint_pick_ov_runs(
    ents: *const SiftSegEntry,
    m: c_int,
    fanin: c_int,
    merge_entries_limit: c_int,
    pol: *const c_void,
    same_tier_cb: unsafe fn(*const c_void, *const SiftSegEntry, c_int) -> bool,
    sel: *mut SiftSegEntry,
) -> c_int {
    unsafe {
        let (m_u, fi) = (m.max(0) as usize, fanin.max(1) as usize);
        let ents_sl = opt_slice(ents, m_u);
        let nover = ents_sl.iter().filter(|e| is_ov(e)).count();
        let (mut longest, mut lat, mut s) = (0usize, 0usize, 0usize);
        loop {
            if s >= m_u {
                break;
            }
            let end = s + ents_sl[s..].iter().take_while(|e| is_ov(e)).count();
            if end - s > longest {
                (longest, lat) = (end - s, s);
            }
            for i in s..=end.saturating_sub(fi) {
                if i + fi > end {
                    break;
                }
                let base_ptr = ents_sl[i..].as_ptr();
                if same_tier_cb(pol, base_ptr, fi as i32) {
                    let kk = fi
                        + (fi..(2 * fi).min(end - i))
                            .take_while(|&k| same_tier_cb(pol, base_ptr, (k + 1) as i32))
                            .count();
                    sift_pg_base::guard::copy_opt(base_ptr, sel, kk);
                    return kk as i32;
                }
            }
            s = end + 1;
        }
        if longest >= 2 && (nover as i32) > merge_entries_limit {
            let n = longest.min(fi);
            sift_pg_base::guard::copy_opt(ents_sl[lat..].as_ptr(), sel, n);
            return n as i32;
        }
        0
    }
}
pub(crate) unsafe fn sift_rs_maint_force_min_ok(
    index: &HostRel,
    sel: &[SiftSegEntry],
    n: c_int,
    cut: u64,
    kc: bool,
    mostly_dead_cb: unsafe fn(*mut c_void, *const SiftSegEntry) -> bool,
) -> bool {
    let index = index.as_ptr();
    unsafe {
        if cut == 0 || n <= 0 {
            return false;
        }
        let (mut bytes, mut rows) = (0u64, 0u64);
        for e in sel {
            if e.bytes < cut / 2
                || e.bytes > (cut / 2) * 3
                || (e.flags & (SIFT_SEG_DIRTY | SIFT_SEG_VERS)) != 0
                || mostly_dead_cb(index.cast(), e)
            {
                return false;
            }
            bytes += e.bytes;
            rows += e.ndocs;
        }
        let need = sift_rs_maint_part_count(bytes, cut, kc).max(rows.div_ceil(SIFT_CPOINT_BUILD_ROWS));
        (n as u64) <= need
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_switch_bounds(
    index: &HostRel,
    mcxt: &HostMemCtx,
    out: *const SiftSegEntry,
    pf: c_int,
    pn: c_int,
    lo0: *const SiftBound,
    known: *const [u8; SIFT_BOUND_BYTES],
    lo_out: *mut [u8; SIFT_BOUND_BYTES],
) -> Result<(), SiftError> {
    unsafe {
        if pn <= 0 {
            return Ok(());
        }
        let (pn_u, pf_u) = (pn as usize, pf as usize);
        let lo_sl = opt_slice_mut(lo_out, pn_u);
        let mut em: SiftBound = FromZeros::new_zeroed();
        sift_bound_clear(&raw mut em);
        sift_bound_pack(if lo0.is_null() { &raw const em } else { lo0 }, lo_sl[0].as_mut_ptr());
        let kn_sl = if known.is_null() { &[] } else { opt_slice(known.add(pf_u), pn_u) };
        let out_sl = opt_slice(out.add(pf_u), pn_u);
        for j in 1..pn_u {
            if !kn_sl.is_empty() {
                lo_sl[j] = kn_sl[j];
                continue;
            }
            let ent = &out_sl[j];
            let bound =
                with_open_seg(Some(index), ent, mcxt, |seg| segment_bound(seg.as_ptr(), false))?.ok_or_else(|| {
                    SiftError::corrupt_index(format!(
                        "Segment {} is a partition of the key and holds no row.",
                        ent.seg_gen
                    ))
                })?;
            sift_bound_pack(&raw const bound, lo_sl[j].as_mut_ptr());
        }
        Ok(())
    }
}
pub(crate) fn maint_roll_merge(
    index: &HostRel,
    sel: &[SiftSegEntry],
    rs: &RollStepC,
    out: &mut [SiftSegEntry],
) -> Result<(c_int, c_int, c_int), SiftError> {
    let nu = sel.len();
    let bounded = unsafe { opt_slice(rs.bounded, nu) };
    let over: Vec<SiftSegEntry> = bounded.iter().zip(sel).filter_map(|(&b, &e)| b.then_some(e)).collect();
    let every = vec![true; nu.max(1)];
    let (mut nout, mut rest) = (0usize, rs.win);
    if rs.win.has_lo && !over.is_empty() {
        rest.has_lo = false;
        rest.has_hi = true;
        rest.hi = rs.win.lo;
        rest.bounded = every.as_ptr();
        nout += roll_write_segments(index, &over, &rest, 0, 1, &mut out[nout..])? as usize;
    }
    let nlow = nout as c_int;
    let nwin = roll_write_segments(index, sel, &rs.win, rs.bytes, rs.parts.max(1), &mut out[nout..])?;
    nout += nwin as usize;
    if rs.win.has_hi && !over.is_empty() {
        let nhigh = rs.nhigh.max(0) as usize;
        for g in 0..=nhigh {
            rest = rs.win;
            rest.has_lo = true;
            rest.lo = if g == 0 { rs.win.hi } else { rs.high[g - 1] };
            rest.has_hi = g < nhigh;
            if rest.has_hi {
                rest.hi = rs.high[g];
            }
            rest.bounded = every.as_ptr();
            nout += roll_write_segments(index, &over, &rest, 0, 1, &mut out[nout..])? as usize;
        }
    }
    Ok((nout as c_int, nlow, nwin))
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_view_open_segs(
    index: &HostRel,
    cx: &HostMemCtx,
    segs: &[SiftSegEntry],
    v: *mut RewriteViewC,
    units: *mut u32,
    key_cut: bool,
    cut_leaf: c_int,
    conn: Option<&StaleParents>,
    scope: *mut SiftScopeStale,
    entries: *const SiftSegEntry,
    parts: *const SiftDirPartC,
    nrec: c_int,
) -> Result<(), SiftError> {
    let index = index.as_ptr();
    unsafe {
        let vr = &mut *v;
        let imm_cap = vr.n as usize + segs.iter().filter(|e| e.kind == SIFT_SEG_IMMUTABLE).count();
        let (imm_sl, seg_sl, span_sl, units_sl, over_sl, stale_sl) = (
            opt_slice_mut(vr.imm, imm_cap),
            opt_slice_mut(vr.seg, imm_cap),
            opt_slice_mut(vr.span, imm_cap),
            opt_slice_mut(units, imm_cap),
            opt_slice_mut(vr.over, imm_cap),
            opt_slice_mut(vr.stale, imm_cap),
        );
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let k = vr.n as usize;
            imm_sl[k] = *e;
            let sp = cseg_open_impl(index, &imm_sl[k], cx)?;
            seg_sl[k] = sp;
            seg_spans_rs(sp, &mut span_sl[k])?;
            units_sl[k] = (*sp).nsb;
            over_sl[k] = !sift_rs_maint_is_partition(&imm_sl[k]);
            let conn_stale = conn.map_or(Ok(false), |conn| conn.outdate(&*sp))?;
            vr.conn_stale |= conn_stale;
            stale_sl[k] =
                conn_stale || (!scope.is_null() && pg::run(|eb| pg::raw::scope_stale(scope, sp.cast(), eb))? != 0);
            vr.n += 1;
        }
        sift_rs_col_view_overlays(vr.imm, units, vr.span, vr.n, vr.over);
        if MAINT_PART_KB.load(Ordering::Relaxed) > 0 && key_cut {
            let mut bad_lin = 0u64;
            if !sift_rs_maint_view_match_parts(vr, entries, opt_slice(parts, nrec.max(0) as usize), &mut bad_lin) {
                return Err(SiftError::corrupt_index(format!(
                    "The lower bound of the partition {bad_lin} is no bound."
                )));
            }
            let vn = vr.n as usize;
            let (segs_sl, klo_sl, khi_sl) =
                (opt_slice(vr.seg, vn), opt_slice_mut(vr.klo, vn), opt_slice_mut(vr.khi, vn));
            for i in 0..vn {
                sift_rs_maint_seg_key_range(segs_sl[i], cut_leaf, &mut klo_sl[i], &mut khi_sl[i])?;
            }
            vr.nkover += sift_rs_col_view_key_overlap(
                vr.imm,
                vr.klo,
                vr.khi,
                vr.n,
                maint_after_build.load(Ordering::Relaxed),
                vr.over,
                vr.kover,
            );
        }
        Ok(())
    }
}
pub(crate) struct MergeOpenInputsSpec<'a> {
    pub(crate) index: &'a HostRel,
    pub(crate) from: Option<&'a HostRel>,
    pub(crate) nfrom: c_int,
    pub(crate) icx: &'a HostMemCtx,
    pub(crate) cx: &'a HostMemCtx,
    pub(crate) mb: usize,
    pub(crate) schema: &'a SiftColSchema,
    pub(crate) in_ents: &'a [SiftSegEntry],
}
pub(crate) fn maint_merge_open_inputs(
    spec: &MergeOpenInputsSpec<'_>,
    seg_out: &mut [*mut SiftColSegmentC],
    same_leaves_cb: unsafe extern "C" fn(*const SiftColSchema, *const SiftColSchema, *mut c_void) -> bool,
    stamp_older_cb: unsafe fn(SiftConnStampC, SiftConnStampC) -> SiftConnStampC,
    carry_sl: &mut [[SiftConnStampC; SIFT_SCOPE_JOURNALS]],
) -> Result<(bool, u64, u64, u64), SiftError> {
    unsafe {
        let (mut exact, mut lb, mut lu, mut lr) = (true, 0u64, 0u64, 0u64);
        for (i, ent) in spec.in_ents.iter().enumerate() {
            let in_cx = create_context(spec.icx.as_ptr(), c"sift_col merge input", false)?;
            let src_rel = spec.from.filter(|_| (i as i32) < spec.nfrom).unwrap_or(spec.index);
            let sp = cseg_open_impl(src_rel.as_ptr(), ent, sift_pg_base::pg::context(in_cx))?;
            seg_out[i] = sp;
            if !same_leaves_cb((&*sp).schema, spec.schema, spec.index.as_ptr().cast()) {
                return Err(SiftError::corrupt_index(format!(
                    "Segment {} was written for another column layout.",
                    ent.seg_gen
                )));
            }
            let handle = Segment::from_raw(sp);
            exact &= kinds_exact(handle)?;
            let lrows = live_rows(handle)?;
            let lv = if ent.ndocs > 0 { (lrows as f64) / (ent.ndocs as f64) } else { 0.0 };
            let sp_ref = &*sp;
            let uu: u64 = opt_slice(sp_ref.sbdir, sp_ref.nsb as usize).iter().map(|d| u64::from(d.len)).sum();
            lb += ((ent.bytes as f64) * lv) as u64;
            lu += ((uu as f64) * lv) as u64;
            lr += lrows;
            host_result!(sift_cpg_mem_assert(c"col_merge".as_ptr(), spec.cx.as_ptr(), spec.mb))?;
            for (k, carry_row) in carry_sl.iter_mut().enumerate() {
                for (j, dst) in carry_row.iter_mut().enumerate() {
                    let s_st = sp_ref.scope[k][j];
                    *dst = if i == 0 { s_st } else { stamp_older_cb(*dst, s_st) };
                }
            }
        }
        Ok((exact, lb, lu, lr))
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn begin_colw_gen(
    wt: *mut c_void,
    seg_gen: u64,
    schema: *const SiftColSchema,
    policy: *const c_void,
    fmt: c_int,
    cx: &HostMemCtx,
    budget: usize,
    fill: *mut c_void,
) -> Result<*mut ColSegWriter, SiftError> {
    unsafe {
        let mut w = ptr::null_mut();
        sift_rs_colw_begin(wt, seg_gen, schema, policy.cast(), fmt, cx, budget, &mut w)?;
        if !fill.is_null() {
            sift_rs_colw_set_fill(w, fill.cast())?;
        }
        Ok(w)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn begin_colw_with_fill(
    index: &HostRel,
    wt: *mut c_void,
    schema: *const SiftColSchema,
    policy: *const c_void,
    fmt: c_int,
    cx: &HostMemCtx,
    budget: usize,
    fill: *mut c_void,
) -> Result<*mut ColSegWriter, SiftError> {
    let seg_gen = host_out(0u64, |output, err| unsafe { sift_cpg_store_new_gen(index.as_ptr(), output, err) })?;
    begin_colw_gen(wt, seg_gen, schema, policy, fmt, cx, budget, fill)
}
pub(crate) struct ScopeRunWriteSpec<'a> {
    pub(crate) index: &'a HostRel,
    pub(crate) r: *const c_void,
    pub(crate) schema: &'a SiftColSchema,
    pub(crate) policy: *const c_void,
    pub(crate) pagg_base: &'a SiftCPaggSpecC,
    pub(crate) scope_cols: &'a [*const bool],
    pub(crate) cx: &'a HostMemCtx,
    pub(crate) wt: *mut c_void,
    pub(crate) fill: *mut c_void,
    pub(crate) idx_rows: u64,
    pub(crate) fmt: c_int,
    pub(crate) aim: u32,
    pub(crate) budget: usize,
}
pub(crate) fn maint_scope_run_write(
    spec: &ScopeRunWriteSpec<'_>,
    rep: &mut [*mut SiftColBatchC],
    out_ptr: *mut SiftSegEntry,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut n = 0i32;
        let step = {
            let _old_mcxt = PgMcxtGuard::switch(spec.cx.as_ptr());
            (|| -> Result<(), SiftError> {
                let n_nonempty = rep.iter().filter(|&&rb| (&*rb).nrows != 0).count();
                let out_sl = opt_slice_mut(out_ptr, n_nonempty);
                for (s, &rb) in rep.iter().enumerate() {
                    if (&*rb).nrows == 0 {
                        continue;
                    }
                    let mut pagg = *spec.pagg_base;
                    let mut cut = [0i32; SIFT_COL_CUT_MAX];
                    let nc = sift_scope_cut(spec.r, s as i32, cut.as_mut_ptr());
                    pagg.lean = true;
                    sift_cpagg_spec_keep(&mut pagg, Some(F1SchemaView::from_ref(spec.schema)), spec.scope_cols[s]);
                    let w = begin_colw_with_fill(
                        spec.index,
                        spec.wt,
                        spec.schema,
                        spec.policy,
                        spec.fmt,
                        sift_pg_base::pg::context(spec.cx.as_ptr()),
                        spec.budget,
                        spec.fill,
                    )?;
                    sift_colw_set_index_rows(w, spec.idx_rows);
                    sift_rs_colw_set_preagg(w, &pagg)?;
                    sift_rs_colw_set_keyed(w, spec.aim, cut.as_ptr(), nc)?;
                    let (mut wr, arr) = (0i32, [rb]);
                    sift_rs_colk_write(
                        w,
                        arr.as_ptr(),
                        1,
                        spec.schema,
                        cut.as_ptr(),
                        nc,
                        sift_colk_unit_rows(spec.aim),
                        spec.cx,
                        0,
                        &mut wr,
                    )?;
                    let dst = &mut out_sl[n as usize];
                    sift_rs_colw_finish(w, dst)?;
                    dst.flags |= SIFT_SEG_SCOPE;
                    dst.pad = s as u32;
                    n += 1;
                }
                Ok(())
            })()
        };
        step?;
        host_mcxt_reset(spec.cx.as_ptr())?;
        for slot in rep {
            let b = sift_cbatch_create(spec.cx.as_ptr(), spec.schema);
            (*b).keyed = true;
            (*b).unsorted = true;
            *slot = b;
        }
        Ok(n)
    }
}
pub(crate) struct ScopeRefillPassSpec<'a> {
    pub(crate) index: &'a HostRel,
    pub(crate) cx: &'a HostMemCtx,
    pub(crate) ucx: &'a HostMemCtx,
    pub(crate) slice_cx: &'a HostMemCtx,
    pub(crate) schema: &'a SiftColSchema,
    pub(crate) ents: &'a [SiftSegEntry],
    pub(crate) sf: *mut c_void,
    pub(crate) fk_leaves: &'a [c_int],
    pub(crate) scope_leaf: &'a [c_int],
    pub(crate) scope_cols: &'a [*const bool],
    pub(crate) is_sample: bool,
    pub(crate) budget: usize,
}
pub(crate) fn maint_scope_refill_pass(
    spec: &ScopeRefillPassSpec<'_>,
    sorters: &mut [MergeSorter<'_>],
    members_cb: unsafe fn(*mut c_void, c_int, *const SiftColBatchC, *mut *const i64, *mut SiftErrBuf) -> SiftStatus,
    peak_cb: Option<unsafe fn()>,
    sample_next_cb: fn(u64, u32) -> u64,
    counts: &mut [u64],
) -> Result<u64, SiftError> {
    unsafe {
        let (mut row_buf, mut key_buf, mut cap, mut sampled) = (ptr::null_mut(), ptr::null_mut(), 0u32, 0u64);
        let (ns, ne) = (spec.fk_leaves.len(), spec.ents.len());
        let ncols = spec.schema.ncols();
        let mut members = vec![ptr::null::<i64>(); ns.max(1)];
        for (i, ent) in spec.ents.iter().enumerate() {
            let take = if spec.is_sample {
                ((24i64 * (i as i64 + 1) / (ne as i64)) - (24i64 * (i as i64) / (ne as i64))) as usize
            } else {
                0
            };
            if spec.is_sample && take == 0 {
                continue;
            }
            let (seg_cx, seg_cx_guard) = if spec.is_sample {
                (spec.cx.as_ptr(), None)
            } else {
                let mut p = ptr::null_mut();
                host_result!(sift_cpg_mcxt_create(
                    spec.cx.as_ptr(),
                    c"sift_col scope refill input".as_ptr(),
                    false,
                    &mut p
                ))?;
                (p, PgMemCtx::from_owned(p))
            };
            let pass_res = with_open_seg(
                spec.index.as_ptr().cast::<sift_abi::HostRel>().as_ref(),
                ent,
                sift_pg_base::pg::context(seg_cx),
                |seg| {
                    let nsb = seg.nsb;
                    let mut last = u32::MAX;
                    let iters = if spec.is_sample { take } else { nsb as usize };
                    for j in 0..iters {
                        if spec.is_sample && nsb == 0 {
                            break;
                        }
                        let u = if spec.is_sample {
                            ((2 * j as u64 + 1) * u64::from(nsb) / (2 * take as u64)) as u32
                        } else {
                            j as u32
                        };
                        if spec.is_sample && u == last {
                            continue;
                        }
                        last = u;
                        host_mcxt_reset(spec.ucx.as_ptr())?;
                        let b = sift_cbatch_create(spec.ucx.as_ptr(), spec.schema);
                        {
                            let _mcxt = PgMcxtGuard::switch(spec.ucx.as_ptr());
                            decode_unit(seg, u, b, None, (ptr::null(), ptr::null_mut()))?;
                        }
                        for (s, mem_slot) in members.iter_mut().enumerate().take(ns) {
                            host_result!(members_cb(spec.sf, s as i32, b, mem_slot))?;
                        }
                        if !spec.is_sample {
                            host_result!(sift_cpg_mem_assert(
                                c"col_scope_refill".as_ptr(),
                                spec.cx.as_ptr(),
                                spec.budget
                            ))?;
                        }
                        let br = &*b;
                        let nrows = br.nrows;
                        let bcols = opt_slice(br.col, ncols);
                        let st = (nrows / 256).max(1);
                        for fr in (0..nrows).step_by(SCOPE_RUN_SLICE as usize) {
                            let chunk = (fr + SCOPE_RUN_SLICE).min(nrows) - fr;
                            for s in 0..ns {
                                let fk = &bcols[spec.fk_leaves[s] as usize];
                                let nulls_p =
                                    if fk.nulls.is_null() { ptr::null() } else { fk.nulls.add((fr / 64) as usize) };
                                let mut nn = 0u32;
                                {
                                    let _o2 = PgMcxtGuard::switch(spec.slice_cx.as_ptr());
                                    sift_rs_scope_fill_expand(SiftRsScopeFillExpandArgs {
                                        st: ScopeFillState::borrow_mut(&mut *spec.sf.cast()),
                                        scope: s as i32,
                                        fk: members[s].add(fr as usize),
                                        nulls: nulls_p,
                                        nrows: chunk,
                                        row_out: &mut row_buf,
                                        key_out: &mut key_buf,
                                        cap_io: &mut cap,
                                        out_n: &mut nn,
                                    })?;
                                }
                                let (sorter, batch) = (&mut sorters[s], RowBatch::of(&*b));
                                let (leaf, kept) = (spec.scope_leaf[s] as usize, opt_slice(spec.scope_cols[s], ncols));
                                let rows_sl = opt_slice(row_buf, nn as usize);
                                let keys_sl = opt_slice(key_buf, nn as usize);
                                if spec.is_sample {
                                    let mut e = 0u32;
                                    loop {
                                        if e >= nn {
                                            break;
                                        }
                                        let (row, key) = (fr + rows_sl[e as usize], keys_sl[e as usize]);
                                        sorter.sample(batch, row, Some(&Scoped { leaf, key, kept }))?;
                                        e = sample_next_cb(u64::from(e), st) as u32;
                                    }
                                } else {
                                    for (&row, &key) in rows_sl.iter().zip(keys_sl) {
                                        sorter.put(batch, fr + row, Some(&Scoped { leaf, key, kept }))?;
                                    }
                                }
                                counts[s] += u64::from(nn);
                            }
                            if !spec.is_sample
                                && let Some(cb) = peak_cb
                            {
                                cb();
                            }
                        }
                        sampled += u64::from(nrows);
                    }
                    Ok(())
                },
            );
            drop(seg_cx_guard);
            pass_res?;
        }
        Ok(sampled)
    }
}
