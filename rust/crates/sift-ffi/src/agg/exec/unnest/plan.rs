//! Direct C-ABI exports and thin bridges for `src/agg/unnest/{pairs_host,plan,cells}.c`
//! and `src/agg/exec/scan.c`, backed by `#![forbid(unsafe_code)]` `sift_agg_exec::unnest_plan_exec`.

use crate::agg::exec::consts::SIFT_AGG_MAX_DERIVE;
use crate::agg::exec::par::wordsink::SAGG_SRC_ATTR;
use crate::agg::exec::sweep::state::SDB_OK;
use crate::agg::exec::unnest::tail::SVD_PG_EXPR;
use crate::agg2_planner_ffi::star_intersect::SAGG_SRC_ELEM;
use crate::r3_ajsp_ffi::unnest_pairs::{sift_rs_un_bs_set_all, sift_rs_un_emit_row_numbers};
use core::ffi::{c_int, c_void};
use core::slice;
use sift_abi::agg::SAGG_MAX;
use sift_abi::agg::SAGG_MIN;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::TEXTOID;

use sift_agg_exec::unnest_emit::unnest_slot_holds;
use sift_agg_exec::unnest_plan_exec::{
    cells_f2_input_ok, cells_spec_header_ok, cells_vqual_array_oid_ok, exec_has_count_rows,
    exec_path_avg_bounds_ok, exec_path_avg_needs_check, exec_rewrite_count_rows,
    unnest_bin_type_ok, unnest_col_pred, unnest_fn_late, unnest_match_type, unnest_native_map_cost,
    unnest_pairs_cost, unnest_reread_cost,
};

use crate::agg::exec::abi::spec::{
    CSiftAggCall, CSiftAggExt, CSiftAggSpec, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_DIMS,
    SIFT_STAR_MAX_KEYS,
};
use crate::agg::exec::abi::vec::{CSiftBatchSel, CSiftVec};
use crate::agg::exec::common::agg_class_of_oid;
use crate::agg::exec::common::opt_slice;
use crate::agg::exec::scan::gather::{sift_vec_gather, sift_vec_gather_nan};
use crate::agg::exec::unnest::emit::sift_rs_un_derive_clear;
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;

const SVD_ARITH: u32 = 5;
const SAGG_E_MEMBERS: u32 = 6;
const SAGG_E_EACH: u32 = 7;
const SAGG_V_RAW: u32 = 2;
const SAGG_V_INT2: u32 = 6;
const SAGG_V_INT4: u32 = 7;
use crate::agg::exec::consts::SIFT_AGG_ORD_LEAF;

/// C-ABI mirror of `SiftUnDeriveIns` (`src/agg/unnest/pairs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnDeriveIns {
    pub ncols: c_int,
    pub nel: c_int,
    pub nderive: c_int,
    pub late_elem: *const crate::agg::exec::abi::spec::CSiftAggXElem,
    pub nin: [c_int; SIFT_AGG_MAX_DERIVE],
    pub r#in: [*const c_int; SIFT_AGG_MAX_DERIVE],
}

/// C-ABI mirror of `SiftUnEmit` (`src/agg/unnest/pairs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnEmit {
    pub spec: *const CSiftAggSpec,
    pub x: *const CSiftAggExt,
    pub pipe: *mut c_void,
    pub rows: *mut c_void,
    pub obs: *mut CSiftBatchSel,
    pub ncols: c_int,
    pub nel: c_int,
    pub row_slot: c_int,
    pub tid_slot: c_int,
    pub ntests: c_int,
    pub tidv: *const CSiftVec,
    pub eused: *mut bool,
    pub flag_used: *mut bool,
    pub flagv: *const CSiftVec,
    pub nan_refused: *mut bool,
    pub arith: *mut c_void,
    pub pg: *mut *mut c_void,
    pub pgslot: *mut *mut c_int,
    pub months: *mut c_void,
    pub pgout: *mut c_void,
    pub out: *mut *mut CSiftVec,
    pub out_valid: *mut *mut u64,
    pub out_nan: *mut *mut u64,
    pub out_data: *mut *mut c_void,
    pub outv: *mut CSiftVec,
    pub pidx: *mut u32,
    pub eidx: *mut u32,
    pub probe: *mut c_void,
    pub econtext: *mut c_void,
}

