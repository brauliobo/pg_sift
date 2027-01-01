use crate::hooks::{
    SiftRsUnExistsReuseFixedStreamArgs, sift_rs_un_exists_cost, sift_rs_un_exists_find_test_idx,
    sift_rs_un_exists_norm_fn, sift_rs_un_exists_reuse_fixed_stream, sift_rs_un_exists_test_need,
};
use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt, opt_abi, planner_oids};
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{BOOLEAN_EQUAL_OPERATOR, INDEX_VAR, SAGG_E_RECORDSET, SIFT_AGG_XFLAG_VATT};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::SAGG_E_UNNEST;
use crate::plan::unnest::elements::{array_test_array_inner, array_test_call_inner, array_test_ops_inner};
use crate::plan::unnest::exists::inits::exists_inits_cost_inner;
use crate::plan::unnest::exists::{
    EXISTS_ROW_OPERATORS, TestBuilt, TestCand, TestStreams, VECTOR_TEST_ROW_OPERATORS, collect_cands, exists_quals,
    keep_list, keep_ref, node_of, sub_rel, test_node,
};
use crate::plan::unnest::host::{
    TAG_AGGREF, TAG_CASEEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_PHV, TAG_RESTRICTINFO, TAG_SUBPLAN, TAG_SUBSCRIPTING,
    TAG_TARGETENTRY, TAG_VAR, lappend, list_copy, list_len, list_make1, list_make3, list_ptrs, make_bool_const,
    make_opclause, make_var, node_children, node_inspect, pg_copy, pg_equal, pg_globals,
};
use crate::plan::unnest::host_plan::{extra_having, fact_ok, for_each_source_plan, plan_add_path, root_info};
use crate::plan::unnest::jsonb::{
    unnest_array_ok_inner, unnest_array_rte_inner, unnest_exists_rte_inner, unnest_rte_col_inner,
};
use crate::plan::unnest::jsonb_seed::{unnest_doc_leaf_inner, unnest_elem_seed_inner, unnest_seed_inner};
use crate::plan::unnest::path::{unnest_path_array_inner, unnest_path_fn_inner, unnest_path_keyed_inner};
use crate::plan::unnest::path_filter::unnest_path_quals_inner;
use crate::plan::unnest::plan::{unnest_compile_inner, unnest_matches_native_inner, unnest_where_inner};
use crate::plan::unnest::plan_cost::unnest_read_share_inner;
use crate::plan::unnest::{NodeList, PlanResult};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, VARCHAROID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggXElem, CSiftAggXTest, SIFT_AGG_XELEM_COLS, SIFT_AGG_XSTREAMS, SIFT_AGG_XTESTS};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned};
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef, PgSet},
    planner,
};
use sift_pg_sys::pg::RestrictInfo;

unsafe fn tests_slice<'a>(p: &'a CAggPlan) -> PlanResult<&'a [TestBuilt]> {
    if p.tests.is_null() {
        return Ok(&[]);
    }
    // SAFETY: `p.tests` was set by `store_plan_tests` via `McxtRef::own` and is never mutated afterward.
    let owned = unsafe { PgOwned::<Vec<TestBuilt>>::from_opaque(p.tests.cast()) }?;
    Ok(owned.into_mut().map_or(&[], |v| v.as_slice()))
}

unsafe fn store_plan_tests(p: &mut CAggPlan, tests: Vec<TestBuilt>) -> PlanResult<()> {
    if tests.is_empty() {
        p.tests = ptr::null_mut();
        return Ok(());
    }
    // SAFETY: runs on the backend thread with the planner's `CurrentMemoryContext` active.
    let owned = unsafe { McxtRef::from_raw(ptr::null_mut()) }.own(tests)?;
    p.tests = owned.as_opaque().cast();
    Ok(())
}

