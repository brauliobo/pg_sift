use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_ptrs;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::read;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke};
use core::ffi::c_void;
use core::ptr;
pub fn restriction(p0: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    field_pointer(p0, FD_INDEXCLAUSE_RINFO)
}
pub fn index_clause(p0: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    field_pointer(
        field_pointer(p0, FD_INDEXCLAUSE_RINFO),
        FD_RESTRICTINFO_CLAUSE,
    )
}
pub fn index_column(p0: *mut sift_abi::PgNode) -> u64 {
    fd_get(p0, FD_INDEXCLAUSE_INDEXCOL)
}
pub fn subplan_id(p0: *mut sift_abi::PgNode) -> u64 {
    fd_get(p0, FD_SUBPLAN_PLAN_ID)
}
pub fn range_function(p0: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    field_pointer(p0, FD_RANGETBLFUNCTION_FUNCEXPR)
}
pub fn join_type(p0: *mut sift_abi::PgNode) -> u64 {
    fd_get(p0, FD_JOINEXPR_JOINTYPE)
}
pub fn placeholder_expr(p0: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    field_pointer(p0, FD_PLACEHOLDERVAR_PHEXPR)
}
pub fn grouping_refs(p0: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    field_pointer(p0, FD_GROUPINGFUNC_REFS)
}
pub fn placeholder_id(p0: *mut sift_abi::PgNode) -> u64 {
    fd_get(p0, FD_PLACEHOLDERVAR_PHID)
}
pub fn param_kind(p0: *mut sift_abi::PgNode) -> u64 {
    read::param_kind(p0)
}
#[derive(Clone, Copy, Debug)]
pub struct NullTest {
    pub arg: *mut sift_abi::PgNode,
    pub row: u64,
    pub kind: u64,
}
pub fn null_test(p0: *mut sift_abi::PgNode) -> NullTest {
    let arg = fd_ptr(p0, FD_NULLTEST_ARG);
    let ar = fd_get(p0, FD_NULLTEST_ARGISROW);
    let nt = fd_get(p0, FD_NULLTEST_NULLTESTTYPE);
    NullTest {
        arg: arg,
        row: ar,
        kind: nt,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct BooleanExpr {
    pub args: *mut sift_abi::PgNode,
    pub kind: u64,
}
pub fn boolean_expr(p0: *mut sift_abi::PgNode) -> BooleanExpr {
    let args = fd_ptr(p0, FD_BOOLEXPR_ARGS);
    let bo = fd_get(p0, FD_BOOLEXPR_BOOLOP);
    BooleanExpr {
        args: args,
        kind: bo,
    }
}
pub fn stats_kind(p0: *mut sift_abi::PgNode) -> u64 {
    fd_get(p0, FD_STATISTICEXTINFO_KIND) & 0xFF
}
#[derive(Clone, Copy, Debug)]
pub struct Cte {
    pub name: *mut sift_abi::PgNode,
    pub recursive: u64,
}
pub fn cte(p0: *mut sift_abi::PgNode) -> Cte {
    let nm = fd_ptr(p0, FD_COMMONTABLEEXPR_CTENAME);
    let rc = fd_get(p0, FD_COMMONTABLEEXPR_CTERECURSIVE);
    Cte {
        name: nm,
        recursive: rc,
    }
}
pub fn subroot(
    p0: *mut sift_abi::PgNode,
    p1: *mut sift_abi::PgNode,
    i0: i64,
) -> *mut sift_abi::PgNode {
    let ids = field_pointer(p1, FD_PLANNERINFO_CTE_PLAN_IDS);
    let sr = if i0 < list_length(ids.cast()) as i64 {
        let pid = crate::plan::host::client::list_int(ids.cast(), i0) as i64;
        if pid > 0 {
            crate::plan::host::client::list_ptr(
                field_pointer(
                    field_pointer(p0, FD_PLANNERINFO_GLOB),
                    FD_PLANNERGLOBAL_SUBROOTS,
                )
                .cast(),
                pid - 1,
            )
            .cast::<c_void>()
        } else {
            ptr::null_mut()
        }
    } else {
        ptr::null_mut()
    };
    sr.cast()
}
pub fn relabel_arg(p0: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    field_pointer(p0, FD_RELABELTYPE_ARG)
}
pub fn aggregate_infos(p0: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    field_pointer(p0, FD_PLANNERINFO_AGGINFOS)
}
#[derive(Clone, Copy, Debug)]
pub struct AggregateInfo {
    pub aggref: *mut sift_abi::PgNode,
    pub transno: i64,
}
pub fn aggregate_info(p0: *mut sift_abi::PgNode) -> AggregateInfo {
    let ar = fd_ptr(p0, FD_AGGINFO_AGGREFS);
    let tn = fd_get(p0, FD_AGGINFO_TRANSNO);
    AggregateInfo {
        aggref: list_node(ar.cast(), 0).cast(),
        transno: tn as i64,
    }
}
pub fn opfamily(p0: *mut sift_abi::PgNode, i0: i64) -> u64 {
    arr_rw(
        field_pointer(p0, FD_INDEXOPTINFO_OPFAMILY),
        4,
        i0 as u64,
        false,
        0,
    )
}
#[derive(Clone, Copy, Debug)]
pub struct FromExpr {
    pub from: *mut sift_abi::PgNode,
    pub quals: *mut sift_abi::PgNode,
}
pub fn from_expr(p0: *mut sift_abi::PgNode) -> FromExpr {
    let fl = fd_ptr(p0, FD_FROMEXPR_FROMLIST);
    let q = fd_ptr(p0, FD_FROMEXPR_QUALS);
    FromExpr { from: fl, quals: q }
}
#[derive(Clone, Copy, Debug)]
pub struct JoinExpr {
    pub left: *mut sift_abi::PgNode,
    pub right: *mut sift_abi::PgNode,
    pub quals: *mut sift_abi::PgNode,
    pub kind: u64,
}
pub fn join_expr(p0: *mut sift_abi::PgNode) -> JoinExpr {
    let la = fd_ptr(p0, FD_JOINEXPR_LARG);
    let ra = fd_ptr(p0, FD_JOINEXPR_RARG);
    let q = fd_ptr(p0, FD_JOINEXPR_QUALS);
    let jt = fd_get(p0, FD_JOINEXPR_JOINTYPE);
    JoinExpr {
        left: la,
        right: ra,
        quals: q,
        kind: jt,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Sublink {
    pub query: *mut sift_abi::PgNode,
    pub kind: u64,
}
pub fn sublink(p0: *mut sift_abi::PgNode) -> Sublink {
    let ss = fd_ptr(p0, FD_SUBLINK_SUBSELECT);
    let slt = fd_get(p0, FD_SUBLINK_SUBLINKTYPE);
    Sublink {
        query: ss,
        kind: slt,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Scores {
    pub targets: *mut sift_abi::PgNode,
    pub having: *mut sift_abi::PgNode,
    pub score: u64,
    pub max_score: u64,
}
pub fn scores(p0: *mut sift_abi::PgNode) -> Scores {
    let ptl = fd_ptr(p0, FD_PLANNERINFO_PROCESSED_TLIST);
    let parse = fd_ptr(p0, FD_PLANNERINFO_PARSE);
    let hq = fd_ptr(parse, FD_QUERY_HAVINGQUAL);
    let g8 = snapshot::scan_settings();
    Scores {
        targets: ptl,
        having: hq,
        score: g8.score,
        max_score: g8.max_score,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub start: *mut sift_abi::PgNode,
    pub end: *mut sift_abi::PgNode,
    pub order: *mut sift_abi::PgNode,
    pub partition: *mut sift_abi::PgNode,
    pub reference: u64,
    pub options: i64,
}
pub fn window(p0: *mut sift_abi::PgNode) -> Window {
    let [so, eo, oc, pc] = fd_ptrs(
        p0,
        [
            FD_WINDOWCLAUSE_STARTOFFSET,
            FD_WINDOWCLAUSE_ENDOFFSET,
            FD_WINDOWCLAUSE_ORDERCLAUSE,
            FD_WINDOWCLAUSE_PARTITIONCLAUSE,
        ],
    );
    let wr = fd_get(p0, FD_WINDOWCLAUSE_WINREF);
    let fo = fd_get(p0, FD_WINDOWCLAUSE_FRAMEOPTIONS);
    Window {
        start: so,
        end: eo,
        order: oc,
        partition: pc,
        reference: wr,
        options: fo as i64,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct WindowFunction {
    pub function: u64,
    pub reference: u64,
}
pub fn window_function(p0: *mut sift_abi::PgNode) -> WindowFunction {
    let wf = fd_get(p0, FD_WINDOWFUNC_WINFNOID);
    let wr = fd_get(p0, FD_WINDOWFUNC_WINREF);
    WindowFunction {
        function: wf,
        reference: wr,
    }
}
pub fn index_keys(p0: *mut sift_abi::HostIndexOptInfo) -> *mut sift_abi::PgNode {
    field_pointer(p0.cast(), FD_INDEXOPTINFO_INDEXKEYS)
}
pub fn string_width(
    p0: *mut sift_abi::HostRelOptInfo,
    p1: *mut sift_abi::HostIndexOptInfo,
    i0: i64,
) -> f64 {
    let nc = fd_get(p1.cast(), FD_INDEXOPTINFO_NCOLUMNS);
    let ik = fd_ptr(p1.cast(), FD_INDEXOPTINFO_INDEXKEYS);
    let ot = fd_ptr(p1.cast(), FD_INDEXOPTINFO_OPCINTYPE);
    let ma = fd_get(p0.cast(), FD_RELOPTINFO_MAX_ATTR);
    let mna = fd_get(p0.cast(), FD_RELOPTINFO_MIN_ATTR);
    let aw = fd_ptr(p0.cast(), FD_RELOPTINFO_ATTR_WIDTHS);
    if i0 >= 0 && i0 < nc as i64 {
        let att = arr_rw(ik, 4, i0 as u64, false, 1) as i64;
        let ty = arr_rw(ot, 4, i0 as u64, false, 0);
        if att > 0 && (ty == 25 || ty == 1043 || ty == 1042) && att <= ma as i64 {
            arr_rw(aw, 4, (att - mna as i64) as u64, false, 1) as i64 as f64
        } else {
            0.0
        }
    } else {
        0.0
    }
}
pub fn sift_id_check(p0: *mut sift_abi::PgNode, u0: u64) -> u64 {
    match u0 {
        0 => inspect::agg_path(p0),
        8 => inspect::group_path(p0),
        6 => inspect::scan_order(p0),
        1..=5 => (inspect::method_flags(p0) >> u0) & 1,
        _ => (inspect::method_flags(p0) >> 7) & 1,
    }
}
pub fn count_specs() {
    unsafe { snapshot::sift_ap_count_specs() }
}
pub fn count_legs() {
    unsafe { snapshot::sift_ap_count_legs() }
}
pub fn memo_ring(ring: *mut sift_abi::PgNode) -> (*mut sift_abi::PgNode, usize, usize) {
    let base = fd_ptr(ring, FD_SIFTSCOPEMEMORING_RING);
    let stride = fd_get(ring, FD_SIFTSCOPEMEMORING_STRIDE);
    let count = fd_get(ring, FD_SIFTSCOPEMEMORING_N);
    (base, stride as usize, count as usize)
}
pub fn memo_slot(slot: *mut sift_abi::HostSlot) -> (*mut sift_abi::PgNode, u64) {
    let context = fd_ptr(slot.cast(), FD_SIFTSCOPEMEMOSLOT_CX);
    let used = fd_get(slot.cast(), FD_SIFTSCOPEMEMOSLOT_USED);
    (context, used)
}
pub fn used_in_transaction(used: u64) -> Result<bool, sift_host::SiftError> {
    Ok(invoke::bool_u64(sift_cache_used_in_xact as *mut sift_abi::PgNode, used)? != 0)
}
#[derive(Clone, Copy, Debug, Default)]
pub struct AggplanInfo {
    pub root: *mut sift_abi::PgNode,
    pub rel: *mut sift_abi::HostRelOptInfo,
    pub spec: *mut sift_abi::PgNode,
    pub output: *mut sift_abi::HostRelOptInfo,
    pub seed: *mut sift_abi::PgNode,
    pub scan_targets: *mut sift_abi::PgNode,
    pub key_bit: *mut sift_abi::PgNode,
    pub flags: u64,
    pub dimensions: i64,
}
pub fn aggplan_info(p0: *mut sift_abi::PgNode) -> AggplanInfo {
    let rt = fd_ptr(p0, FD_AGGPLAN_ROOT);
    let rl = fd_ptr(p0, FD_AGGPLAN_REL);
    let out = fd_ptr(p0, FD_AGGPLAN_OUT);
    let xs = fd_ptr(p0, FD_AGGPLAN_XSEED);
    let stl = fd_ptr(p0, FD_AGGPLAN_SCAN_TLIST);
    let kb = fd_ptr(p0, FD_AGGPLAN_KEY_BIT);
    let inf = fd_get(p0, FD_AGGPLAN_IN_FILTER);
    let bo = fd_get(p0, FD_AGGPLAN_BATCH_OK);
    let sp = fd_addr(p0, FD_AGGPLAN_SPEC);
    let (un, nd) = if !xs.is_null() {
        let u = fd_get(xs, FD_SIFTAGGEXT_UNNEST);
        let n = fd_get(xs, FD_SIFTAGGEXT_NDIMS);
        (u, n as i64)
    } else {
        (0, 0)
    };
    AggplanInfo {
        root: rt,
        rel: rl.cast(),
        spec: sp,
        output: out.cast(),
        seed: xs,
        scan_targets: stl,
        key_bit: kb,
        flags: inf | (bo << 1) | (un << 2),
        dimensions: nd,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct SpecInfo {
    pub sets: *mut sift_abi::PgNode,
    pub tid_range: u64,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub keys: i64,
    pub aggs: i64,
    pub sets_count: i64,
}
pub fn spec_info(p0: *mut sift_abi::PgNode) -> SpecInfo {
    let sm = fd_ptr(p0, FD_SIFTAGGSPEC_SET_MASK);
    let tr = fd_get(p0, FD_SIFTAGGSPEC_TID_RANGE);
    let tl = fd_get(p0, FD_SIFTAGGSPEC_TID_LO);
    let th = fd_get(p0, FD_SIFTAGGSPEC_TID_HI);
    let nk = fd_get(p0, FD_SIFTAGGSPEC_NKEYS);
    let na = fd_get(p0, FD_SIFTAGGSPEC_NAGGS);
    let ns = fd_get(p0, FD_SIFTAGGSPEC_NSETS);
    SpecInfo {
        sets: sm,
        tid_range: tr,
        tid_lo: tl,
        tid_hi: th,
        keys: nk as i64,
        aggs: na as i64,
        sets_count: ns as i64,
    }
}
pub fn set_tid_range(p0: *mut sift_abi::PgNode, lo: u64, hi: u64) {
    fd_set(p0, FD_SIFTAGGSPEC_TID_RANGE, 1);
    fd_set(p0, FD_SIFTAGGSPEC_TID_LO, lo);
    fd_set(p0, FD_SIFTAGGSPEC_TID_HI, hi);
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RefuseCandInfo {
    pub index_oid: u64,
    pub am_oid: u64,
    pub ordinal: i64,
    pub coverage: f64,
    pub linked_ratio: f64,
}
pub fn refuse_cand_info(p0: *mut sift_abi::PgNode) -> RefuseCandInfo {
    let io_ = fd_get(p0, FD_SIFTREFUSALCANDIDATE_INDEXOID);
    let am = fd_get(p0, FD_SIFTREFUSALCANDIDATE_AMOID);
    let co = fd_get(p0, FD_SIFTREFUSALCANDIDATE_CUBE_ORDINAL);
    let cv = fd_get(p0, FD_SIFTREFUSALCANDIDATE_COVERAGE);
    let lr = fd_get(p0, FD_SIFTREFUSALCANDIDATE_LINKED_RATIO);
    RefuseCandInfo {
        index_oid: io_,
        am_oid: am,
        ordinal: co as i64,
        coverage: f64::from_bits(cv),
        linked_ratio: f64::from_bits(lr),
    }
}
pub fn why_desc_natts(p0: *mut sift_abi::PgNode) -> u64 {
    let tuple_attr = inspect::tuple_attr(p0, 0);
    tuple_attr.flags >> 32
}
#[derive(Clone, Copy, Debug, Default)]
pub struct TextQualInfo {
    pub bytes: *mut sift_abi::PgNode,
    pub needle: *mut sift_abi::PgNode,
    pub flags: u64,
    pub shape: u64,
    pub len: u64,
}
pub fn text_qual_info(p0: *mut sift_abi::PgNode) -> TextQualInfo {
    let lk = fd_get(p0, FD_SIFTTEXTQUAL_LIKE);
    let ng = fd_get(p0, FD_SIFTTEXTQUAL_NEGATE);
    let sh = fd_get(p0, FD_SIFTTEXTQUAL_SHAPE);
    let by = fd_ptr(p0, FD_SIFTTEXTQUAL_BYTES);
    let ln = fd_get(p0, FD_SIFTTEXTQUAL_LEN);
    let nd = fd_addr(p0, FD_SIFTTEXTQUAL_NEEDLE);
    TextQualInfo {
        bytes: by,
        needle: nd,
        flags: lk | (ng << 1),
        shape: sh,
        len: ln,
    }
}
pub fn write_text_qual(
    p0: *mut sift_abi::PgNode,
    p1: *mut sift_abi::PgNode,
    u0: u64,
    shape: u64,
    len: u64,
) {
    fd_set(p0, FD_SIFTTEXTQUAL_LIKE, u64::from((u0 & 1) != 0));
    fd_set(p0, FD_SIFTTEXTQUAL_NEGATE, u64::from((u0 & 2) != 0));
    fd_set(p0, FD_SIFTTEXTQUAL_SHAPE, shape);
    fd_set_ptr(p0, FD_SIFTTEXTQUAL_BYTES, p1);
    fd_set(p0, FD_SIFTTEXTQUAL_LEN, len & 0xFFFF_FFFF);
}
#[derive(Clone, Copy, Debug, Default)]
pub struct AggCallInfo {
    pub kind: u64,
    pub arg_type: u64,
    pub json_leaf: i64,
}
pub fn agg_call_info(p0: *mut sift_abi::PgNode) -> AggCallInfo {
    let k = fd_get(p0, FD_SIFTAGGCALL_KIND);
    let ty = fd_get(p0, FD_SIFTAGGCALL_ARG_TYPID);
    let jl = fd_get(p0, FD_SIFTAGGCALL_ARG_JLEAF);
    AggCallInfo {
        kind: k,
        arg_type: ty,
        json_leaf: jl as i64,
    }
}
pub fn set_target_expr(p: *mut sift_abi::PgNode, expr: *mut sift_abi::PgNode) {
    fd_set_ptr(p, FD_TARGETENTRY_EXPR, expr)
}
pub fn set_placeholder_expr(p: *mut sift_abi::PgNode, expr: *mut sift_abi::PgNode) {
    fd_set_ptr(p, FD_PLACEHOLDERVAR_PHEXPR, expr)
}
pub fn set_rows(p: *mut sift_abi::PgNode, rows: f64) {
    fd_set(p, FD_RELOPTINFO_ROWS, rows.to_bits())
}
pub fn set_quals(p: *mut sift_abi::PgNode, quals: *mut sift_abi::PgNode) {
    fd_set_ptr(p, FD_FROMEXPR_QUALS, quals)
}
pub fn set_targets(
    p: *mut sift_abi::PgNode,
    targets: *mut sift_abi::PgNode,
    having: *mut sift_abi::PgNode,
) {
    {
        fd_set_ptr(p, FD_QUERY_TARGETLIST, targets);
        fd_set_ptr(p, FD_QUERY_HAVINGQUAL, having);
    }
}
