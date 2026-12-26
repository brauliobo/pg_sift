//! Thin FFI bridges for `src/agg/two/{cost,disjoint,exec_join}.c` and
//! `src/agg/unnest/{cells_two,cells_two_dead}.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_agg_two::plan_helpers`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::slice;

use sift_agg_two::plan_helpers::{
    TwoGenKeyMeta, star_keeps_fact, two_arm_raw_cost, two_arm_scope_cost, two_arm_stored_blend,
    two_arm_stored_fallback_cost, two_bin_op_of_name, two_common_key_mask, two_covers_all,
    two_explain_has_nonzero, two_ext_preserves_any_dim, two_gen_avail_mem,
    two_gen_fits_generic_keys, two_gen_unkeyed_fits, two_guard_blocks_dim,
    two_inner_spec_header_ok, two_map_inner_elem_agg, two_mapping_entity_dim, two_plan_header_ok,
};

use crate::agg::exec::abi::bridges::sift_rs_two_xdim_keys_match;
use crate::agg::exec::abi::spec::{
    CSiftAggCall, CSiftAggExplainStats, CSiftAggExt, CSiftAggScanStats, CSiftAggSpec, CSiftAggXDim,
    SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
use crate::agg::exec::common::agg_class_of_oid;
use crate::agg::exec::common::opt_slice;
use crate::agg::exec::unnest::plan::sift_agg_elem_int_bits;

/// C-ABI mirror of `TwoGenKeyMeta` (`src/agg/two/cost.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoGenKeyMeta {
    pub is_generic: bool,
    pub is_text: bool,
    pub typbyval: bool,
    pub avg_width: i32,
}

/// C-ABI mirror of `TwoSummaryMemo` (`src/agg/two/plan_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoSummaryMemo {
    pub oid: [u32; 32],
    pub share: [f64; 32],
    pub read_cost: [f64; 32],
    pub n: c_int,
}

type DimCompatCb = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> bool;

pub(crate) fn sift_rs_two_gen_avail_mem(
    hash_limit: u64,
    work_mem_kb: c_int,
    has_dist: bool,
) -> f64 {
    two_gen_avail_mem(hash_limit, work_mem_kb, has_dist)
}

pub(crate) fn sift_rs_two_gen_unkeyed_fits(ngenref: c_int, nsets: c_int, avail: f64) -> bool {
    two_gen_unkeyed_fits(ngenref, nsets, avail)
}