#[inline]
unsafe fn sift_agg_refuse_nan(v: *const CSiftVec, bs: *mut CSiftBatchSel) {
    unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_refuse_nan(v, bs) };
}

/* ---- Direct C-ABI exports for src/agg/unnest/pairs_host.c (0 C lines!) ---- */

/// Direct C-ABI export of `sift_un_fn_late` (`src/agg/unnest/pairs.h`).
///
/// # Safety
/// `x` must point to a valid `SiftAggExt`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_fn_late(x: *const CSiftAggExt) -> bool {
    if x.is_null() {
        return false;
    }
    // SAFETY: `x` is a valid `SiftAggExt`.
    let xe = unsafe { &*x };
    let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize;
    let modes: [u32; SIFT_STAR_MAX_DIMS] = core::array::from_fn(|i| xe.dim[i].mode);
    unnest_fn_late(xe.elem.semi, &modes[..nd])
}

/// Direct C-ABI export of `sift_un_emit_row_numbers` (`src/agg/unnest/pairs.h`).
///
/// # Safety
/// `em` must be valid with `row_slot >= 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_row_numbers(em: *const CSiftUnEmit, m: u32) {
    if em.is_null() {
        return;
    }
    // SAFETY: caller provides a valid `SiftUnEmit` with initialized output arrays.
    unsafe {
        let e = &*em;
        let rs = e.row_slot as usize;
        sift_rs_un_emit_row_numbers(
            e.pidx,
            *e.out_data.add(rs),
            *e.out_valid.add(rs),
            e.outv.add(rs),
            m,
        );
    }
}

/// Direct C-ABI export of `sift_un_emit_gather_fact` (`src/agg/unnest/pairs.h`).
///
/// # Safety
/// `em` and `fact[..em.ncols]` must be valid.
pub unsafe extern "C" fn sift_un_emit_gather_fact(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    m: u32,
) {
    if em.is_null() || fact.is_null() {
        return;
    }
    // SAFETY: caller provides valid `SiftUnEmit` and `fact[..ncols]` vectors; none of these calls throw.
    unsafe {
        let e = &*em;
        sift_rs_un_bs_set_all(e.obs, m);
        for i in 0..(e.ncols.max(0) as usize) {
            let out_i = *e.out.add(i);
            sift_vec_gather(
                out_i,
                *e.out_valid.add(i),
                *e.out_data.add(i),
                fact.add(i),
                e.pidx,
                m,
            );
            sift_vec_gather_nan(out_i, *e.out_nan.add(i), fact.add(i), e.pidx, m);
            if *e.nan_refused.add(i) {
                sift_agg_refuse_nan(out_i, e.obs);
            }
        }
    }
}

/// Direct C-ABI export of `sift_agg_elem_int_bits` (`src/agg/unnest/jsonb.h`).
///
/// # Safety
/// `e` must point to a valid `SiftAggXElem`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_elem_int_bits(
    e: *const crate::agg::exec::abi::spec::CSiftAggXElem,
    c: c_int,
) -> c_int {
    if e.is_null() {
        return 0;
    }
    // SAFETY: `e` is valid.
    let el = unsafe { &*e };
    if el.r#fn != SAGG_E_EACH || c != 1 || el.vread < SAGG_V_INT2 {
        return 0;
    }
    if el.vread == SAGG_V_INT2 {
        16
    } else if el.vread == SAGG_V_INT4 {
        32
    } else {
        64
    }
}

/// Direct C-ABI export of `sift_agg_elem_read_type` (`src/agg/unnest/jsonb.h`).
///
/// # Safety
/// `e` must point to a valid `SiftAggXElem` with `c` in bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_elem_read_type(
    e: *const crate::agg::exec::abi::spec::CSiftAggXElem,
    c: c_int,
) -> u32 {
    if e.is_null() || c < 0 || (c as usize) >= 16 {
        return 0;
    }
    // SAFETY: `e` is valid and `c` is in `0..16`.
    let el = unsafe { &*e };
    let cu = c as usize;
    if el.col_valid_type[cu] != 0 {
        el.col_valid_type[cu]
    } else {
        // SAFETY: `e` is valid.
        if unsafe { sift_agg_elem_int_bits(e, c) } > 0 {
            FLOAT8OID
        } else {
            el.col_type[cu]
        }
    }
}

