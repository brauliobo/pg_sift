//! Submodule split from `exists.rs`.

use crate::hooks::{
    sift_rs_un_exists_cost, sift_rs_un_exists_find_test_idx, sift_rs_un_exists_norm_fn,
    sift_rs_un_exists_reuse_fixed_stream, sift_rs_un_exists_test_need,
};
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::unnest::{
    BOOLEAN_EQUAL_OPERATOR, INDEX_VAR, SAGG_E_RECORDSET, SIFT_AGG_XFLAG_VATT,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::SAGG_E_UNNEST;
use crate::plan::unnest::elements::{
    array_test_array_inner, array_test_call_inner, array_test_ops_inner,
};
use crate::plan::unnest::exists::inits::exists_inits_cost_inner;
use crate::plan::unnest::exists::{
    EXISTS_ROW_OPERATORS, TestBuilt, TestCand, TestStreams, VECTOR_TEST_ROW_OPERATORS,
    collect_cands, exists_quals, sub_rel, test_node,
};
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    TAG_SUBSCRIPTING, UNNEST_TAG_AGGREF as TAG_AGGREF, UNNEST_TAG_CASEEXPR as TAG_CASEEXPR,
    UNNEST_TAG_CONST as TAG_CONST, UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR, UNNEST_TAG_PHV as TAG_PHV,
    UNNEST_TAG_RESTRICTINFO as TAG_RESTRICTINFO, UNNEST_TAG_SUBPLAN as TAG_SUBPLAN,
    UNNEST_TAG_TARGETENTRY as TAG_TARGETENTRY, UNNEST_TAG_VAR as TAG_VAR, bms_is_subset, lappend,
    list_copy, list_len, list_make1, list_make3, list_nth, list_nth_cell_ptr_addr, list_nth_oid,
    make_bool_const, make_opclause, make_var, mcxt_alloc, node_children, node_inspect, pg_copy,
    pg_equal, pg_globals,
};
use crate::plan::unnest::host_plan::{
    agg_plan_view, extra_having, fact_ok, for_each_source_plan, plan_add_path, rel_info, root_info,
};
use crate::plan::unnest::jsonb::{
    unnest_array_ok_inner, unnest_array_rte_inner, unnest_exists_rte_inner, unnest_rte_col_inner,
};
use crate::plan::unnest::jsonb_seed::{
    unnest_doc_leaf_inner, unnest_elem_seed_inner, unnest_seed_inner,
};
use crate::plan::unnest::path::{
    unnest_path_array_inner, unnest_path_fn_inner, unnest_path_keyed_inner,
};
use crate::plan::unnest::path_filter::unnest_path_quals_inner;
use crate::plan::unnest::plan::{
    unnest_compile_inner, unnest_matches_native_inner, unnest_where_inner,
};
use crate::plan::unnest::plan_cost::unnest_read_share_inner;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID,
    TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{
    CSiftAggXElem, CSiftAggXTest, SIFT_AGG_XELEM_COLS, SIFT_AGG_XSTREAMS, SIFT_AGG_XTESTS,
};

fn stream_of<'a>(
    p: *mut c_void,
    st: &'a mut TestStreams,
    array: *const c_void,
    fn_kind: u32,
    at: &mut c_int,
) -> Result<Option<&'a mut CSiftAggElemRte>, SiftError> {
    let pv = agg_plan_view(p)?;
    for idx in st.nfixed..st.n {
        if st.rte[idx].r#fn == fn_kind && pg_equal(st.rte[idx].array, array)? {
            *at = idx as c_int;
            return Ok(Some(&mut st.rte[idx]));
        }
    }
    if st.n == SIFT_AGG_XSTREAMS || (st.n > 0 && !pv.jb_streams()) {
        return Ok(None);
    }
    let idx = st.n;
    st.n += 1;
    st.rte[idx] = CSiftAggElemRte::zeroed();
    *at = idx as c_int;
    Ok(Some(&mut st.rte[idx]))
}

