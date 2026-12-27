#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::read;
use crate::plan::host::inlines::read_fields;
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn restriction(p0: *mut c_void) -> *mut c_void {
    u2p(fd_get(p0, FD_INDEXCLAUSE_RINFO))
}
pub fn index_clause(p0: *mut c_void) -> *mut c_void {
    u2p(fd_get(
        u2p(fd_get(p0, FD_INDEXCLAUSE_RINFO)),
        FD_RESTRICTINFO_CLAUSE,
    ))
}
pub fn index_column(p0: *mut c_void) -> u64 {
    fd_get(p0, FD_INDEXCLAUSE_INDEXCOL)
}
pub fn subplan_id(p0: *mut c_void) -> u64 {
    fd_get(p0, FD_SUBPLAN_PLAN_ID)
}
pub fn range_function(p0: *mut c_void) -> *mut c_void {
    u2p(fd_get(p0, FD_RANGETBLFUNCTION_FUNCEXPR))
}
pub fn join_type(p0: *mut c_void) -> u64 {
    fd_get(p0, FD_JOINEXPR_JOINTYPE)
}
pub fn placeholder_expr(p0: *mut c_void) -> *mut c_void {
    u2p(fd_get(p0, FD_PLACEHOLDERVAR_PHEXPR))
}
pub fn grouping_refs(p0: *mut c_void) -> *mut c_void {
    u2p(fd_get(p0, FD_GROUPINGFUNC_REFS))
}
pub fn placeholder_id(p0: *mut c_void) -> u64 {
    fd_get(p0, FD_PLACEHOLDERVAR_PHID)
}
pub fn param_kind(p0: *mut c_void) -> u64 {
    read::param_kind(p0 as u64)
}
#[derive(Clone, Copy, Debug)]
pub struct NullTest {
    pub arg: *mut c_void,
    pub row: u64,
    pub kind: u64,
}
pub fn null_test(p0: *mut c_void) -> NullTest {
    read_fields!(
        p0,
        arg = FD_NULLTEST_ARG,
        ar = FD_NULLTEST_ARGISROW,
        nt = FD_NULLTEST_NULLTESTTYPE
    );
    NullTest {
        arg: u2p(arg),
        row: ar,
        kind: nt,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct BooleanExpr {
    pub args: *mut c_void,
    pub kind: u64,
}
pub fn boolean_expr(p0: *mut c_void) -> BooleanExpr {
    let [args, bo] = fd_batch(p0, [FD_BOOLEXPR_ARGS, FD_BOOLEXPR_BOOLOP]);
    BooleanExpr {
        args: u2p(args),
        kind: bo,
    }
}
pub fn stats_kind(p0: *mut c_void) -> u64 {
    fd_get(p0, FD_STATISTICEXTINFO_KIND) & 0xFF
}
#[derive(Clone, Copy, Debug)]
pub struct Cte {
    pub name: *mut c_void,
    pub recursive: u64,
}
pub fn cte(p0: *mut c_void) -> Cte {
    let [nm, rc] = fd_batch(
        p0,
        [FD_COMMONTABLEEXPR_CTENAME, FD_COMMONTABLEEXPR_CTERECURSIVE],
    );
    Cte {
        name: u2p(nm),
        recursive: rc,
    }
}
pub fn subroot(p0: *mut c_void, p1: *mut c_void, i0: i64) -> *mut c_void {
    let ids = u2p(fd_get(p1, FD_PLANNERINFO_CTE_PLAN_IDS));
    let sr = if i0 < list_length(ids.cast()) as i64 {
        let pid = crate::plan::host::client::list_int(ids.cast(), i0) as i64;
        if pid > 0 {
            crate::plan::host::client::list_ptr(
                u2p(fd_get(
                    u2p(fd_get(p0, FD_PLANNERINFO_GLOB)),
                    FD_PLANNERGLOBAL_SUBROOTS,
                ))
                .cast(),
                pid - 1,
            )
        } else {
            0
        }
    } else {
        0
    };
    u2p(sr)
}
pub fn relabel_arg(p0: *mut c_void) -> *mut c_void {
    u2p(fd_get(p0, FD_RELABELTYPE_ARG))
}
pub fn aggregate_infos(p0: *mut c_void) -> *mut c_void {
    u2p(fd_get(p0, FD_PLANNERINFO_AGGINFOS))
}
#[derive(Clone, Copy, Debug)]
pub struct AggregateInfo {
    pub aggref: *mut c_void,
    pub transno: i64,
}
pub fn aggregate_info(p0: *mut c_void) -> AggregateInfo {
    let [ar, tn] = fd_batch(p0, [FD_AGGINFO_AGGREFS, FD_AGGINFO_TRANSNO]);
    AggregateInfo {
        aggref: u2p(list_ptr(u2p(ar).cast(), 0)),
        transno: tn as i64,
    }
}
pub fn opfamily(p0: *mut c_void, i0: i64) -> u64 {
    arr_rw(
        u2p(fd_get(p0, FD_INDEXOPTINFO_OPFAMILY)),
        4,
        i0 as u64,
        false,
        0,
    )
}
#[derive(Clone, Copy, Debug)]
pub struct FromExpr {
    pub from: *mut c_void,
    pub quals: *mut c_void,
}
pub fn from_expr(p0: *mut c_void) -> FromExpr {
    let [fl, q] = fd_batch(p0, [FD_FROMEXPR_FROMLIST, FD_FROMEXPR_QUALS]);
    FromExpr {
        from: u2p(fl),
        quals: u2p(q),
    }
}
#[derive(Clone, Copy, Debug)]
pub struct JoinExpr {
    pub left: *mut c_void,
    pub right: *mut c_void,
    pub quals: *mut c_void,
    pub kind: u64,
}
pub fn join_expr(p0: *mut c_void) -> JoinExpr {
    let [la, ra, q, jt] = fd_batch(p0, JOIN_EXPR_FIELDS);
    JoinExpr {
        left: u2p(la),
        right: u2p(ra),
        quals: u2p(q),
        kind: jt,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Sublink {
    pub query: *mut c_void,
    pub kind: u64,
}
pub fn sublink(p0: *mut c_void) -> Sublink {
    let [ss, slt] = fd_batch(p0, [FD_SUBLINK_SUBSELECT, FD_SUBLINK_SUBLINKTYPE]);
    Sublink {
        query: u2p(ss),
        kind: slt,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Scores {
    pub targets: *mut c_void,
    pub having: *mut c_void,
    pub score: u64,
    pub max_score: u64,
}
pub fn scores(p0: *mut c_void) -> Scores {
    let [ptl, parse] = fd_batch(p0, [FD_PLANNERINFO_PROCESSED_TLIST, FD_PLANNERINFO_PARSE]);
    let hq = fd_get(u2p(parse), FD_QUERY_HAVINGQUAL);
    let g8 = crate::plan::host::snapshot::scan_settings();
    Scores {
        targets: u2p(ptl),
        having: u2p(hq),
        score: g8.score,
        max_score: g8.max_score,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub start: *mut c_void,
    pub end: *mut c_void,
    pub order: *mut c_void,
    pub partition: *mut c_void,
    pub reference: u64,
    pub options: i64,
}
pub fn window(p0: *mut c_void) -> Window {
    let [so, eo, oc, pc, wr, fo] = fd_batch(p0, WINDOW_BOUNDS_FIELDS);
    Window {
        start: u2p(so),
        end: u2p(eo),
        order: u2p(oc),
        partition: u2p(pc),
        reference: wr,
        options: fo as i64,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct WindowFunction {
    pub function: u64,
    pub reference: u64,
}
pub fn window_function(p0: *mut c_void) -> WindowFunction {
    let [wf, wr] = fd_batch(p0, [FD_WINDOWFUNC_WINFNOID, FD_WINDOWFUNC_WINREF]);
    WindowFunction {
        function: wf,
        reference: wr,
    }
}
pub fn index_keys(p0: *mut sift_abi::HostIndexOptInfo) -> *mut c_void {
    u2p(fd_get(p0.cast(), FD_INDEXOPTINFO_INDEXKEYS))
}
pub fn string_width(
    p0: *mut sift_abi::HostRelOptInfo,
    p1: *mut sift_abi::HostIndexOptInfo,
    i0: i64,
) -> f64 {
    read_fields!(
        p1.cast(),
        nc = FD_INDEXOPTINFO_NCOLUMNS,
        ik = FD_INDEXOPTINFO_INDEXKEYS,
        ot = FD_INDEXOPTINFO_OPCINTYPE
    );
    read_fields!(
        p0.cast(),
        ma = FD_RELOPTINFO_MAX_ATTR,
        mna = FD_RELOPTINFO_MIN_ATTR,
        aw = FD_RELOPTINFO_ATTR_WIDTHS
    );
    if i0 >= 0 && i0 < nc as i64 {
        let att = arr_rw(u2p(ik), 4, i0 as u64, false, 1) as i64;
        let ty = arr_rw(u2p(ot), 4, i0 as u64, false, 0);
        if att > 0 && (ty == 25 || ty == 1043 || ty == 1042) && att <= ma as i64 {
            arr_rw(u2p(aw), 4, (att - mna as i64) as u64, false, 1) as i64 as f64
        } else {
            0.0
        }
    } else {
        0.0
    }
}
pub fn sift_id_check(p0: *mut c_void, u0: u64) -> u64 {
    match u0 {
        0 => inspect::agg_path(p0),
        8 => inspect::group_path(p0),
        6 => inspect::scan_order(p0),
        1..=5 => (inspect::method_flags(p0) >> u0) & 1,
        _ => (inspect::method_flags(p0) >> 7) & 1,
    }
}

pub fn count_specs() {
    // SAFETY: the counter is local to the current backend.
    unsafe { crate::plan::host::snapshot::sift_ap_count_specs() }
}
pub fn count_legs() {
    // SAFETY: the counter is local to the current backend.
    unsafe { crate::plan::host::snapshot::sift_ap_count_legs() }
}
pub fn memo_ring(ring: *mut c_void) -> (*mut c_void, usize, usize) {
    let [base, stride, count] = fd_batch(
        ring,
        [
            FD_SIFTSCOPEMEMORING_RING,
            FD_SIFTSCOPEMEMORING_STRIDE,
            FD_SIFTSCOPEMEMORING_N,
        ],
    );
    (u2p(base), stride as usize, count as usize)
}
pub fn memo_slot(slot: *mut sift_abi::HostSlot) -> (*mut c_void, u64) {
    let [context, used] = fd_batch(
        slot.cast(),
        [FD_SIFTSCOPEMEMOSLOT_CX, FD_SIFTSCOPEMEMOSLOT_USED],
    );
    (u2p(context), used)
}
pub fn used_in_transaction(used: u64) -> Result<bool, sift_host::SiftError> {
    Ok(invoke::call!(sift_cache_used_in_xact, bool_u64, used)? != 0)
}
#[derive(Clone, Copy, Debug, Default)]
pub struct AggplanInfo {
    pub root: *mut c_void,
    pub rel: *mut sift_abi::HostRelOptInfo,
    pub spec: *mut c_void,
    pub output: *mut sift_abi::HostRelOptInfo,
    pub seed: *mut c_void,
    pub scan_targets: *mut c_void,
    pub key_bit: *mut c_void,
    pub flags: u64,
    pub dimensions: i64,
}
pub fn aggplan_info(p0: *mut c_void) -> AggplanInfo {
    read_fields!(
        p0,
        rt = FD_AGGPLAN_ROOT,
        rl = FD_AGGPLAN_REL,
        out = FD_AGGPLAN_OUT,
        xs = FD_AGGPLAN_XSEED,
        stl = FD_AGGPLAN_SCAN_TLIST,
        kb = FD_AGGPLAN_KEY_BIT,
        inf = FD_AGGPLAN_IN_FILTER,
        bo = FD_AGGPLAN_BATCH_OK
    );
    let sp = fd_addr(p0, FD_AGGPLAN_SPEC);
    let (un, nd) = if xs != 0 {
        let [u, n] = fd_batch(u2p(xs), [FD_SIFTAGGEXT_UNNEST, FD_SIFTAGGEXT_NDIMS]);
        (u, n as i64)
    } else {
        (0, 0)
    };
    AggplanInfo {
        root: u2p(rt),
        rel: u2p(rl).cast(),
        spec: sp,
        output: u2p(out).cast(),
        seed: u2p(xs),
        scan_targets: u2p(stl),
        key_bit: u2p(kb),
        flags: inf | (bo << 1) | (un << 2),
        dimensions: nd,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct SpecInfo {
    pub sets: *mut c_void,
    pub tid_range: u64,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub keys: i64,
    pub aggs: i64,
    pub sets_count: i64,
}
pub fn spec_info(p0: *mut c_void) -> SpecInfo {
    let [sm, tr, tl, th, nk, na, ns] = fd_batch(p0, AGG_SETS_FIELDS);
    SpecInfo {
        sets: u2p(sm),
        tid_range: tr,
        tid_lo: tl,
        tid_hi: th,
        keys: nk as i64,
        aggs: na as i64,
        sets_count: ns as i64,
    }
}
pub fn set_tid_range(p0: *mut c_void, lo: u64, hi: u64) {
    fd_set_batch(
        p0,
        [
            (FD_SIFTAGGSPEC_TID_RANGE, 1),
            (FD_SIFTAGGSPEC_TID_LO, lo),
            (FD_SIFTAGGSPEC_TID_HI, hi),
        ],
    );
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RefuseCandInfo {
    pub index_oid: u64,
    pub am_oid: u64,
    pub ordinal: i64,
    pub coverage: f64,
    pub linked_ratio: f64,
}
pub fn refuse_cand_info(p0: *mut c_void) -> RefuseCandInfo {
    read_fields!(
        p0,
        io_ = FD_SIFTREFUSALCANDIDATE_INDEXOID,
        am = FD_SIFTREFUSALCANDIDATE_AMOID,
        co = FD_SIFTREFUSALCANDIDATE_CUBE_ORDINAL,
        cv = FD_SIFTREFUSALCANDIDATE_COVERAGE,
        lr = FD_SIFTREFUSALCANDIDATE_LINKED_RATIO
    );
    RefuseCandInfo {
        index_oid: io_,
        am_oid: am,
        ordinal: co as i64,
        coverage: f64::from_bits(cv),
        linked_ratio: f64::from_bits(lr),
    }
}
pub fn why_desc_natts(p0: *mut c_void) -> u64 {
    let tuple_attr = inspect::tuple_attr(p0, 0);
    tuple_attr.flags >> 32
}
#[derive(Clone, Copy, Debug, Default)]
pub struct TextQualInfo {
    pub bytes: *mut c_void,
    pub needle: *mut c_void,
    pub flags: u64,
    pub shape: u64,
    pub len: u64,
}
pub fn text_qual_info(p0: *mut c_void) -> TextQualInfo {
    read_fields!(
        p0,
        lk = FD_SIFTTEXTQUAL_LIKE,
        ng = FD_SIFTTEXTQUAL_NEGATE,
        sh = FD_SIFTTEXTQUAL_SHAPE,
        by = FD_SIFTTEXTQUAL_BYTES,
        ln = FD_SIFTTEXTQUAL_LEN
    );
    let nd = fd_addr(p0, FD_SIFTTEXTQUAL_NEEDLE);
    TextQualInfo {
        bytes: u2p(by),
        needle: nd,
        flags: lk | (ng << 1),
        shape: sh,
        len: ln,
    }
}
pub fn write_text_qual(p0: *mut c_void, p1: *mut c_void, u0: u64, shape: u64, len: u64) {
    fd_set_batch(
        p0,
        [
            (FD_SIFTTEXTQUAL_LIKE, u64::from((u0 & 1) != 0)),
            (FD_SIFTTEXTQUAL_NEGATE, u64::from((u0 & 2) != 0)),
            (FD_SIFTTEXTQUAL_SHAPE, shape),
            (FD_SIFTTEXTQUAL_BYTES, p2u(p1)),
        ],
    );
    fd_set(p0, FD_SIFTTEXTQUAL_LEN, len & 0xFFFF_FFFF);
}
#[derive(Clone, Copy, Debug, Default)]
pub struct AggCallInfo {
    pub kind: u64,
    pub arg_type: u64,
    pub json_leaf: i64,
}
pub fn agg_call_info(p0: *mut c_void) -> AggCallInfo {
    read_fields!(
        p0,
        k = FD_SIFTAGGCALL_KIND,
        ty = FD_SIFTAGGCALL_ARG_TYPID,
        jl = FD_SIFTAGGCALL_ARG_JLEAF
    );
    AggCallInfo {
        kind: k,
        arg_type: ty,
        json_leaf: jl as i64,
    }
}
pub fn mem_context_info(p0: *mut sift_abi::HostRelOptInfo) -> *mut c_void {
    pg_leaf::chunk_context(p0.cast())
}

pub fn set_target_expr(p: *mut c_void, expr: *mut c_void) {
    fd_set(p, FD_TARGETENTRY_EXPR, p2u(expr))
}
pub fn set_placeholder_expr(p: *mut c_void, expr: *mut c_void) {
    fd_set(p, FD_PLACEHOLDERVAR_PHEXPR, p2u(expr))
}
pub fn set_rows(p: *mut c_void, rows: f64) {
    fd_set(p, FD_RELOPTINFO_ROWS, rows.to_bits())
}
pub fn set_quals(p: *mut c_void, quals: *mut c_void) {
    fd_set(p, FD_FROMEXPR_QUALS, p2u(quals))
}
pub fn set_targets(p: *mut c_void, targets: *mut c_void, having: *mut c_void) {
    fd_set_batch(
        p,
        [
            (FD_QUERY_TARGETLIST, p2u(targets)),
            (FD_QUERY_HAVINGQUAL, p2u(having)),
        ],
    )
}
const JOIN_EXPR_FIELDS: [u16; 4] = [
    FD_JOINEXPR_LARG,
    FD_JOINEXPR_RARG,
    FD_JOINEXPR_QUALS,
    FD_JOINEXPR_JOINTYPE,
];
const WINDOW_BOUNDS_FIELDS: [u16; 6] = [
    FD_WINDOWCLAUSE_STARTOFFSET,
    FD_WINDOWCLAUSE_ENDOFFSET,
    FD_WINDOWCLAUSE_ORDERCLAUSE,
    FD_WINDOWCLAUSE_PARTITIONCLAUSE,
    FD_WINDOWCLAUSE_WINREF,
    FD_WINDOWCLAUSE_FRAMEOPTIONS,
];
const AGG_SETS_FIELDS: [u16; 7] = [
    FD_SIFTAGGSPEC_SET_MASK,
    FD_SIFTAGGSPEC_TID_RANGE,
    FD_SIFTAGGSPEC_TID_LO,
    FD_SIFTAGGSPEC_TID_HI,
    FD_SIFTAGGSPEC_NKEYS,
    FD_SIFTAGGSPEC_NAGGS,
    FD_SIFTAGGSPEC_NSETS,
];