/// Direct C-ABI export of `sift_agg_elem_late` (`src/agg/unnest/jsonb.h`).
///
/// # Safety
/// `e` must point to a valid `SiftAggXElem` with `slot` in bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_elem_late(
    e: *const crate::agg::exec::abi::spec::CSiftAggXElem,
    slot: c_int,
) -> bool {
    if e.is_null() || slot < 0 || (slot as usize) >= 16 {
        return false;
    }
    // SAFETY: `e` is valid and `slot` is in `0..16`.
    let el = unsafe { &*e };
    let su = slot as usize;
    el.col_leaf[su] != SIFT_AGG_ORD_LEAF
        && if el.r#fn >= SAGG_E_EACH {
            slot == 1 && el.vread != SAGG_V_RAW
        } else {
            el.r#fn == SAGG_E_MEMBERS && el.col_type[su] != TEXTOID
        }
}

/// Direct C-ABI export of `sift_un_derive_clear` (`src/agg/unnest/pairs.h`).
///
/// # Safety
/// `di`, `read`, and `on` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_derive_clear(
    di: *const CSiftUnDeriveIns,
    read: *const *const c_void,
    on: *mut bool,
) {
    if di.is_null() {
        return;
    }
    // SAFETY: `di` is valid; forwards directly to `sift_rs_un_derive_clear`.
    unsafe {
        let d = &*di;
        let late_mask = if d.late_elem.is_null() {
            0u64
        } else {
            let el = &*d.late_elem;
            let mut mask = 0u64;
            for i in 0..(el.ncols.clamp(0, 16)) {
                if sift_agg_elem_late(d.late_elem, i) {
                    mask |= 1u64 << (i as u32);
                }
            }
            mask
        };
        sift_rs_un_derive_clear(
            d.ncols,
            d.nel,
            d.nderive,
            late_mask,
            !d.late_elem.is_null(),
            d.nin.as_ptr(),
            d.r#in.as_ptr(),
            read,
            on,
        );
    }
}

/// Gathers fact, element, flag, row_number, and tid vectors for `sift_un_emit_pairs` (non-throwing).
///
/// # Safety
/// `em`, `fact`, and `elems` must be valid.
pub(crate) unsafe fn sift_rs_un_gather_pair_vecs(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
) {
    if em.is_null() {
        return;
    }
    // SAFETY: all `sift_vec_gather` / `sift_un_emit_gather_fact` / `sift_un_emit_row_numbers` calls are non-throwing.
    unsafe {
        let e = &*em;
        let ncols = e.ncols.max(0) as usize;
        let nel = e.nel.max(0) as usize;
        let nderive = (*e.spec).nderive.max(0) as usize;
        let flag_base = ncols + nel + nderive;

        sift_un_emit_gather_fact(em, fact, m);
        for c in 0..nel {
            if *e.eused.add(c) {
                let s = ncols + c;
                sift_vec_gather(
                    *e.out.add(s),
                    *e.out_valid.add(s),
                    *e.out_data.add(s),
                    elems.add(c),
                    e.eidx,
                    m,
                );
            }
        }
        for k in 0..(e.ntests.max(0) as usize) {
            if *e.flag_used.add(k) {
                let s = flag_base + k;
                sift_vec_gather(
                    *e.out.add(s),
                    *e.out_valid.add(s),
                    *e.out_data.add(s),
                    e.flagv.add(k),
                    e.pidx,
                    m,
                );
            }
        }
    }
}

/// Gathers post-derive row_number and tid vectors for `sift_un_emit_pairs`.
///
/// # Safety
/// `em` must be valid.
pub(crate) unsafe fn sift_rs_un_gather_pair_tail(em: *const CSiftUnEmit, m: u32) {
    if em.is_null() {
        return;
    }
    // SAFETY: `em` has valid slots when `row_slot >= 0` / `tid_slot >= 0`.
    unsafe {
        let e = &*em;
        if e.row_slot >= 0 {
            sift_un_emit_row_numbers(em, m);
        }
        if e.tid_slot >= 0 {
            let s = e.tid_slot as usize;
            sift_vec_gather(
                *e.out.add(s),
                *e.out_valid.add(s),
                *e.out_data.add(s),
                e.tidv,
                e.pidx,
                m,
            );
        }
    }
}