pub(in crate::plan::unnest) unsafe fn tests_len(p: &CAggPlan) -> PlanResult<c_int> {
    // SAFETY: `p.tests` is null or owned by `store_plan_tests`.
    Ok(unsafe { tests_slice(p)? }.len() as c_int)
}
fn stream_of<'a>(
    p: &CAggPlan,
    st: &'a mut TestStreams,
    array: NodeOpt<'_>,
    fn_kind: u32,
    at: &mut c_int,
) -> PlanResult<Option<&'a mut CSiftAggElemRte>> {
    for idx in st.nfixed..st.n {
        if st.rte[idx].r#fn == fn_kind && pg_equal(unsafe { PgRef::from_raw(st.rte[idx].array.cast()) }, array)? {
            *at = idx as c_int;
            return Ok(Some(&mut st.rte[idx]));
        }
    }
    if st.n == SIFT_AGG_XSTREAMS || (st.n > 0 && !p.jb_streams()) {
        return Ok(None);
    }
    let idx = st.n;
    st.n += 1;
    st.rte[idx] = CSiftAggElemRte::default();
    *at = idx as c_int;
    Ok(Some(&mut st.rte[idx]))
}

fn merge_declared(rte: &mut CSiftAggElemRte, one: &CSiftAggElemRte, b: &mut TestBuilt) -> PlanResult<bool> {
    if rte.array.is_null() {
        *rte = CSiftAggElemRte::default();
        rte.r#fn = SAGG_E_RECORDSET;
        rte.array = one.array;
        rte.base = one.base;
        rte.key = one.key;
    }
    for (c, (name_node, typ)) in
        list_ptrs(one.names.cast()).zip(planner_oids(&(one.types as *mut PgNode)).iter()).enumerate()
    {
        let s = node_inspect(unsafe { PgRef::from_raw(name_node) })?.cstr;
        if s.is_null() {
            return Ok(false);
        }
        // SAFETY: `s` is a live PG string node's C string.
        let at = unsafe { unnest_rte_col_inner(rte, core::ffi::CStr::from_ptr(s), typ, false)? };
        if at < 0 {
            return Ok(false);
        }
        b.map[c] = at;
    }
    Ok(true)
}

fn reuse_fixed_stream(st: &TestStreams, one: &CSiftAggElemRte, fn_kind: u32, b: &mut TestBuilt) -> PlanResult<bool> {
    let own = &st.rte[0];
    if st.nfixed != 1
        || own.r#fn != fn_kind
        || !pg_equal(unsafe { PgRef::from_raw(own.array.cast()) }, unsafe { PgRef::from_raw(one.array.cast()) })?
    {
        return Ok(false);
    }
    let n_own = list_len(unsafe { PgRef::from_raw(own.names.cast()) })? as usize;
    let n_one = list_len(unsafe { PgRef::from_raw(one.names.cast()) })? as usize;
    if fn_kind == SAGG_E_RECORDSET && (n_own > SIFT_AGG_XELEM_COLS || n_one > SIFT_AGG_XELEM_COLS) {
        return Ok(false);
    }
    let mut own_names = [ptr::null::<c_char>(); SIFT_AGG_XELEM_COLS];
    let mut one_names = [ptr::null::<c_char>(); SIFT_AGG_XELEM_COLS];
    let mut own_types = [0u32; SIFT_AGG_XELEM_COLS];
    let mut one_types = [0u32; SIFT_AGG_XELEM_COLS];
    if fn_kind == SAGG_E_RECORDSET {
        for (j, (nm, typ)) in
            list_ptrs(own.names.cast()).zip(planner_oids(&(own.types as *mut PgNode)).iter()).enumerate()
        {
            own_names[j] = node_inspect(unsafe { PgRef::from_raw(nm) })?.cstr;
            own_types[j] = typ;
        }
        for (c, (nm, typ)) in
            list_ptrs(one.names.cast()).zip(planner_oids(&(one.types as *mut PgNode)).iter()).enumerate()
        {
            one_names[c] = node_inspect(unsafe { PgRef::from_raw(nm) })?.cstr;
            one_types[c] = typ;
        }
    }
    let mut own_b = [&[][..]; SIFT_AGG_XELEM_COLS];
    let mut one_b = [&[][..]; SIFT_AGG_XELEM_COLS];
    for i in 0..n_own {
        if own_names[i].is_null() {
            return Ok(false);
        }
        own_b[i] = unsafe { core::ffi::CStr::from_ptr(own_names[i]) }.to_bytes();
    }
    for i in 0..n_one {
        if one_names[i].is_null() {
            return Ok(false);
        }
        one_b[i] = unsafe { core::ffi::CStr::from_ptr(one_names[i]) }.to_bytes();
    }
    let reused = sift_rs_un_exists_reuse_fixed_stream(SiftRsUnExistsReuseFixedStreamArgs {
        nfixed: st.nfixed as i32,
        own_fn: own.r#fn,
        fn_kind,
        same_array: true,
        own_names: &own_b[..n_own],
        own_types: &own_types[..n_own],
        one_names: &one_b[..n_one],
        one_types: &one_types[..n_one],
        map_out: &mut b.map[..n_one],
    });
    if !reused {
        return Ok(false);
    }
    b.test.stream = 0;
    Ok(true)
}