fn merge_declared(
    rte: &mut CSiftAggElemRte,
    one: &CSiftAggElemRte,
    b: &mut TestBuilt,
) -> Result<bool, SiftError> {
    if rte.array.is_null() {
        *rte = CSiftAggElemRte::zeroed();
        rte.r#fn = SAGG_E_RECORDSET;
        rte.array = one.array;
        rte.base = one.base;
        rte.key = one.key;
    }
    for c in 0..list_len(one.names.cast())? {
        let s = node_inspect(list_nth(one.names.cast(), c)?)?.cstr;
        let at = unnest_rte_col_inner(rte, s, list_nth_oid(one.types.cast(), c)?, false)?;
        if at < 0 {
            return Ok(false);
        }
        b.map[c as usize] = at;
    }
    Ok(true)
}

fn reuse_fixed_stream(
    st: &TestStreams,
    one: &CSiftAggElemRte,
    fn_kind: u32,
    b: &mut TestBuilt,
) -> Result<bool, SiftError> {
    let own = &st.rte[0];
    if st.nfixed != 1 || own.r#fn != fn_kind || !pg_equal(own.array, one.array)? {
        return Ok(false);
    }
    let n_own = list_len(own.names.cast())? as usize;
    let n_one = list_len(one.names.cast())? as usize;
    if fn_kind == SAGG_E_RECORDSET && (n_own > SIFT_AGG_XELEM_COLS || n_one > SIFT_AGG_XELEM_COLS) {
        return Ok(false);
    }
    let mut own_names = [ptr::null::<c_char>(); SIFT_AGG_XELEM_COLS];
    let mut one_names = [ptr::null::<c_char>(); SIFT_AGG_XELEM_COLS];
    let mut own_types = [0u32; SIFT_AGG_XELEM_COLS];
    let mut one_types = [0u32; SIFT_AGG_XELEM_COLS];
    if fn_kind == SAGG_E_RECORDSET {
        for j in 0..n_own {
            own_names[j] = node_inspect(list_nth(own.names.cast(), j as i32)?)?.cstr;
            own_types[j] = list_nth_oid(own.types.cast(), j as i32)?;
        }
        for c in 0..n_one {
            one_names[c] = node_inspect(list_nth(one.names.cast(), c as i32)?)?.cstr;
            one_types[c] = list_nth_oid(one.types.cast(), c as i32)?;
        }
    }
    // SAFETY: arrays hold `n_own` and `n_one` entries.
    let reused = unsafe {
        sift_rs_un_exists_reuse_fixed_stream(
            st.nfixed as i32,
            own.r#fn,
            fn_kind,
            true,
            own_names.as_ptr(),
            own_types.as_ptr(),
            n_own as i32,
            one_names.as_ptr(),
            one_types.as_ptr(),
            n_one as i32,
            b.map.as_mut_ptr(),
        )
    };
    if !reused {
        return Ok(false);
    }
    b.test.stream = 0;
    Ok(true)
}

