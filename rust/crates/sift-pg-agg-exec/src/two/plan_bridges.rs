use crate::abi::bridges::{SiftRsTwoXdimKeysMatchArgs, sift_rs_two_xdim_keys_match};
use crate::abi::spec::{
    CSiftAggCall, CSiftAggExplainStats, CSiftAggExt, CSiftAggScanStats, CSiftAggSpec, CSiftAggXDim,
    SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
use crate::common::{agg_class_of_oid, opt_slice};
use crate::unnest::plan::sift_agg_elem_int_bits;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::slice;
use sift_agg_two::plan::{
    TwoCoversAllArgs, TwoExplainHasNonzeroArgs, TwoGenKeyMeta, TwoInnerSpecHeaderOkArgs,
    TwoPlanHeaderOkArgs, star_keeps_fact, two_arm_scope_cost, two_bin_op_of_name,
    two_common_key_mask, two_covers_all, two_explain_has_nonzero, two_ext_preserves_any_dim,
    two_gen_fits_generic_keys, two_guard_blocks_dim, two_inner_spec_header_ok,
    two_map_inner_elem_agg, two_mapping_entity_dim, two_plan_header_ok,
};
/// C-ABI mirror of `TwoGenKeyMeta` (`src/agg/two/cost.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoGenKeyMeta {
    pub is_generic: bool,
    pub is_text: bool,
    pub typbyval: bool,
    pub avg_width: i32,
}
/// C-ABI mirror of `TwoSummaryMemo` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoSummaryMemo {
    pub oid: [u32; 32],
    pub share: [f64; 32],
    pub read_cost: [f64; 32],
    pub n: c_int,
}
type DimCompatCb = unsafe fn(*mut c_void, c_int, c_int) -> bool;
pub fn sift_rs_two_gen_fits_generic(
    keyed_sets: c_int,
    naggs: c_int,
    ngenref: c_int,
    cells: f64,
    groups: f64,
    avail: f64,
    keys: &[CTwoGenKeyMeta],
) -> bool {
    let metas: Vec<TwoGenKeyMeta> = keys
        .iter()
        .map(|k| TwoGenKeyMeta {
            is_generic: k.is_generic,
            is_text: k.is_text,
            typbyval: k.typbyval,
            avg_width: k.avg_width,
        })
        .collect();
    two_gen_fits_generic_keys(keyed_sets, naggs, ngenref, cells, groups, avail, &metas)
}
pub unsafe fn sift_rs_two_common_key_mask(spec: *const CSiftAggSpec) -> u32 {
    if spec.is_null() {
        return 0;
    }
    let (nkeys, masks) = unsafe {
        let sp = &*spec;
        (sp.nkeys, opt_slice(sp.set_mask, sp.nsets.max(0) as usize))
    };
    two_common_key_mask(nkeys, masks)
}
pub unsafe fn sift_rs_two_memo_find(memo: *const CTwoSummaryMemo, sum_oid: u32) -> c_int {
    if memo.is_null() || sum_oid == 0 {
        return -1;
    }
    let m = unsafe { &*memo };
    let n = m.n.clamp(0, 32) as usize;
    for j in 0..n {
        if m.oid[j] == sum_oid {
            return j as i32;
        }
    }
    -1
}
pub unsafe fn sift_rs_two_memo_put(
    memo: *mut CTwoSummaryMemo,
    sum_oid: u32,
    stored: f64,
    read_cost: f64,
) {
    if memo.is_null() || sum_oid == 0 {
        return;
    }
    let m = unsafe { &mut *memo };
    if m.n >= 0 && (m.n as usize) < 32 {
        let i = m.n as usize;
        m.oid[i] = sum_oid;
        m.share[i] = stored;
        m.read_cost[i] = read_cost;
        m.n += 1;
    }
}
pub unsafe fn sift_rs_two_arm_scope_cost(
    arm_rows: f64,
    stored: f64,
    read_cost: f64,
    stream_cost: f64,
    fold_cells_out: &mut f64,
) -> f64 {
    let (fc, cost) = two_arm_scope_cost(arm_rows, stored, read_cost, stream_cost);
    unsafe { sift_pg_base::guard::write_opt(fold_cells_out, fc) };
    cost
}
pub fn sift_rs_two_accum_arm_stats(ex: &mut CSiftAggExplainStats, st: &CSiftAggScanStats) {
    let (e, s) = (&mut *ex, &*st);
    e.grans_scanned = e.grans_scanned.wrapping_add(s.grans);
    e.grans_threaded = e.grans_threaded.wrapping_add(s.grans_threaded);
    e.grans_replayed = e.grans_replayed.wrapping_add(s.grans_replayed);
    e.grans_pruned_zone = e.grans_pruned_zone.wrapping_add(s.grans_pruned_zone);
    e.grans_pruned_skip = e.grans_pruned_skip.wrapping_add(s.grans_pruned_skip);
    e.grans_pruned_dict = e.grans_pruned_dict.wrapping_add(s.grans_pruned_dict);
    e.grans_pruned_search = e.grans_pruned_search.wrapping_add(s.grans_pruned_search);
    e.grans_pruned_router = e.grans_pruned_router.wrapping_add(s.grans_pruned_router);
    e.grans_preagg = e.grans_preagg.wrapping_add(s.grans_preagg);
    e.grans_preagg_delta = e.grans_preagg_delta.wrapping_add(s.grans_preagg_delta);
    e.grans_preagg_super = e.grans_preagg_super.wrapping_add(s.grans_preagg_super);
    e.grans_preagg_net = e.grans_preagg_net.wrapping_add(s.grans_preagg_net);
    e.grans_except_read = e.grans_except_read.wrapping_add(s.grans_except_read);
    e.grans_reread = e.grans_reread.wrapping_add(s.grans_reread);
    e.sparse_decodes = e.sparse_decodes.wrapping_add(s.sparse_decodes);
}
pub unsafe fn sift_rs_two_explain_has_stats(ex: *const CSiftAggExplainStats) -> bool {
    unsafe { ex.as_ref() }.is_some_and(|e| {
        two_explain_has_nonzero(TwoExplainHasNonzeroArgs {
            grans_scanned: e.grans_scanned,
            grans_pruned_zone: e.grans_pruned_zone,
            grans_pruned_skip: e.grans_pruned_skip,
            grans_pruned_search: e.grans_pruned_search,
            grans_pruned_dict: e.grans_pruned_dict,
            grans_pruned_router: e.grans_pruned_router,
            grans_preagg: e.grans_preagg,
            spill_count: e.spill_count,
            peak_mem_bytes: e.peak_mem_bytes,
            budget_mem_bytes: e.budget_mem_bytes,
        })
    })
}
pub unsafe fn sift_rs_two_star_dims_compat(
    x: *const CSiftAggExt,
    y: *const CSiftAggExt,
    npa: c_int,
    npb: c_int,
    cb_ctx: *mut c_void,
    compat_cb: DimCompatCb,
) -> bool {
    unsafe {
        if x.is_null() || y.is_null() {
            return false;
        }
        let (xe, ye) = (&*x, &*y);
        let nx = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
        let ny = ye.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
        if (npa as usize) < nx || (npb as usize) < ny {
            return false;
        }
        let xm: [u32; SIFT_STAR_MAX_DIMS] = core::array::from_fn(|i| xe.dim[i].mode);
        let ym: [u32; SIFT_STAR_MAX_DIMS] = core::array::from_fn(|i| ye.dim[i].mode);
        if two_ext_preserves_any_dim(&xm[..nx]) || two_ext_preserves_any_dim(&ym[..ny]) {
            return false;
        }
        let mut matched = 0u32;
        for d in 0..nx {
            if star_keeps_fact(xe.dim[d].mode) {
                continue;
            }
            if !xe.on[d].is_null() {
                return false;
            }
            let mut found = false;
            for j in 0..ny {
                if ((matched >> j) & 1) != 0 || !ye.on[j].is_null() {
                    continue;
                }
                if !(compat_cb(cb_ctx, d as i32, j as i32)) {
                    continue;
                }
                matched |= 1u32 << j;
                found = true;
                break;
            }
            if !found {
                return false;
            }
        }
        for j in 0..ny {
            if !star_keeps_fact(ye.dim[j].mode) && ((matched >> j) & 1) == 0 {
                return false;
            }
        }
        true
    }
}
pub unsafe fn sift_rs_two_bin_op_of(name: *const c_char, swapped: bool, op_out: &mut u8) -> bool {
    if name.is_null() {
        return false;
    }
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    let Some(op) = two_bin_op_of_name(bytes, swapped) else {
        return false;
    };
    *op_out = op;
    true
}
pub fn sift_rs_two_is_mapped_pres_rcol(x: &CSiftAggExt, rcol: c_int) -> bool {
    use crate::consts::SIFT_AGG_XFLAG_VATT;
    use crate::consts::SIFT_AGG_XTESTS;
    use sift_abi::pg::BOOLOID;
    use sift_pg_base::abi::consts::SAGG_SRC_ATTR;
    if rcol < 0 {
        return false;
    }
    let xe = x;
    if rcol >= xe.nrcol {
        return false;
    }
    let c = &xe.rcol[rcol as usize];
    let is_flag = c.src == SAGG_SRC_ATTR
        && c.attno >= SIFT_AGG_XFLAG_VATT
        && c.attno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS as i32;
    c.src == SAGG_SRC_ATTR
        && c.derive == 0
        && c.jtype
        && c.typid == BOOLOID
        && c.jleaf > 0
        && c.jmember == 0
        && !c.jint
        && !is_flag
}
pub unsafe fn sift_rs_two_mapping_entity_dim(
    key_mask: u32,
    keys: *const crate::shared::exec_vexpr_expr_str::CSiftAggCol,
    dims: u32,
) -> c_int {
    if keys.is_null() {
        return -1;
    }
    let ks = unsafe { slice::from_raw_parts(keys, SIFT_STAR_MAX_KEYS) };
    let srcs: [u32; SIFT_STAR_MAX_KEYS] = core::array::from_fn(|i| ks[i].src);
    let kdims: [i32; SIFT_STAR_MAX_KEYS] = core::array::from_fn(|i| ks[i].dim);
    two_mapping_entity_dim(key_mask, &srcs, &kdims, SIFT_STAR_MAX_DIMS as i32, dims)
}
pub unsafe fn sift_rs_two_arm_summary_oid(ispec: *const CSiftAggSpec) -> u32 {
    if ispec.is_null() {
        return 0;
    }
    unsafe {
        let sp = &*ispec;
        if !sp.route.is_null() {
            #[repr(C)]
            struct RouteHead {
                summary_oid: u32,
                _ord: c_int,
                keys: *const c_void,
            }
            let r = &*sp.route.cast::<RouteHead>();
            if !r.keys.is_null() && r.summary_oid != 0 {
                return r.summary_oid;
            }
        }
        if sp.derived_list_preagg != 0 {
            return sp.derived_list_preagg;
        }
        if sp.derived_preagg != 0 {
            return sp.derived_preagg;
        }
        0
    }
}
pub unsafe fn sift_two_xdim_keys_match(
    xd: *const CSiftAggXDim,
    yd: *const CSiftAggXDim,
    require_plain_attr: bool,
) -> bool {
    if xd.is_null() || yd.is_null() {
        return false;
    }
    unsafe {
        let (a, b) = (&*xd, &*yd);
        sift_rs_two_xdim_keys_match(SiftRsTwoXdimKeysMatchArgs {
            x_mode: a.mode,
            y_mode: b.mode,
            x_nkeys: a.nkeys,
            y_nkeys: b.nkeys,
            x_null_safe: a.null_safe,
            y_null_safe: b.null_safe,
            keeps_fact: star_keeps_fact(a.mode),
            require_plain_attr,
            x_kx: a.kx.as_ptr(),
            y_kx: b.kx.as_ptr(),
            x_fsrc: a.fsrc.as_ptr(),
            y_fsrc: b.fsrc.as_ptr(),
            x_fatt: a.fatt.as_ptr(),
            y_fatt: b.fatt.as_ptr(),
            x_ftype: a.ftype.as_ptr(),
            y_ftype: b.ftype.as_ptr(),
        })
    }
}
pub unsafe fn sift_rs_two_inner_header_ok(
    inner: *const CSiftAggSpec,
    allow_vqual: bool,
    allow_month: bool,
    allow_ext: bool,
) -> bool {
    if inner.is_null() {
        return false;
    }
    let sp = unsafe { &*inner };
    two_inner_spec_header_ok(TwoInnerSpecHeaderOkArgs {
        allow_ext,
        allow_month,
        allow_vqual,
        nfilters: sp.nfilters,
        nbins: sp.nbins,
        nfuncs: sp.nfuncs,
        nderive: sp.nderive,
        nsets: sp.nsets,
        has_text_queries: !sp.text_queries.is_null(),
        has_jsonqual: !sp.jsonqual.is_null(),
        has_vqual: !sp.vqual.is_null(),
        has_genref: !sp.genref.is_null(),
        constant_groups: sp.constant_groups,
        lock_k: sp.lock_k as i32,
        rows: sp.rows,
        affine: sp.affine,
        tid_range: sp.tid_range,
        has_indexqual: !sp.indexqual.is_null(),
    })
}
pub unsafe fn sift_rs_two_elem_cols_ok(x: *const CSiftAggExt) -> bool {
    use crate::consts::SIFT_AGG_ORD_LEAF;
    if x.is_null() {
        return false;
    }
    unsafe {
        let xe = &*x;
        let nc = xe.elem.ncols.clamp(0, 64) as usize;
        for c in 0..nc {
            if xe.elem.col_leaf[c] == SIFT_AGG_ORD_LEAF
                || xe.elem.col_kind[c]
                || sift_agg_elem_int_bits(&xe.elem, c as i32) > 0
            {
                return false;
            }
        }
        true
    }
}
pub unsafe fn sift_rs_two_plan_header_ok(
    outer: *const CSiftAggSpec,
    inner: *const CSiftAggSpec,
    allow_ext: bool,
) -> bool {
    if outer.is_null() || inner.is_null() {
        return false;
    }
    let (o, i) = unsafe { (&*outer, &*inner) };
    two_plan_header_ok(TwoPlanHeaderOkArgs {
        allow_ext,
        outer_naggs: o.naggs,
        outer_nkeys: o.nkeys,
        inner_nkeys: i.nkeys,
        outer_nfilters: o.nfilters,
        outer_nbins: o.nbins,
        outer_nfuncs: o.nfuncs,
        outer_nsets: o.nsets,
        outer_nderive: o.nderive,
        outer_constant_groups: o.constant_groups,
        outer_lock_k: o.lock_k as i32,
    })
}
pub fn sift_rs_two_map_inner_elem_agg(
    oa: &CSiftAggCall,
    ia: &CSiftAggCall,
    src_out: &mut u32,
    ecol_out: &mut c_int,
) -> bool {
    let (o, i) = (oa, ia);
    let (src, ecol) = two_map_inner_elem_agg(
        o.kind,
        o.arg.typid,
        agg_class_of_oid(o.arg.typid),
        i.kind,
        i.arg.src,
        i.arg.slot,
    );
    if src == 0 {
        return false;
    }
    *src_out = src;
    *ecol_out = ecol;
    true
}
#[derive(Debug)]
pub struct SiftRsTwoCoversAllArgs {
    pub inner_elem: u64,
    pub common_elem: u64,
    pub inner_rdim: u32,
    pub common_rdim: u32,
    pub inner_month: bool,
    pub common_month: bool,
    pub multi_in_collapses: bool,
    pub outer_nsets: c_int,
    pub lookup_group_pay: *const u32,
    pub outer_lookup_pay: *const u32,
}
pub unsafe fn sift_rs_two_covers_all(
    SiftRsTwoCoversAllArgs {
        inner_elem,
        common_elem,
        inner_rdim,
        common_rdim,
        inner_month,
        common_month,
        multi_in_collapses,
        outer_nsets,
        lookup_group_pay,
        outer_lookup_pay,
    }: SiftRsTwoCoversAllArgs,
) -> bool {
    let (gp, op) = unsafe {
        (
            opt_slice(lookup_group_pay, SIFT_STAR_MAX_DIMS),
            opt_slice(outer_lookup_pay, SIFT_STAR_MAX_DIMS),
        )
    };
    two_covers_all(TwoCoversAllArgs {
        inner_elem,
        common_elem,
        inner_rdim,
        common_rdim,
        inner_month,
        common_month,
        multi_in_collapses,
        outer_nsets,
        lookup_group_pay: gp,
        outer_lookup_pay: op,
    })
}
pub unsafe fn sift_rs_two_guard_blocks_dim(x: *const CSiftAggExt, d: c_int) -> bool {
    if x.is_null() || d < 0 {
        return false;
    }
    let xe = unsafe { &*x };
    let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
    let guards: [u32; SIFT_STAR_MAX_DIMS] = core::array::from_fn(|i| xe.dim[i].guard_dims);
    two_guard_blocks_dim(&guards[..nd], d)
}
pub unsafe fn sift_rs_two_cohort_xdims_match(x: *const CSiftAggExt, y: *const CSiftAggExt) -> bool {
    if x.is_null() || y.is_null() {
        return false;
    }
    unsafe {
        let (xe, ye) = (&*x, &*y);
        if xe.ndims != ye.ndims || xe.ndims < 0 {
            return false;
        }
        let nd = xe.ndims.min(SIFT_STAR_MAX_DIMS as i32) as usize;
        for d in 0..nd {
            if !sift_two_xdim_keys_match(&xe.dim[d], &ye.dim[d], false) {
                return false;
            }
        }
        true
    }
}
pub fn sift_rs_two_add_group_stats(
    ex: &mut CSiftAggExplainStats,
    puts: u64,
    bytes: u64,
    parts: u64,
    peak: u64,
    budget: u64,
    sum_peak: bool,
) {
    let e = &mut *ex;
    e.spill_count = e.spill_count.wrapping_add(puts);
    e.spill_bytes = e.spill_bytes.wrapping_add(bytes);
    e.spill_partitions = e.spill_partitions.wrapping_add(parts);
    e.peak_mem_bytes = if sum_peak {
        e.peak_mem_bytes.wrapping_add(peak)
    } else {
        e.peak_mem_bytes.max(peak)
    };
    e.budget_mem_bytes = e.budget_mem_bytes.max(budget);
}
