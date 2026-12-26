//! Pure-Rust port of `src/host_pg/f2_preagg_pg_spec.c`:
//! preagg reloption validation, declaration/measure/sketch/grouping_sets parsing,
//! key/expression/date_bin dimension resolution, and `sift_preagg_index_prepare`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::f2::preagg::api::abi::{CColSchema, CDerivedBase, CPreaggIndexSpec};
use crate::f2::preagg::api::spec_build::{
    sift_rs_preagg_spec_add_dim, sift_rs_preagg_spec_apply_grouping_sets,
    sift_rs_preagg_spec_finalize_body, sift_rs_preagg_spec_measure_kind,
    sift_rs_preagg_spec_prepare_finish,
};
use crate::f2::preagg::cond::SiftPreaggCondPred as SiftPreaggCondPredC;
use crate::f2::preagg::cond_io::sift_preagg_cond_find_stream;
use crate::f2::preagg::overlay::SiftCondLiteral as SiftCondLiteralC;
use crate::f2::preagg::path::{
    sift_preagg_dimension_kind, sift_preagg_filter_kind, sift_preagg_paths_validate,
    sift_preagg_sketch_path,
};

use super::derived_ops::sift_derived_predicate_ok;
use super::lookup_core::sift_list_lookup_ddl;
use super::lookup_ddl::list_lookup_parse_rs;
use super::preagg_core::{preagg_cond_parse_raw_rs, preagg_index_granularity_rs};
use super::*;
use crate::f2::preagg::spec::sift_rs_preagg_parse_grouping_sets;

mod part1;
#[allow(unused_imports)]
pub use self::part1::*;

#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_PREAGG_COND_MAX_STREAMS;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_PREAGG_MAX_CUBES;
pub(super) use crate::f2::preagg::common::SIFT_PREAGG_MAX_DIMS;
pub(super) use crate::f2::preagg::common::SIFT_PREAGG_MAX_MEAS;
pub(super) use crate::f2::preagg::common::SIFT_PREAGG_MAX_SKETCHES;
pub(super) const SIFT_PREAGG_COND_COUNT_STAR: i32 = 0xFFFF;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SIFT_KLL_K_DEFAULT;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_DATEBIN_DAY;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_PSTREAM_MERGE_ONLY;
pub(super) const PDL_PDIM_DICT32: u8 = 2;
pub(super) const PDL_PDIM_TS_DAY: i32 = 5;
pub(super) const PDL_PDIM_TS_YEAR: i32 = 11;
pub(super) const PDL_PDIM_DATE_DAY: i32 = 12;

pub(super) use crate::f2::preagg::common::SPM_COUNT;
pub(super) use crate::f2::preagg::common::SPM_COUNT_DISTINCT;
pub(super) use crate::f2::preagg::common::SPM_COUNT_STAR;
pub(super) use crate::f2::preagg::common::SPM_MAX;
pub(super) use crate::f2::preagg::common::SPM_MIN;

pub(super) const SIFT_LIT_INT: c_int = 1;
pub(super) const SIFT_LIT_NUMERAL: c_int = 4;

pub(super) struct PreaggDecl {
    paths: CPdlPathSpec,
    measures: [CPdlPathMeasure; SIFT_PREAGG_MAX_MEAS],
    filter_expr: [*mut c_void; SIFT_PREAGG_MAX_MEAS],
    dims: [*const c_char; SIFT_PREAGG_MAX_DIMS],
    filters: Vec<*const c_char>,
}

impl Default for PreaggDecl {
    fn default() -> Self {
        Self {
            paths: CPdlPathSpec::default(),
            measures: [CPdlPathMeasure::default(); SIFT_PREAGG_MAX_MEAS],
            filter_expr: [ptr::null_mut(); SIFT_PREAGG_MAX_MEAS],
            dims: [ptr::null(); SIFT_PREAGG_MAX_DIMS],
            filters: Vec::new(),
        }
    }
}

pub(super) fn option_items(value: *const c_char) -> Result<*mut c_void, SiftError> {
    if value.is_null() {
        return Ok(ptr::null_mut());
    }
    let a = call_b(3, &[value.cast_mut().cast()], &[], &[0])?;
    if a.p[1].is_null() {
        ereport_err(
            PDL_ERR_INVALID_PARAM,
            "expected a list of preaggregate declarations",
            None,
            None,
        )?;
    }
    Ok(a.p[1])
}