unsafe fn build_exists(
    p: *mut c_void,
    st: &mut TestStreams,
    b: &mut TestBuilt,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `b.cand` and `pv` are valid.
    unsafe {
        let c = &*b.cand;
        let mut one = CSiftAggElemRte::zeroed();
        if !c.td.is_null() {
            let td = &*c.td;
            if !pv.has_jsonb() || !unnest_array_ok_inner(*pv.root, *pv.rel, td.rte.array)? {
                return Ok(false);
            }
            b.elem_rel = td.elem_rel;
            b.test.dim = td.dim;
            b.test.ndims = td.ndims;
            one = td.rte;
        } else {
            b.elem_rel = sub_rel(c.sub)?;
            let mut rr = requests::RelationPaths::default();
            rr.arg0 = b.elem_rel;
            let relid = rr.execute()?.i32s[0] as u32;
            let mut rter = requests::PlannerRelation::default();
            rter.arg0 = c.sub.cast_mut();
            rter.i32s[0] = 1;
            rter.u32s[0] = relid;
            let rte = rter.execute()?.arg0;
            if !unnest_exists_rte_inner(rte, c.sp, &mut one)?
                || !unnest_array_ok_inner(*pv.root, *pv.rel, one.array)?
            {
                return Ok(false);
            }
        }
        let fn_kind = sift_rs_un_exists_norm_fn(one.r#fn);
        if reuse_fixed_stream(st, &one, fn_kind, b)? {
            return Ok(true);
        }
        let Some(rte) = stream_of(p, st, one.array, fn_kind, &mut b.test.stream)? else {
            return Ok(false);
        };
        if fn_kind != SAGG_E_RECORDSET && rte.array.is_null() {
            *rte = one;
        }
        Ok(fn_kind != SAGG_E_RECORDSET || merge_declared(rte, &one, b)?)
    }
}

unsafe fn build_path(
    p: *mut c_void,
    st: &mut TestStreams,
    b: &mut TestBuilt,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `b.cand` and `pv` are valid.
    unsafe {
        let e = (*b.cand).node;
        let is_table = *pv.is_table;
        let array = unnest_path_array_inner(e, is_table)?;
        if array.is_null() || !unnest_array_ok_inner(*pv.root, *pv.rel, array)? {
            return Ok(false);
        }
        let pfn = unnest_path_fn_inner(e)?;
        let Some(rte) = stream_of(p, st, array, pfn, &mut b.test.stream)? else {
            return Ok(false);
        };
        if rte.array.is_null() {
            unnest_array_rte_inner(array, rte)?;
            rte.r#fn = pfn;
        }
        b.test.nullable = true;
        b.heap = pg_copy(e)?.cast();
        if !is_table {
            return Ok(unnest_path_quals_inner(p, rte, e, &mut b.parts)?
                && (!unnest_path_keyed_inner(e)?
                    || unnest_doc_leaf_inner(p, rte, &mut b.test.doc_leaf)?
                    || b.test.need == 1));
        }
        if pv.jb_exact_values() && b.test.need == 1 && unnest_path_keyed_inner(e)? {
            let mut typed = *rte;
            typed.names = list_copy(rte.names.cast())?.cast();
            typed.types = list_copy(rte.types.cast())?.cast();
            typed.kinds = list_copy(rte.kinds.cast())?.cast();
            if unnest_path_quals_inner(p, &mut typed, e, &mut b.parts)? {
                *rte = typed;
                return Ok(true);
            }
        }
        *pv.heap_rows = true;
        Ok(true)
    }
}

unsafe fn array_elems_held(p: *mut c_void, e: *const c_void) -> Result<bool, SiftError> {
    let mut rte = CSiftAggElemRte::zeroed();
    unnest_array_rte_inner(array_test_array_inner(e)?, &mut rte)?;
    rte.r#fn = SAGG_E_UNNEST;
    let mut el = CSiftAggXElem::zeroed();
    let mut names = ptr::null_mut();
    // SAFETY: `p` is valid.
    Ok(unsafe { unnest_elem_seed_inner(p, &rte, false, &mut el, &mut names)? } && el.image == 0)
}

unsafe fn build_tests(
    p: *mut c_void,
    cands: *const c_void,
    st: &mut TestStreams,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = *pv.rel;
        let rel_relids = rr.execute()?.arg0;
        for i in 0..list_len(cands)? {
            let c_ptr = list_nth(cands, i)?.cast::<TestCand>();
            let c = &*c_ptr;
            if c.sp.is_null() && array_test_call_inner(c.node)? && !array_elems_held(p, c.node)? {
                continue;
            }
            let defer_td = if !c.td.is_null() && !(*c.td).ri.is_null() {
                !bms_is_subset(node_inspect((*c.td).ri)?.ptrs[2], rel_relids)?
            } else {
                false
            };
            let b = mcxt_alloc(ptr::null_mut(), size_of::<TestBuilt>(), true)?.cast::<TestBuilt>();
            (*b).cand = c_ptr;
            (*b).index = list_len(*pv.tests)?;
            (*b).test = CSiftAggXTest::zeroed();
            (*b).test.need = sift_rs_un_exists_test_need(!c.r#where.is_null(), c.negated);
            (*b).test.joined = !c.bind.is_null() || defer_td;
            (*b).test.stage = if !c.td.is_null() { (*c.td).stage } else { -1 };
            let ok = if !c.sp.is_null() {
                build_exists(p, st, &mut *b)?
            } else {
                build_path(p, st, &mut *b)?
            };
            if !ok {
                return Ok(false);
            }
            *pv.tests = lappend(*pv.tests, b.cast())?;
        }
        Ok(true)
    }
}

unsafe fn seed_streams(p: *mut c_void, st: &TestStreams) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.xseed` is valid.
    unsafe {
        let x = &mut *(*pv.xseed);
        for s in st.nfixed.max(1)..st.n {
            let mut names = ptr::null_mut();
            let idx = x.nstreams as usize;
            if !unnest_elem_seed_inner(p, &st.rte[s], false, &mut x.streams[idx], &mut names)? {
                return Ok(false);
            }
            x.stream_names = lappend(x.stream_names, names)?;
            x.stream_arrays = lappend(x.stream_arrays, pg_copy(st.rte[s].array)?)?;
            x.nstreams += 1;
        }
        Ok(true)
    }
}

unsafe fn build_exists_quals(p: *mut c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: saves and restores `elem_rel`, `elem_map`, `elem_stream`.
    unsafe {
        let own = *pv.elem_rel;
        let mut ok = true;
        let ntests = list_len(*pv.tests)?;
        let res = (|| -> Result<bool, SiftError> {
            for i in 0..ntests {
                let b = &mut *list_nth(*pv.tests, i)?.cast::<TestBuilt>();
                *pv.elem_rel = b.elem_rel;
                *pv.elem_map = b.map.as_ptr();
                *pv.elem_stream = b.test.stream;
                ok = ok && ((*b.cand).sp.is_null() || exists_quals(p, b)?);
            }
            Ok(ok)
        })();
        *pv.elem_rel = own;
        *pv.elem_map = ptr::null();
        *pv.elem_stream = 0;
        res
    }
}

unsafe fn store_tests(p: *mut c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.xseed` and `pv.tests` are valid.
    unsafe {
        let x = &mut *(*pv.xseed);
        for i in 0..list_len(*pv.tests)? {
            let b = &*list_nth(*pv.tests, i)?.cast::<TestBuilt>();
            x.test[x.ntests as usize] = b.test;
            x.ntests += 1;
            let p1 = if !(*b.cand).sp.is_null() {
                list_make1(b.quals)?
            } else {
                b.parts
            };
            let p2 = if !b.heap.is_null() {
                list_make1(b.heap.cast())?
            } else {
                ptr::null_mut()
            };
            x.test_quals = lappend(x.test_quals, list_make3(p1, p2, b.ors)?)?;
        }
        Ok(true)
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn unnest_test_info_inner(
    p: *const c_void,
    at: c_int,
    by_dim: bool,
    elem_rel: *mut *mut c_void,
    elem_map: *mut *const c_int,
    stream: *mut c_int,
    td: *mut *const c_void,
    tq: *mut *mut *mut c_void,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p.cast_mut())?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let mut dims = [0i32; SIFT_AGG_XTESTS];
        let mut ndims = [0i32; SIFT_AGG_XTESTS];
        let n = list_len(*pv.tests)? as usize;
        for i in 0..n {
            let b = &*list_nth(*pv.tests, i as i32)?.cast::<TestBuilt>();
            dims[i] = b.test.dim;
            ndims[i] = b.test.ndims;
        }
        let hit =
            sift_rs_un_exists_find_test_idx(dims.as_ptr(), ndims.as_ptr(), n as i32, at, by_dim);
        if hit < 0 {
            return Ok(false);
        }
        let b = &*list_nth(*pv.tests, hit)?.cast::<TestBuilt>();
        if !elem_rel.is_null() {
            *elem_rel = b.elem_rel;
        }
        if !elem_map.is_null() {
            *elem_map = b.map.as_ptr();
        }
        if !stream.is_null() {
            *stream = b.test.stream;
        }
        if !td.is_null() {
            *td = (*b.cand).td.cast();
        }
        if !tq.is_null() {
            *tq = list_nth_cell_ptr_addr((*(*pv.xseed)).test_quals, hit)?;
        }
        Ok(true)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_test_info`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/exists.h`.
pub unsafe extern "C" fn sift_agg_unnest_test_info(
    p: *const c_void,
    at: c_int,
    by_dim: bool,
    elem_rel: *mut *mut c_void,
    elem_map: *mut *const c_int,
    stream: *mut c_int,
    td: *mut *const c_void,
    tq: *mut *mut *mut c_void,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe { unnest_test_info_inner(p, at, by_dim, elem_rel, elem_map, stream, td, tq) }
    })
}