/// Evaluates `sift_two_gen_fits` memory model for generic-key plans (`src/agg/two/cost.c`).
///
/// # Safety
/// `keys` must cover `nkeys` entries.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_gen_fits_generic(
    keyed_sets: c_int,
    naggs: c_int,
    ngenref: c_int,
    cells: f64,
    groups: f64,
    avail: f64,
    keys: *const CTwoGenKeyMeta,
    nkeys: c_int,
) -> bool {
    // SAFETY: caller provides `nkeys` valid entries.
    let raw = unsafe { opt_slice(keys, nkeys.max(0) as usize) };
    let metas: Vec<TwoGenKeyMeta> = raw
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

/// Computes `common_mask` across grouping sets of `spec` (`src/agg/two/disjoint.c`).
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
pub(crate) unsafe fn sift_rs_two_common_key_mask(spec: *const CSiftAggSpec) -> u32 {
    if spec.is_null() {
        return 0;
    }
    // SAFETY: `spec` is valid and `set_mask` covers `nsets`.
    let (nkeys, masks) = unsafe {
        let sp = &*spec;
        (sp.nkeys, opt_slice(sp.set_mask, sp.nsets.max(0) as usize))
    };
    two_common_key_mask(nkeys, masks)
}

/// Looks up `sum_oid` in `TwoSummaryMemo`; returns index or `-1`.
///
/// # Safety
/// `memo` may be null or valid.
pub(crate) unsafe fn sift_rs_two_memo_find(memo: *const CTwoSummaryMemo, sum_oid: u32) -> c_int {
    if memo.is_null() || sum_oid == 0 {
        return -1;
    }
    // SAFETY: `memo` is valid.
    let m = unsafe { &*memo };
    let n = m.n.clamp(0, 32) as usize;
    for j in 0..n {
        if m.oid[j] == sum_oid {
            return j as c_int;
        }
    }
    -1
}

/// Inserts `(sum_oid, stored, read_cost)` into `TwoSummaryMemo` if space remains.
///
/// # Safety
/// `memo` may be null or writable.
pub(crate) unsafe fn sift_rs_two_memo_put(
    memo: *mut CTwoSummaryMemo,
    sum_oid: u32,
    stored: f64,
    read_cost: f64,
) {
    if memo.is_null() || sum_oid == 0 {
        return;
    }
    // SAFETY: `memo` is writable.
    let m = unsafe { &mut *memo };
    if m.n >= 0 && (m.n as usize) < 32 {
        let i = m.n as usize;
        m.oid[i] = sum_oid;
        m.share[i] = stored;
        m.read_cost[i] = read_cost;
        m.n += 1;
    }
}

pub(crate) fn sift_rs_two_arm_stored_blend(
    stored: f64,
    stored_read_cost: f64,
    stream_cost: f64,
    children_cost: f64,
) -> f64 {
    two_arm_stored_blend(stored, stored_read_cost, stream_cost, children_cost)
}

/// Computes scope arm `(fold_cells, total_cost)`.
///
/// # Safety
/// `fold_cells_out` must be writable when non-null.
pub(crate) unsafe fn sift_rs_two_arm_scope_cost(
    arm_rows: f64,
    stored: f64,
    read_cost: f64,
    stream_cost: f64,
    fold_cells_out: *mut f64,
) -> f64 {
    let (fc, cost) = two_arm_scope_cost(arm_rows, stored, read_cost, stream_cost);
    if !fold_cells_out.is_null() {
        // SAFETY: `fold_cells_out` is writable.
        unsafe { *fold_cells_out = fc };
    }
    cost
}

pub(crate) fn sift_rs_two_arm_stored_fallback_cost(
    cp_total_cost: f64,
    cp_rows: f64,
    cpu_tuple_cost: f64,
    stored: f64,
) -> f64 {
    two_arm_stored_fallback_cost(cp_total_cost, cp_rows, cpu_tuple_cost, stored)
}

pub(crate) fn sift_rs_two_arm_raw_cost(
    cp_total_cost: f64,
    cp_rows: f64,
    cpu_tuple_cost: f64,
) -> f64 {
    two_arm_raw_cost(cp_total_cost, cp_rows, cpu_tuple_cost)
}

/// Accumulates one arm's `SiftAggScanStats` into `SiftAggExplainStats` (`sift_two_explain_arms`).
///
/// # Safety
/// `ex` and `st` must be valid pointers.
pub(crate) unsafe fn sift_rs_two_accum_arm_stats(
    ex: *mut CSiftAggExplainStats,
    st: *const CSiftAggScanStats,
) {
    if ex.is_null() || st.is_null() {
        return;
    }
    // SAFETY: caller provides valid mutable `ex` and readable `st`.
    let (e, s) = unsafe { (&mut *ex, &*st) };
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

/// Checks whether `SiftAggExplainStats` has any non-zero explain fields (`sift_two_explain_arms`).
///
/// # Safety
/// `ex` must be valid.
pub(crate) unsafe fn sift_rs_two_explain_has_stats(ex: *const CSiftAggExplainStats) -> bool {
    // SAFETY: `ex` is null or valid.
    unsafe { ex.as_ref() }.is_some_and(|e| {
        two_explain_has_nonzero(
            e.grans_scanned,
            e.grans_pruned_zone,
            e.grans_pruned_skip,
            e.grans_pruned_search,
            e.grans_pruned_dict,
            e.grans_pruned_router,
            e.grans_preagg,
            e.spill_count,
            e.peak_mem_bytes,
            e.budget_mem_bytes,
        )
    })
}

/// Bipartite matcher for `star_filter_dims_compatible` (`src/agg/two/exec_join.c`).
///
/// # Safety
/// `x` and `y` must be valid `SiftAggExt`; `compat_cb` compares `(d, j)`.
pub(crate) unsafe fn sift_rs_two_star_dims_compat(
    x: *const CSiftAggExt,
    y: *const CSiftAggExt,
    npa: c_int,
    npb: c_int,
    cb_ctx: *mut c_void,
    compat_cb: DimCompatCb,
) -> bool {
    if x.is_null() || y.is_null() {
        return false;
    }
    // SAFETY: `x` and `y` are valid `SiftAggExt`.
    let (xe, ye) = unsafe { (&*x, &*y) };
    let nx = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize;
    let ny = ye.ndims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize;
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
            // SAFETY: invokes C `xdim_keys_match && same_star_dim_plan` callback.
            if !unsafe { compat_cb(cb_ctx, d as c_int, j as c_int) } {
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

/// Maps comparison op name to `SiftTwoBinOp` (`two_bin_op_of` in `src/agg/unnest/cells_two.c`).
///
/// # Safety
/// `name` must be NUL-terminated when non-null; `op_out` must be writable.
pub(crate) unsafe fn sift_rs_two_bin_op_of(
    name: *const c_char,
    flip: bool,
    op_out: *mut u8,
) -> bool {
    if name.is_null() || op_out.is_null() {
        return false;
    }
    // SAFETY: `name` is a valid C string and `op_out` is writable.
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    let Some(op) = two_bin_op_of_name(bytes, flip) else {
        return false;
    };
    // SAFETY: `op_out` is writable.
    unsafe { *op_out = op };
    true
}

/// Checks `is_mapped_pres_rcol` (`src/agg/unnest/cells_two_dead.c`).
///
/// # Safety
/// `x` must point to a valid `SiftAggExt`.
pub(crate) unsafe fn sift_rs_two_is_mapped_pres_rcol(x: *const CSiftAggExt, rcol: c_int) -> bool {
    use crate::abi::consts::SAGG_SRC_ATTR;
    use crate::agg::exec::consts::SIFT_AGG_XFLAG_VATT;
    use crate::agg::exec::consts::SIFT_AGG_XTESTS;
    use sift_abi::pg::BOOLOID;
    if x.is_null() || rcol < 0 {
        return false;
    }
    // SAFETY: `x` is valid.
    let xe = unsafe { &*x };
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

/// Computes `mapping_entity_dim` (`src/agg/unnest/cells_two_dead.c`).
///
/// # Safety
/// `keys` must cover `SIFT_STAR_MAX_KEYS` `SiftAggCol` entries.
pub(crate) unsafe fn sift_rs_two_mapping_entity_dim(
    key_mask: u32,
    keys: *const crate::agg::exec::vexpr::expr_str::CSiftAggCol,
    dims: u32,
) -> c_int {
    if keys.is_null() {
        return -1;
    }
    // SAFETY: `keys` covers `SIFT_STAR_MAX_KEYS` entries.
    let ks = unsafe { slice::from_raw_parts(keys, SIFT_STAR_MAX_KEYS) };
    let srcs: [u32; SIFT_STAR_MAX_KEYS] = core::array::from_fn(|i| ks[i].src);
    let kdims: [i32; SIFT_STAR_MAX_KEYS] = core::array::from_fn(|i| ks[i].dim);
    two_mapping_entity_dim(key_mask, &srcs, &kdims, SIFT_STAR_MAX_DIMS as i32, dims)
}

/// Returns the summary OID of a two-level arm (`arm_summary_oid` in `src/agg/two/disjoint.c`).
///
/// # Safety
/// `ispec` must point to a valid `SiftAggSpec`.
pub(crate) unsafe fn sift_rs_two_arm_summary_oid(ispec: *const CSiftAggSpec) -> u32 {
    if ispec.is_null() {
        return 0;
    }
    // SAFETY: `ispec` is valid; when `route` is non-null its first two fields are `(summary_oid: u32, ord: i32, keys: *mut c_void)`.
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

/// Direct C-ABI export of `sift_two_xdim_keys_match` (`src/agg/two/exec_int.h`).
///
/// # Safety
/// `xd` and `yd` must point to valid `SiftAggXDim` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_xdim_keys_match(
    xd: *const CSiftAggXDim,
    yd: *const CSiftAggXDim,
    require_plain_attr: bool,
) -> bool {
    if xd.is_null() || yd.is_null() {
        return false;
    }
    // SAFETY: `xd` and `yd` are valid `SiftAggXDim` structs.
    unsafe {
        let a = &*xd;
        let b = &*yd;
        sift_rs_two_xdim_keys_match(
            a.mode,
            b.mode,
            a.nkeys,
            b.nkeys,
            a.null_safe,
            b.null_safe,
            star_keeps_fact(a.mode),
            require_plain_attr,
            a.kx.as_ptr(),
            b.kx.as_ptr(),
            a.fsrc.as_ptr(),
            b.fsrc.as_ptr(),
            a.fatt.as_ptr(),
            b.fatt.as_ptr(),
            a.ftype.as_ptr(),
            b.ftype.as_ptr(),
        )
    }
}

/// Checks `two_inner_ok` spec header flags (`src/agg/unnest/cells_two.c`).
///
/// # Safety
/// `inner` must point to a valid `SiftAggSpec`.
pub(crate) unsafe fn sift_rs_two_inner_header_ok(
    inner: *const CSiftAggSpec,
    allow_vqual: bool,
    allow_month: bool,
    allow_ext: bool,
) -> bool {
    if inner.is_null() {
        return false;
    }
    // SAFETY: `inner` is valid.
    let sp = unsafe { &*inner };
    two_inner_spec_header_ok(
        allow_ext,
        allow_month,
        allow_vqual,
        sp.nfilters,
        sp.nbins,
        sp.nfuncs,
        sp.nderive,
        sp.nsets,
        !sp.text_queries.is_null(),
        !sp.jsonqual.is_null(),
        !sp.vqual.is_null(),
        !sp.genref.is_null(),
        sp.constant_groups,
        sp.lock_k as i32,
        sp.rows,
        sp.affine,
        sp.tid_range,
        !sp.indexqual.is_null(),
    )
}

/// Checks element columns loop in `two_inner_ok` (`src/agg/unnest/cells_two.c`).
///
/// # Safety
/// `x` must point to a valid `SiftAggExt`.
pub(crate) unsafe fn sift_rs_two_elem_cols_ok(x: *const CSiftAggExt) -> bool {
    use crate::agg::exec::consts::SIFT_AGG_ORD_LEAF;
    if x.is_null() {
        return false;
    }
    // SAFETY: `x` is valid.
    unsafe {
        let xe = &*x;
        let nc = xe.elem.ncols.clamp(0, 64) as usize;
        for c in 0..nc {
            if xe.elem.col_leaf[c] == SIFT_AGG_ORD_LEAF
                || xe.elem.col_kind[c]
                || sift_agg_elem_int_bits(&xe.elem, c as c_int) > 0
            {
                return false;
            }
        }
        true
    }
}

/// Checks `plan_two_cells` outer/inner header flags (`src/agg/unnest/cells_two.c`).
///
/// # Safety
/// `outer` and `inner` must point to valid `SiftAggSpec`.
pub(crate) unsafe fn sift_rs_two_plan_header_ok(
    outer: *const CSiftAggSpec,
    inner: *const CSiftAggSpec,
    allow_ext: bool,
) -> bool {
    if outer.is_null() || inner.is_null() {
        return false;
    }
    // SAFETY: `outer` and `inner` are valid.
    let (o, i) = unsafe { (&*outer, &*inner) };
    two_plan_header_ok(
        allow_ext,
        o.naggs,
        o.nkeys,
        i.nkeys,
        o.nfilters,
        o.nbins,
        o.nfuncs,
        o.nsets,
        o.nderive,
        o.constant_groups,
        o.lock_k as i32,
    )
}

/// Maps an outer `AVG`/`SUM`/`MIN`/`MAX` over an inner element aggregate (`two_map_agg`).
///
/// # Safety
/// `oa`, `ia`, `src_out`, and `ecol_out` must be valid pointers.
pub(crate) unsafe fn sift_rs_two_map_inner_elem_agg(
    oa: *const CSiftAggCall,
    ia: *const CSiftAggCall,
    src_out: *mut u32,
    ecol_out: *mut c_int,
) -> bool {
    if oa.is_null() || ia.is_null() {
        return false;
    }
    // SAFETY: `oa` and `ia` are valid.
    let (o, i) = unsafe { (&*oa, &*ia) };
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
    if !src_out.is_null() {
        // SAFETY: `src_out` is writable.
        unsafe { *src_out = src };
    }
    if !ecol_out.is_null() {
        // SAFETY: `ecol_out` is writable.
        unsafe { *ecol_out = ecol };
    }
    true
}

/// Computes `covers_all` in `plan_two_cells` (`src/agg/unnest/cells_two.c`).
///
/// # Safety
/// `lookup_group_pay` and `outer_lookup_pay` must cover `SIFT_STAR_MAX_DIMS` when non-null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_covers_all(
    inner_elem: u64,
    common_elem: u64,
    inner_rdim: u32,
    common_rdim: u32,
    inner_month: bool,
    common_month: bool,
    multi_in_collapses: bool,
    outer_nsets: c_int,
    lookup_group_pay: *const u32,
    outer_lookup_pay: *const u32,
) -> bool {
    // SAFETY: pointers are either null or cover `SIFT_STAR_MAX_DIMS` elements.
    let (gp, op) = unsafe {
        (
            opt_slice(lookup_group_pay, SIFT_STAR_MAX_DIMS),
            opt_slice(outer_lookup_pay, SIFT_STAR_MAX_DIMS),
        )
    };
    two_covers_all(
        inner_elem,
        common_elem,
        inner_rdim,
        common_rdim,
        inner_month,
        common_month,
        multi_in_collapses,
        outer_nsets,
        gp,
        op,
    )
}

/// Checks whether any dimension in `x` guards `d` (`sift_two_arm_star_open`).
///
/// # Safety
/// `x` must point to a valid `SiftAggExt`.
pub unsafe extern "C" fn sift_rs_two_guard_blocks_dim(x: *const CSiftAggExt, d: c_int) -> bool {
    if x.is_null() || d < 0 {
        return false;
    }
    // SAFETY: `x` is valid.
    let xe = unsafe { &*x };
    let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize;
    let guards: [u32; SIFT_STAR_MAX_DIMS] = core::array::from_fn(|i| xe.dim[i].guard_dims);
    two_guard_blocks_dim(&guards[..nd], d)
}

/// Checks whether `x` and `y` have matching star dim keys (`cohort_star_shareable`).
///
/// # Safety
/// `x` and `y` must be valid `SiftAggExt`.
pub unsafe extern "C" fn sift_rs_two_cohort_xdims_match(
    x: *const CSiftAggExt,
    y: *const CSiftAggExt,
) -> bool {
    if x.is_null() || y.is_null() {
        return false;
    }
    // SAFETY: `x` and `y` are valid `SiftAggExt`.
    unsafe {
        let (xe, ye) = (&*x, &*y);
        if xe.ndims != ye.ndims || xe.ndims < 0 {
            return false;
        }
        let nd = xe.ndims.min(SIFT_STAR_MAX_DIMS as c_int) as usize;
        for d in 0..nd {
            if !sift_two_xdim_keys_match(&xe.dim[d], &ye.dim[d], false) {
                return false;
            }
        }
        true
    }
}

/// Updates `SiftAggExplainStats` with one group's spill/memory stats (`two_add_group_stats`).
///
/// # Safety
/// `ex` must point to a valid `SiftAggExplainStats`.
pub(crate) unsafe fn sift_rs_two_add_group_stats(
    ex: *mut CSiftAggExplainStats,
    puts: u64,
    bytes: u64,
    parts: u64,
    peak: u64,
    budget: u64,
    sum_peak: bool,
) {
    if ex.is_null() {
        return;
    }
    // SAFETY: `ex` is writable.
    let e = unsafe { &mut *ex };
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