pub(super) fn column_name(node: *const c_void) -> *const c_char {
    raw_col_name_node(node)
}

pub(super) fn call_name(funcname: *const c_void) -> &'static str {
    if list_len(funcname) == 1 {
        let f0 = list_nth_ptr(funcname, 0);
        if qb(0, f0, ptr::null(), 0) == 19 {
            return unsafe { cstr_to_str(qb(0, f0, ptr::null(), 16) as *const c_char) };
        }
    }
    ""
}

pub(crate) fn walk_filter_columns(node: *mut c_void, arg: *mut c_void) -> bool {
    if node.is_null() {
        return false;
    }
    if qb(0, node, ptr::null(), 0) != 14 {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 2;
        a.i[1] = 5;
        a.u[0] = 2; // raw_expression_tree_walker
        a.p[0] = node;
        a.p[1] = arg;
        return leaf_b(1, &mut a).map(|()| a.u[0] != 0).unwrap_or(true);
    }
    let name = column_name(node);
    if name.is_null() {
        return true;
    }
    let list = unsafe { &mut *arg.cast::<Vec<*const c_char>>() };
    let ns = unsafe { cstr_to_str(name) };
    if list.iter().any(|&old| unsafe { cstr_to_str(old) } == ns) {
        return false;
    }
    list.push(name);
    false
}

pub(super) fn read_cut(node: *const c_void, cut: &mut f64) -> bool {
    if node.is_null() || qb(0, node, ptr::null(), 0) != 16 {
        return false;
    }
    let mut lit = unsafe { core::mem::zeroed::<SiftCondLiteralC>() };
    qb(0, node, (&raw mut lit).cast(), 13);
    if lit.kind == SIFT_LIT_INT {
        *cut = lit.i as f64;
        true
    } else if lit.kind == SIFT_LIT_NUMERAL {
        *cut = lit.f;
        true
    } else {
        false
    }
}

pub(super) fn read_buckets(
    d: &mut PreaggDecl,
    args: *const c_void,
    agg_filter: *const c_void,
    distinct: bool,
) -> bool {
    if list_len(args) != 3 || !d.paths.bucket.is_null() || !agg_filter.is_null() || distinct {
        return false;
    }
    let leaf = column_name(list_nth_ptr(args, 0));
    if leaf.is_null()
        || !read_cut(list_nth_ptr(args, 1), &mut d.paths.cuts[0])
        || !read_cut(list_nth_ptr(args, 2), &mut d.paths.cuts[1])
    {
        return false;
    }
    d.paths.bucket = leaf;
    true
}