pub unsafe fn unnest_tests_beside_inner(
    p: *mut c_void,
    own: &CSiftAggElemRte,
    out: *mut c_void,
    extra: *mut c_void,
    splits: *const c_void,
) -> Result<(), SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let streams = pv.jb_streams();
        let wflags = pv.jb_where_flags() && !*pv.is_table;
        let cands = collect_cands(
            *pv.root,
            *pv.rel,
            out,
            extra,
            wflags,
            *pv.is_table,
            splits,
            p,
            *pv.test_dims,
        )?;
        if cands.is_null() || !streams {
            return Ok(());
        }
        let x = &mut *(*pv.xseed);
        for pass in 0..2 {
            let mut st = TestStreams::new();
            st.n = 1;
            st.nfixed = 1;
            st.rte[0] = *own;
            let try_cands = if pass == 0 {
                cands
            } else {
                let mut only_filter = ptr::null_mut();
                for i in 0..list_len(cands)? {
                    let c_ptr = list_nth(cands, i)?;
                    if (*c_ptr.cast::<TestCand>()).r#where.is_null() {
                        only_filter = lappend(only_filter, c_ptr)?;
                    }
                }
                only_filter
            };
            if !try_cands.is_null()
                && build_tests(p, try_cands, &mut st)?
                && seed_streams(p, &st)?
                && build_exists_quals(p)?
                && store_tests(p)?
            {
                return Ok(());
            }
            *pv.tests = ptr::null_mut();
            x.nstreams = 0;
            x.ntests = 0;
            x.stream_names = ptr::null_mut();
            x.stream_arrays = ptr::null_mut();
            x.test_quals = ptr::null_mut();
            x.test_inits = ptr::null_mut();
        }
        Ok(())
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_tests_beside`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/exists.h`.
pub unsafe extern "C" fn sift_agg_unnest_tests_beside(
    p: *mut c_void,
    own: *const CSiftAggElemRte,
    out: *mut c_void,
    extra: *mut c_void,
    splits: *const c_void,
) {
    pg_call(|| {
        // SAFETY: `own` is valid.
        unsafe { unnest_tests_beside_inner(p, &*own, out, extra, splits) }
    });
}

