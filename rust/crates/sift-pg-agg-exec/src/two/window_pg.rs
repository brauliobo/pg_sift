//! Two-level aggregation execution & plan-equivalence helpers ported from `postgres/exec/agg/window.c`.

use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::state::agg_state_tail;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::plan::scope_route_cache::CSiftAggScopeRoute;
use crate::two::abi::CTwoStateTail;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicI32, Ordering};
use sift_abi::handles::{SiftAggCall, SiftAggGroup, SiftAggState, SiftTwoExtPlan, TwoHash, TwoPlan, TwoState};
use sift_abi::{
    HostMemCtx, HostSlot, PgCustomScanState, PgExecutorState, PgExprContext, PgList, PgNode, PgTupleDesc, SiftErrBuf,
    SiftStatus,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::{externs as pge, pg_try_call, server as pgs};
use sift_pg_sys::pg::{
    self, Aggref, CustomScanState, Expr, ExprState, Node, NodeTag, Plan, PlanState, SubqueryScanState,
};

const SIFT_AGG_MAX_KEYS: usize = 32;
const SIFT_STAR_MAX_DIMS: usize = 16;
const SIFT_STAR_MAX_KEYS: usize = 8;
const SIFT_STAR_MAX_PAY: usize = 16;
const SIFT_AGG_XELEM_COLS: usize = 16;
const SIFT_TWO_CELLS_MAX_AGGS: usize = 64;
const SIFT_TWO_BIN_MAX_CLAUSES: usize = 4;
const SIFT_AGG_ELEM_VATT: i16 = 1 << 13;
const INDEX_VAR: i32 = 65002;
const SK_ISNULL: c_int = 0x0001;
const SK_SEARCHARRAY: c_int = 0x0020;
const STWO_KEY_ELEM: u8 = 1;
const STWO_KEY_ATTR: u8 = 5;
const STWO_KEY_JEXPR: u8 = 7;
const STWO_KEY_CONST: u8 = 9;
const SAGG_COUNT_STAR: u32 = 0;
const SAGG_COUNT: u32 = 1;
const SAGG_GEN_PG: u32 = 12;
const PG_CATALOG_NAMESPACE: u32 = 11;
const AGGKIND_NORMAL: c_char = b'n' as c_char;

static COMPAT_META_BUF: [AtomicI32; 13] = [const { AtomicI32::new(0) }; 13];

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftTwoKeyPlan {
    kind: u8,
    idx: c_int,
    dim: c_int,
    pay: c_int,
    attno: i16,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftTwoBinPred {
    ecol: c_int,
    nclauses: c_int,
    is_or: bool,
    want_nonnull: bool,
    op: [u8; SIFT_TWO_BIN_MAX_CLAUSES],
    val: [f64; SIFT_TWO_BIN_MAX_CLAUSES],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftTwoAggMap {
    src: u32,
    ecol: c_int,
    inner_key: c_int,
    has_bin: bool,
    map_only_bin: bool,
    bin: CSiftTwoBinPred,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftTwoCellsPlan {
    inner_elem_dims: u64,
    outer_dims: u64,
    key_ecol: [c_int; SIFT_AGG_MAX_KEYS],
    month_key_idx: c_int,
    pub(crate) rewrite_dist_id: u64,
    naggs: c_int,
    agg: [CSiftTwoAggMap; SIFT_TWO_CELLS_MAX_AGGS],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftTwoDeadLookupPlan {
    pub(crate) lookup_relid: u32,
    out_attnum: [i16; SIFT_STAR_MAX_PAY],
    key_attnum: [i16; SIFT_STAR_MAX_KEYS],
    out_slot: [i16; SIFT_STAR_MAX_PAY],
    key_slot: [i16; SIFT_STAR_MAX_KEYS],
    static_quals: *mut PgList,
    unique_keys: *mut PgList,
    has_limit_one: bool,
    parameterized: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftTwoDeadLookup {
    key: [CSiftAggCol; SIFT_STAR_MAX_KEYS],
    key_mask: u32,
    raw_elem_cols: u64,
    resid_dead_pay: [i8; SIFT_AGG_XELEM_COLS],
    jexpr_dead_pay: *mut i8,
    dim_states: *const PgList,
    pub(crate) plan: CSiftTwoDeadLookupPlan,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftTwoExtPlan {
    pub(crate) base: CSiftTwoCellsPlan,
    magic: u32,
    keys: [CSiftTwoKeyPlan; SIFT_AGG_MAX_KEYS],
    n_spine_keys: c_int,
    spine_keys: [CSiftTwoKeyPlan; SIFT_STAR_MAX_KEYS],
    has_month: bool,
    month_shifted: bool,
    month_unit: u32,
    month_date_col: CSiftAggCol,
    month_date_rcol: c_int,
    month_iv_pay: c_int,
    month_const_iv: pg::Interval,
    mapped_elem_quals: *mut PgList,
    mapped_elem_where_cols: u64,
    mapped_elem_multi_in_cols: u64,
    elem_where_cols: u64,
    elem_where_multi_cols: u64,
    elem_notnull_cols: u64,
    filter_ecol: c_int,
    agg_fclause: [c_int; SIFT_TWO_CELLS_MAX_AGGS],
    mapping_entity_dim: c_int,
    lookup_dims: u32,
    lookup_group_pay: [u32; SIFT_STAR_MAX_DIMS],
    lookup_common_pay: [u32; SIFT_STAR_MAX_DIMS],
    bail_no_cube: bool,
    data_bailed: *mut bool,
    jexpr_keys: *mut sift_abi::PgBitmapset,
    derive_mask: u32,
    pub(crate) spine_hash: *mut c_void,
    pub(crate) arm_desc: *mut PgTupleDesc,
    outer_inputs: *const PgList,
    spine_cell_keys: *const PgList,
    nconsts: c_int,
    consts: [*const pg::Const; SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS],
    pub(crate) dead_left_dim: c_int,
    pub(crate) dead_lookup: CSiftTwoDeadLookup,
    mapped_raw_leaf: c_int,
    mapped_notnull_elem_mask: u64,
    mapped_null_elem_mask: u64,
    njexpr: c_int,
    jexpr_elem_slot: *mut i8,
    pair_disjoint_ecol: c_int,
    pair_rollup_ok: bool,
    pair_ok_grans: *mut c_void,
    pair_check_grans: *mut c_void,
    jexpr_cache: *mut *mut c_void,
}

#[repr(C)]
struct CTwoPlanHead {
    root: *mut pg::PlannerInfo,
    _input: *mut pg::RelOptInfo,
    _rel: *mut pg::RelOptInfo,
    _srti: u32,
    _ndims: c_int,
    _dim: *mut c_void,
    _post_quals: *mut pg::List,
    _ncols: c_int,
    _narms: c_int,
    _arm_capacity: c_int,
    _arm: *mut c_void,
    spec: *mut CSiftAggSpec,
}

#[repr(C)]
struct TgvPairElemMap {
    ncols: c_int,
    map: [c_int; SIFT_AGG_XELEM_COLS],
    ok: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct TgvParamMap {
    n: c_int,
    from: [c_int; 16],
    to: [c_int; 16],
}

unsafe extern "C-unwind" {
    fn sift_two_hash_join_spilled(h: *mut TwoHash, cd: pg::TupleDesc, emit: *mut c_void, arg: *mut c_void);
}

#[inline]
fn write_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}

#[inline]
pub fn sift_tgv_two_state_tail(st: *mut PgCustomScanState) -> *mut u8 {
    let hdr = size_of::<CustomScanState>();
    // SAFETY: `st` allocates `CustomScanState` followed immediately by `CTwoStateTail`.
    unsafe { opt_slice_mut(st.cast::<u8>(), hdr + size_of::<CTwoStateTail>())[hdr..].as_mut_ptr() }
}

#[inline]
fn two_state_tail<'a>(st: *mut TwoState) -> &'a mut CTwoStateTail {
    // SAFETY: `st` is an initialized `TwoState` whose tail is `CTwoStateTail`.
    unsafe { &mut *sift_tgv_two_state_tail(st.cast()).cast::<CTwoStateTail>() }
}

#[inline]
fn list_len(l: *const pg::List) -> usize {
    if l.is_null() { 0 } else { unsafe { sift_pg_sys::pg_list_len(l.cast()).max(0) as usize } }
}

#[inline]
fn list_nth_ptr<T>(l: *const pg::List, i: usize) -> *mut T {
    unsafe { sift_pg_base::pg::list_nth::<T>(l.cast(), i).unwrap_or(ptr::null_mut()) }
}

#[inline]
fn list_nth_int(l: *const pg::List, i: usize) -> c_int {
    unsafe { sift_pg_base::pg::list_nth_int(l.cast(), i).unwrap_or(0) }
}

#[inline]
fn exec_get_result_type(ps: *mut PlanState) -> pg::TupleDesc {
    unsafe { (*ps).ps_ResultTupleDesc }
}

unsafe extern "C-unwind" fn tgv_remap_params_m(n: *mut Node, cx: *mut c_void) -> *mut Node {
    unsafe {
        if n.is_null() {
            return ptr::null_mut();
        }
        let pmap = &*cx.cast::<TgvParamMap>();
        if (*n).type_ == NodeTag::T_Param {
            let p = pg::copyObjectImpl(n.cast()).cast::<pg::Param>();
            if (*p).paramkind == pg::ParamKind::PARAM_EXEC {
                for i in (0..pmap.n.max(0) as usize).rev() {
                    if (*p).paramid == pmap.from[i] {
                        (*p).paramid = pmap.to[i];
                        break;
                    }
                }
            }
            return p.cast();
        }
        if (*n).type_ == NodeTag::T_RangeTblFunction {
            let rt = pg::copyObjectImpl(n.cast()).cast::<pg::RangeTblFunction>();
            (*rt).funcexpr = tgv_remap_params_m((*rt).funcexpr, cx);
            if !(*rt).funcparams.is_null() {
                let mut remapped: *mut pg::Bitmapset = ptr::null_mut();
                for x in bms_iter((*rt).funcparams) {
                    let mut mapped = x;
                    for i in (0..pmap.n.max(0) as usize).rev() {
                        if x == pmap.from[i] {
                            mapped = pmap.to[i];
                            break;
                        }
                    }
                    remapped = pgs::bms_add_member(remapped.cast(), mapped).cast();
                }
                (*rt).funcparams = remapped;
            }
            return rt.cast();
        }
        pg::expression_tree_mutator_impl(n, Some(tgv_remap_params_m), cx)
    }
}

fn tgv_same_pe(a: *const Node, ra: u32, b: *const Node, rb: u32, pmap: Option<&TgvParamMap>) -> bool {
    unsafe {
        if a == b {
            return true;
        }
        if a.is_null() || b.is_null() {
            return false;
        }
        if ra == rb && pmap.is_none_or(|p| p.n == 0) {
            return pg::equal(a.cast(), b.cast());
        }
        let m = match pmap {
            Some(p) if p.n > 0 => tgv_remap_params_m(a.cast_mut(), ptr::from_ref(p).cast_mut().cast()),
            _ => pg::copyObjectImpl(a.cast()).cast::<Node>(),
        };
        if ra != rb {
            pg::ChangeVarNodes(m, ra as c_int, rb as c_int, 0);
        }
        pg::equal(m.cast(), b.cast())
    }
}

fn tgv_same_dim_plan_ex(es: *mut pg::EState, a: *const Plan, b: *const Plan, pmap: Option<&TgvParamMap>) -> bool {
    unsafe {
        if a == b {
            return true;
        }
        if a.is_null() || b.is_null() || (*a).type_ != (*b).type_ {
            return false;
        }
        let tag = (*a).type_;
        if tag == NodeTag::T_CteScan {
            let (ca, cb) = (&*a.cast::<pg::CteScan>(), &*b.cast::<pg::CteScan>());
            return ca.ctePlanId == cb.ctePlanId
                && tgv_same_pe((*a).qual.cast(), ca.scan.scanrelid, (*b).qual.cast(), cb.scan.scanrelid, pmap);
        }
        if matches!(
            tag,
            NodeTag::T_SeqScan
                | NodeTag::T_IndexScan
                | NodeTag::T_IndexOnlyScan
                | NodeTag::T_BitmapHeapScan
                | NodeTag::T_BitmapIndexScan
        ) {
            let (sa, sb) = (&*a.cast::<pg::Scan>(), &*b.cast::<pg::Scan>());
            let rta = list_nth_ptr::<pg::RangeTblEntry>((*es).es_range_table, (sa.scanrelid - 1) as usize);
            let rtb = list_nth_ptr::<pg::RangeTblEntry>((*es).es_range_table, (sb.scanrelid - 1) as usize);
            if (*rta).relid != (*rtb).relid {
                return false;
            }
            if tag != NodeTag::T_BitmapIndexScan
                && !tgv_same_pe((*a).qual.cast(), sa.scanrelid, (*b).qual.cast(), sb.scanrelid, pmap)
            {
                return false;
            }
            if tag == NodeTag::T_BitmapHeapScan {
                let (ba, bb) = (&*a.cast::<pg::BitmapHeapScan>(), &*b.cast::<pg::BitmapHeapScan>());
                return tgv_same_pe(
                    ba.bitmapqualorig.cast(),
                    sa.scanrelid,
                    bb.bitmapqualorig.cast(),
                    sb.scanrelid,
                    pmap,
                ) && tgv_same_dim_plan_ex(es, (*a).lefttree, (*b).lefttree, pmap);
            }
            if tag == NodeTag::T_IndexScan {
                let (ia, ib) = (&*a.cast::<pg::IndexScan>(), &*b.cast::<pg::IndexScan>());
                return ia.indexid == ib.indexid
                    && tgv_same_pe(ia.indexqual.cast(), sa.scanrelid, ib.indexqual.cast(), sb.scanrelid, pmap);
            }
            if tag == NodeTag::T_IndexOnlyScan {
                let (ia, ib) = (&*a.cast::<pg::IndexOnlyScan>(), &*b.cast::<pg::IndexOnlyScan>());
                return ia.indexid == ib.indexid
                    && tgv_same_pe(ia.indexqual.cast(), sa.scanrelid, ib.indexqual.cast(), sb.scanrelid, pmap);
            }
            if tag == NodeTag::T_BitmapIndexScan {
                let (ia, ib) = (&*a.cast::<pg::BitmapIndexScan>(), &*b.cast::<pg::BitmapIndexScan>());
                return ia.indexid == ib.indexid
                    && tgv_same_pe(ia.indexqual.cast(), sa.scanrelid, ib.indexqual.cast(), sb.scanrelid, pmap);
            }
            return true;
        }
        if tag == NodeTag::T_SubqueryScan {
            let (sa, sb) = (&*a.cast::<pg::SubqueryScan>(), &*b.cast::<pg::SubqueryScan>());
            return tgv_same_pe((*a).qual.cast(), sa.scan.scanrelid, (*b).qual.cast(), sb.scan.scanrelid, pmap)
                && tgv_same_dim_plan_ex(es, sa.subplan, sb.subplan, pmap);
        }
        if tag == NodeTag::T_ValuesScan {
            let (va, vb) = (&*a.cast::<pg::ValuesScan>(), &*b.cast::<pg::ValuesScan>());
            return tgv_same_pe(
                va.values_lists.cast(),
                va.scan.scanrelid,
                vb.values_lists.cast(),
                vb.scan.scanrelid,
                pmap,
            ) && tgv_same_pe((*a).qual.cast(), va.scan.scanrelid, (*b).qual.cast(), vb.scan.scanrelid, pmap);
        }
        if tag == NodeTag::T_FunctionScan {
            let (fa, fb) = (&*a.cast::<pg::FunctionScan>(), &*b.cast::<pg::FunctionScan>());
            return fa.funcordinality == fb.funcordinality
                && tgv_same_pe(fa.functions.cast(), fa.scan.scanrelid, fb.functions.cast(), fb.scan.scanrelid, pmap)
                && tgv_same_pe((*a).qual.cast(), fa.scan.scanrelid, (*b).qual.cast(), fb.scan.scanrelid, pmap);
        }
        if tag == NodeTag::T_Result {
            let (ra, rb) = (&*a.cast::<pg::Result>(), &*b.cast::<pg::Result>());
            return (*a).qual.is_null()
                && (*b).qual.is_null()
                && tgv_same_pe(ra.resconstantqual, 0, rb.resconstantqual, 0, pmap)
                && tgv_same_dim_plan_ex(es, (*a).lefttree, (*b).lefttree, pmap);
        }
        if matches!(
            tag,
            NodeTag::T_Agg
                | NodeTag::T_Sort
                | NodeTag::T_Unique
                | NodeTag::T_Material
                | NodeTag::T_Limit
                | NodeTag::T_Hash
        ) {
            return (*a).qual.is_null()
                && (*b).qual.is_null()
                && tgv_same_dim_plan_ex(es, (*a).lefttree, (*b).lefttree, pmap);
        }
        if tag == NodeTag::T_NestLoop {
            let (na, nb) = (&*a.cast::<pg::NestLoop>(), &*b.cast::<pg::NestLoop>());
            let mut rmap = pmap.copied().unwrap_or_default();
            if !(*a).qual.is_null()
                || !(*b).qual.is_null()
                || na.join.jointype != nb.join.jointype
                || !tgv_same_pe(na.join.joinqual.cast(), 0, nb.join.joinqual.cast(), 0, pmap)
                || list_len(na.nestParams) != list_len(nb.nestParams)
                || !tgv_same_dim_plan_ex(es, (*a).lefttree, (*b).lefttree, pmap)
            {
                return false;
            }
            for i in 0..list_len(na.nestParams) {
                let pa = &*list_nth_ptr::<pg::NestLoopParam>(na.nestParams, i);
                let pb = &*list_nth_ptr::<pg::NestLoopParam>(nb.nestParams, i);
                if !pg::equal(pa.paramval.cast(), pb.paramval.cast()) || rmap.n >= 16 {
                    return false;
                }
                let idx = rmap.n as usize;
                rmap.from[idx] = pa.paramno;
                rmap.to[idx] = pb.paramno;
                rmap.n += 1;
            }
            return tgv_same_dim_plan_ex(es, (*a).righttree, (*b).righttree, (rmap.n > 0).then_some(&rmap));
        }
        if matches!(tag, NodeTag::T_HashJoin | NodeTag::T_MergeJoin) {
            return (*a).qual.is_null()
                && (*b).qual.is_null()
                && tgv_same_dim_plan_ex(es, (*a).lefttree, (*b).lefttree, pmap)
                && tgv_same_dim_plan_ex(es, (*a).righttree, (*b).righttree, pmap);
        }
        if tag == NodeTag::T_Append {
            let (aa, ab) = (&*a.cast::<pg::Append>(), &*b.cast::<pg::Append>());
            if !(*a).qual.is_null() || !(*b).qual.is_null() || list_len(aa.appendplans) != list_len(ab.appendplans) {
                return false;
            }
            for i in 0..list_len(aa.appendplans) {
                if !tgv_same_dim_plan_ex(
                    es,
                    list_nth_ptr::<Plan>(aa.appendplans, i),
                    list_nth_ptr::<Plan>(ab.appendplans, i),
                    pmap,
                ) {
                    return false;
                }
            }
            return true;
        }
        false
    }
}

unsafe extern "C-unwind" fn tgv_remap_elem_m(n: *mut Node, cx: *mut c_void) -> *mut Node {
    unsafe {
        if n.is_null() {
            return ptr::null_mut();
        }
        let m = &mut *cx.cast::<TgvPairElemMap>();
        if (*n).type_ == NodeTag::T_Var {
            let v = pg::copyObjectImpl(n.cast()).cast::<pg::Var>();
            if (*v).varno == INDEX_VAR
                && (*v).varattno >= SIFT_AGG_ELEM_VATT
                && (*v).varattno < SIFT_AGG_ELEM_VATT + (SIFT_AGG_XELEM_COLS as i16)
            {
                let c = c_int::from((*v).varattno - SIFT_AGG_ELEM_VATT);
                if c < 0 || c >= m.ncols || m.map[c as usize] < 0 {
                    m.ok = false;
                    return v.cast();
                }
                (*v).varattno = SIFT_AGG_ELEM_VATT + (m.map[c as usize] as i16);
            }
            return v.cast();
        }
        pg::expression_tree_mutator_impl(n, Some(tgv_remap_elem_m), cx)
    }
}

fn tgv_pair_key_eq(
    s0: &CSiftAggSpec,
    s1: &CSiftAggSpec,
    p0: &CSiftTwoExtPlan,
    p1: &CSiftTwoExtPlan,
    k0: &CSiftTwoKeyPlan,
    k1: &CSiftTwoKeyPlan,
    m: &TgvPairElemMap,
) -> bool {
    unsafe {
        if k0.kind != k1.kind {
            return false;
        }
        match k0.kind {
            STWO_KEY_CONST => pg::equal(p0.consts[k0.idx as usize].cast(), p1.consts[k1.idx as usize].cast()),
            STWO_KEY_ELEM => k0.idx >= 0 && k0.idx < m.ncols && m.map[k0.idx as usize] == k1.idx,
            STWO_KEY_ATTR => {
                let sk0: &[_] = &s0.keys;
                let sk1: &[_] = &s1.keys;
                k0.idx >= 0
                    && (k0.idx as usize) < sk0.len()
                    && k1.idx >= 0
                    && (k1.idx as usize) < sk1.len()
                    && sk0[k0.idx as usize].src == sk1[k1.idx as usize].src
                    && sk0[k0.idx as usize].attno == sk1[k1.idx as usize].attno
            }
            STWO_KEY_JEXPR => {
                let j0 = (*s0.ext).jexpr.cast::<pg::List>();
                let j1 = (*s1.ext).jexpr.cast::<pg::List>();
                (k0.idx as usize) < list_len(j0)
                    && (k1.idx as usize) < list_len(j1)
                    && pg::equal(
                        list_nth_ptr::<c_void>(j0, k0.idx as usize),
                        list_nth_ptr::<c_void>(j1, k1.idx as usize),
                    )
            }
            _ => k0.idx == k1.idx && k0.dim == k1.dim && k0.pay == k1.pay,
        }
    }
}

unsafe extern "C-unwind" fn tgv_two_recheck(_ss: *mut pg::ScanState, _slot: *mut pg::TupleTableSlot) -> bool {
    true
}

unsafe extern "C-unwind" fn tgv_two_next_cb(ss: *mut pg::ScanState) -> *mut pg::TupleTableSlot {
    crate::two::exec::sift_tgv_two_next(unsafe { ss.cast::<PgCustomScanState>().as_mut() }).cast()
}

pub(crate) fn sift_two_pg_project(
    flag0: *mut bool,
    arg0: *mut SiftAggGroup,
    arg1: *mut PgCustomScanState,
    arg2: *mut SubqueryScanState,
    arg3: *mut *mut HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let css = &mut *arg1.cast::<CustomScanState>();
                let is = css.ss.ss_ScanTupleSlot;
                if let Some(clear) = (*(*is).tts_ops).clear {
                    clear(is);
                }
                let ok = crate::host::sift_agg_group_next(arg0.cast(), (*is).tts_values, (*is).tts_isnull);
                *flag0 = ok;
                if ok {
                    let mut mid = pg::ExecStoreVirtualTuple(is);
                    for proj_ps in [
                        (!css.ss.ps.ps_ProjInfo.is_null()).then_some(&mut css.ss.ps),
                        arg2.as_mut().filter(|s| !s.ss.ps.ps_ProjInfo.is_null()).map(|s| &mut s.ss.ps),
                    ] {
                        if let Some(ps) = proj_ps {
                            pge::MemoryContextReset((*ps.ps_ExprContext).ecxt_per_tuple_memory.cast());
                            (*ps.ps_ExprContext).ecxt_scantuple = mid;
                            let pi = &*ps.ps_ProjInfo;
                            if let Some(eval) = pi.pi_state.evalfunc {
                                let mut isnull = false;
                                eval((&raw const pi.pi_state).cast_mut(), pi.pi_exprContext, &raw mut isnull);
                                mid = pi.pi_state.resultslot;
                            }
                        }
                    }
                    *arg3 = mid.cast();
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_fold(
    flag0: bool,
    flag1: bool,
    arg0: *mut TwoState,
    arg1: *mut SiftTwoExtPlan,
    arg2: *mut PgTupleDesc,
    arg3: *mut *mut sift_abi::handles::SiftAggSpec,
    arg4: *mut *mut sift_abi::handles::TwoFold,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let st_p = two_state_tail(arg0);
                let pl = &mut *arg1.cast::<CSiftTwoExtPlan>();
                let os = crate::abi::entry::sift_two_fold_outer_spec(
                    st_p.spec.cast::<sift_abi::handles::SiftAggSpec>().as_ref(),
                    arg1.as_ref(),
                    flag0,
                    st_p.gcx.as_mut(),
                );
                pl.bail_no_cube = flag1;
                *arg3 = os;
                *arg4 = crate::two::direct::sift_two_fold_new(
                    os.cast::<CSiftAggSpec>().as_ref(),
                    st_p.inputs.as_mut(),
                    st_p.fold_cx.as_mut(),
                    st_p.gcx.as_mut(),
                    arg2.as_mut(),
                )
                .cast();
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_qual(
    flag0: *mut bool,
    arg0: *mut ExprState,
    arg1: *mut PgExprContext,
    arg2: *mut HostSlot,
    arg3: *mut HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let ectx = arg1.cast::<pg::ExprContext>();
                pge::MemoryContextReset((*ectx).ecxt_per_tuple_memory.cast());
                (*ectx).ecxt_scantuple = arg2.cast();
                (*ectx).ecxt_outertuple = arg3.cast();
                *flag0 = match (*arg0).evalfunc {
                    Some(eval) => {
                        let mut isnull = false;
                        let res = eval(arg0, ectx, &raw mut isnull);
                        !isnull && res != 0
                    }
                    None => false,
                };
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_null_slot(
    arg0: *mut PlanState,
    arg1: *mut *mut HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let slot = pg::MakeSingleTupleTableSlot(exec_get_result_type(arg0), &raw const pg::TTSOpsVirtual);
                *arg1 = pg::ExecStoreAllNullTuple(slot).cast();
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_next(
    flag0: *mut bool,
    arg0: *mut PlanState,
    arg1: *mut *mut HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let slot = (*arg0).ExecProcNode.map_or(ptr::null_mut(), |f| f(arg0));
                *arg1 = slot.cast();
                *flag0 = !slot.is_null() && ((*slot).tts_flags & 2) == 0;
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_spill(
    arg0: *mut TwoHash,
    arg1: *mut PlanState,
    arg2: *mut c_void,
    arg3: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let desc = if arg1.is_null() { ptr::null_mut() } else { exec_get_result_type(arg1) };
                sift_two_hash_join_spilled(arg0, desc, arg2, arg3);
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_probe(
    arg0: *mut PgExprContext,
    arg1: *mut HostSlot,
    arg2: *mut TwoHash,
    arg3: *mut HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let ectx = arg0.cast::<pg::ExprContext>();
                (*ectx).ecxt_outertuple = arg1.cast();
                (*ectx).ecxt_innertuple = arg1.cast();
                crate::abi::entry::sift_two_hash_probe(
                    arg2.cast::<crate::two::hash::CTwoHash>().as_mut(),
                    arg3.as_mut(),
                );
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_pair_source(
    flag0: *mut bool,
    flag1: *mut bool,
    index1: *mut i64,
    index2: *mut i64,
    index3: *mut i64,
    index4: *mut i64,
    index5: *mut i64,
    arg0: *mut SiftAggState,
    arg1: *mut SiftAggState,
    arg2: *mut *mut c_void,
    arg3: *mut *mut c_void,
    arg4: *mut *mut c_void,
    arg5: *mut *mut c_void,
    value0: *mut u64,
    value1: *mut u64,
    value2: *mut u64,
    value3: *mut u64,
    value4: *mut u64,
    value5: *mut u64,
) -> SiftStatus {
    unsafe {
        let a = agg_state_tail(arg0.cast());
        let b = agg_state_tail(arg1.cast());
        let sa = if a.nsources == 1 { a.sources } else { ptr::null_mut() };
        let sb = if b.nsources == 1 { b.sources } else { ptr::null_mut() };
        *flag0 = !sa.is_null() && !sb.is_null();
        if *flag0 {
            let sa = &*sa;
            let sb = &*sb;
            let ra = (*a.spec).route.cast::<CSiftAggScopeRoute>();
            let rb = (*b.spec).route.cast::<CSiftAggScopeRoute>();
            let mut sk_eq = sa.nkeys == sb.nkeys;
            if sk_eq {
                let n = sa.nkeys.max(0) as usize;
                for (ka, kb) in opt_slice(sa.keys, n).iter().zip(opt_slice(sb.keys, n)) {
                    if ka.sk_flags != kb.sk_flags
                        || ka.sk_attno != kb.sk_attno
                        || ka.sk_strategy != kb.sk_strategy
                        || ka.sk_subtype != kb.sk_subtype
                        || ka.sk_collation != kb.sk_collation
                        || ka.sk_func.fn_oid != kb.sk_func.fn_oid
                    {
                        sk_eq = false;
                        break;
                    } else if (ka.sk_flags & SK_ISNULL) == 0 {
                        sk_eq = if (ka.sk_flags & SK_SEARCHARRAY) != 0 {
                            pg::datumIsEqual(ka.sk_argument, kb.sk_argument, false, -1)
                        } else if ka.sk_subtype != pg::InvalidOid {
                            let (mut tl, mut bv) = (0i16, false);
                            pg::get_typlenbyval(ka.sk_subtype, &raw mut tl, &raw mut bv);
                            pg::datumIsEqual(ka.sk_argument, kb.sk_argument, bv, c_int::from(tl))
                        } else {
                            ka.sk_argument == kb.sk_argument
                        };
                        if !sk_eq {
                            break;
                        }
                    }
                }
            }
            let sa_ext = (*sa.spec).ext;
            let sb_ext = (*sb.spec).ext;
            let acss = &*arg0.cast::<CustomScanState>();
            let bcss = &*arg1.cast::<CustomScanState>();
            *index1 = i64::from(a.nsources);
            *index2 = i64::from(b.nsources);
            *index3 = if !sa_ext.is_null() { i64::from((*sa_ext).elem.group_leaf) } else { -1 };
            *index4 = if !sb_ext.is_null() { i64::from((*sb_ext).elem.group_leaf) } else { -1 };
            *index5 = acss.ss.ps.state as usize as i64;
            let has_multi =
                !sa.ops.is_null() && !(*sa.ops).jsonb.is_null() && !(*(*sa.ops).jsonb).unnest_two_level_multi.is_null();
            *value0 = u64::from(!a.star.is_null())
                | (u64::from(!b.star.is_null()) << 1)
                | (u64::from(!(*a.spec).marker.is_null()) << 2)
                | (u64::from(!(*b.spec).marker.is_null()) << 3)
                | (u64::from(!ra.is_null()) << 4)
                | (u64::from(!rb.is_null()) << 5)
                | (u64::from(!ra.is_null() && (*ra).keys.is_null()) << 6)
                | (u64::from(!rb.is_null() && (*rb).keys.is_null()) << 7)
                | (u64::from(
                    !ra.is_null() && !rb.is_null() && crate::host::sift_agg_scope_route_same(ra.cast(), rb.cast()),
                ) << 8)
                | (u64::from(!ra.is_null() && !(*ra).next.is_null()) << 9)
                | (u64::from(!rb.is_null() && !(*rb).next.is_null()) << 10)
                | (u64::from(!ra.is_null() && (*ra).once) << 11)
                | (u64::from(!rb.is_null() && (*rb).once) << 12)
                | (u64::from(has_multi) << 13)
                | (u64::from(!sa.router.is_null()) << 14)
                | (u64::from(!sb.router.is_null()) << 15)
                | (u64::from(!sa_ext.is_null()) << 16)
                | (u64::from(!sb_ext.is_null()) << 17);
            *value1 = u64::from(if !ra.is_null() { (*ra).summary_oid } else { 0 })
                | (u64::from(if !rb.is_null() { (*rb).summary_oid } else { 0 }) << 32);
            *value2 = u64::from(if !ra.is_null() { (*ra).ord as u32 } else { 0 })
                | (u64::from(if !rb.is_null() { (*rb).ord as u32 } else { 0 }) << 32);
            let sa_idx = if !sa.index.is_null() { (*sa.index.cast::<pg::RelationData>()).rd_id } else { 0 };
            let sb_idx = if !sb.index.is_null() { (*sb.index.cast::<pg::RelationData>()).rd_id } else { 0 };
            *value3 = u64::from(sa_idx) | (u64::from(sb_idx) << 32);
            let sa_heap = (*sa.heap.cast::<pg::RelationData>()).rd_id;
            let sb_heap = (*sb.heap.cast::<pg::RelationData>()).rd_id;
            *value4 = u64::from(sa_heap) | (u64::from(sb_heap) << 32);
            let sa_fn = if !sa_ext.is_null() { (*sa_ext).elem.r#fn } else { 0 };
            let sb_fn = if !sb_ext.is_null() { (*sb_ext).elem.r#fn } else { 0 };
            *value5 = u64::from(sa_fn) | (u64::from(sb_fn) << 32);
            *arg2 = (*a.spec).ext.cast();
            *arg3 = (*b.spec).ext.cast();
            *arg4 = (*acss.ss.ps.plan.cast::<pg::CustomScan>()).custom_plans.cast();
            *arg5 = (*bcss.ss.ps.plan.cast::<pg::CustomScan>()).custom_plans.cast();
            *flag1 = sk_eq
                && pg::equal((*sa.spec).fact_quals.cast(), (*sb.spec).fact_quals.cast())
                && pg::equal((*sa_ext).r#where.cast(), (*sb_ext).r#where.cast())
                && pg::equal((*sa.spec).vqual.cast(), (*sb.spec).vqual.cast());
        }
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_rewrite(
    flag0: *mut bool,
    index1: *mut i64,
    index2: *mut i64,
    arg0: *mut SiftAggState,
    arg1: *mut SiftAggState,
    arg2: *mut SiftTwoExtPlan,
    arg3: *mut SiftTwoExtPlan,
    arg4: *mut u64,
    arg5: *mut u64,
    value0: *mut u64,
    value1: *mut u64,
    value2: *mut u64,
) -> SiftStatus {
    unsafe {
        let p0 = &*arg2.cast::<CSiftTwoExtPlan>();
        let p1 = &*arg3.cast::<CSiftTwoExtPlan>();
        let ok = p0.base.rewrite_dist_id != 0 && p0.base.rewrite_dist_id == p1.base.rewrite_dist_id;
        *flag0 = ok;
        if ok {
            let x0 = &*(*(*agg_state_tail(arg0.cast()).sources).spec).ext;
            let x1 = &*(*(*agg_state_tail(arg1.cast()).sources).spec).ext;
            *value0 = p0.base.rewrite_dist_id;
            *value1 = x0.elem.col_leaf.as_ptr() as usize as u64;
            *value2 = x1.elem.col_leaf.as_ptr() as usize as u64;
            *index1 = i64::from(x0.elem.ncols);
            *index2 = i64::from(x1.elem.ncols);
            let m0 = opt_slice_mut(arg4, 5);
            m0[0] = p0.mapped_elem_where_cols;
            m0[1] = p0.elem_where_cols;
            m0[2] = p0.elem_notnull_cols;
            m0[3] = p0.mapped_notnull_elem_mask;
            m0[4] = p0.mapped_null_elem_mask;
            let m1 = opt_slice_mut(arg5, 5);
            m1[0] = p1.mapped_elem_where_cols;
            m1[1] = p1.elem_where_cols;
            m1[2] = p1.elem_notnull_cols;
            m1[3] = p1.mapped_notnull_elem_mask;
            m1[4] = p1.mapped_null_elem_mask;
        }
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_compatible(
    flag0: bool,
    flag1: *mut bool,
    index1: i64,
    index2: i64,
    arg0: *mut *mut c_void,
    arg1: *mut SiftAggState,
    arg2: *mut SiftAggState,
    arg3: *mut SiftTwoExtPlan,
    arg4: *mut SiftTwoExtPlan,
    arg5: *mut c_void,
    value0: u64,
    value1: u64,
    value2: *mut u64,
    value3: *mut u64,
    value4: *mut u64,
    value5: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let os = &*(*arg0).cast::<CSiftAggSpec>();
                let s0 = &*(*agg_state_tail(arg1.cast()).sources).spec;
                let s1 = &*(*agg_state_tail(arg2.cast()).sources).spec;
                let p0 = &*arg3.cast::<CSiftTwoExtPlan>();
                let p1 = &*arg4.cast::<CSiftTwoExtPlan>();
                let mut m = TgvPairElemMap { ncols: index1 as c_int, map: [0; SIFT_AGG_XELEM_COLS], ok: true };
                m.map.copy_from_slice(opt_slice(arg5.cast::<c_int>(), SIFT_AGG_XELEM_COLS));
                let ew0 = (*s0.ext).elem_where;
                let ew1 = (*s1.ext).elem_where;
                let mut ok = (ew0.is_null() && ew1.is_null())
                    || if flag0 {
                        pg::equal(ew0.cast(), ew1.cast())
                    } else {
                        m.ok = true;
                        pg::equal(tgv_remap_elem_m(ew0.cast(), (&raw mut m).cast()).cast(), ew1.cast()) && m.ok
                    };
                let mq0 = p0.mapped_elem_quals;
                let mq1 = p1.mapped_elem_quals;
                ok = ok
                    && ((mq0.is_null() && mq1.is_null())
                        || if flag0 {
                            pg::equal(mq0.cast(), mq1.cast())
                        } else {
                            m.ok = true;
                            pg::equal(tgv_remap_elem_m(mq0.cast(), (&raw mut m).cast()).cast(), mq1.cast()) && m.ok
                        });
                let mut nsub = 0;
                for k in 0..os.keys.count().max(0) as usize {
                    if !ok {
                        break;
                    }
                    if p0.keys[k].kind == STWO_KEY_ELEM
                        && p0.keys[k].idx == index2 as c_int
                        && p1.keys[k].kind == STWO_KEY_CONST
                        && (*p1.consts[p1.keys[k].idx as usize]).constisnull
                    {
                        nsub += 1;
                    } else if !tgv_pair_key_eq(s0, s1, p0, p1, &p0.keys[k], &p1.keys[k], &m) {
                        ok = false;
                    }
                }
                ok = ok && nsub == 1;
                for k in 0..p0.n_spine_keys.max(0) as usize {
                    if !ok {
                        break;
                    }
                    ok = tgv_pair_key_eq(s0, s1, p0, p1, &p0.spine_keys[k], &p1.spine_keys[k], &m);
                }
                *flag1 = ok;
                if ok {
                    let tmp = [
                        p0.mapped_raw_leaf,
                        p1.mapped_raw_leaf,
                        p0.dead_left_dim,
                        p1.dead_left_dim,
                        p0.mapping_entity_dim,
                        p1.mapping_entity_dim,
                        p0.n_spine_keys,
                        p1.n_spine_keys,
                        p0.month_date_rcol,
                        p1.month_date_rcol,
                        p0.month_iv_pay,
                        p1.month_iv_pay,
                        SIFT_STAR_MAX_DIMS as c_int,
                    ];
                    for (slot, val) in COMPAT_META_BUF.iter().zip(tmp) {
                        slot.store(val, Ordering::Relaxed);
                    }
                    opt_slice_mut(value0 as usize as *mut u32, SIFT_STAR_MAX_DIMS)
                        .copy_from_slice(&p0.lookup_group_pay);
                    opt_slice_mut(value1 as usize as *mut u32, SIFT_STAR_MAX_DIMS)
                        .copy_from_slice(&p1.lookup_group_pay);
                    *arg0 = COMPAT_META_BUF.as_ptr().cast_mut().cast();
                    *value2 = u64::from(p0.lookup_dims) | (u64::from(p1.lookup_dims) << 32);
                    *value3 = p0.elem_where_cols
                        | p0.mapped_elem_where_cols
                        | p0.mapped_null_elem_mask
                        | p0.mapped_notnull_elem_mask;
                    *value4 = u64::from(p0.has_month)
                        | (u64::from(p1.has_month) << 1)
                        | (u64::from(p0.month_shifted) << 2)
                        | (u64::from(p1.month_shifted) << 3);
                    *value5 = u64::from(p0.month_unit) | (u64::from(p1.month_unit) << 32);
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_bind(
    flag0: *mut bool,
    index1: i64,
    index2: i64,
    arg0: *mut TwoState,
    arg1: *mut PgExecutorState,
    arg2: *mut SubqueryScanState,
    arg3: *mut PgCustomScanState,
    arg4: *mut PgList,
    arg5: *mut PgList,
    value0: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let st_p = two_state_tail(arg0);
                let css = &*arg3.cast::<CustomScanState>();
                let ist = agg_state_tail(arg3.cast());
                let pl = &mut *(value0 as usize as *mut CSiftTwoExtPlan);
                let mut ok = opt_slice(ist.sources, ist.nsources.max(0) as usize).iter().all(|src| {
                    !src.ops.is_null()
                        && !(*src.ops).jsonb.is_null()
                        && !(*(*src.ops).jsonb).unnest_two_level.is_null()
                        && !(*(*src.ops).jsonb).two_lookup_distinct_ok.is_null()
                        && !(*(*src.ops).jsonb).two_gran_set_new.is_null()
                });
                if ok {
                    let sub_tlist =
                        if arg2.is_null() { ptr::null() } else { (*(*arg2).ss.ps.plan).targetlist.cast::<PgList>() };
                    let inner_tlist = (*css.ss.ps.plan).targetlist.cast::<PgList>();
                    let unused = crate::host::sift_two_unused_left_dim(
                        (*ist.spec).ext.as_ref(),
                        sift_pg_base::pg::borrow::PgRef::from_raw(css.custom_ps.cast()),
                    );
                    use sift_pg_base::pg::borrow::PgRef;
                    ok = crate::host::sift_agg_two_ext_plan_f2(
                        st_p.spec.as_ref(),
                        PgRef::from_raw(st_p.inputs),
                        ist.spec.as_ref(),
                        PgRef::from_raw(sub_tlist.cast_mut()),
                        PgRef::from_raw(inner_tlist),
                        index2 as c_int,
                        unused,
                        true,
                        true,
                        PgRef::from_raw(arg4),
                        PgRef::from_raw(arg5),
                        ptr::from_mut(pl).cast(),
                    );
                }
                if ok {
                    pl.dead_lookup.dim_states = css.custom_ps.cast();
                    if pl.mapped_raw_leaf >= 0 {
                        use sift_pg_base::pg::borrow::PgRef;
                        let dim = &(*(*ist.spec).ext).dim[pl.dead_left_dim as usize];
                        let ps =
                            list_nth_ptr::<sift_pg_base::sys::pg::PlanState>(css.custom_ps, pl.dead_left_dim as usize);
                        let fact = if ist.nsources == 1 { ist.sources.cast() } else { ptr::null_mut() };
                        crate::host::sift_two_bind_dead_lookup_plan(
                            Some(dim),
                            PgRef::from_raw(ps),
                            PgRef::from_raw(fact),
                            (&raw mut pl.dead_lookup).cast(),
                            PgRef::from_raw(st_p.gcx),
                        );
                    }
                    let idx = index1 as usize;
                    let cache = &mut opt_slice_mut(st_p.jexpr_cache, idx + 1)[idx];
                    if pl.njexpr > 0 && cache.is_null() {
                        let bytes = (pl.njexpr as usize) * size_of::<*mut c_void>();
                        *cache =
                            pgs::MemoryContextAllocZero((*arg1.cast::<pg::EState>()).es_query_cxt.cast(), bytes).cast();
                    }
                    pl.jexpr_cache = *cache;
                }
                *flag0 = ok;
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_key(
    flag0: *mut bool,
    flag1: *mut bool,
    index1: i64,
    index2: i64,
    index3: i64,
    index4: *mut i64,
    index5: *mut i64,
    arg0: *mut SiftTwoExtPlan,
    value0: *mut u64,
    value1: *mut u64,
) -> SiftStatus {
    unsafe {
        let plans = opt_slice(arg0.cast::<CSiftTwoExtPlan>(), (index1.max(index2) + 1) as usize);
        let (p0, p1) = (&plans[index1 as usize], &plans[index2 as usize]);
        let k0 = &p0.keys[index3 as usize];
        let k1 = &p1.keys[index3 as usize];
        *value0 = u64::from(k0.kind);
        *value1 = u64::from(k1.kind);
        *index4 = i64::from(k0.idx);
        *index5 = i64::from(k1.idx);
        *flag0 = k0.kind == STWO_KEY_CONST && (*p0.consts[k0.idx as usize]).constisnull;
        *flag1 = k1.kind == STWO_KEY_CONST && (*p1.consts[k1.idx as usize]).constisnull;
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_same_dim(
    flag0: *mut bool,
    index1: i64,
    index2: i64,
    arg0: *mut PgExecutorState,
    arg1: *mut PgList,
    arg2: *mut PgList,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let pa = list_nth_ptr::<Plan>(arg1.cast(), index1 as usize);
                let pb = list_nth_ptr::<Plan>(arg2.cast(), index2 as usize);
                *flag0 = tgv_same_dim_plan_ex(arg0.cast(), pa, pb, None);
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_single(
    flag0: *mut bool,
    arg0: *mut PgCustomScanState,
    arg1: *mut SiftAggState,
) -> SiftStatus {
    unsafe {
        let st = agg_state_tail(arg1.cast());
        let ok = st.nsources == 1 && !(*(*(*st.sources).ops).jsonb).unnest_two_level_multi.is_null();
        *flag0 = ok;
        if ok && (*st.sources).nrt > 0 {
            let css = &*arg0.cast::<CustomScanState>();
            pg::ExecIndexEvalRuntimeKeys(css.ss.ps.ps_ExprContext, (*st.sources).rtkeys.cast(), (*st.sources).nrt);
        }
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_aggregate(
    flag0: *mut bool,
    flag1: *mut bool,
    flag2: *mut bool,
    index1: i64,
    index2: *mut i64,
    index3: *mut i64,
    arg0: *mut SiftTwoExtPlan,
    arg1: *mut SiftTwoExtPlan,
    value0: *mut u64,
    value1: *mut u64,
) -> SiftStatus {
    unsafe {
        let p0 = &*arg0.cast::<CSiftTwoExtPlan>();
        let p1 = &*arg1.cast::<CSiftTwoExtPlan>();
        let a0 = &p0.base.agg[index1 as usize];
        let a1 = &p1.base.agg[index1 as usize];
        *value0 = u64::from(a0.src);
        *value1 = u64::from(a1.src);
        *flag0 = a0.has_bin;
        *flag1 = a1.has_bin;
        let ba = &a0.bin;
        let bb = &a1.bin;
        let vals_eq = ba.val.iter().zip(bb.val.iter()).all(|(x, y)| x.to_bits() == y.to_bits());
        *flag2 = ba.ecol == bb.ecol
            && ba.nclauses == bb.nclauses
            && ba.is_or == bb.is_or
            && ba.want_nonnull == bb.want_nonnull
            && ba.op == bb.op
            && vals_eq;
        *index2 = i64::from(a0.ecol);
        *index3 = i64::from(a1.ecol);
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_size(value0: *mut u64) -> SiftStatus {
    unsafe { *value0 = size_of::<CSiftTwoExtPlan>() as u64 };
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_dist_id(arg0: *mut SiftTwoExtPlan, value0: *mut u64) -> SiftStatus {
    unsafe { *value0 = (*arg0.cast::<CSiftTwoExtPlan>()).base.rewrite_dist_id };
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_disjoint(
    flag0: bool,
    index1: i64,
    arg0: *mut SiftAggState,
    arg1: *mut SiftTwoExtPlan,
    arg2: *mut SiftTwoExtPlan,
    arg3: *mut HostMemCtx,
) -> SiftStatus {
    unsafe {
        let p1 = &mut *arg1.cast::<CSiftTwoExtPlan>();
        let p2 = &mut *arg2.cast::<CSiftTwoExtPlan>();
        p1.pair_disjoint_ecol = index1 as c_int;
        p1.pair_rollup_ok = flag0;
        let new_fn_ptr = (*(*(*agg_state_tail(arg0.cast()).sources).ops).jsonb).two_gran_set_new;
        let new_fn: unsafe extern "C" fn(*mut HostMemCtx) -> *mut c_void = ptr::read((&raw const new_fn_ptr).cast());
        let set = new_fn(arg3);
        p1.pair_ok_grans = set;
        p2.pair_check_grans = set;
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_bail(
    flag0: bool,
    flag1: *mut bool,
    index1: i64,
    arg0: *mut TwoState,
    arg1: *mut SiftAggState,
    arg2: *mut SiftTwoExtPlan,
    arg3: *mut bool,
    arg4: *mut TwoHash,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let pl = &mut *arg2.cast::<CSiftTwoExtPlan>();
                pl.data_bailed = arg3;
                let ok = flag0 && crate::two::cohorts::sift_two_arm_star_open(arg1.as_mut(), arg2.as_ref());
                *flag1 = ok;
                if ok {
                    crate::two::cohorts::sift_two_bind_plan_hash(
                        arg0.as_ref(),
                        index1 as c_int,
                        arg4.as_mut(),
                        arg2.as_mut(),
                    );
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_bind_star(flag0: bool, arg0: *mut SiftTwoExtPlan) -> SiftStatus {
    unsafe { (*arg0.cast::<CSiftTwoExtPlan>()).bail_no_cube = flag0 };
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_agg_info(
    flag0: *mut bool,
    flag1: *mut bool,
    flag2: *mut bool,
    index1: *mut i64,
    arg0: *mut Aggref,
    value0: *mut u64,
    value1: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let a = &*arg0;
                let mut pl = *a;
                pl.aggfilter = ptr::null_mut();
                let mut k = core::mem::MaybeUninit::new(0u32);
                let nargs = list_len(a.args);
                *index1 = nargs as i64;
                *flag0 = a.agglevelsup == 0;
                *flag1 = a.agglevelsup == 0
                    && crate::host::sift_agg_agg_kind(
                        sift_pg_base::pg::borrow::PgRef::from_raw(&raw const pl),
                        Some(&mut k),
                    );
                let k = k.assume_init();
                *flag2 = nargs == 1
                    && !(*list_nth_ptr::<pg::TargetEntry>(a.args, 0)).expr.is_null()
                    && (*(*list_nth_ptr::<pg::TargetEntry>(a.args, 0)).expr).type_ == NodeTag::T_RowExpr;
                *value0 = u64::from(a.aggtype);
                *value1 = u64::from(k);
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_agg_arg(
    arg0: *mut Aggref,
    arg1: *mut *mut PgNode,
    value0: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let a = &*arg0;
                let k = *value0 as u32;
                let arg: *mut Expr = if k == SAGG_COUNT_STAR {
                    pg::makeBoolConst(true, false).cast()
                } else {
                    (*list_nth_ptr::<pg::TargetEntry>(a.args, 0)).expr
                };
                *arg1 = if a.aggfilter.is_null() {
                    if k == SAGG_COUNT_STAR { ptr::null_mut() } else { arg.cast() }
                } else {
                    crate::host::sift_agg_case_when(
                        sift_pg_base::pg::borrow::PgRef::from_raw(a.aggfilter.cast()),
                        sift_pg_base::pg::borrow::PgRef::from_raw(arg.cast()),
                    )
                };
                *value0 = u64::from(if !a.aggfilter.is_null() && k == SAGG_COUNT_STAR { SAGG_COUNT } else { k });
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_genref(
    flag0: *mut bool,
    arg0: *mut TwoPlan,
    arg1: *mut Aggref,
    arg2: *mut SiftAggCall,
    arg3: *mut Expr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let t = &*arg0.cast::<CTwoPlanHead>();
                let a = &*arg1;
                let g = &mut *arg2.cast::<CSiftAggCall>();
                let ok = a.aggsplit.0 == 0 && (a.aggdistinct.is_null() || list_len(a.aggdistinct) == 1);
                *flag0 = ok;
                if ok {
                    let r = pg::copyObjectImpl(arg1.cast()).cast::<Aggref>();
                    g.kind = SAGG_GEN_PG;
                    (*r).aggfilter = ptr::null_mut();
                    let te = list_nth_ptr::<pg::TargetEntry>((*r).args, 0);
                    let expr_n: *mut Node = arg3.cast();
                    (*te).expr = pg::makeVar(
                        1,
                        g.arg.attno as i16,
                        pg::exprType(expr_n),
                        pg::exprTypmod(expr_n),
                        pg::exprCollation(expr_n),
                        0,
                    )
                    .cast();
                    (*t.spec).genref = pgs::lappend((*t.spec).genref.cast(), r.cast()).cast();
                    pg::record_plan_function_dependency(t.root, a.aggfnoid);
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_builtin(
    flag0: *mut bool,
    flag1: *mut bool,
    flag2: *mut bool,
    flag3: *mut bool,
    flag4: *mut bool,
    arg0: *mut Aggref,
    arg1: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let a = &*arg0;
                *flag0 = pg::get_func_namespace(a.aggfnoid) == PG_CATALOG_NAMESPACE;
                *flag1 = !a.aggorder.is_null();
                *flag2 = a.aggkind == AGGKIND_NORMAL;
                *flag3 = a.aggvariadic;
                *flag4 = !a.aggdistinct.is_null();
                *arg1 = pg::get_func_name(a.aggfnoid);
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_begin(
    index1: i64,
    arg0: *mut TwoState,
    arg1: *mut PgExecutorState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let css = &mut *arg0.cast::<CustomScanState>();
                let st_p = two_state_tail(arg0);
                let es = arg1.cast::<pg::EState>();
                let cs = &*css.ss.ps.plan.cast::<pg::CustomScan>();
                let cp = cs.custom_private;
                let cp_len = list_len(cp);
                let dp = list_nth_ptr::<pg::List>(cp, 4);
                st_p.spec = crate::host::sift_agg_spec_unpack(list_nth_ptr::<PgList>(cp, 0), (*es).es_param_list_info);
                st_p.inputs = pg::copyObjectImpl(list_nth_ptr::<c_void>(cp, 1)).cast();
                st_p.labels = list_nth_ptr::<c_void>(cp, 2);
                st_p.sort = list_nth_ptr::<c_void>(cp, 3);
                st_p.dims = if !dp.is_null() {
                    pg::copyObjectImpl(list_nth_ptr::<c_void>(dp, 0)).cast()
                } else {
                    ptr::null_mut()
                };
                st_p.ndims = list_len(st_p.dims.cast()) as c_int;
                st_p.id_attno = if cp_len >= 6 { (*list_nth_ptr::<pg::Integer>(cp, 5)).ival } else { 0 };
                st_p.arm_id_attnos = if cp_len >= 8 { list_nth_ptr::<PgList>(cp, 7) } else { ptr::null_mut() };
                let dis_list = list_nth_ptr::<pg::List>(cp, 6);
                for i in 0..list_len(dis_list) {
                    st_p.disjoint_arms = pgs::bms_add_member(st_p.disjoint_arms, list_nth_int(dis_list, i));
                }
                if cp_len >= 9 {
                    let sto_list = list_nth_ptr::<pg::List>(cp, 8);
                    for i in 0..list_len(sto_list) {
                        st_p.stored_arms =
                            pgs::bms_add_member(st_p.stored_arms.cast(), list_nth_int(sto_list, i)).cast();
                    }
                }
                pg::fix_opfuncids(st_p.inputs.cast());
                if !dp.is_null() {
                    let post = pg::copyObjectImpl(list_nth_ptr::<c_void>(dp, 1)).cast::<Node>();
                    st_p.dim_kind = pg::palloc((st_p.ndims.max(0) as usize) * size_of::<c_int>()).cast();
                    let dim_kinds = opt_slice_mut(st_p.dim_kind, st_p.ndims.max(0) as usize);
                    for (i, dk) in dim_kinds.iter_mut().enumerate().take(list_len(st_p.dims.cast())) {
                        let dm = list_nth_ptr::<pg::List>(st_p.dims.cast(), i);
                        pg::fix_opfuncids(list_nth_ptr::<Node>(dm, 1));
                        pg::fix_opfuncids(list_nth_ptr::<Node>(dm, 2));
                        let dm3 = list_nth_ptr::<pg::List>(dm, 3);
                        pg::fix_opfuncids(list_nth_ptr::<Node>(dm3, 3));
                        *dk = (*list_nth_ptr::<pg::Integer>(dm, 0)).ival;
                    }
                    pg::fix_opfuncids(post);
                    st_p.post = pg::ExecInitQual(post.cast(), ptr::null_mut()).cast();
                    st_p.post_cx = pg::CreateExprContext(es).cast();
                    st_p.hash_cx = pg::CreateExprContext(es).cast();
                }
                st_p.fold_cx = pg::CreateExprContext(es).cast();
                if !st_p.sort.is_null() {
                    st_p.sorted_slot = pg::ExecInitExtraTupleSlot(
                        es,
                        (*css.ss.ss_ScanTupleSlot).tts_tupleDescriptor,
                        &raw const pg::TTSOpsMinimalTuple,
                    )
                    .cast();
                }
                let nplans = list_len(cs.custom_plans);
                let narms = (nplans as c_int) - st_p.ndims;
                st_p.jexpr_cache = pg::palloc0((narms.max(0) as usize) * size_of::<*mut *mut c_void>()).cast();
                for i in 0..nplans {
                    let arm = list_nth_ptr::<Plan>(cs.custom_plans, i);
                    let ps = pg::ExecInitNode(arm, es, index1 as c_int);
                    if (i as c_int) >= narms {
                        css.custom_ps = pgs::lappend(css.custom_ps.cast(), ps.cast()).cast();
                    } else {
                        st_p.arms = pgs::lappend(st_p.arms, ps.cast());
                    }
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_exec(arg0: *mut TwoState, arg1: *mut *mut HostSlot, err: *mut SiftErrBuf) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let css = &mut *arg0.cast::<CustomScanState>();
                let old = pge::CurrentMemoryContext;
                *arg1 = pg::ExecScan(&raw mut css.ss, Some(tgv_two_next_cb), Some(tgv_two_recheck)).cast();
                pge::CurrentMemoryContext = old;
            })
        },
        err,
    )
}