pub(super) fn read_measure(d: &mut PreaggDecl, node: *mut c_void) -> bool {
    const NAMES: [&str; 7] = ["count", "count", "sum", "avg", "min", "max", "count"];
    if qb(0, node, ptr::null(), 0) == 14 {
        let name = column_name(node);
        if !name.is_null() && unsafe { cstr_to_str(name) } == "per_fact" {
            d.paths.per_fact = true;
            return true;
        }
    }
    if qb(0, node, ptr::null(), 0) != 15 || (d.paths.nmeasures as usize) == SIFT_PREAGG_MAX_MEAS {
        return false;
    }
    let mut fo = [0u64; 4];
    qb(0, node, fo.as_mut_ptr().cast(), 12);
    let name = call_name(fo[0] as *const c_void);
    let args = fo[1] as *const c_void;
    let agg_filter = fo[2] as *mut c_void;
    let fl = fo[3];
    if (fl & (1 | 2 | 4 | 8)) != 0 {
        return false;
    }
    if !agg_filter.is_null() {
        let mut tmp: Vec<*const c_char> = Vec::new();
        if walk_filter_columns(agg_filter, (&raw mut tmp).cast()) {
            return false;
        }
    }
    let distinct = (fl & 32) != 0;
    if name == "buckets" {
        return read_buckets(d, args, agg_filter, distinct);
    }
    let mut fact = false;
    let (leaf, func) = if (fl & 16) != 0 {
        (ptr::null(), SPM_COUNT_STAR)
    } else {
        if list_len(args) != 1 {
            return false;
        }
        let a0 = list_nth_ptr(args, 0);
        if qb(0, a0, ptr::null(), 0) != 14 {
            return false;
        }
        let mut lf = column_name(a0);
        let fields = qb(0, a0, ptr::null(), 11) as *const c_void;
        if distinct && list_len(fields) == 2 {
            let f0 = list_nth_ptr(fields, 0);
            let f1 = list_nth_ptr(fields, 1);
            if qb(0, f0, ptr::null(), 0) == 19
                && qb(0, f1, ptr::null(), 0) == 19
                && unsafe { cstr_to_str(qb(0, f0, ptr::null(), 16) as *const c_char) } == "fact"
            {
                fact = true;
                lf = qb(0, f1, ptr::null(), 16) as *const c_char;
            }
        }
        if lf.is_null() {
            return false;
        }
        let mut f = if distinct {
            SPM_COUNT_DISTINCT
        } else {
            SPM_COUNT
        };
        while !distinct && f < SPM_COUNT_DISTINCT && NAMES[f as usize] != name {
            f += 1;
        }
        if !distinct && f == SPM_COUNT_DISTINCT {
            return false;
        }
        (lf, f)
    };
    if NAMES[func as usize] != name {
        return false;
    }
    let idx = d.paths.nmeasures as usize;
    d.filter_expr[idx] = agg_filter;
    d.measures[idx] = CPdlPathMeasure {
        name: leaf,
        func,
        fact,
        _pad: [0; 3],
    };
    d.paths.nmeasures += 1;
    true
}

pub(super) fn dimension_names(value: *const c_char) -> Result<*mut c_void, SiftError> {
    if value.is_null() {
        return Ok(ptr::null_mut());
    }
    let a = call_a(4, &[value.cast_mut().cast()], &[u64::from(b',')], &[19])?;
    if a.u[0] == 0 || (list_len(a.p[1]) as usize) > SIFT_PREAGG_MAX_DIMS {
        ereport_err(
            PDL_ERR_INVALID_PARAM,
            "invalid preaggregate dimension list",
            None,
            None,
        )?;
    }
    Ok(a.p[1])
}