unsafe fn test_flag(p: *const c_void, node: *const c_void) -> Result<c_int, SiftError> {
    let pv = agg_plan_view(p.cast_mut())?;
    // SAFETY: `pv.tests` holds `*const TestBuilt`.
    unsafe {
        for i in 0..list_len(*pv.tests)? {
            let b = &*list_nth(*pv.tests, i)?.cast::<TestBuilt>();
            if (*b.cand).r#where.is_null() && pg_equal((*b.cand).node, node)? {
                return Ok(b.index);
            }
        }
        Ok(-1)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_test_qual`.
///
/// # Safety
/// Pointers must be valid per `agg/plan/ffi.h`.
pub unsafe extern "C" fn sift_agg_unnest_test_qual(
    p: *const c_void,
    conjunct: *const c_void,
) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        let pv = agg_plan_view(p.cast_mut())?;
        // SAFETY: `pv` is valid.
        unsafe {
            let mut negated = false;
            let node = test_node(*pv.root, conjunct, *pv.is_table, &mut negated)?;
            let k = if !node.is_null() {
                test_flag(p, node)?
            } else {
                -1
            };
            if k < 0 {
                return Ok(ptr::null_mut());
            }
            let flag = make_var(INDEX_VAR as u32, SIFT_AGG_XFLAG_VATT + k, BOOLOID, -1, 0, 0)?;
            make_opclause(
                BOOLEAN_EQUAL_OPERATOR,
                BOOLOID,
                false,
                flag,
                make_bool_const(!negated, false)?,
                0,
                0,
                false,
            )
        }
    })
}

/// Exported C-ABI replacement for `sift_agg_unnest_test_vatt`.
///
/// # Safety
/// Pointers must be valid per `agg/plan/ffi.h`.
pub unsafe extern "C" fn sift_agg_unnest_test_vatt(p: *const c_void, e: *const c_void) -> c_int {
    pg_call_ret(0, || {
        let pv = agg_plan_view(p.cast_mut())?;
        // SAFETY: `pv` is valid.
        unsafe {
            let mut negated = false;
            let node = test_node(*pv.root, e, *pv.is_table, &mut negated)?;
            let k = if !node.is_null() && !negated && node == e {
                test_flag(p, node)?
            } else {
                -1
            };
            Ok(if k < 0 { 0 } else { SIFT_AGG_XFLAG_VATT + k })
        }
    })
}

/// Exported C-ABI replacement for `sift_agg_unnest_split_flag`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/exists.h`.
pub unsafe extern "C" fn sift_agg_unnest_split_flag(
    p: *const c_void,
    sp: *const c_void,
    value: *const c_void,
) -> c_int {
    pg_call_ret(-1, || {
        let pv = agg_plan_view(p.cast_mut())?;
        // SAFETY: `pv.tests` holds `*const TestBuilt`.
        unsafe {
            for i in 0..list_len(*pv.tests)? {
                let b = &*list_nth(*pv.tests, i)?.cast::<TestBuilt>();
                let c = &*b.cand;
                if c.sp == sp && !c.bind.is_null() && pg_equal(c.value, value)? {
                    return Ok(b.index);
                }
            }
            Ok(-1)
        }
    })
}

pub unsafe fn unnest_test_ri_inner(p: *const c_void, ri: *const c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p.cast_mut())?;
    // SAFETY: `pv` is valid.
    unsafe {
        if ri == *pv.sub_qual {
            return Ok(true);
        }
        for i in 0..list_len(*pv.tests)? {
            let b = &*list_nth(*pv.tests, i)?.cast::<TestBuilt>();
            if (*b.cand).r#where == ri {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_test_ri`.
///
/// # Safety
/// Pointers must be valid per `agg/plan/ffi.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_test_ri(p: *const c_void, ri: *const c_void) -> bool {
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe { unnest_test_ri_inner(p, ri) }
    })
}