/// Computes `on[0..nderive]` for `emit_late_pair` in `src/agg/unnest/pairs_host.c`.
///
/// # Safety
/// `di` and `on_out` must be valid; `outer_on` is null or covers `di.nderive`.
pub(crate) unsafe fn sift_rs_un_late_pair_derive_on(
    di: *const CSiftUnDeriveIns,
    late_elem_mask: u64,
    outer_on: *const bool,
    on_out: *mut bool,
) {
    if di.is_null() || on_out.is_null() {
        return;
    }
    // SAFETY: `di` and `on_out` cover `nderive`.
    unsafe {
        let d = &*di;
        let nd = d.nderive.clamp(0, SIFT_AGG_MAX_DERIVE as c_int) as usize;
        let on = slice::from_raw_parts_mut(on_out, nd);
        for idx in 0..nd {
            let mut ok = true;
            let nin = d.nin[idx].max(0) as usize;
            let ins = opt_slice(d.r#in[idx], nin);
            for &slot in ins {
                if !unnest_slot_holds(
                    d.ncols.max(0) as usize,
                    d.nel.max(0) as usize,
                    late_elem_mask,
                    on,
                    slot,
                    idx as i32,
                ) {
                    ok = false;
                    break;
                }
            }
            on[idx] = ok;
        }
        if !outer_on.is_null() {
            let oo = slice::from_raw_parts(outer_on, nd);
            for idx in 0..nd {
                on[idx] &= oo[idx];
            }
        }
    }
}

/* ---- src/agg/unnest/plan.c bridges ---- */

/// Checks `computes_only_months` directly on `const SiftAggSpec *` (`src/agg/unnest/plan.c`).
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
pub(crate) unsafe fn sift_rs_un_computes_only_months(spec: *const CSiftAggSpec) -> bool {
    if spec.is_null() {
        return false;
    }
    // SAFETY: `spec` and its `bin`/`key`/`derive` arrays cover their declared counts.
    unsafe {
        let s = &*spec;
        let bins = &s.bin[..s.nbins.clamp(0, 32) as usize];
        let keys = opt_slice(s.key, s.nkeys.max(0) as usize);
        let derives = &s.derive[..s.nderive.clamp(0, 64) as usize];
        for b in bins {
            let kidx = b.key as usize;
            if kidx >= keys.len() {
                return false;
            }
            if b.status != SDB_OK
                || b.origin != 0
                || !matches!(b.stride_us, 86_400_000_000 | -1 | -2 | -3 | -4)
                || !unnest_bin_type_ok(keys[kidx].typid)
            {
                return false;
            }
        }
        for d in derives {
            if d.kind != SVD_ARITH && d.kind != SVD_PG_EXPR {
                return false;
            }
        }
        for k in keys {
            if k.derive != 0 {
                let di = (k.derive - 1) as usize;
                if di >= derives.len() || derives[di].kind != SVD_PG_EXPR {
                    return false;
                }
            }
        }
        true
    }
}

/// Evaluates `table_datum`, `is_type_tag`, `is_untyped`, `is_non_native`, `is_non_native_qual`.
///
/// # Safety
/// `col` must point to a valid `SiftAggCol`.
pub(crate) unsafe fn sift_rs_un_col_pred(
    pred_kind: u32,
    col: *const CSiftAggCol,
    col_class: u32,
    exact_unnest_keys: bool,
) -> bool {
    if col.is_null() {
        return false;
    }
    // SAFETY: `col` is valid.
    let c = unsafe { &*col };
    unnest_col_pred(
        pred_kind,
        c.src,
        c.derive,
        c.attno as i16,
        c.typid,
        c.scale as i16,
        c.jleaf,
        c.jtype,
        c.jmember as u8,
        col_class,
        agg_class_of_oid(c.typid),
        exact_unnest_keys,
    )
}

/// Sets `group_leaf = -1` on `x.elem` and all `x.streams` (`rows_from_heap`).
///
/// # Safety
/// `x` must point to a valid mutable `SiftAggExt`.
pub(crate) unsafe fn sift_rs_un_rows_from_heap(x: *mut CSiftAggExt) {
    if x.is_null() {
        return;
    }
    // SAFETY: `x` is valid mutable `SiftAggExt`.
    unsafe {
        let xe = &mut *x;
        xe.elem.group_leaf = -1;
        let ns = xe.nstreams.clamp(0, xe.streams.len() as c_int) as usize;
        for s in 0..ns {
            xe.streams[s].group_leaf = -1;
        }
    }
}

/// Checks `sift_agg_unnest_match_type` (`src/agg/unnest/plan.c`).
pub(crate) fn sift_rs_un_match_type(typid: u32, base_typid: u32) -> bool {
    unnest_match_type(typid, base_typid, agg_class_of_oid(typid))
}

/// Computes `sift_agg_unnest_pairs_cost` (`src/agg/unnest/plan.c`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_un_pairs_cost(
    has_elem_rel: bool,
    elem_tuples: f64,
    input_rows: f64,
    has_dims: bool,
    rel_rows: f64,
    rel_tuples: f64,
    guess: f64,
    unnest_rows: f64,
    read_share: f64,
    res_qual: f64,
    heavy: c_int,
    cpu_operator_cost: f64,
    reread_cost_val: f64,
) -> f64 {
    unnest_pairs_cost(
        has_elem_rel,
        elem_tuples,
        input_rows,
        has_dims,
        rel_rows,
        rel_tuples,
        guess,
        unnest_rows,
        read_share,
        res_qual,
        heavy,
        cpu_operator_cost,
        reread_cost_val,
    )
}

