use super::decode::{
    ColPlan, DecodedCol, DecodedElem, ElemPlan, TargetVal, build_col_plan, col_matches, decode_col,
    get_or_open_lookup_cache, read_col_nulls, resolve_target, str_cell_bytes,
};
use crate::common::{err_failed, sift_f2agg_mcxt_create, sift_host_pg_mcxt_delete};
use crate::consts::{
    SIFT_DERIVED_LEAF_BASE, SIFT_GVIS_HEAP, SIFT_GVIS_SETTLED, SIFT_PMEAS_F8, SIFT_PMEAS_INT64,
    SIFT_PMEAS_NUM64,
};
use crate::leaf::pg::{CSiftLazyGranule, key_row_present};
use crate::leaf::pg_context::{sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use crate::two::core::abi::{
    CTwoPreaggCtx, NullSubBinOverride, TWO_MAX_AGGS, alloc_typed_mcxt, dlh_bypass_leaf,
    dlh_fk_leaf, dlh_list_group1, dlh_lookup_relid, dlh_n_out, dlh_raw_key_leaf, pag_group,
};
use crate::two::core::pg::sift_f2pg_two_mcxt_switch;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTNULL, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT,
    SIFT_COLS_STR,
};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::{HostLookupCache, SiftErrBuf};
use sift_f2_agg::preagg::live_engine::SIFT_PDIM_DICT32;
use sift_f2_agg::two_preagg::comp_exec::{
    NullSubFactAvg, NullSubOverrideDisposition, classify_null_sub_exact_count,
    null_sub_review_in_a_minus_b, two_bin_count_sum,
};
use sift_pg_base::abi::CSiftStrCell;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::host::{
    CPdlLookupEntry, CPdlLookupKey, sift_derived_cache_entity, sift_derived_cache_probe,
};
use sift_pg_f2_storage::storage::abi::DerivedStrHdr;
use sift_pg_f2_storage::storage::abi::consts::SIFT_PMEAS_F4;
use sift_pg_f2_storage::storage::granule::core::{
    sift_rs_granule_chunk_len, sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_tags,
};
use sift_pg_f2_storage::storage::granule::vec::layout::sift_r3_granule_array_layout_valid;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;

pub(super) const MAX_AMBIG_CELLS: usize = 64;
const MAX_AMBIG_ROWS: usize = 64;

pub(super) struct AmbigCell {
    pub(super) cell: u32,
    pub(super) fcnt0: u64,
    pub(super) bins0: [u32; 5],
    pub(super) n1: u64,
    pub(super) bins1: [u32; 5],
    pub(super) agg_mask: u64,
}

pub(super) struct ResolveAmbiguousArgs<'a0, 'a1> {
    pub(super) ctx: &'a0 mut CTwoPreaggCtx,
    pub(super) o: *const CSiftF2GranOffer,
    pub(super) cd: *const CSiftPreaggCubeDesc,
    pub(super) gran: *const CPreaggGran,
    pub(super) sub_dim: usize,
    pub(super) subtract: bool,
    pub(super) ambig: &'a1 [AmbigCell],
    pub(super) zmask: *mut u64,
    pub(super) err: *mut SiftErrBuf,
}