pub(super) fn read_measures(d: &mut PreaggDecl, value: *const c_char) -> Result<bool, SiftError> {
    let items = option_items(value)?;
    for i in 0..list_len(items) {
        let item = list_nth_ptr(items, i);
        let mut ro = [0u64; 2];
        qb(0, item, ro.as_mut_ptr().cast(), 15);
        if ro[0] != 0 || !read_measure(d, ro[1] as *mut c_void) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[inline]
pub(super) fn pa_opt_str(
    opt: *const CPdlPreaggIndexOptions,
    field: impl FnOnce(&CPdlPreaggIndexOptions) -> c_int,
) -> *const c_char {
    if opt.is_null() {
        ptr::null()
    } else {
        opt_str_at(opt.cast(), field(unsafe { &*opt }))
    }
}

pub(super) fn read_decl(
    opt: *const CPdlPreaggIndexOptions,
    d: &mut PreaggDecl,
) -> Result<Option<String>, SiftError> {
    let dims = pa_opt_str(opt, |o| o.dims);
    let measures = pa_opt_str(opt, |o| o.measures);
    let lookup = pa_opt_str(opt, |o| o.list_lookup);
    let names = dimension_names(dims)?;
    d.paths.unnest = pa_opt_str(opt, |o| o.unnest);
    d.paths.element_enum = pa_opt_str(opt, |o| o.element_enum);
    if !lookup.is_null() {
        d.paths.list_lookup = list_lookup_parse_rs(lookup, d.paths.unnest)?;
    }
    for i in 0..list_len(names) {
        let nm = list_nth_ptr(names, i).cast::<c_char>();
        let idx = d.paths.ndims as usize;
        d.dims[idx] = nm;
        d.paths.ndims += 1;
    }
    if !read_measures(d, measures)? {
        return Ok(Some(
            "Expected count, sum, avg, min, max, count(DISTINCT ...), buckets, or per_fact in measures."
                .to_owned(),
        ));
    }
    Ok(None)
}

pub(super) fn stride_dimension(stride: i64, vartype: u32) -> i32 {
    for kind in PDL_PDIM_TS_DAY..=PDL_PDIM_TS_YEAR {
        if sift_preagg_trunc_stride_rs(kind) == stride {
            return kind
                + if vartype == PDL_DATEOID {
                    PDL_PDIM_DATE_DAY - PDL_PDIM_TS_DAY
                } else {
                    0
                };
        }
    }
    0
}

pub(super) fn date_bin_dimension(expr: *const c_void, att_out: &mut i16) -> Result<i32, SiftError> {
    if expr.is_null() || qb(0, expr, ptr::null(), 0) != 11 {
        return Ok(0);
    }
    let mut fo = [0u64; 2];
    qb(0, expr, fo.as_mut_ptr().cast(), 8);
    let args = fo[1] as *const c_void;
    if list_len(args) != 3 {
        return Ok(0);
    }
    let ns = call_b(1, &[], &[fo[0]], &[5, 16])?;
    if ns.u[0] != PDL_PG_CATALOG_NS {
        return Ok(0);
    }
    let fn_a = call_b(1, &[], &[fo[0]], &[5, 17])?;
    if fn_a.u[0] == 0 || unsafe { cstr_to_str(fn_a.u[0] as *const c_char) } != "date_bin" {
        return Ok(0);
    }
    let a0 = list_nth_ptr(args, 0);
    let a1 = list_nth_ptr(args, 1);
    let a2 = list_nth_ptr(args, 2);
    if qb(0, a0, ptr::null(), 0) != 2
        || qb(0, a1, ptr::null(), 0) != 1
        || qb(0, a2, ptr::null(), 0) != 2
    {
        return Ok(0);
    }
    let mut c0 = [0u64; 5];
    let mut v1 = [0u64; 4];
    let mut c2 = [0u64; 5];
    qb(0, a0, c0.as_mut_ptr().cast(), 2);
    qb(0, a1, v1.as_mut_ptr().cast(), 1);
    qb(0, a2, c2.as_mut_ptr().cast(), 2);
    if c0[1] != 0 || c2[1] != 0 || (v1[2] as i16) <= 0 {
        return Ok(0);
    }
    let mut iv = [0i64; 3];
    qb(1, c0[2] as *const c_void, iv.as_mut_ptr().cast(), 10);
    if iv[0] != 0 {
        return Ok(0);
    }
    let stride = iv[2] + iv[1] * SIFT_DATEBIN_DAY;
    let origin = c2[2] as i64;
    if stride <= 0 || origin % stride != 0 {
        return Ok(0);
    }
    *att_out = v1[2] as i16;
    Ok(stride_dimension(stride, v1[3] as u32))
}

pub(super) fn expression_dimension(
    expr: *const c_void,
    att_out: &mut i16,
) -> Result<i32, SiftError> {
    let dt = call_b(3, &[expr.cast_mut()], &[], &[1])?;
    let src = dt.p[1];
    if !src.is_null() && qb(0, src, ptr::null(), 0) == 1 {
        let mut vo = [0u64; 4];
        qb(0, src, vo.as_mut_ptr().cast(), 1);
        let att = vo[2] as i16;
        if att > 0 {
            *att_out = att;
            return Ok(stride_dimension(dt.i[1], vo[3] as u32));
        }
    }
    date_bin_dimension(expr, att_out)
}

pub(super) fn sketch_leaf(item: *const c_void, kll: &mut bool) -> *const c_char {
    let mut ro = [0u64; 2];
    qb(0, item, ro.as_mut_ptr().cast(), 15);
    let val = ro[1] as *const c_void;
    if val.is_null() || qb(0, val, ptr::null(), 0) != 15 {
        return ptr::null();
    }
    let mut fo = [0u64; 4];
    qb(0, val, fo.as_mut_ptr().cast(), 12);
    let name = call_name(fo[0] as *const c_void);
    let args = fo[1] as *const c_void;
    *kll = name == "kll";
    if (!*kll && name != "hll")
        || list_len(args) != 1
        || fo[2] != 0
        || (fo[3] & (1 | 2 | 32)) != 0
        || ro[0] != 0
    {
        return ptr::null();
    }
    column_name(list_nth_ptr(args, 0))
}