/// Computes `reread_cost` (`src/agg/unnest/plan.c`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_un_reread_cost(
    group_leaf: c_int,
    unheld_rows: f64,
    heap_rows: bool,
    rel_tuples: f64,
    rel_rows: f64,
    fetch_cost: f64,
    fn_total_cost: f64,
    elem_rows: f64,
    cpu_tuple_cost: f64,
) -> f64 {
    unnest_reread_cost(
        group_leaf,
        unheld_rows,
        heap_rows,
        rel_tuples,
        rel_rows,
        fetch_cost,
        fn_total_cost,
        elem_rows,
        cpu_tuple_cost,
    )
}

/// Computes `native_map_cost` (`src/agg/unnest/plan.c`).
pub(crate) fn sift_rs_un_native_map_cost(
    native_read_cost: f64,
    fact_rows: f64,
    elem_total_cost: f64,
    per_row: f64,
    cpu_tuple_cost: f64,
    cpu_operator_cost: f64,
) -> f64 {
    unnest_native_map_cost(
        native_read_cost,
        fact_rows,
        elem_total_cost,
        per_row,
        cpu_tuple_cost,
        cpu_operator_cost,
    )
}

/* ---- src/agg/unnest/cells.c bridges ---- */

pub(crate) fn sift_rs_un_cells_vqual_oid_ok(vartype: u32, elem_type: u32) -> bool {
    cells_vqual_array_oid_ok(
        vartype,
        elem_type,
        agg_class_of_oid(vartype),
        agg_class_of_oid(elem_type),
    )
}

/// Checks `f2_input_ok` (`src/agg/unnest/cells.c`).
///
/// # Safety
/// `rc` must be valid; `dims_io` is null or writable.
pub(crate) unsafe fn sift_rs_un_cells_f2_input_ok(
    rc: *const CSiftAggCol,
    ldim: c_int,
    kdim: c_int,
    base_typid: u32,
    max_pay: c_int,
    attr_input_ok: bool,
    dims_io: *mut u64,
) -> bool {
    if rc.is_null() {
        return false;
    }
    // SAFETY: `rc` is valid and `dims_io` is writable when non-null.
    let (c, dims_opt) = unsafe {
        (
            &*rc,
            if dims_io.is_null() {
                None
            } else {
                Some(&mut *dims_io)
            },
        )
    };
    cells_f2_input_ok(
        c.src,
        c.derive,
        c.dim as i16,
        c.slot as i16,
        base_typid,
        ldim,
        kdim,
        max_pay as i16,
        attr_input_ok,
        dims_opt,
    )
}