pub(super) unsafe fn resolve_ambiguous_null_sub_cells(
    ResolveAmbiguousArgs {
        ctx,
        o,
        cd,
        gran,
        sub_dim,
        subtract,
        ambig,
        zmask,
        err,
    }: ResolveAmbiguousArgs<'_, '_>,
) -> bool {
    unsafe {
        if subtract || o.is_null() || cd.is_null() || gran.is_null() || ambig.is_empty() {
            return false;
        }
        let offer = &*o;
        if offer.rel.is_null()
            || offer.part.is_null()
            || offer.gd.is_null()
            || offer.schema.is_null()
            || (offer.vis != SIFT_GVIS_SETTLED && offer.vis != SIFT_GVIS_HEAP as u32)
            || !offer.dead.is_null()
            || offer.pend_hit
            || !offer.patch.is_null()
            || !offer.phys.is_null()
        {
            return false;
        }
        let cdr = &*cd;
        if cdr.bin_meas == 0 || usize::from(cdr.bin_meas) > usize::from(cdr.nmeasures) {
            return false;
        }
        let bin_m = usize::from(cdr.bin_meas) - 1;
        let require_nonnull = if ctx.pb.nn_meas >= 0 {
            if ctx.pb.nn_meas as usize == bin_m {
                true
            } else {
                return false;
            }
        } else {
            false
        };
        let mk = cdr.meas_kind[bin_m];
        let is_float_meas = mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8;
        let is_int_meas = mk == SIFT_PMEAS_INT64 || mk == SIFT_PMEAS_NUM64;
        if !is_float_meas && !is_int_meas {
            return false;
        }
        let meas_leaf = c_int::from(cdr.meas_leaf[bin_m]);
        let sch = &*offer.schema;
        let dlp = ctx.pb.derived;
        let group_leaf = if !dlp.is_null() {
            dlh_list_group1(&(*dlp).hdr) - 1
        } else if !ctx.u.is_null() && !(*ctx.u).x.is_null() {
            (*(*ctx.u).x).elem.group_leaf
        } else {
            -1
        };
        if group_leaf < 0
            || group_leaf >= sch.ncols
            || meas_leaf < 0
            || meas_leaf >= sch.ncols
            || sift_f2_exc_has(
                ctx.pb.pbind.exc.cast(),
                ctx.pb.pbind.nexc,
                offer.g,
                group_leaf,
            )
            || sift_f2_exc_has(
                ctx.pb.pbind.exc.cast(),
                ctx.pb.pbind.nexc,
                offer.g,
                meas_leaf,
            )
        {
            return false;
        }

        let cnd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let mut scalar_plans: Vec<ColPlan> = Vec::new();
        let mut elem_plans: Vec<ElemPlan> = Vec::new();
        let mut sub_elem_idx: Option<usize> = None;
        let mut has_derived_dims = false;

        for d in 0..cnd {
            let dleaf = cdr.dim_leaf[d];
            let dk = cdr.dim_kind[d];
            if dleaf >= SIFT_DERIVED_LEAF_BASE {
                if dlp.is_null() || dk != SIFT_PDIM_DICT32 {
                    return false;
                }
                let out_idx = usize::from(dleaf - SIFT_DERIVED_LEAF_BASE);
                if out_idx >= 2 {
                    return false;
                }
                has_derived_dims = true;
                if d == sub_dim {
                    sub_elem_idx = Some(elem_plans.len());
                }
                elem_plans.push(ElemPlan::DerivedStr { dim: d, out_idx });
                continue;
            }
            let leaf = c_int::from(dleaf);
            if leaf < 0 || leaf >= sch.ncols {
                return false;
            }
            let col_def = &*sch.cols.add(leaf as usize);
            let Some(plan) = build_col_plan(d, leaf, dk, col_def.store) else {
                return false;
            };
            if i32::from(col_def.parent) == group_leaf {
                if d == sub_dim {
                    sub_elem_idx = Some(elem_plans.len());
                }
                elem_plans.push(ElemPlan::Col(plan));
            } else {
                if d == sub_dim {
                    return false;
                }
                scalar_plans.push(plan);
            }
        }
        let Some(sub_elem_pos) = sub_elem_idx else {
            return false;
        };

        let (fk_leaf, bypass_leaf, bypass_store, raw_leaves, n_out, lk_relid, lk_key1) =
            if has_derived_dims {
                let h = &(*dlp).hdr;
                let fk = dlh_fk_leaf(h);
                let byp = dlh_bypass_leaf(h);
                let raw = dlh_raw_key_leaf(h);
                let nout = dlh_n_out(h);
                let lrel = dlh_lookup_relid(h);
                let key1 = h.lk_key_attnum[1];
                let exc_has = |l: c_int| {
                    sift_f2_exc_has(ctx.pb.pbind.exc.cast(), ctx.pb.pbind.nexc, offer.g, l)
                };
                if fk < 0
                    || fk >= sch.ncols
                    || raw[0] < 0
                    || raw[0] >= sch.ncols
                    || (raw[1] >= 0 && raw[1] >= sch.ncols)
                    || (byp >= 0 && byp >= sch.ncols)
                    || nout == 0
                    || exc_has(fk)
                    || exc_has(raw[0])
                    || (raw[1] >= 0 && exc_has(raw[1]))
                    || (byp >= 0 && exc_has(byp))
                {
                    return false;
                }
                let bstore = if byp >= 0 {
                    (*sch.cols.add(byp as usize)).store
                } else {
                    0
                };
                (fk, byp, bstore, raw, nout, lrel, key1)
            } else {
                (-1, -1, 0, [-1, -1], 0, 0, 0)
            };

        let gr = &*gran;
        let mut cell_scalar_targets: Vec<Vec<TargetVal<'_>>> = Vec::with_capacity(ambig.len());
        let mut cell_elem_targets: Vec<Vec<TargetVal<'_>>> = Vec::with_capacity(ambig.len());
        for ac in ambig {
            let grp = &*pag_group(cdr, gr.cells, ac.cell);
            let mut st = Vec::with_capacity(scalar_plans.len());
            for &sp in &scalar_plans {
                let Some(tv) = resolve_target(sp.dim(), sp.is_str(), grp, &ctx.pb.dict) else {
                    return false;
                };
                st.push(tv);
            }
            cell_scalar_targets.push(st);

            let mut et = Vec::with_capacity(elem_plans.len());
            for (ei, &ep) in elem_plans.iter().enumerate() {
                if ei == sub_elem_pos {
                    et.push(TargetVal::Int(None));
                    continue;
                }
                let (dim, is_str) = match ep {
                    ElemPlan::Col(cp) => (cp.dim(), cp.is_str()),
                    ElemPlan::DerivedStr { dim, .. } => (dim, true),
                };
                let Some(tv) = resolve_target(dim, is_str, grp, &ctx.pb.dict) else {
                    return false;
                };
                et.push(tv);
            }
            cell_elem_targets.push(et);
        }

        let mut null_pred_plans: Vec<(c_int, u8, bool)> = Vec::new();
        if !ctx.u.is_null() {
            let ps = &(*ctx.u).ps;
            let npred = ps.npred.max(0) as usize;
            if !ps.pred.is_null() && npred > 0 {
                for k in 0..npred {
                    let p = &*ps.pred.add(k);
                    let want_null = if p.op == SIFT_COL_CMP_ISNULL {
                        true
                    } else if p.op == SIFT_COL_CMP_NOTNULL {
                        false
                    } else {
                        continue;
                    };
                    let leaf = p.col;
                    if leaf < 0 || leaf >= sch.ncols {
                        continue;
                    }
                    let col_def = &*sch.cols.add(leaf as usize);
                    if i32::from(col_def.parent) >= 0
                        || !matches!(
                            col_def.store,
                            SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8 | SIFT_COLS_STR
                        )
                    {
                        continue;
                    }
                    if !null_pred_plans
                        .iter()
                        .any(|&(l, _, w)| l == leaf && w == want_null)
                    {
                        null_pred_plans.push((leaf, col_def.store, want_null));
                    }
                }
            }
        }

        let list_bind = ctx.list_bind;
        let bin_masks = ctx.pb.bin_mask;
        let tmp_cx =
            sift_f2agg_mcxt_create(ptr::null_mut(), c"sift null sub resolve".as_ptr(), err);
        if tmp_cx.is_null() || err_failed(err) {
            return false;
        }
        let old_cx = sift_f2pg_two_mcxt_switch(tmp_cx);
        let mut out_overrides: Vec<NullSubBinOverride> = Vec::new();
        let ok = (|| -> bool {
            let mut lg = CSiftLazyGranule::default();
            let mut gv = [0u8; 64];
            sift_f2as_pg_lazy_gran_open(
                offer.rel,
                offer.part,
                offer.g,
                offer.gd,
                &mut lg,
                gv.as_mut_ptr().cast(),
                err,
            );
            if err_failed(err) {
                return false;
            }
            let mut chunks: Vec<c_int> = Vec::with_capacity(16);
            chunks.push(group_leaf + 1);
            chunks.push(meas_leaf + 1);
            for &sp in &scalar_plans {
                chunks.push(sp.leaf() + 1);
            }
            for &ep in &elem_plans {
                if let ElemPlan::Col(cp) = ep {
                    chunks.push(cp.leaf() + 1);
                }
            }
            for &(leaf, _, _) in &null_pred_plans {
                chunks.push(leaf + 1);
            }
            if has_derived_dims {
                chunks.push(fk_leaf + 1);
                if bypass_leaf >= 0 {
                    chunks.push(bypass_leaf + 1);
                }
                chunks.push(raw_leaves[0] + 1);
                if raw_leaves[1] >= 0 {
                    chunks.push(raw_leaves[1] + 1);
                }
            }
            chunks.sort_unstable();
            chunks.dedup();
            sift_f2as_pg_lazy_gran_load(
                offer.rel,
                &mut lg,
                chunks.as_ptr(),
                chunks.len() as c_int,
                err,
            );
            if err_failed(err) {
                return false;
            }
            let nrows = usize::from(lg.gd.nrows);
            if nrows == 0 {
                return false;
            }

            let mut layout = CSiftArrayLayout::default();
            let mut layout_ok = false;
            if sift_r3_granule_array_layout_valid(
                gv.as_ptr().cast(),
                group_leaf,
                ptr::addr_of_mut!(layout).cast(),
                ptr::null_mut(),
                &mut layout_ok,
            )
            .is_err()
                || !layout_ok
            {
                return false;
            }
            let n_elems = layout.n_elems as usize;
            let offsets = opt_slice(layout.offsets, nrows + 1);

            let mut decoded_scalars: Vec<DecodedCol> = Vec::with_capacity(scalar_plans.len());
            for &sp in &scalar_plans {
                let Some(dc) = decode_col(gv.as_ptr(), sp, nrows, false) else {
                    return false;
                };
                decoded_scalars.push(dc);
            }

            let mut decoded_null_preds: Vec<(Vec<bool>, bool)> =
                Vec::with_capacity(null_pred_plans.len());
            for &(leaf, store, want_null) in &null_pred_plans {
                let mut isnull = vec![false; nrows];
                if !read_col_nulls(gv.as_ptr(), leaf, store, nrows, &mut isnull) {
                    return false;
                }
                decoded_null_preds.push((isnull, want_null));
            }

            let mut cell_rows: Vec<Vec<usize>> = vec![Vec::new(); ambig.len()];
            let mut any_row_matched = false;
            for r in 0..nrows {
                if decoded_null_preds
                    .iter()
                    .any(|(isnull, want_null)| isnull[r] != *want_null)
                {
                    continue;
                }
                for ai in 0..ambig.len() {
                    if decoded_scalars
                        .iter()
                        .enumerate()
                        .all(|(si, ds)| col_matches(ds, r, &cell_scalar_targets[ai][si]))
                    {
                        cell_rows[ai].push(r);
                        any_row_matched = true;
                    }
                }
            }
            let total_matched_rows: usize = cell_rows.iter().map(Vec::len).sum();
            if !any_row_matched || n_elems == 0 || total_matched_rows > MAX_AMBIG_ROWS {
                return false;
            }

            let mut meas_len = 0i32;
            if sift_rs_granule_chunk_len(gv.as_ptr().cast(), meas_leaf, &mut meas_len).is_err()
                || meas_len as usize != n_elems
            {
                return false;
            }
            let mut meas_f8: Vec<f64> = Vec::new();
            let mut meas_i64: Vec<i64> = Vec::new();
            let mut meas_null = vec![false; n_elems];
            if is_float_meas {
                meas_f8.resize(n_elems, 0.0);
                if sift_rs_granule_f8(
                    gv.as_ptr().cast(),
                    meas_leaf,
                    meas_f8.as_mut_ptr(),
                    meas_null.as_mut_ptr(),
                )
                .is_err()
                {
                    return false;
                }
            } else {
                meas_i64.resize(n_elems, 0);
                if sift_rs_granule_ints(
                    gv.as_ptr().cast(),
                    meas_leaf,
                    meas_i64.as_mut_ptr(),
                    meas_null.as_mut_ptr(),
                )
                .is_err()
                {
                    return false;
                }
            }

            let mut decoded_elems: Vec<DecodedElem> = Vec::with_capacity(elem_plans.len());
            for &ep in &elem_plans {
                match ep {
                    ElemPlan::DerivedStr { out_idx, .. } => {
                        decoded_elems.push(DecodedElem::Derived(out_idx));
                    }
                    ElemPlan::Col(cp) => {
                        let Some(dc) = decode_col(gv.as_ptr(), cp, n_elems, true) else {
                            return false;
                        };
                        decoded_elems.push(DecodedElem::Col(dc));
                    }
                }
            }

            let mut fk_vals: Vec<i64> = Vec::new();
            let mut fk_null: Vec<bool> = Vec::new();
            let mut row_bypass: Vec<bool> = Vec::new();
            let mut raw_cols: [Vec<CSiftStrCell>; 2] = [Vec::new(), Vec::new()];
            if has_derived_dims {
                fk_vals.resize(nrows, 0);
                fk_null.resize(nrows, false);
                if sift_rs_granule_ints(
                    gv.as_ptr().cast(),
                    fk_leaf,
                    fk_vals.as_mut_ptr(),
                    fk_null.as_mut_ptr(),
                )
                .is_err()
                {
                    return false;
                }
                if bypass_leaf >= 0 {
                    let mut bnull = vec![false; nrows];
                    if !read_col_nulls(gv.as_ptr(), bypass_leaf, bypass_store, nrows, &mut bnull) {
                        return false;
                    }
                    let mut btags = vec![0u8; nrows];
                    let mut ntags = 0i32;
                    if sift_rs_granule_tags(
                        gv.as_ptr().cast(),
                        bypass_leaf,
                        btags.as_mut_ptr(),
                        &mut ntags,
                    )
                    .is_err()
                        || ntags as usize != nrows
                    {
                        return false;
                    }
                    row_bypass = bnull
                        .iter()
                        .zip(btags.iter())
                        .map(|(&nul, &tg)| key_row_present(nul, tg))
                        .collect();
                }
                for (i, &rl) in raw_leaves.iter().enumerate() {
                    if rl < 0 {
                        continue;
                    }
                    let Some(DecodedCol::Str(cells)) = decode_col(
                        gv.as_ptr(),
                        ColPlan::Str { dim: 0, leaf: rl },
                        n_elems,
                        true,
                    ) else {
                        return false;
                    };
                    raw_cols[i] = cells;
                }
            }

            let mut lookup_cache: *mut HostLookupCache = ptr::null_mut();
            let mut zmask_updates: Vec<(u32, u64)> = Vec::new();

            for (ai, ac) in ambig.iter().enumerate() {
                let mut check_fcnt0 = 0u64;
                let mut check_bins0 = [0u32; 5];
                let mut check_n1 = 0u64;
                let mut check_bins1 = [0u32; 5];
                let mut exact_counts = [0u64; TWO_MAX_AGGS];

                for &row in &cell_rows[ai] {
                    let e_lo = offsets[row] as usize;
                    let e_hi = offsets[row + 1] as usize;
                    if e_lo >= e_hi || e_hi > n_elems {
                        continue;
                    }
                    let bypass = has_derived_dims && bypass_leaf >= 0 && row_bypass[row];
                    let mut attr_p: *const c_char = ptr::null();
                    let mut attr_len: u32 = 0;
                    if has_derived_dims && !bypass && lk_relid != 0 && !fk_null[row] {
                        if lookup_cache.is_null() {
                            lookup_cache =
                                get_or_open_lookup_cache(list_bind, dlp, offer, &mut *err);
                            if lookup_cache.is_null() || err_failed(err) {
                                return false;
                            }
                        }
                        let mut attr_ptr = ptr::null();
                        if !sift_derived_cache_entity(lookup_cache, fk_vals[row], &mut attr_ptr) {
                            return false;
                        }
                        if !attr_ptr.is_null() {
                            let hdr = attr_ptr.cast::<DerivedStrHdr>();
                            attr_len = (*hdr).len;
                            attr_p = hdr.add(1).cast::<c_char>();
                        }
                    }

                    let mut has_arm0 = false;
                    let mut has_arm1 = false;
                    let mut avg0 = NullSubFactAvg::default();
                    let mut avg1 = NullSubFactAvg::default();

                    for e in e_lo..e_hi {
                        let mut derived_out: [Option<&[u8]>; 2] = [None, None];
                        if has_derived_dims {
                            let r0 = raw_cols[0][e];
                            let r1 = if raw_leaves[1] >= 0 {
                                raw_cols[1][e]
                            } else {
                                CSiftStrCell {
                                    p: ptr::null(),
                                    len: 0,
                                    isnull: true,
                                }
                            };
                            if bypass || lk_relid == 0 {
                                if n_out >= 1 {
                                    derived_out[0] = str_cell_bytes(r0);
                                }
                                if n_out >= 2 {
                                    derived_out[1] = str_cell_bytes(r1);
                                }
                            } else if !attr_p.is_null()
                                && !r0.isnull
                                && (lk_key1 == 0 || !r1.isnull)
                            {
                                if lookup_cache.is_null() {
                                    lookup_cache =
                                        get_or_open_lookup_cache(list_bind, dlp, offer, &mut *err);
                                    if lookup_cache.is_null() || err_failed(err) {
                                        return false;
                                    }
                                }
                                let lkey = CPdlLookupKey {
                                    p: [attr_p, r0.p, if r1.isnull { ptr::null() } else { r1.p }],
                                    len: [attr_len, r0.len, if r1.isnull { 0 } else { r1.len }],
                                    _pad: 0,
                                };
                                let mut scratch = CPdlLookupEntry {
                                    key: lkey,
                                    charge: 0,
                                    out: [ptr::null(); 2],
                                    dict_code: [0; 2],
                                    dict_gen: 0,
                                    found: false,
                                    invalid: false,
                                    _pad: [0; 2],
                                };
                                let entry = sift_derived_cache_probe(
                                    lookup_cache.cast(),
                                    &lkey,
                                    &mut scratch,
                                );
                                if !entry.is_null() {
                                    if (*entry).invalid {
                                        return false;
                                    }
                                    for (oi, slot) in
                                        derived_out.iter_mut().enumerate().take(n_out.min(2))
                                    {
                                        let op = (*entry).out[oi];
                                        if !op.is_null() {
                                            let hdr = op.cast::<DerivedStrHdr>();
                                            let olen = (*hdr).len as usize;
                                            *slot = Some(opt_slice(hdr.add(1).cast::<u8>(), olen));
                                        }
                                    }
                                }
                            }
                        }

                        let mut elem_matched = true;
                        let mut is_sub_null = false;
                        for (ei, de) in decoded_elems.iter().enumerate() {
                            if ei == sub_elem_pos {
                                is_sub_null = match de {
                                    DecodedElem::Derived(oi) => derived_out[*oi].is_none(),
                                    DecodedElem::Col(DecodedCol::Str(cells)) => cells[e].isnull,
                                    DecodedElem::Col(DecodedCol::Int(_, isnull)) => isnull[e],
                                    DecodedElem::Col(DecodedCol::NullFlag(_)) => false,
                                };
                                continue;
                            }
                            let ok_dim = match (de, &cell_elem_targets[ai][ei]) {
                                (DecodedElem::Derived(oi), TargetVal::Str(want)) => {
                                    derived_out[*oi] == *want
                                }
                                (DecodedElem::Col(dc), tv) => col_matches(dc, e, tv),
                                _ => false,
                            };
                            if !ok_dim {
                                elem_matched = false;
                                break;
                            }
                        }
                        if !elem_matched {
                            continue;
                        }
                        has_arm1 = true;
                        if is_sub_null {
                            has_arm0 = true;
                        }
                        if !meas_null[e] {
                            if is_float_meas {
                                let v = meas_f8[e];
                                avg1.add_f8(v);
                                if is_sub_null {
                                    avg0.add_f8(v);
                                }
                            } else {
                                let v = meas_i64[e];
                                avg1.add_i64(v);
                                if is_sub_null {
                                    avg0.add_i64(v);
                                }
                            }
                        }
                    }

                    if has_arm1 {
                        let b1 = avg1.finish_bin(cdr.bin_cut, is_float_meas);
                        if !require_nonnull || b1 < 5 {
                            check_n1 += 1;
                            if b1 < 5 {
                                check_bins1[b1] += 1;
                            }
                        }
                    }
                    if has_arm0 {
                        let b0 = avg0.finish_bin(cdr.bin_cut, is_float_meas);
                        let b1 = avg1.finish_bin(cdr.bin_cut, is_float_meas);
                        if !require_nonnull || b0 < 5 {
                            check_fcnt0 += 1;
                            if b0 < 5 {
                                check_bins0[b0] += 1;
                            }
                        }
                        let mut am = ac.agg_mask;
                        while am != 0 {
                            let j = am.trailing_zeros() as usize;
                            am &= am - 1;
                            if null_sub_review_in_a_minus_b(b0, b1, bin_masks[j], require_nonnull) {
                                exact_counts[j] += 1;
                            }
                        }
                    }
                }

                if check_fcnt0 != ac.fcnt0
                    || check_bins0 != ac.bins0
                    || check_n1 != ac.n1
                    || check_bins1 != ac.bins1
                {
                    return false;
                }

                let mut zm_add = 0u64;
                let mut am = ac.agg_mask;
                while am != 0 {
                    let j = am.trailing_zeros() as usize;
                    am &= am - 1;
                    let a = two_bin_count_sum(&ac.bins0, bin_masks[j], ac.fcnt0);
                    match classify_null_sub_exact_count(exact_counts[j], a) {
                        NullSubOverrideDisposition::ZeroArm0 => zm_add |= 1u64 << (j as u32),
                        NullSubOverrideDisposition::KeepArm0 => {}
                        NullSubOverrideDisposition::Override(exact_count) => {
                            out_overrides.push(NullSubBinOverride {
                                cell: ac.cell,
                                agg: j as u8,
                                _pad: [0; 3],
                                exact_count,
                            });
                        }
                    }
                }
                if zm_add != 0 {
                    zmask_updates.push((ac.cell, zm_add));
                }
            }

            for (cell, zm_add) in zmask_updates {
                *zmask.add(cell as usize) |= zm_add;
            }
            true
        })();

        sift_f2pg_two_mcxt_switch(old_cx);
        let _ = sift_host_pg_mcxt_delete(tmp_cx, err);
        if !ok || err_failed(err) {
            return false;
        }
        if !out_overrides.is_empty() {
            let ov_ptr = alloc_typed_mcxt::<NullSubBinOverride>(
                ptr::null_mut(),
                out_overrides.len(),
                0,
                false,
                &mut *err,
            );
            if ov_ptr.is_null() || err_failed(err) {
                return false;
            }
            sift_pg_base::guard::copy_opt(out_overrides.as_ptr(), ov_ptr, out_overrides.len());
            ctx.null_sub_overrides = ov_ptr;
            ctx.null_sub_noverrides = out_overrides.len() as u32;
        }
        true
    }
}
