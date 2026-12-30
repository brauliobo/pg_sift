use crate::abi::bm::{SIFT_CPOINT_BUILD_ROWS, SIFT_SCOPE_JOURNALS, SIFT_SCOPE_MAX, SiftConnStampC};
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::SIFT_SEG_DIRTY;
use crate::col::pg_prim::{sift_cpg_mcxt_create, sift_cpg_mem_assert, sift_cpg_store_new_gen};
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
use crate::order::sift_rs_colk_write;
use crate::order::sort::{sift_rs_colsort_put_scoped, sift_rs_colsort_sample_put_scoped};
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
use crate::seg_write::begin::sift_rs_colw_begin;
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
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
        for (c, col) in opt_slice(sc.cols, ncols).iter().enumerate() {
            if sp.gorder[c] {
                let is_str = col.store != SIFT_COLS_INT;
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
        let ents_sl = opt_slice(ents, m_u);
        let nover = ents_sl.iter().filter(|e| is_ov(e)).count();
        let (mut longest, mut lat, mut s) = (0usize, 0usize, 0usize);
        loop {
            if s >= m_u {
                break;
            }
            let end = s + ents_sl[s..].iter().take_while(|e| is_ov(e)).count();
            if end - s > longest {
                longest = end - s;
                lat = s;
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_switch_bounds(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    out: *const SiftSegEntry,
    pf: c_int,
    pn: c_int,
    lo0: *const SiftBound,
    known: *const [u8; SIFT_BOUND_BYTES],
    lo_out: *mut [u8; SIFT_BOUND_BYTES],
    bound_cb: unsafe fn(
        *mut SiftColSegmentC,
        bool,
        *mut SiftBound,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
) -> Result<(), SiftError> {
    unsafe {
        if pn <= 0 {
            return Ok(());
        }
        let pn_u = pn as usize;
        let pf_u = pf as usize;
        let lo_sl = opt_slice_mut(lo_out, pn_u);
        let mut em: SiftBound = FromZeros::new_zeroed();
        sift_bound_clear(&raw mut em);
        let b0 = if lo0.is_null() { &raw const em } else { lo0 };
        sift_bound_pack(b0, lo_sl[0].as_mut_ptr());
        let kn_sl = if known.is_null() {
            &[]
        } else {
            opt_slice(known.add(pf_u), pn_u)
        };
        let out_sl = opt_slice(out.add(pf_u), pn_u);
        for j in 1..pn_u {
            if !kn_sl.is_empty() {
                lo_sl[j] = kn_sl[j];
                continue;
            }
            let ent = &out_sl[j];
            let mut b: SiftBound = FromZeros::new_zeroed();
            let mut ok = false;
            with_open_seg(index, ent, mcxt, |seg| {
                host_result!(bound_cb(seg, false, &raw mut b, &mut ok))
            })?;
            if !ok {
                return Err(SiftError::corrupt_index(format!(
                    "Segment {} is a partition of the key and holds no row.",
                    ent.seg_gen
                )));
            }
            sift_bound_pack(&raw const b, lo_sl[j].as_mut_ptr());
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_roll_merge(
    index: *mut HostRel,
    sel: *const SiftSegEntry,
    n: c_int,
    rs: &RollStepC,
    write_cb: unsafe extern "C" fn(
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
    out: *mut SiftSegEntry,
    nout_out: &mut c_int,
    nlow_out: &mut c_int,
    nwin_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let rr = rs;
        let nu = n.max(0) as usize;
        let mut over = Vec::with_capacity(nu);
        for (&bounded, &ent) in opt_slice(rr.bounded, nu).iter().zip(opt_slice(sel, nu)) {
            if bounded {
                over.push(ent);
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_view_open_segs(
    index: *mut HostRel,
    cx: *mut HostMemCtx,
    segs: &[SiftSegEntry],
    v: *mut RewriteViewC,
    units: *mut u32,
    key_cut: bool,
    cut_leaf: c_int,
    conn: *mut c_void,
    scope: *mut c_void,
    spans_cb: unsafe fn(*mut SiftColSegmentC, *mut SbSpansC, *mut SiftErrBuf) -> SiftStatus,
    conn_stale_cb: unsafe fn(
        *mut c_void,
        *mut SiftColSegmentC,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    scope_stale_cb: unsafe fn(
        *mut c_void,
        *mut SiftColSegmentC,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    entries: *const SiftSegEntry,
    parts: *const SiftDirPartC,
    nrec: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let vr = &mut *v;
        let imm_cap = vr.n as usize
            + segs
                .iter()
                .filter(|e| e.kind == SIFT_SEG_IMMUTABLE)
                .count();
        let imm_sl = opt_slice_mut(vr.imm, imm_cap);
        let seg_sl = opt_slice_mut(vr.seg, imm_cap);
        let span_sl = opt_slice_mut(vr.span, imm_cap);
        let units_sl = opt_slice_mut(units, imm_cap);
        let over_sl = opt_slice_mut(vr.over, imm_cap);
        let stale_sl = opt_slice_mut(vr.stale, imm_cap);
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let k = vr.n as usize;
            imm_sl[k] = *e;
            let sp = cseg_open_impl(index, &imm_sl[k], cx)?;
            seg_sl[k] = sp;
            host_result!(spans_cb(sp, &mut span_sl[k]))?;
            units_sl[k] = (*sp).nsb;
            over_sl[k] = !sift_rs_maint_is_partition(&imm_sl[k]);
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
            stale_sl[k] = sc || ss;
            vr.n += 1;
        }
        sift_rs_col_view_overlays(vr.imm, units, vr.span, vr.n, vr.over);
        if MAINT_PART_KB.load(Ordering::Relaxed) > 0 && key_cut {
            let mut bad_lin = 0u64;
            if !(sift_rs_maint_view_match_parts(
                vr,
                entries,
                opt_slice(parts, nrec.max(0) as usize),
                &mut bad_lin,
            )) {
                return Err(SiftError::corrupt_index(format!(
                    "The lower bound of the partition {bad_lin} is no bound."
                )));
            }
            let vn = vr.n as usize;
            let segs_sl = opt_slice(vr.seg, vn);
            let klo_sl = opt_slice_mut(vr.klo, vn);
            let khi_sl = opt_slice_mut(vr.khi, vn);
            for i in 0..vn {
                (sift_rs_maint_seg_key_range(
                    segs_sl[i],
                    cut_leaf,
                    &mut klo_sl[i],
                    &mut khi_sl[i],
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_merge_open_inputs(
    index: *mut HostRel,
    from: *mut c_void,
    nfrom: c_int,
    icx: *mut HostMemCtx,
    cx: *mut HostMemCtx,
    mb: usize,
    schema: *const SiftColSchema,
    in_ents: *const SiftSegEntry,
    n: c_int,
    nscope: c_int,
    seg_out: *mut *mut SiftColSegmentC,
    same_leaves_cb: unsafe extern "C" fn(
        *const SiftColSchema,
        *const SiftColSchema,
        *mut c_void,
    ) -> bool,
    stamp_older_cb: unsafe fn(SiftConnStampC, SiftConnStampC) -> SiftConnStampC,
    carry: *mut [SiftConnStampC; SIFT_SCOPE_JOURNALS],
    exact_out: &mut bool,
    lb_out: &mut u64,
    lu_out: &mut u64,
    lr_out: &mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let (mut exact, mut lb, mut lu, mut lr) = (true, 0u64, 0u64, 0u64);
        let nu = n.max(0) as usize;
        let ents_sl = opt_slice(in_ents, nu);
        let seg_out_sl = opt_slice_mut(seg_out, nu);
        let nsc = (nscope.max(0) as usize).min(SIFT_SCOPE_MAX);
        let carry_sl = opt_slice_mut(carry, nsc);
        for (i, ent) in ents_sl.iter().enumerate() {
            let in_cx = create_context(icx, c"sift_col merge input", false)?;
            let src_rel = if !from.is_null() && (i as i32) < nfrom {
                from
            } else {
                index.cast()
            };
            let sp = cseg_open_impl(src_rel.cast(), ent, in_cx)?;
            seg_out_sl[i] = sp;
            let sp_schema = (&*sp).schema;
            if !(same_leaves_cb(sp_schema, schema, index.cast())) {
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
            let sp_ref = &*sp;
            let uu: u64 = opt_slice(sp_ref.sbdir, sp_ref.nsb as usize)
                .iter()
                .map(|d| u64::from(d.len))
                .sum();
            lb += ((ent.bytes as f64) * lv) as u64;
            lu += ((uu as f64) * lv) as u64;
            lr += lrows;
            let sp_scope = sp_ref.scope;
            host_result!(sift_cpg_mem_assert(c"col_merge".as_ptr(), cx, mb))?;
            for (k, carry_row) in carry_sl.iter_mut().enumerate() {
                for (j, dst) in carry_row.iter_mut().enumerate() {
                    let s_st = sp_scope[k][j];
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
#[allow(clippy::too_many_arguments)]
pub(crate) fn begin_colw_gen(
    wt: *mut c_void,
    seg_gen: u64,
    schema: *const SiftColSchema,
    policy: *const c_void,
    fmt: c_int,
    cx: *mut HostMemCtx,
    budget: usize,
    fill: *mut c_void,
) -> Result<*mut ColSegWriter, SiftError> {
    unsafe {
        let mut w = ptr::null_mut();
        (sift_rs_colw_begin(wt, seg_gen, schema, policy.cast(), fmt, cx, budget, &mut w))?;
        if !fill.is_null() {
            sift_rs_colw_set_fill(w, fill.cast())?;
        }
        Ok(w)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn begin_colw_with_fill(
    index: *mut HostRel,
    wt: *mut c_void,
    schema: *const SiftColSchema,
    policy: *const c_void,
    fmt: c_int,
    cx: *mut HostMemCtx,
    budget: usize,
    fill: *mut c_void,
) -> Result<*mut ColSegWriter, SiftError> {
    let seg_gen = host_out(0u64, |output, err| unsafe {
        sift_cpg_store_new_gen(index, output, err)
    })?;
    begin_colw_gen(wt, seg_gen, schema, policy, fmt, cx, budget, fill)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_scope_run_write(
    index: *mut HostRel,
    r: *const c_void,
    schema: *const SiftColSchema,
    policy: *const c_void,
    pagg_base: *const SiftCPaggSpecC,
    scope_cols: *const *const bool,
    nscope: c_int,
    rep: *mut *mut SiftColBatchC,
    cx: *mut HostMemCtx,
    wt: *mut c_void,
    fill: *mut c_void,
    idx_rows: u64,
    fmt: c_int,
    aim: u32,
    budget: usize,
    out: *mut SiftSegEntry,
    n_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let ns = nscope.max(0) as usize;
        let scols_sl = opt_slice(scope_cols, ns);
        let mut n = 0i32;
        let step = (|| -> Result<(), SiftError> {
            let rep_sl = opt_slice(rep, ns);
            let n_nonempty = rep_sl.iter().filter(|&&rb| (&*rb).nrows != 0).count();
            let out_sl = opt_slice_mut(out, n_nonempty);
            for (s, &rb) in rep_sl.iter().enumerate() {
                if (&*rb).nrows == 0 {
                    continue;
                }
                let mut pagg = *pagg_base;
                let mut cut = [0i32; SIFT_COL_CUT_MAX];
                let nc = sift_scope_cut(r, s as i32, cut.as_mut_ptr());
                pagg.lean = true;
                sift_cpagg_spec_keep(&mut pagg, schema, scols_sl[s]);
                let w = begin_colw_with_fill(index, wt, schema, policy, fmt, cx, budget, fill)?;
                sift_colw_set_index_rows(w, idx_rows);
                (sift_rs_colw_set_preagg(w, &pagg))?;
                sift_rs_colw_set_keyed(w, aim, cut.as_ptr(), nc)?;
                let mut wr = 0i32;
                let arr = [rb];
                (sift_rs_colk_write(
                    w,
                    arr.as_ptr(),
                    1,
                    schema,
                    cut.as_ptr(),
                    nc,
                    sift_colk_unit_rows(aim),
                    cx,
                    0,
                    &mut wr,
                ))?;
                let dst = &mut out_sl[n as usize];
                sift_rs_colw_finish(w, dst)?;
                dst.flags |= SIFT_SEG_SCOPE;
                dst.pad = s as u32;
                n += 1;
            }
            Ok(())
        })();
        drop(_old_mcxt);
        step?;
        host_mcxt_reset(cx)?;
        for slot in opt_slice_mut(rep, ns) {
            let b = sift_cbatch_create(cx, schema);
            let br = &mut *b;
            br.keyed = true;
            br.unsorted = true;
            *slot = b;
        }
        *n_out = n;
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_scope_refill_pass(
    index: *mut HostRel,
    cx: *mut HostMemCtx,
    ucx: *mut HostMemCtx,
    slice_cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    ents: *const SiftSegEntry,
    nents: c_int,
    nscope: c_int,
    sf: *mut c_void,
    fk_leaves: *const c_int,
    scope_leaf: *const c_int,
    scope_cols: *const *const bool,
    sorters: *const *mut c_void,
    is_sample: bool,
    budget: usize,
    members_cb: unsafe fn(
        *mut c_void,
        c_int,
        *const SiftColBatchC,
        *mut *const i64,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    peak_cb: Option<unsafe fn()>,
    sample_next_cb: unsafe fn(u64, u32) -> u64,
    counts_io: *mut u64,
    sampled_out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut row_buf: *mut u32 = ptr::null_mut();
        let mut key_buf: *mut i64 = ptr::null_mut();
        let mut cap = 0u32;
        let mut sampled = 0u64;
        let ns = nscope.max(0) as usize;
        let ne = nents.max(0) as usize;
        let ents_sl = opt_slice(ents, ne);
        let fk_leaves_sl = opt_slice(fk_leaves, ns);
        let sorters_sl = opt_slice(sorters, ns);
        let scope_leaf_sl = opt_slice(scope_leaf, ns);
        let scope_cols_sl = opt_slice(scope_cols, ns);
        let counts_sl = opt_slice_mut(counts_io, ns);
        let ncols = (&*schema).ncols.max(0) as usize;
        let mut members = vec![ptr::null::<i64>(); ns.max(1)];
        for (i, ent) in ents_sl.iter().enumerate() {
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
            let pass_res = with_open_seg(index, ent, seg_cx, |seg| {
                let nsb = (&*seg).nsb;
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
                    let dec = {
                        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ucx);
                        sift_rs_cseg_decode_unit(
                            seg,
                            u,
                            b,
                            ptr::null(),
                            ptr::null(),
                            ptr::null_mut(),
                        )
                    };
                    dec?;
                    for (s, mem_slot) in members.iter_mut().enumerate().take(ns) {
                        host_result!(members_cb(sf, s as i32, b, mem_slot))?;
                    }
                    if !is_sample {
                        sift_pg_base::host_result!(sift_cpg_mem_assert(
                            c"col_scope_refill".as_ptr(),
                            cx,
                            budget
                        ))?;
                    }
                    let br = &*b;
                    let nrows = br.nrows;
                    let bcols = opt_slice(br.col, ncols);
                    let st = (nrows / 256).max(1);
                    for fr in (0..nrows).step_by(SCOPE_RUN_SLICE as usize) {
                        let chunk = (fr + SCOPE_RUN_SLICE).min(nrows) - fr;
                        for s in 0..ns {
                            let fk = &bcols[fk_leaves_sl[s] as usize];
                            let nulls_p = if fk.nulls.is_null() {
                                ptr::null()
                            } else {
                                fk.nulls.add((fr / 64) as usize)
                            };
                            let _o2_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(slice_cx);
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
                            drop(_o2_mcxt);
                            ex?;
                            let sorter = sorters_sl[s];
                            let sl = scope_leaf_sl[s];
                            let scols = scope_cols_sl[s];
                            let rows_sl = opt_slice(row_buf, nn as usize);
                            let keys_sl = opt_slice(key_buf, nn as usize);
                            if is_sample {
                                let mut e = 0u32;
                                loop {
                                    if e >= nn {
                                        break;
                                    }
                                    sift_rs_colsort_sample_put_scoped(
                                        sorter.cast(),
                                        b,
                                        fr + rows_sl[e as usize],
                                        sl,
                                        keys_sl[e as usize],
                                        scols,
                                    )?;
                                    e = sample_next_cb(u64::from(e), st) as u32;
                                }
                            } else {
                                for (&row_off, &key_val) in rows_sl.iter().zip(keys_sl) {
                                    sift_rs_colsort_put_scoped(
                                        sorter.cast(),
                                        b,
                                        fr + row_off,
                                        sl,
                                        key_val,
                                        scols,
                                    )?;
                                }
                            }
                            counts_sl[s] += u64::from(nn);
                        }
                        if !is_sample && let Some(cb) = peak_cb {
                            cb();
                        }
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