/// Checks `spec_ok` header/ext/elem/agg invariants directly on `const SiftAggSpec *`.
///
/// # Safety
/// `spec` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_cells_spec_header_ok(
    spec: *const CSiftAggSpec,
    allow_vqual: bool,
    allow_month: bool,
    kdim: c_int,
    jexpr_len: c_int,
    resid_len: c_int,
    null_cast_raises: bool,
) -> bool {
    if spec.is_null() {
        return false;
    }
    // SAFETY: `spec` is valid.
    unsafe {
        let sp = &*spec;
        let has_ext = !sp.ext.is_null();
        let (
            unnest,
            group_leaf,
            ntests,
            has_resid,
            elem_left,
            elem_semi,
            elem_fn,
            has_jexpr,
            nrcol,
            ncols,
            leaves,
            kinds,
            int_bits,
        ) = if has_ext {
            let x = &*sp.ext;
            let nc = x.elem.ncols.clamp(0, 16) as usize;
            let mut lf = [0i32; 16];
            let mut kd = [false; 16];
            let mut ib = [0u32; 16];
            for c in 0..nc {
                lf[c] = x.elem.col_leaf[c];
                kd[c] = x.elem.col_kind[c];
                ib[c] = sift_agg_elem_int_bits(&x.elem, c as c_int) as u32;
            }
            (
                x.unnest,
                x.elem.group_leaf,
                x.ntests,
                !x.resid.is_null(),
                x.elem.left,
                x.elem.semi,
                x.elem.r#fn,
                !x.jexpr.is_null(),
                x.nrcol,
                nc,
                lf,
                kd,
                ib,
            )
        } else {
            (
                false,
                -1,
                0,
                false,
                false,
                false,
                0,
                false,
                0,
                0,
                [0; 16],
                [false; 16],
                [0; 16],
            )
        };
        cells_spec_header_ok(
            allow_vqual,
            allow_month,
            sp.nbins,
            sp.nfuncs,
            !sp.text_queries.is_null(),
            !sp.jsonqual.is_null(),
            !sp.vqual.is_null(),
            !sp.genref.is_null(),
            sp.constant_groups,
            sp.lock_k,
            sp.rows,
            sp.affine,
            sp.tid_range,
            !sp.indexqual.is_null(),
            sp.naggs,
            sp.nkeys,
            has_ext,
            unnest,
            group_leaf,
            ntests,
            has_resid,
            elem_left,
            elem_semi,
            null_cast_raises,
            elem_fn,
            kdim,
            has_jexpr,
            nrcol,
            jexpr_len,
            resid_len,
            SIFT_AGG_MAX_KEYS as c_int,
            &leaves[..ncols],
            &kinds[..ncols],
            &int_bits[..ncols],
        )
    }
}

/* ---- src/agg/exec/scan.c bridges ---- */

/// Checks whether `spec` contains any `SAGG_COUNT_ROWS` aggregate (`has_count_rows`).
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
pub unsafe extern "C" fn sift_rs_exec_has_count_rows(spec: *const CSiftAggSpec) -> bool {
    if spec.is_null() {
        return false;
    }
    // SAFETY: `spec` and `spec.agg[..naggs]` are valid.
    unsafe {
        let sp = &*spec;
        let aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        let kinds: Vec<u32> = aggs.iter().map(|a| a.kind).collect();
        exec_has_count_rows(&kinds)
    }
}

/// Rewrites `SAGG_COUNT_ROWS` -> `SAGG_COUNT_DISTINCT` in `aggs[..naggs]`.
///
/// # Safety
/// `aggs` must cover `naggs` writable entries.
pub unsafe extern "C" fn sift_rs_exec_rewrite_count_rows(aggs: *mut CSiftAggCall, naggs: c_int) {
    let n = naggs.max(0) as usize;
    if aggs.is_null() || n == 0 {
        return;
    }
    // SAFETY: caller provides `n` writable `SiftAggCall` entries.
    let slice = unsafe { slice::from_raw_parts_mut(aggs, n) };
    let mut kinds: Vec<u32> = slice.iter().map(|a| a.kind).collect();
    exec_rewrite_count_rows(&mut kinds);
    for (a, k) in slice.iter_mut().zip(kinds) {
        a.kind = k;
    }
}