pub unsafe fn unnest_exists_cost_inner(p: *mut c_void) -> Result<f64, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` is valid.
    unsafe {
        let mut test_ops = [0.0f64; SIFT_AGG_XTESTS];
        let mut parts = [0i32; SIFT_AGG_XTESTS];
        let n = list_len(*pv.tests)? as usize;
        for i in 0..n {
            let b = &*list_nth(*pv.tests, i as i32)?.cast::<TestBuilt>();
            let array_test = (*b.cand).sp.is_null() && array_test_call_inner((*b.cand).node)?;
            test_ops[i] = if array_test {
                array_test_ops_inner(*pv.root, (*b.cand).node)?
            } else if !b.parts.is_null() && !*pv.heap_rows {
                VECTOR_TEST_ROW_OPERATORS
            } else {
                EXISTS_ROW_OPERATORS
            };
            parts[i] = list_len(b.parts)?;
        }
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = *pv.rel;
        let rel_i = rr.execute()?;
        let read_share = unnest_read_share_inner(p, rel_i.f64s[0])?;
        let (cpu_op, _, _, _, _) = pg_globals()?;
        let inits_cost = if !(*pv.xseed).is_null() {
            exists_inits_cost_inner(*pv.root, (*(*pv.xseed)).test_inits)?
        } else {
            0.0
        };
        Ok(sift_rs_un_exists_cost(
            read_share,
            rel_i.f64s[1],
            cpu_op,
            inits_cost,
            test_ops.as_ptr(),
            parts.as_ptr(),
            n as i32,
        ))
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_exists_cost`.
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_agg_unnest_exists_cost(p: *mut c_void) -> f64 {
    pg_call_ret(0.0, || {
        // SAFETY: `p` is valid.
        unsafe { unnest_exists_cost_inner(p) }
    })
}

