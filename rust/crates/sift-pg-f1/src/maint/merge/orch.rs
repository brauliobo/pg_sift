use crate::abi::bm::{SIFT_CPOINT_BUILD_ROWS, SIFT_SCOPE_JOURNALS, SIFT_SCOPE_MAX, SiftConnStampC};
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::SIFT_SEG_DIRTY;
use crate::col::pg_prim::{
    sift_cpg_mcxt_create, sift_cpg_mcxt_switch, sift_cpg_mem_assert, sift_cpg_store_new_gen,
};
use crate::common::host_out;
use crate::consts::{SIFT_COL_CUT_MAX, SIFT_SEG_UNIT, SIFT_SEG_VERS, SIFT_SLICE_SLACK_PCT};
use crate::core::SiftColBatchC;
use crate::core::batch::sift_cbatch_create;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::leaf::helpers::create_context;
use crate::maint::merge::{sift_rs_col_view_key_overlap, sift_rs_col_view_overlays};
use crate::maint::orch::sift_rs_maint_view_match_parts;
use crate::maint::pick::SbSpansC;
use crate::maint::pick_orch::{RewriteViewC, RollStepC, sift_rs_maint_seg_key_range};
use crate::maint::{
    MAINT_PART_KB, maint_after_build, sift_rs_maint_is_partition, sift_rs_maint_part_count,
    sift_rs_maint_part_kb_for,
};
use crate::order::sort::{sift_rs_colsort_put_scoped, sift_rs_colsort_sample_put_scoped};
use crate::order::{SiftRsColkWriteArgs, sift_rs_colk_write};
use crate::pagg::build::sift_cpagg_spec_keep;
use crate::pagg::types::SiftCPaggSpecC;
use crate::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use crate::root::verify_orch::SiftDirPartC;
use crate::scope::fill::sift_scope_cut;
use crate::scope::fill_expand::{SiftRsScopeFillExpandArgs, sift_rs_scope_fill_expand};
use crate::seg::core::cseg_open_impl;
use crate::seg::core_exports::cseg_live_rows;
use crate::seg::maint_exports::sift_rs_cseg_decode_unit;
use crate::seg::zone_prune::cseg_kinds_exact_impl;
use crate::seg::{SiftColSegmentC, with_open_seg};
use crate::seg_write::begin::{SiftRsColwBeginArgs, sift_rs_colw_begin};
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{
    ColSegWriter, sift_colw_held, sift_colw_rows, sift_colw_set_index_rows,
};
use crate::seg_write::{sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use crate::table::col::api::SiftColSchema;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_SEG_IMMUTABLE};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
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
        let ncols = sc.ncols.max(0) as usize;
        for c in 0..ncols {
            if sp.gorder[c] {
                let is_str = (*sc.cols.add(c)).store != SIFT_COLS_INT;
                cap = cap.min(crate::leaf::scan_visibility::cgord_free_cap(is_str));
            }
        }
        sp.unordered = sp.lean
            && sp.gorderauto
            && overlay_rows.saturating_mul(10) <= index_rows
            && overlay_rows <= cap;
    }
}
pub fn sift_rs_maint_use_partitions(
    segs: &[SiftSegEntry],

    vac_cap: u64,
    vac_limit_mb: c_int,
    maint_mem_bytes: usize,
) {
    let mut bytes = 0u64;
    for e in segs {
        if e.kind == SIFT_SEG_IMMUTABLE {
            bytes += e.bytes;
        }
    }
    let kb = sift_rs_maint_part_kb_for(bytes, vac_cap, vac_limit_mb, maint_mem_bytes);
    MAINT_PART_KB.store(kb, Ordering::Relaxed);
}
pub(crate) unsafe fn sift_rs_maint_out_full(
    w: &mut ColSegWriter,
    budget: usize,
    held: usize,
    done: u64,
    live: u64,
    open: bool,
) -> bool {
    unsafe {
        let r = sift_colw_rows(&*w);
        if r >= SIFT_CPOINT_BUILD_ROWS {
            return true;
        }
        let w_held = sift_colw_held(w) as u64;
        let target = budget.saturating_sub(held.min(budget / 2)) as u64;
        let near = crate::core::order_bound::sift_colk_cut_near(
            w_held,
            target,
            SIFT_SLICE_SLACK_PCT,
            open,
        );
        near && (live as i64 - (done + r) as i64) * 100
            > (r as i64) * i64::from(SIFT_SLICE_SLACK_PCT)
    }
}
#[inline]
fn is_ov(e: &SiftSegEntry) -> bool {
    e.kind == SIFT_SEG_IMMUTABLE
        && (e.flags & (SIFT_SEG_SCOPE | SIFT_SEG_UNIT)) == 0
        && !unsafe { sift_rs_maint_is_partition(e) }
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
        let m_u = m.max(0) as usize;
        let fi = fanin.max(1) as usize;
        let mut nover = 0usize;
        for i in 0..m_u {
            if is_ov(&*ents.add(i)) {
                nover += 1;
            }
        }
        let (mut longest, mut lat, mut s) = (0usize, 0usize, 0usize);
        while s < m_u {
            let mut end = s;
            while end < m_u && is_ov(&*ents.add(end)) {
                end += 1;
            }
            if end - s > longest {
                longest = end - s;
                lat = s;
            }
            let mut i = s;
            while i + fi <= end {
                if same_tier_cb(pol, ents.add(i), fi as i32) {
                    let mut kk = fi;
                    while kk < 2 * fi
                        && i + kk < end
                        && same_tier_cb(pol, ents.add(i), (kk + 1) as i32)
                    {
                        kk += 1;
                    }
                    ptr::copy_nonoverlapping(ents.add(i), sel, kk);
                    return kk as i32;
                }
                i += 1;
            }
            s = end + 1;
        }
        if longest >= 2 && (nover as i32) > merge_entries_limit {
            let n = longest.min(fi);
            ptr::copy_nonoverlapping(ents.add(lat), sel, n);
            return n as i32;
        }
        0
    }
}
pub(crate) unsafe fn sift_rs_maint_force_min_ok(
    index: *mut HostRel,
    sel: &[SiftSegEntry],
    n: c_int,
    cut: u64,
    kc: bool,
    mostly_dead_cb: unsafe fn(*mut c_void, *const SiftSegEntry) -> bool,
) -> bool {
    unsafe {
        if cut == 0 || n <= 0 {
            return false;
        }
        let (mut bytes, mut rows) = (0u64, 0u64);
        for e in sel {
            if e.bytes < cut / 2
                || e.bytes > (cut / 2) * 3
                || (e.flags & (SIFT_SEG_DIRTY | SIFT_SEG_VERS)) != 0
                || { mostly_dead_cb(index.cast(), e) }
            {
                return false;
            }
            bytes += e.bytes;
            rows += e.ndocs;
        }
        let need =
            sift_rs_maint_part_count(bytes, cut, kc).max(rows.div_ceil(SIFT_CPOINT_BUILD_ROWS));
        (n as u64) <= need
    }
}
pub(crate) struct SiftRsMaintSwitchBoundsArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) out: *const SiftSegEntry,
    pub(crate) pf: c_int,
    pub(crate) pn: c_int,
    pub(crate) lo0: *const SiftBound,
    pub(crate) known: *const [u8; SIFT_BOUND_BYTES],
    pub(crate) lo_out: *mut [u8; SIFT_BOUND_BYTES],
    pub(crate) bound_cb: unsafe fn(
        *mut SiftColSegmentC,
        bool,
        *mut SiftBound,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
}
pub(crate) unsafe fn sift_rs_maint_switch_bounds(
    SiftRsMaintSwitchBoundsArgs {
        index,
        mcxt,
        out,
        pf,
        pn,
        lo0,
        known,
        lo_out,
        bound_cb,
    }: SiftRsMaintSwitchBoundsArgs,
) -> Result<(), SiftError> {
    unsafe {
        if pn <= 0 {
            return Ok(());
        }
        let mut em: SiftBound = FromZeros::new_zeroed();
        sift_bound_clear(&raw mut em);
        let b0 = if lo0.is_null() { &raw const em } else { lo0 };
        sift_bound_pack(b0, (*lo_out).as_mut_ptr());
        let kn = if known.is_null() {
            ptr::null()
        } else {
            known.add(pf as usize)
        };
        for j in 1..(pn as usize) {
            if !kn.is_null() {
                *lo_out.add(j) = *kn.add(j);
                continue;
            }
            let ent = out.add(pf as usize + j);
            let mut b: SiftBound = FromZeros::new_zeroed();
            let mut ok = false;
            with_open_seg(index, ent, mcxt, |seg| {
                host_result!(bound_cb(seg, false, &raw mut b, &mut ok))
            })?;
            if !ok {
                return Err(SiftError::corrupt_index(format!(
                    "Segment {} is a partition of the key and holds no row.",
                    (*ent).seg_gen
                )));
            }
            sift_bound_pack(&raw const b, (*lo_out.add(j)).as_mut_ptr());
        }
        Ok(())
    }
}
pub(crate) struct SiftRsMaintRollMergeArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) index: *mut HostRel,
    pub(crate) sel: *const SiftSegEntry,
    pub(crate) n: c_int,
    pub(crate) rs: &'a0 RollStepC,
    pub(crate) write_cb: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSegEntry,
        c_int,
        *const c_void,
        u64,
        c_int,
        *mut SiftSegEntry,
        *mut c_int,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    pub(crate) out: *mut SiftSegEntry,
    pub(crate) nout_out: &'a1 mut c_int,
    pub(crate) nlow_out: &'a2 mut c_int,
    pub(crate) nwin_out: &'a3 mut c_int,
}
pub(crate) unsafe fn sift_rs_maint_roll_merge(
    SiftRsMaintRollMergeArgs {
        index,
        sel,
        n,
        rs,
        write_cb,
        out,
        nout_out,
        nlow_out,
        nwin_out,
    }: SiftRsMaintRollMergeArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let rr = &*rs;
        let nu = n.max(0) as usize;
        let mut over = Vec::with_capacity(nu);
        for i in 0..nu {
            if *rr.bounded.add(i) {
                over.push(*sel.add(i));
            }
        }
        let every = vec![true; nu.max(1)];
        let (mut nout, mut rest) = (0i32, rr.win);
        let run_rest = |r: &crate::maint::pick_orch::SiftColWindowFullC,
                        nout: &mut i32|
         -> Result<(), SiftError> {
            let w = host_out(0i32, |output, err| {
                write_cb(
                    index.cast(),
                    over.as_ptr(),
                    over.len() as i32,
                    core::ptr::from_ref(r).cast(),
                    0,
                    1,
                    out.add(*nout as usize),
                    output,
                    err,
                )
            })?;
            *nout += w;
            Ok(())
        };
        if rr.win.has_lo && !over.is_empty() {
            rest.has_lo = false;
            rest.has_hi = true;
            rest.hi = rr.win.lo;
            rest.bounded = every.as_ptr();
            run_rest(&rest, &mut nout)?;
        }
        let nlow = nout;
        let nwin = host_out(0i32, |output, err| {
            write_cb(
                index.cast(),
                sel,
                n,
                (&raw const rr.win).cast(),
                rr.bytes,
                rr.parts.max(1),
                out.add(nout as usize),
                output,
                err,
            )
        })?;
        nout += nwin;
        if rr.win.has_hi && !over.is_empty() {
            for g in 0..=(rr.nhigh.max(0) as usize) {
                rest = rr.win;
                rest.has_lo = true;
                rest.lo = if g == 0 { rr.win.hi } else { rr.high[g - 1] };
                rest.has_hi = g < rr.nhigh.max(0) as usize;
                if rest.has_hi {
                    rest.hi = rr.high[g];
                }
                rest.bounded = every.as_ptr();
                run_rest(&rest, &mut nout)?;
            }
        }
        *nout_out = nout;
        *nlow_out = nlow;
        *nwin_out = nwin;
        Ok(())
    }
}
pub(crate) struct SiftRsMaintViewOpenSegsArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) segs: &'a0 [SiftSegEntry],
    pub(crate) v: *mut RewriteViewC,
    pub(crate) units: *mut u32,
    pub(crate) key_cut: bool,
    pub(crate) cut_leaf: c_int,
    pub(crate) conn: *mut c_void,
    pub(crate) scope: *mut c_void,
    pub(crate) spans_cb:
        unsafe fn(*mut SiftColSegmentC, *mut SbSpansC, *mut SiftErrBuf) -> SiftStatus,
    pub(crate) conn_stale_cb:
        unsafe fn(*mut c_void, *mut SiftColSegmentC, *mut bool, *mut SiftErrBuf) -> SiftStatus,
    pub(crate) scope_stale_cb:
        unsafe fn(*mut c_void, *mut SiftColSegmentC, *mut bool, *mut SiftErrBuf) -> SiftStatus,
    pub(crate) entries: *const SiftSegEntry,
    pub(crate) parts: *const SiftDirPartC,
    pub(crate) nrec: c_int,
}
pub(crate) unsafe fn sift_rs_maint_view_open_segs(
    SiftRsMaintViewOpenSegsArgs {
        index,
        cx,
        segs,
        v,
        units,
        key_cut,
        cut_leaf,
        conn,
        scope,
        spans_cb,
        conn_stale_cb,
        scope_stale_cb,
        entries,
        parts,
        nrec,
    }: SiftRsMaintViewOpenSegsArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let vr = &mut *v;
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let k = vr.n as usize;
            *vr.imm.add(k) = *e;
            let sp = cseg_open_impl(index, vr.imm.add(k), cx)?;
            *vr.seg.add(k) = sp;
            host_result!(spans_cb(sp, vr.span.add(k)))?;
            *units.add(k) = (*sp).nsb;
            *vr.over.add(k) = !sift_rs_maint_is_partition(vr.imm.add(k));
            let mut sc = false;
            if !conn.is_null() {
                (host_result!(conn_stale_cb(conn, sp, &mut sc)))?;
            }
            if sc {
                vr.conn_stale = true;
            }
            let mut ss = false;
            if !sc && !scope.is_null() {
                (host_result!(scope_stale_cb(scope, sp, &mut ss)))?;
            }
            *vr.stale.add(k) = sc || ss;
            vr.n += 1;
        }
        sift_rs_col_view_overlays(vr.imm, units, vr.span, vr.n, vr.over);
        if MAINT_PART_KB.load(Ordering::Relaxed) > 0 && key_cut {
            let mut bad_lin = 0u64;
            if !(sift_rs_maint_view_match_parts(
                &mut *v,
                entries,
                opt_slice(parts, nrec.max(0) as usize),
                &mut bad_lin,
            )) {
                return Err(SiftError::corrupt_index(format!(
                    "The lower bound of the partition {bad_lin} is no bound."
                )));
            }
            for i in 0..(vr.n as usize) {
                (sift_rs_maint_seg_key_range(
                    *vr.seg.add(i),
                    cut_leaf,
                    vr.klo.add(i),
                    vr.khi.add(i),
                ))?;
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
pub(crate) struct SiftRsMaintMergeOpenInputsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) index: *mut HostRel,
    pub(crate) from: *mut c_void,
    pub(crate) nfrom: c_int,
    pub(crate) icx: *mut HostMemCtx,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) mb: usize,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) in_ents: *const SiftSegEntry,
    pub(crate) n: c_int,
    pub(crate) nscope: c_int,
    pub(crate) seg_out: *mut *mut SiftColSegmentC,
    pub(crate) same_leaves_cb:
        unsafe extern "C" fn(*const SiftColSchema, *const SiftColSchema, *mut c_void) -> bool,
    pub(crate) stamp_older_cb: unsafe fn(SiftConnStampC, SiftConnStampC) -> SiftConnStampC,
    pub(crate) carry: *mut [SiftConnStampC; SIFT_SCOPE_JOURNALS],
    pub(crate) exact_out: &'a0 mut bool,
    pub(crate) lb_out: &'a1 mut u64,
    pub(crate) lu_out: &'a2 mut u64,
    pub(crate) lr_out: &'a3 mut u64,
}
pub(crate) unsafe fn sift_rs_maint_merge_open_inputs(
    SiftRsMaintMergeOpenInputsArgs {
        index,
        from,
        nfrom,
        icx,
        cx,
        mb,
        schema,
        in_ents,
        n,
        nscope,
        seg_out,
        same_leaves_cb,
        stamp_older_cb,
        carry,
        exact_out,
        lb_out,
        lu_out,
        lr_out,
    }: SiftRsMaintMergeOpenInputsArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (mut exact, mut lb, mut lu, mut lr) = (true, 0u64, 0u64, 0u64);
        for i in 0..(n.max(0) as usize) {
            let in_cx = create_context(icx, c"sift_col merge input", false)?;
            let src_rel = if !from.is_null() && (i as i32) < nfrom {
                from
            } else {
                index.cast()
            };
            let ent = &*in_ents.add(i);
            let sp = cseg_open_impl(src_rel.cast(), ent, in_cx)?;
            *seg_out.add(i) = sp;
            if !(same_leaves_cb((*sp).schema, schema, index.cast())) {
                return Err(SiftError::corrupt_index(format!(
                    "Segment {} was written for another column layout.",
                    ent.seg_gen
                )));
            }
            let ke = cseg_kinds_exact_impl(sp)?;
            exact &= ke;
            let lrows = cseg_live_rows(sp)?;
            let lv = if ent.ndocs > 0 {
                (lrows as f64) / (ent.ndocs as f64)
            } else {
                0.0
            };
            let nsb = ((*sp).nsb) as usize;
            let mut uu = 0u64;
            for u in 0..nsb {
                uu += u64::from((*(*sp).sbdir.add(u)).len);
            }
            lb += ((ent.bytes as f64) * lv) as u64;
            lu += ((uu as f64) * lv) as u64;
            lr += lrows;
            host_result!(sift_cpg_mem_assert(c"col_merge".as_ptr(), cx, mb))?;
            for k in 0..(nscope.max(0) as usize).min(SIFT_SCOPE_MAX) {
                for j in 0..SIFT_SCOPE_JOURNALS {
                    let s_st = (*sp).scope[k][j];
                    let dst = &mut (*carry.add(k))[j];
                    *dst = if i == 0 {
                        s_st
                    } else {
                        stamp_older_cb(*dst, s_st)
                    };
                }
            }
        }
        *exact_out = exact;
        *lb_out = lb;
        *lu_out = lu;
        *lr_out = lr;
        Ok(())
    }
}
pub(crate) struct BeginColwGenArgs {
    pub(crate) wt: *mut c_void,
    pub(crate) seg_gen: u64,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) policy: *const c_void,
    pub(crate) fmt: c_int,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) budget: usize,
    pub(crate) fill: *mut c_void,
}
pub(crate) fn begin_colw_gen(
    BeginColwGenArgs {
        wt,
        seg_gen,
        schema,
        policy,
        fmt,
        cx,
        budget,
        fill,
    }: BeginColwGenArgs,
) -> Result<*mut ColSegWriter, SiftError> {
    unsafe {
        let mut w = ptr::null_mut();
        (sift_rs_colw_begin(SiftRsColwBeginArgs {
            wt,
            seg_gen,
            schema,
            pol: policy.cast(),
            format: fmt,
            parent: cx,
            budget,
            out: &mut w,
        }))?;
        if !fill.is_null() {
            sift_rs_colw_set_fill(w, fill.cast())?;
        }
        Ok(w)
    }
}
pub(crate) struct BeginColwWithFillArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) wt: *mut c_void,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) policy: *const c_void,
    pub(crate) fmt: c_int,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) budget: usize,
    pub(crate) fill: *mut c_void,
}
pub(crate) fn begin_colw_with_fill(
    BeginColwWithFillArgs {
        index,
        wt,
        schema,
        policy,
        fmt,
        cx,
        budget,
        fill,
    }: BeginColwWithFillArgs,
) -> Result<*mut ColSegWriter, SiftError> {
    let seg_gen = host_out(0u64, |output, err| unsafe {
        sift_cpg_store_new_gen(index, output, err)
    })?;
    begin_colw_gen(BeginColwGenArgs {
        wt,
        seg_gen,
        schema,
        policy,
        fmt,
        cx,
        budget,
        fill,
    })
}
pub(crate) struct SiftRsMaintScopeRunWriteArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) r: *const c_void,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) policy: *const c_void,
    pub(crate) pagg_base: *const SiftCPaggSpecC,
    pub(crate) scope_cols: *const *const bool,
    pub(crate) nscope: c_int,
    pub(crate) rep: *mut *mut SiftColBatchC,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) wt: *mut c_void,
    pub(crate) fill: *mut c_void,
    pub(crate) idx_rows: u64,
    pub(crate) fmt: c_int,
    pub(crate) aim: u32,
    pub(crate) budget: usize,
    pub(crate) out: *mut SiftSegEntry,
    pub(crate) n_out: &'a0 mut c_int,
}
pub(crate) unsafe fn sift_rs_maint_scope_run_write(
    SiftRsMaintScopeRunWriteArgs {
        index,
        r,
        schema,
        policy,
        pagg_base,
        scope_cols,
        nscope,
        rep,
        cx,
        wt,
        fill,
        idx_rows,
        fmt,
        aim,
        budget,
        out,
        n_out,
    }: SiftRsMaintScopeRunWriteArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let old = sift_cpg_mcxt_switch(cx);
        let mut n = 0i32;
        let step = (|| -> Result<(), SiftError> {
            for (s, &rb) in (opt_slice(rep, nscope.max(0) as usize)).iter().enumerate() {
                if (*rb).nrows == 0 {
                    continue;
                }
                let mut pagg = *pagg_base;
                let mut cut = [0i32; SIFT_COL_CUT_MAX];
                let nc = sift_scope_cut(r, s as i32, cut.as_mut_ptr());
                pagg.lean = true;
                sift_cpagg_spec_keep(&mut pagg, schema, *scope_cols.add(s));
                let w = begin_colw_with_fill(BeginColwWithFillArgs {
                    index,
                    wt,
                    schema,
                    policy,
                    fmt,
                    cx,
                    budget,
                    fill,
                })?;
                sift_colw_set_index_rows(w, idx_rows);
                (sift_rs_colw_set_preagg(w, &pagg))?;
                sift_rs_colw_set_keyed(w, aim, cut.as_ptr(), nc)?;
                let mut wr = 0i32;
                let arr = [rb];
                (sift_rs_colk_write(SiftRsColkWriteArgs {
                    w,
                    in_batches: arr.as_ptr(),
                    nin: 1,
                    schema,
                    leaf: cut.as_ptr(),
                    nleaf: nc,
                    unit_rows: sift_colk_unit_rows(aim),
                    cx,
                    unit_base: 0,
                    out: &mut wr,
                }))?;
                let dst = out.add(n as usize);
                sift_rs_colw_finish(w, dst)?;
                (*dst).flags |= SIFT_SEG_SCOPE;
                (*dst).pad = s as u32;
                n += 1;
            }
            Ok(())
        })();
        sift_cpg_mcxt_switch(old);
        step?;
        host_mcxt_reset(cx)?;
        for s in 0..(nscope.max(0) as usize) {
            let b = sift_cbatch_create(cx, schema);
            (*b).keyed = true;
            (*b).unsorted = true;
            *rep.add(s) = b;
        }
        *n_out = n;
        Ok(())
    }
}
pub(crate) struct SiftRsMaintScopeRefillPassArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) ucx: *mut HostMemCtx,
    pub(crate) slice_cx: *mut HostMemCtx,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) ents: *const SiftSegEntry,
    pub(crate) nents: c_int,
    pub(crate) nscope: c_int,
    pub(crate) sf: *mut c_void,
    pub(crate) fk_leaves: *const c_int,
    pub(crate) scope_leaf: *const c_int,
    pub(crate) scope_cols: *const *const bool,
    pub(crate) sorters: *const *mut c_void,
    pub(crate) is_sample: bool,
    pub(crate) budget: usize,
    pub(crate) members_cb: unsafe fn(
        *mut c_void,
        c_int,
        *const SiftColBatchC,
        *mut *const i64,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    pub(crate) peak_cb: Option<unsafe fn()>,
    pub(crate) sample_next_cb: unsafe fn(u64, u32) -> u64,
    pub(crate) counts_io: *mut u64,
    pub(crate) sampled_out: *mut u64,
}
pub(crate) unsafe fn sift_rs_maint_scope_refill_pass(
    SiftRsMaintScopeRefillPassArgs {
        index,
        cx,
        ucx,
        slice_cx,
        schema,
        ents,
        nents,
        nscope,
        sf,
        fk_leaves,
        scope_leaf,
        scope_cols,
        sorters,
        is_sample,
        budget,
        members_cb,
        peak_cb,
        sample_next_cb,
        counts_io,
        sampled_out,
    }: SiftRsMaintScopeRefillPassArgs,
) -> Result<(), SiftError> {
    unsafe {
        let mut row_buf: *mut u32 = ptr::null_mut();
        let mut key_buf: *mut i64 = ptr::null_mut();
        let mut cap = 0u32;
        let mut sampled = 0u64;
        let ns = nscope.max(0) as usize;
        let ne = nents.max(0) as usize;
        let mut members = vec![ptr::null::<i64>(); ns.max(1)];
        for i in 0..ne {
            let take = if is_sample {
                ((24i64 * (i as i64 + 1) / (ne as i64)) - (24i64 * (i as i64) / (ne as i64)))
                    as usize
            } else {
                0
            };
            if is_sample && take == 0 {
                continue;
            }
            let mut seg_cx = cx;
            if !is_sample {
                host_result!(sift_cpg_mcxt_create(
                    cx,
                    c"sift_col scope refill input".as_ptr(),
                    false,
                    &mut seg_cx
                ))?;
            }
            let pass_res = with_open_seg(index, ents.add(i), seg_cx, |seg| {
                let nsb = (*seg).nsb;
                let mut last = u32::MAX;
                let iters = if is_sample { take } else { nsb as usize };
                for j in 0..iters {
                    if is_sample && nsb == 0 {
                        break;
                    }
                    let u = if is_sample {
                        ((2 * j as u64 + 1) * u64::from(nsb) / (2 * take as u64)) as u32
                    } else {
                        j as u32
                    };
                    if is_sample && u == last {
                        continue;
                    }
                    last = u;
                    host_mcxt_reset(ucx)?;
                    let b = sift_cbatch_create(ucx, schema);
                    sift_cpg_mcxt_switch(ucx);
                    let dec = sift_rs_cseg_decode_unit(
                        seg,
                        u,
                        b,
                        ptr::null(),
                        ptr::null(),
                        ptr::null_mut(),
                    );
                    sift_cpg_mcxt_switch(cx);
                    dec?;
                    for s in 0..ns {
                        host_result!(members_cb(sf, s as i32, b, &mut members[s]))?;
                    }
                    if !is_sample {
                        sift_pg_base::host_result!(sift_cpg_mem_assert(
                            c"col_scope_refill".as_ptr(),
                            cx,
                            budget
                        ))?;
                    }
                    let nrows = (*b).nrows;
                    let st = (nrows / 256).max(1);
                    let mut fr = 0u32;
                    while fr < nrows {
                        let chunk = (fr + SCOPE_RUN_SLICE).min(nrows) - fr;
                        for s in 0..ns {
                            let fk = &*(*b).col.add(*fk_leaves.add(s) as usize);
                            let nulls_p = if fk.nulls.is_null() {
                                ptr::null()
                            } else {
                                fk.nulls.add((fr / 64) as usize)
                            };
                            let o2 = sift_cpg_mcxt_switch(slice_cx);
                            let mut nn = 0u32;
                            let ex = {
                                sift_rs_scope_fill_expand(SiftRsScopeFillExpandArgs {
                                    f: sf.cast(),
                                    scope: s as i32,
                                    fk: members[s].add(fr as usize),
                                    nulls: nulls_p,
                                    nrows: chunk,
                                    row_out: &mut row_buf,
                                    key_out: &mut key_buf,
                                    cap_io: &mut cap,
                                    out_n: &mut nn,
                                })
                            };
                            sift_cpg_mcxt_switch(o2);
                            ex?;
                            let sorter = *sorters.add(s);
                            let sl = *scope_leaf.add(s);
                            let scols = *scope_cols.add(s);
                            if is_sample {
                                let mut e = 0u32;
                                while e < nn {
                                    sift_rs_colsort_sample_put_scoped(
                                        sorter.cast(),
                                        b,
                                        fr + *row_buf.add(e as usize),
                                        sl,
                                        *key_buf.add(e as usize),
                                        scols,
                                    )?;
                                    e = sample_next_cb(u64::from(e), st) as u32;
                                }
                            } else {
                                for e in 0..(nn as usize) {
                                    sift_rs_colsort_put_scoped(
                                        sorter.cast(),
                                        b,
                                        fr + *row_buf.add(e),
                                        sl,
                                        *key_buf.add(e),
                                        scols,
                                    )?;
                                }
                            }
                            *counts_io.add(s) += u64::from(nn);
                        }
                        if !is_sample && let Some(cb) = peak_cb {
                            cb();
                        }
                        fr += SCOPE_RUN_SLICE;
                    }
                    sampled += u64::from(nrows);
                }
                Ok(())
            });
            if !is_sample {
                let del = host_mcxt_delete(seg_cx);
                pass_res?;
                del?;
            } else {
                pass_res?;
            }
        }
        sift_pg_base::guard::write_opt(sampled_out, sampled);
        Ok(())
    }
}