/// Populates a `MIN`/`MAX` probe `SiftAggSpec` and `aggs_out` for `filtered_path_avg_safe`.
///
/// # Safety
/// `src`, `probe_out`, and `aggs_out` (size `2 * path_avgs`) must be valid.
pub unsafe extern "C" fn sift_rs_exec_init_path_avg_probe(
    src: *const CSiftAggSpec,
    probe_out: *mut CSiftAggSpec,
    aggs_out: *mut CSiftAggCall,
) -> c_int {
    if src.is_null() || probe_out.is_null() || aggs_out.is_null() {
        return 0;
    }
    // SAFETY: `src` is valid and `probe_out`/`aggs_out` are writable.
    unsafe {
        let sp = &*src;
        let aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        let mut n = 0usize;
        for a in aggs {
            if exec_path_avg_needs_check(a.arg.jleaf, a.arg.typid, a.kind) {
                let mut base = *a;
                base.restype = FLOAT8OID;
                base.nxcols = 0;
                base.kind = SAGG_MIN;
                *aggs_out.add(n) = base;
                n += 1;
                base.kind = SAGG_MAX;
                *aggs_out.add(n) = base;
                n += 1;
            }
        }
        let mut p = *sp;
        p.agg = aggs_out;
        p.naggs = n as c_int;
        p.nkeys = 0;
        p.nbins = 0;
        p.nsets = 0;
        p.ntopk = 0;
        p.nord = 0;
        p.topk = 0;
        p.lock_k = 0;
        p.par_strategy = 0;
        p.par_workers = 0;
        p.constant_groups = false;
        p.affine = false;
        p.nfuncs = 0;
        p.genref = core::ptr::null_mut();
        *probe_out = p;
        n as c_int
    }
}

/// Checks whether all non-null float8 min/max values lie within `[-2^400, 2^400]`.
///
/// # Safety
/// `nulls` and `vals` must cover `n` entries.
pub unsafe extern "C" fn sift_rs_exec_path_avg_bounds_ok(
    n: c_int,
    nulls: *const bool,
    vals: *const f64,
) -> bool {
    let len = n.max(0) as usize;
    // SAFETY: caller provides `len` elements.
    let (ns, vs) = unsafe { (opt_slice(nulls, len), opt_slice(vals, len)) };
    exec_path_avg_bounds_ok(ns, vs)
}

/// Checks whether `spec.ext` has all native attr columns in `rcol` and `dim` (`sift_agg_unnest_matches_native`).
///
/// # Safety
/// `x` must be valid; `base_rcol[..nrcol]` and `base_dim[..ndims * MAX_KEYS]` provide base OIDs.
pub(crate) unsafe fn sift_rs_un_matches_native(
    x: *const CSiftAggExt,
    base_rcol: *const u32,
    base_dim: *const u32,
) -> bool {
    if x.is_null() {
        return false;
    }
    // SAFETY: `x` and base OID arrays cover their declared counts.
    unsafe {
        let xe = &*x;
        let nr = xe.nrcol.max(0) as usize;
        let br = opt_slice(base_rcol, nr);
        for (i, &bt) in br.iter().enumerate() {
            if xe.rcol[i].src == SAGG_SRC_ATTR
                && !unnest_match_type(xe.rcol[i].typid, bt, agg_class_of_oid(xe.rcol[i].typid))
            {
                return false;
            }
        }
        let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize;
        let bd = opt_slice(base_dim, nd * SIFT_STAR_MAX_KEYS);
        for d in 0..nd {
            let dim = &xe.dim[d];
            let nk = dim.nkeys.clamp(0, SIFT_STAR_MAX_KEYS as c_int) as usize;
            for k in 0..nk {
                if dim.kx[k] == 0
                    && dim.fsrc[k] == SAGG_SRC_ATTR
                    && !unnest_match_type(
                        dim.ftype[k],
                        bd[d * SIFT_STAR_MAX_KEYS + k],
                        agg_class_of_oid(dim.ftype[k]),
                    )
                {
                    return false;
                }
            }
        }
        true
    }
}

/// Computes `key_leaf` for `src/agg/unnest/plan.c`.
///
/// # Safety
/// `k` and `elem` must be valid.
pub(crate) unsafe fn sift_rs_un_key_leaf(
    k: *const CSiftAggCol,
    elem: *const crate::agg::exec::abi::spec::CSiftAggXElem,
    index_card_leaf: c_int,
) -> c_int {
    if k.is_null() {
        return -1;
    }
    // SAFETY: `k` and optional `elem` are valid.
    unsafe {
        let c = &*k;
        if c.derive > 0 || c.jmember > 0 || c.jtype {
            return -1;
        }
        if c.jleaf > 0 {
            return c.jleaf - 1;
        }
        if c.src == SAGG_SRC_ELEM && !elem.is_null() {
            let e = &*elem;
            if c.slot >= 0 && c.slot < e.ncols && e.image == 0 {
                return e.col_leaf[c.slot as usize];
            }
            return -1;
        }
        if c.src == SAGG_SRC_ATTR {
            return index_card_leaf;
        }
        -1
    }
}