pub unsafe fn unnest_tests_seed_inner(
    p: *mut c_void,
    extra: *mut c_void,
    splits: *const c_void,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` is valid.
    unsafe {
        let mut st = TestStreams::new();
        let cands = collect_cands(
            *pv.root,
            *pv.rel,
            *pv.out,
            extra,
            pv.jb_where_flags() && !*pv.is_table,
            *pv.is_table,
            splits,
            p,
            *pv.test_dims,
        )?;
        if cands.is_null() {
            return Ok(true);
        }
        if !build_tests(p, cands, &mut st)? {
            return Ok(false);
        }
        if (*pv.tests).is_null() {
            return Ok(true);
        }
        if !unnest_seed_inner(p, ptr::null_mut(), &st.rte[0], false)?
            || !seed_streams(p, &st)?
            || !build_exists_quals(p)?
        {
            return Ok(false);
        }
        (*(*pv.xseed)).row_tests = true;
        store_tests(p)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_tests_seed`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/exists.h`.
pub unsafe extern "C" fn sift_agg_unnest_tests_seed(
    p: *mut c_void,
    extra: *mut c_void,
    splits: *const c_void,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe { unnest_tests_seed_inner(p, extra, splits) }
    })
}

pub unsafe fn unnest_exists_seed_inner(
    p: *mut c_void,
    extra: *mut c_void,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` is valid.
    unsafe {
        let batch_ok = *pv.batch_ok;
        let seeded = unnest_tests_seed_inner(p, extra, ptr::null())? && !(*pv.xseed).is_null();
        if !seeded {
            *pv.tests = ptr::null_mut();
            *pv.xseed = ptr::null_mut();
            *pv.batch_ok = batch_ok;
        }
        Ok(seeded)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_exists_seed`.
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_agg_unnest_exists_seed(p: *mut c_void, extra: *mut c_void) -> bool {
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe { unnest_exists_seed_inner(p, extra) }
    })
}

pub unsafe fn unnest_exists_compile_inner(
    p: *mut c_void,
    extra: *mut c_void,
    group_exprs: *mut c_void,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    unsafe {
        Ok(unnest_compile_inner(p, extra, group_exprs)?
            && unnest_where_inner(p)?
            && unnest_matches_native_inner(p)?)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_exists_compile`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/exists.h`.
pub unsafe extern "C" fn sift_agg_unnest_exists_compile(
    p: *mut c_void,
    extra: *mut c_void,
    group_exprs: *mut c_void,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe { unnest_exists_compile_inner(p, extra, group_exprs) }
    })
}

fn plain_scalar_oid(t: u32) -> bool {
    matches!(
        t,
        INT2OID
            | INT4OID
            | INT8OID
            | FLOAT4OID
            | FLOAT8OID
            | BOOLOID
            | DATEOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | TEXTOID
            | VARCHAROID
            | NUMERICOID
    )
}

fn unnest_cand_hint_walk(n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let ni = node_inspect(n)?;
    match ni.tag {
        TAG_VAR | TAG_CONST => Ok(!plain_scalar_oid(ni.u32s[0])),
        TAG_RESTRICTINFO | TAG_TARGETENTRY => unnest_cand_hint_walk(ni.ptrs[0]),
        TAG_AGGREF => Ok(!ni.ptrs[1].is_null() || unnest_cand_hint_walk(ni.ptrs[0])?),
        TAG_SUBPLAN | TAG_FUNCEXPR | TAG_CASEEXPR | TAG_PHV | TAG_SUBSCRIPTING => Ok(true),
        _ => {
            let kids = node_children(n)?;
            for i in 0..list_len(kids)? {
                if unnest_cand_hint_walk(list_nth(kids, i)?)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_exists_paths`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/exists.h`.
pub unsafe extern "C" fn sift_agg_unnest_exists_paths(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    out: *mut c_void,
    extra: *mut c_void,
    group_exprs: *mut c_void,
) {
    pg_call(|| {
        let subplans = root_info(root)?.arg2;
        let rel_i = rel_info(rel)?;
        let out_exprs = rel_info(out)?.arg5;
        let having = extra_having(extra)?;
        if subplans.is_null()
            && !unnest_cand_hint_walk(rel_i.arg3)?
            && !unnest_cand_hint_walk(out_exprs)?
            && (having.is_null() || !unnest_cand_hint_walk(having)?)
        {
            return Ok(());
        }
        if !fact_ok(root, rel)? {
            return Ok(());
        }
        for_each_source_plan(
            root,
            rel,
            ptr::null_mut(),
            out,
            |s_i| {
                let is_table = s_i.i32s[0] != 0;
                Ok(!collect_cands(
                    root,
                    rel,
                    out,
                    extra,
                    true,
                    is_table,
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                )?
                .is_null())
            },
            |p, _s_i, _source| {
                let pv = agg_plan_view(p)?;
                // SAFETY: `p` is valid `AggPlan`.
                unsafe {
                    *pv.check_path_avg = pv.has_float8_paths_bounded();
                    if unnest_exists_seed_inner(p, extra)?
                        && unnest_exists_compile_inner(p, extra, group_exprs)?
                    {
                        let cost = unnest_exists_cost_inner(p)?;
                        plan_add_path(p, group_exprs, having, 0.0, cost, rel_i.f64s[0])?;
                    }
                }
                Ok(true)
            },
        )
    });
}