unsafe fn build_exists(p: &CAggPlan, st: &mut TestStreams, b: &mut TestBuilt) -> PlanResult<bool> {
    let c = b.cand;
    let mut one = CSiftAggElemRte::default();
    if let Some(td_ref) = c.td {
        let td = unsafe { &*td_ref.as_ptr() };
        if !p.has_jsonb() {
            return Ok(false);
        }
        b.elem_rel = unsafe { PgRef::from_raw(td.elem_rel.cast()) };
        b.test.dim = td.dim;
        b.test.ndims = td.ndims;
        one = td.rte;
    } else {
        let (Some(sub), Some(sp)) = (c.sub, c.sp) else { return Ok(false) };
        let Some(rel) = sub_rel(sub) else { return Ok(false) };
        b.elem_rel = keep_ref(Some(rel));
        let Some(rte) = sub.rte(rel.relid()) else { return Ok(false) };
        if !unnest_exists_rte_inner(rte, sp, &mut one)? {
            return Ok(false);
        }
    }
    // SAFETY: The plan holds the planner, fact and selected range function.
    if !unsafe {
        unnest_array_ok_inner(planner::live(p.root)?, planner::live(p.rel)?, PgRef::from_raw(one.array.cast()))?
    } {
        return Ok(false);
    }
    let fn_kind = sift_rs_un_exists_norm_fn(one.r#fn);
    if reuse_fixed_stream(st, &one, fn_kind, b)? {
        return Ok(true);
    }
    let Some(rte) = stream_of(p, st, unsafe { PgRef::from_raw(one.array.cast()) }, fn_kind, &mut b.test.stream)? else {
        return Ok(false);
    };
    if fn_kind != SAGG_E_RECORDSET && rte.array.is_null() {
        *rte = one;
    }
    Ok(fn_kind != SAGG_E_RECORDSET || merge_declared(rte, &one, b)?)
}

unsafe fn build_path(p: &mut CAggPlan, st: &mut TestStreams, b: &mut TestBuilt) -> PlanResult<bool> {
    let e = b.cand.node;
    let is_table = p.is_table;
    let array = unnest_path_array_inner(e, is_table)?;
    // SAFETY: The path array belongs to the current plan.
    let (root, rel, input) = unsafe { (planner::live(p.root)?, planner::live(p.rel)?, array) };
    if !unnest_array_ok_inner(root, rel, crate::pg::tagged(input))? {
        return Ok(false);
    }
    let pfn = unnest_path_fn_inner(e)?;
    let Some(rte) = stream_of(p, st, array, pfn, &mut b.test.stream)? else { return Ok(false) };
    if rte.array.is_null() {
        unnest_array_rte_inner(crate::pg::tagged(input), rte)?;
        rte.r#fn = pfn;
    }
    b.test.nullable = true;
    b.heap = keep_ref(pg_copy(e)?);
    // SAFETY: `p` holds live planner state and `rte`/`b` are valid.
    unsafe {
        let mut bind = |rte: &mut CSiftAggElemRte| {
            let mut parts = b.parts;
            let ok = unnest_path_quals_inner(p, rte, e, &mut parts)?;
            b.parts = keep_list(parts);
            Ok::<_, SiftError>(ok)
        };
        if !is_table {
            return Ok(bind(rte)?
                && (!unnest_path_keyed_inner(e)?
                    || unnest_doc_leaf_inner(p, rte, &mut b.test.doc_leaf)?
                    || b.test.need == 1));
        }
        if p.jb_exact_values() && b.test.need == 1 && unnest_path_keyed_inner(e)? {
            let mut typed = *rte;
            typed.names = list_copy(PgRef::from_raw(rte.names.cast()))?.as_ptr().cast();
            typed.types = list_copy(PgRef::from_raw(rte.types.cast()))?.as_ptr().cast();
            typed.kinds = list_copy(PgRef::from_raw(rte.kinds.cast()))?.as_ptr().cast();
            if bind(&mut typed)? {
                *rte = typed;
                return Ok(true);
            }
        }
    }
    p.heap_rows = true;
    Ok(true)
}

unsafe fn array_elems_held(p: &mut CAggPlan, e: NodeOpt<'_>) -> PlanResult<bool> {
    let mut rte = CSiftAggElemRte::default();
    // SAFETY: the array expression belongs to the current test.
    let array = unsafe { PgRef::from_raw(array_test_array_inner(e)?.as_ptr().cast()) };
    unnest_array_rte_inner(array, &mut rte)?;
    rte.r#fn = SAGG_E_UNNEST;
    let mut el = CSiftAggXElem::zero();
    let mut names = PgListRef::NIL;
    // SAFETY: `p` holds live planner state.
    Ok(unsafe { unnest_elem_seed_inner(p, &rte, false, &mut el, &mut names)? } && el.image == 0)
}

unsafe fn build_tests(
    p: &mut CAggPlan,
    cands: &[TestCand],
    st: &mut TestStreams,
) -> PlanResult<Option<Vec<TestBuilt>>> {
    let rel = crate::plan::unnest::host::rel_paths(unsafe { PgRef::from_raw(p.rel.cast()) })?;
    let mut out = Vec::with_capacity(cands.len());
    // SAFETY: `p` and each `c.td` (if present) are live PG planner handles.
    unsafe {
        let rel_relids = PgSet::from_raw(rel.arg0.cast());
        for &c in cands {
            if c.sp.is_none() && array_test_call_inner(c.node)? && !array_elems_held(p, c.node)? {
                continue;
            }
            let td = c.td.map(|r| &*r.as_ptr());
            let defer_td = if let Some(td) = td
                && !td.ri.is_null()
            {
                PgSet::from_raw(node_inspect(PgRef::from_raw(td.ri.cast()))?.ptrs[2].cast())
                    .iter()
                    .any(|r| !rel_relids.contains(r))
            } else {
                false
            };
            let mut test = CSiftAggXTest::zero();
            test.need = sift_rs_un_exists_test_need(c.r#where.is_some(), c.negated);
            test.joined = c.bind.is_some() || defer_td;
            test.stage = td.map_or(-1, |t| t.stage);
            let mut built = TestBuilt {
                cand: c,
                index: out.len() as c_int,
                test,
                quals: None,
                ors: None,
                parts: PgListRef::NIL,
                heap: None,
                map: [0; SIFT_AGG_XELEM_COLS],
                elem_rel: None,
            };
            let ok = if c.sp.is_some() { build_exists(p, st, &mut built)? } else { build_path(p, st, &mut built)? };
            if !ok {
                return Ok(None);
            }
            out.push(built);
        }
    }
    Ok(Some(out))
}

unsafe fn seed_streams(p: &mut CAggPlan, st: &TestStreams) -> PlanResult<bool> {
    // SAFETY: `p.xseed` is an initialized `CSiftAggExt`.
    unsafe {
        let x = &mut *p.xseed;
        for s in st.nfixed.max(1)..st.n {
            let (mut names, idx) = (PgListRef::NIL, x.nstreams as usize);
            if !unnest_elem_seed_inner(p, &st.rte[s], false, &mut x.streams[idx], &mut names)? {
                return Ok(false);
            }
            x.stream_names = lappend(x.stream_names.cast(), names.as_ptr().cast())?.cast();
            x.stream_arrays =
                lappend(x.stream_arrays.cast(), pg_copy(PgRef::from_raw(st.rte[s].array.cast()))?.as_ptr())?.cast();
            x.nstreams += 1;
        }
        Ok(true)
    }
}

unsafe fn build_exists_quals(p: &mut CAggPlan, tests: &mut [TestBuilt]) -> PlanResult<bool> {
    let own = p.elem_rel;
    let mut ok = true;
    let res = (|| -> PlanResult<bool> {
        for b in tests {
            p.elem_rel = b.elem_rel.as_ptr().cast();
            p.elem_map = b.map.as_ptr();
            p.elem_stream = b.test.stream;
            // SAFETY: `p.xseed` and `b.elem_rel` are live PG planner handles.
            ok = ok && (b.cand.sp.is_none() || unsafe { exists_quals(p, b)? });
        }
        Ok(ok)
    })();
    p.elem_rel = own;
    p.elem_map = ptr::null();
    p.elem_stream = 0;
    res
}

fn store_tests(x: &mut sift_pg_agg_abi::agg::CSiftAggExt, tests: &[TestBuilt]) -> PlanResult<bool> {
    for b in tests {
        x.test[x.ntests as usize] = b.test;
        x.ntests += 1;
        let p1 = if b.cand.sp.is_some() { list_make1(b.quals.as_ptr())? } else { b.parts.as_ptr().cast() };
        let p2 = if b.heap.is_some() { list_make1(b.heap.as_ptr())? } else { ptr::null_mut() };
        x.test_quals = lappend(x.test_quals.cast(), list_make3(p1, p2, b.ors.as_ptr())?)?.cast();
    }
    Ok(true)
}

#[derive(Debug)]
pub struct TestInfo {
    pub elem_rel: *mut sift_abi::HostRelOptInfo,
    pub elem_map: *const c_int,
    pub stream: c_int,
    pub td: *const crate::plan::abi::join::CSiftAggExistsTestDim,
    pub(in crate::plan::unnest) index: c_int,
}

pub unsafe fn unnest_test_info_inner(p: &CAggPlan, at: c_int, by_dim: bool) -> PlanResult<Option<TestInfo>> {
    // SAFETY: `p.tests` is null or owned by `store_plan_tests`.
    let tests = unsafe { tests_slice(p)? };
    let mut dims = [0i32; SIFT_AGG_XTESTS];
    let mut ndims = [0i32; SIFT_AGG_XTESTS];
    let n = tests.len().min(SIFT_AGG_XTESTS);
    for (i, b) in tests.iter().take(n).enumerate() {
        dims[i] = b.test.dim;
        ndims[i] = b.test.ndims;
    }
    let hit = sift_rs_un_exists_find_test_idx(&dims[..n], &ndims[..n], at, by_dim);
    let Some(b) = usize::try_from(hit).ok().and_then(|i| tests.get(i)) else { return Ok(None) };
    Ok(Some(TestInfo {
        elem_rel: b.elem_rel.as_ptr().cast(),
        elem_map: b.map.as_ptr(),
        stream: b.test.stream,
        td: b.cand.td.as_ptr().cast_const(),
        index: hit,
    }))
}

pub unsafe fn unnest_tests_beside_inner(
    p: &mut CAggPlan,
    own: &CSiftAggElemRte,
    out: NodeOpt<'_>,
    extra: NodeOpt<'_>,
    splits: NodeOpt<'_>,
) -> PlanResult<()> {
    // SAFETY: `p` holds live planner state and initialized `p.xseed`.
    unsafe {
        let streams = p.jb_streams();
        let wflags = p.jb_where_flags() && !p.is_table;
        let pres_rel = crate::plan::rewrites::plan_compile::plan_rel_impl(p)?;
        let cands = collect_cands(
            PgRef::from_raw(p.root),
            PgRef::from_raw(p.rel.cast()),
            PgRef::from_raw(out.as_ptr().cast()),
            extra,
            wflags,
            p.is_table,
            PgListRef::from_raw(splits.as_ptr().cast()),
            Some(&pres_rel),
            PgListRef::from_raw(p.test_dims.cast()),
        )?;
        if cands.is_empty() || !streams {
            return Ok(());
        }
        for pass in 0..2 {
            let mut st = TestStreams::new();
            st.n = 1;
            st.nfixed = 1;
            st.rte[0] = *own;
            let filtered: Vec<TestCand>;
            let try_cands: &[TestCand] = if pass == 0 {
                &cands
            } else {
                filtered = cands.iter().copied().filter(|c| c.r#where.is_none()).collect();
                &filtered
            };
            if !try_cands.is_empty()
                && let Some(mut built) = build_tests(p, try_cands, &mut st)?
                && seed_streams(p, &st)?
                && build_exists_quals(p, &mut built)?
                && store_tests(&mut *p.xseed, &built)?
            {
                store_plan_tests(p, built)?;
                return Ok(());
            }
            p.tests = ptr::null_mut();
            let x = &mut *p.xseed;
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

fn test_flag(tests: &[TestBuilt], node: NodeOpt<'_>) -> PlanResult<c_int> {
    for b in tests {
        if b.cand.r#where.is_none() && pg_equal(b.cand.node, node)? {
            return Ok(b.index);
        }
    }
    Ok(-1)
}

pub(crate) unsafe fn unnest_test_qual_impl<'a>(
    p: &'a CAggPlan,
    conjunct: NodeOpt<'_>,
) -> PlanResult<Option<PgRef<'a, sift_pg_sys::pg::Expr>>> {
    let mut negated = false;
    let node = test_node(unsafe { PgRef::from_raw(p.root) }, conjunct, p.is_table, &mut negated)?;
    // SAFETY: `p.tests` is null or owned by `store_plan_tests`.
    unsafe {
        let k = if node.is_some() { test_flag(tests_slice(p)?, node)? } else { -1 };
        if k < 0 {
            return Ok(None);
        }
        let flag = make_var(INDEX_VAR as u32, SIFT_AGG_XFLAG_VATT + k, BOOLOID, -1, 0, 0)?;
        make_opclause(BOOLEAN_EQUAL_OPERATOR, BOOLOID, false, flag, make_bool_const(!negated, false)?, 0, 0, false)
            .map(|p| PgRef::from_raw(p.as_ptr().cast()))
    }
}

pub(crate) unsafe fn unnest_test_vatt_impl(
    p: &CAggPlan,
    e: Option<PgRef<'_, sift_pg_sys::pg::Expr>>,
) -> PlanResult<c_int> {
    let e = e.map_or(ptr::null_mut(), PgRef::as_ptr);
    let mut negated = false;
    let node =
        test_node(unsafe { PgRef::from_raw(p.root) }, unsafe { PgRef::from_raw(e.cast()) }, p.is_table, &mut negated)?
            .as_ptr();
    // SAFETY: `p.tests` is null or owned by `store_plan_tests`.
    let k = if !node.is_null() && !negated && node == e.cast() {
        test_flag(unsafe { tests_slice(p)? }, unsafe { PgRef::from_raw(node.cast()) })?
    } else {
        -1
    };
    Ok(if k < 0 { 0 } else { SIFT_AGG_XFLAG_VATT + k })
}

pub(crate) unsafe fn unnest_split_flag_impl(
    p: &CAggPlan,
    sp: Option<PgRef<'_, sift_pg_sys::pg::SubPlan>>,
    value: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
) -> PlanResult<c_int> {
    // SAFETY: `p.tests` is null or owned by `store_plan_tests`.
    for b in unsafe { tests_slice(p)? } {
        let c = b.cand;
        if c.sp.as_ptr() == sp.as_ptr() && c.bind.is_some() && pg_equal(node_of(c.value), node_of(value))? {
            return Ok(b.index);
        }
    }
    Ok(-1)
}

pub unsafe fn unnest_test_ri_inner(p: &CAggPlan, ri: NodeOpt<'_>) -> PlanResult<bool> {
    if ri.as_ptr().cast_const() == p.sub_qual.cast() {
        return Ok(true);
    }
    // SAFETY: `p.tests` is null or owned by `store_plan_tests`.
    Ok(unsafe { tests_slice(p)? }.iter().any(|b| b.cand.r#where.as_ptr().cast() == ri.as_ptr()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_test_ri(p: *const CAggPlan, ri: *const RestrictInfo) -> bool {
    pg_call_ret(false, || unsafe { unnest_test_ri_inner(&*p, PgRef::from_raw(ri.cast())) })
}

pub unsafe fn unnest_exists_cost_inner(p: &mut CAggPlan) -> PlanResult<f64> {
    let mut test_ops = [0.0f64; SIFT_AGG_XTESTS];
    let mut parts = [0i32; SIFT_AGG_XTESTS];
    // SAFETY: `p.tests` and `p.xseed` are live planner handles.
    unsafe {
        let tests = tests_slice(p)?;
        let n = tests.len().min(SIFT_AGG_XTESTS);
        for (i, b) in tests.iter().take(n).enumerate() {
            let cand = b.cand;
            let array_test = cand.sp.is_none() && array_test_call_inner(cand.node)?;
            test_ops[i] = if array_test {
                array_test_ops_inner(PgRef::from_raw(p.root), cand.node)?
            } else if !b.parts.is_empty() && !p.heap_rows {
                VECTOR_TEST_ROW_OPERATORS
            } else {
                EXISTS_ROW_OPERATORS
            };
            parts[i] = b.parts.len() as i32;
        }
        let rel_i = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.rel.cast()))?;
        let read_share = unnest_read_share_inner(p, rel_i.f64s[0])?;
        let (cpu_op, _, _, _, _) = pg_globals()?;
        let inits_cost = if !p.xseed.is_null() {
            exists_inits_cost_inner(planner::live(p.root)?, PgListRef::from_raw((*p.xseed).test_inits.cast()))?
        } else {
            0.0
        };
        Ok(sift_rs_un_exists_cost(read_share, rel_i.f64s[1], cpu_op, inits_cost, &test_ops[..n], &parts[..n]))
    }
}

pub unsafe fn unnest_tests_seed_inner(p: &mut CAggPlan, extra: NodeOpt<'_>, splits: NodeOpt<'_>) -> PlanResult<bool> {
    // SAFETY: `p` holds live planner state.
    unsafe {
        let mut st = TestStreams::new();
        let pres_rel = crate::plan::rewrites::plan_compile::plan_rel_impl(p)?;
        let cands = collect_cands(
            PgRef::from_raw(p.root),
            PgRef::from_raw(p.rel.cast()),
            PgRef::from_raw(p.out.cast()),
            extra,
            p.jb_where_flags() && !p.is_table,
            p.is_table,
            PgListRef::from_raw(splits.as_ptr().cast()),
            Some(&pres_rel),
            PgListRef::from_raw(p.test_dims.cast()),
        )?;
        if cands.is_empty() {
            return Ok(true);
        }
        let Some(mut built) = build_tests(p, &cands, &mut st)? else { return Ok(false) };
        if built.is_empty() {
            return Ok(true);
        }
        if !unnest_seed_inner(p, None, &st.rte[0], false)?
            || !seed_streams(p, &st)?
            || !build_exists_quals(p, &mut built)?
        {
            return Ok(false);
        }
        (*p.xseed).row_tests = true;
        let ok = store_tests(&mut *p.xseed, &built)?;
        if ok {
            store_plan_tests(p, built)?;
        }
        Ok(ok)
    }
}

pub unsafe fn unnest_exists_seed_inner(p: &mut CAggPlan, extra: NodeOpt<'_>) -> PlanResult<bool> {
    let batch_ok = p.batch_ok;
    // SAFETY: `p` holds live planner state.
    let seeded = unsafe { unnest_tests_seed_inner(p, extra, None)? } && !p.xseed.is_null();
    if !seeded {
        p.tests = ptr::null_mut();
        p.xseed = ptr::null_mut();
        p.batch_ok = batch_ok;
    }
    Ok(seeded)
}

pub unsafe fn unnest_exists_compile_inner(
    p: &mut CAggPlan,
    extra: NodeOpt<'_>,
    group_exprs: NodeOpt<'_>,
) -> PlanResult<bool> {
    // SAFETY: `p` holds live planner state.
    unsafe {
        Ok(unnest_compile_inner(p, extra, group_exprs)? && unnest_where_inner(p)? && unnest_matches_native_inner(p)?)
    }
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

fn unnest_cand_hint_walk(n: NodeOpt<'_>) -> PlanResult<bool> {
    if n.is_none() {
        return Ok(false);
    }
    let ni = node_inspect(n)?;
    match ni.tag {
        TAG_VAR | TAG_CONST => Ok(!plain_scalar_oid(ni.u32s[0])),
        TAG_RESTRICTINFO | TAG_TARGETENTRY => unnest_cand_hint_walk(ni.child(0)),
        TAG_AGGREF => Ok(!ni.ptrs[1].is_null() || unnest_cand_hint_walk(ni.child(0))?),
        TAG_SUBPLAN | TAG_FUNCEXPR | TAG_CASEEXPR | TAG_PHV | TAG_SUBSCRIPTING => Ok(true),
        _ => {
            let kids = node_children(n)?.as_ptr();
            for item in list_ptrs(kids.cast()) {
                if unnest_cand_hint_walk(unsafe { PgRef::from_raw(item.cast()) })? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

pub(crate) fn unnest_exists_paths_impl(
    root: PlanRootOpt<'_>,
    rel: Option<PgRef<'_, sift_abi::HostRel>>,
    out: PlanRelOpt<'_>,
    extra: NodeOpt<'_>,
    group_exprs: NodeList<'_>,
) -> PlanResult<()> {
    let subplans = root_info(root)?.arg2;
    let rel_i = crate::plan::unnest::host::rel_paths(unsafe { PgRef::from_raw(rel.as_ptr().cast()) })?;
    let out_exprs = crate::plan::unnest::host::rel_paths(unsafe { PgRef::from_raw(out.as_ptr().cast()) })?.arg5;
    let having = extra_having(extra)?;
    if subplans.is_null()
        && !unnest_cand_hint_walk(unsafe { PgRef::from_raw(rel_i.arg3.cast()) })?
        && !unnest_cand_hint_walk(unsafe { PgRef::from_raw(out_exprs.cast()) })?
        && (having.is_none() || !unnest_cand_hint_walk(having)?)
    {
        return Ok(());
    }
    if !fact_ok(root, unsafe { PgRef::from_raw(rel.as_ptr().cast()) })? {
        return Ok(());
    }
    for_each_source_plan(
        root,
        unsafe { PgRef::from_raw(rel.as_ptr().cast()) },
        None,
        opt_abi(out),
        |s_i| {
            let is_table = s_i.is_table;
            Ok(!collect_cands(root, rel, out, extra, true, is_table, PgListRef::NIL, None, PgListRef::NIL)?.is_empty())
        },
        |p, _s_i, _source| {
            // SAFETY: `p` is a live `CAggPlan` created by `for_each_source_plan`.
            unsafe {
                p.check_path_avg = p.has_float8_paths_bounded();
                if unnest_exists_seed_inner(p, extra)?
                    && unnest_exists_compile_inner(p, extra, PgRef::from_raw(group_exprs.as_ptr().cast()))?
                {
                    let cost = unnest_exists_cost_inner(p)?;
                    plan_add_path(p, PgRef::from_raw(group_exprs.as_ptr().cast()), having, 0.0, cost, rel_i.f64s[0])?;
                }
            }
            Ok(true)
        },
    )
}
