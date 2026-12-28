#[cfg(feature = "host-pg")]
pub mod tail;
use super::u2p;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::{
    SiftApArgs, fd_addr, fd_batch, fd_get, list_length, list_ptr, node_tags, read,
};
use crate::plan::host::fields::*;
use crate::plan::host::pg;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_host::SiftError;
pub fn datum_i64_leaf(ty: u32, v: u64) -> i64 {
    match ty {
        1082 | 3912 | 23 | 3904 => i64::from(v as u32 as i32),
        16 => i64::from((v & 0xFF) != 0),
        _ => v as i64,
    }
}
pub fn path_whole_sub(p: *const c_void, mode: u64) -> Result<u64, SiftError> {
    let ap = pg::unique_subpath(p.cast_mut())?;
    if !ap.is_null() {
        return Ok((ap) as usize as u64);
    }
    let pt = node_tags(p, false).3;
    Ok(match pt {
        28 => fd_get(p, FD_AGGPATH_SUBPATH),
        26 => fd_get(p, FD_GROUPPATH_SUBPATH),
        29 => fd_get(p, FD_GROUPINGSETSPATH_SUBPATH),
        31 => fd_get(p, FD_WINDOWAGGPATH_SUBPATH),
        24 => fd_get(p, FD_SORTPATH_SUBPATH),
        25 => fd_get(p, FD_INCREMENTALSORTPATH_SPATH_SUBPATH),
        22 => fd_get(p, FD_PROJECTIONPATH_SUBPATH),
        23 => fd_get(p, FD_PROJECTSETPATH_SUBPATH),
        17 => fd_get(p, FD_MATERIALPATH_SUBPATH),
        19 => fd_get(p, FD_UNIQUEPATH_SUBPATH),
        20 => fd_get(p, FD_GATHERPATH_SUBPATH),
        21 => fd_get(p, FD_GATHERMERGEPATH_SUBPATH),
        18 if mode == 1 => fd_get(p, FD_MEMOIZEPATH_SUBPATH),
        36 if mode == 2 => fd_get(p, FD_LIMITPATH_SUBPATH),
        _ => 0,
    })
}
pub fn jpg_plan_tag_code(plan_tag: u8) -> u64 {
    match plan_tag {
        17 => 1,  // SeqScan
        18 => 2,  // IndexScan
        19 => 3,  // IndexOnlyScan
        25 => 4,  // BitmapHeapScan
        33 => 5,  // BitmapIndexScan
        20 => 6,  // CustomScan
        3 => 7,   // NestLoop
        1 => 8,   // HashJoin
        4 => 9,   // Hash
        7 => 10,  // SubqueryScan
        9 => 11,  // CteScan
        32 => 12, // ValuesScan
        21 => 13, // Append
        22 => 14, // MergeAppend
        30 => 15, // Limit
        _ => 0,
    }
}
pub fn expression_type(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    let ap = crate::plan::host::pg::expression_info(p)?;
    Ok([ap.ty, ap.typmod as u64, ap.collation, 0])
}
pub fn variable(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    Ok([
        read::var_no(a) | ((read::var_attno(a) & 0xffff_ffff) << 32),
        read::var_type(a) | (read::var_levelsup(a) << 32),
        (read::var_typmod(a) & 0xffff_ffff) | (read::var_collid(a) << 32),
        u64::from(!read::var_nulling(a).is_null()),
    ])
}
pub fn constant(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let ty = read::const_type(a);
    let nl = read::const_isnull(a);
    let val = read::const_value(a);
    Ok([
        ty | (nl << 32),
        val,
        if nl != 0 {
            0
        } else {
            datum_i64_leaf(ty as u32, val) as u64
        },
        0,
    ])
}
pub fn operator(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let on = read::op_no(a);
    let ic = read::op_inputcollid(a);
    let args = read::op_args(a).cast::<c_void>();
    let len = list_length(args.cast());
    let a0 = if len >= 1 {
        list_ptr(args.cast(), 0).cast::<c_void>()
    } else {
        ptr::null_mut::<c_void>()
    };
    let a1 = if len >= 2 {
        list_ptr(args.cast(), 1).cast::<c_void>()
    } else {
        ptr::null_mut::<c_void>()
    };
    Ok([
        on,
        (len & 0xFFFF_FFFF) | (ic << 32),
        (a0) as usize as u64,
        (a1) as usize as u64,
    ])
}
pub fn function(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    let fid = fd_get(p, FD_FUNCEXPR_FUNCID);
    let va = fd_get(p, FD_FUNCEXPR_FUNCVARIADIC);
    let args = fd_ptr(p, FD_FUNCEXPR_ARGS);
    let len = list_length(args.cast());
    let a0 = if !args.is_null() {
        list_ptr(args.cast(), 0).cast::<c_void>()
    } else {
        ptr::null_mut::<c_void>()
    };
    Ok([
        fid | (u64::from(va != 0) << 32),
        len,
        (args) as usize as u64,
        (a0) as usize as u64,
    ])
}
pub fn parameter(a: u64, b: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = u2p(a);
    let [pk, pid, pty, pco] = if a != 0 {
        fd_batch(
            p,
            [
                FD_PARAM_PARAMKIND,
                FD_PARAM_PARAMID,
                FD_PARAM_PARAMTYPE,
                FD_PARAM_PARAMCOLLID,
            ],
        )
    } else {
        [0; 4]
    };
    let [narg, nir] = if !b.is_null() {
        fd_batch(b, [FD_NULLTEST_ARG, FD_NULLTEST_ARGISROW])
    } else {
        [0; 2]
    };
    Ok([
        if a != 0 {
            pk | ((pid & 0xFFFF_FFFF) << 32)
        } else {
            0
        },
        if a != 0 { pty | (pco << 32) } else { 0 },
        narg,
        nir,
    ])
}
pub fn case_expr(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    let args = fd_get(p, FD_CASEEXPR_ARGS);
    let arg = fd_get(p, FD_CASEEXPR_ARG);
    let def = fd_get(p, FD_CASEEXPR_DEFRESULT);
    let ct = fd_get(p, FD_CASEEXPR_CASETYPE);
    let cc = fd_get(p, FD_CASEEXPR_CASECOLLID);
    Ok([args, arg, def, ct | (cc << 32)])
}
pub fn case_when(a: *mut c_void, b: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    let [ce, cr] = if !a.is_null() {
        fd_batch(p, [FD_CASEWHEN_EXPR, FD_CASEWHEN_RESULT])
    } else {
        [0; 2]
    };
    let [rl, rr] = if !b.is_null() {
        fd_batch(b, [FD_ROWCOMPAREEXPR_LARGS, FD_ROWCOMPAREEXPR_RARGS])
    } else {
        [0; 2]
    };
    Ok([ce, cr, rl, rr])
}
pub fn placeholder(a: *mut c_void, b: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    let ex = fd_get(p, FD_PLACEHOLDERVAR_PHEXPR);
    let lvl = fd_get(p, FD_PLACEHOLDERVAR_PHLEVELSUP);
    let ev = if !b.is_null() {
        let ap = pg::placeholder_eval(b, p)?;
        ap
    } else {
        ptr::null_mut::<c_void>()
    };
    Ok([ex, lvl, (ev) as usize as u64, 0])
}
pub fn operator_info(a: u64, b: *mut c_void) -> Result<[u64; 4], SiftError> {
    let ap = pg::operator_info(a)?;
    let (oc, cm, st) = (ap.function, ap.commutator, ap.strict);
    let in_opf = if !b.is_null() {
        let ap = pg::in_family(a, (b) as usize as u64)?;
        ap
    } else {
        0
    };
    Ok([oc, cm, st, in_opf])
}
pub fn target(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    Ok(fd_batch(
        p,
        [
            FD_TARGETENTRY_EXPR,
            FD_TARGETENTRY_RESNO,
            FD_TARGETENTRY_RESJUNK,
            FD_TARGETENTRY_RESSORTGROUPREF,
        ],
    ))
}
pub fn sort_group(a: *mut c_void, b: u64) -> Result<[*mut c_void; 4], SiftError> {
    let p = a;
    let ap = pg::sort_expression(p, u2p(b))?;
    let ex = ap;
    let ap = pg::sort_tle(p, u2p(b))?;
    let tle = ap;
    let so = fd_get(p, FD_SORTGROUPCLAUSE_SORTOP) as usize as *mut c_void;
    let rf = fd_get(p, FD_SORTGROUPCLAUSE_TLESORTGROUPREF) as usize as *mut c_void;
    Ok([ex, tle, so, rf])
}
pub fn query_flags(a: u64) -> Result<[u64; 4], SiftError> {
    let p = u2p(a);
    let cmd = fd_get(p, FD_QUERY_COMMANDTYPE);
    let ha = fd_get(p, FD_QUERY_HASAGGS);
    let hw = fd_get(p, FD_QUERY_HASWINDOWFUNCS);
    let hs = fd_get(p, FD_QUERY_HASTARGETSRFS);
    let hsl = fd_get(p, FD_QUERY_HASSUBLINKS);
    let hm = fd_get(p, FD_QUERY_HASMODIFYINGCTE);
    let hdo = fd_get(p, FD_QUERY_HASDISTINCTON);
    let rm = fd_get(p, FD_QUERY_ROWMARKS);
    let lopt = fd_get(p, FD_QUERY_LIMITOPTION);
    let rt = fd_get(p, FD_QUERY_RTABLE);
    let tl = fd_get(p, FD_QUERY_TARGETLIST);
    let jt = fd_get(p, FD_QUERY_JOINTREE);
    Ok([
        cmd | (u64::from(ha != 0) << 8)
            | (u64::from(hw != 0) << 9)
            | (u64::from(hs != 0) << 10)
            | (u64::from(hsl != 0) << 11)
            | (u64::from(hm != 0) << 12)
            | (u64::from(hdo != 0) << 13)
            | (u64::from(rm != 0) << 14)
            | (lopt << 16),
        rt,
        tl,
        jt,
    ])
}
pub fn query_clauses(a: u64) -> Result<[u64; 4], SiftError> {
    let p = u2p(a);
    Ok(fd_batch(
        p,
        [
            FD_QUERY_SORTCLAUSE,
            FD_QUERY_GROUPCLAUSE,
            FD_QUERY_DISTINCTCLAUSE,
            FD_QUERY_GROUPINGSETS,
        ],
    ))
}
pub fn query_limits(a: u64) -> Result<[u64; 4], SiftError> {
    let p = u2p(a);
    Ok(fd_batch(
        p,
        [
            FD_QUERY_HAVINGQUAL,
            FD_QUERY_LIMITCOUNT,
            FD_QUERY_LIMITOFFSET,
            FD_QUERY_SETOPERATIONS,
        ],
    ))
}
pub fn query_tree(a: u64) -> Result<[*mut c_void; 4], SiftError> {
    let p = u2p(a);
    let ct = fd_ptr(p, FD_QUERY_CTELIST);
    let jt = fd_ptr(p, FD_QUERY_JOINTREE);
    let [fl, ql] = if !jt.is_null() {
        fd_batch(jt, [FD_FROMEXPR_FROMLIST, FD_FROMEXPR_QUALS])
    } else {
        [0; 2]
    };
    Ok([
        ct,
        fl as usize as *mut c_void,
        ql as usize as *mut c_void,
        ptr::null_mut::<c_void>(),
    ])
}
pub fn set_operation(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    let sop = fd_get(p, FD_SETOPERATIONSTMT_OP);
    let all = fd_get(p, FD_SETOPERATIONSTMT_ALL);
    let l = fd_get(p, FD_SETOPERATIONSTMT_LARG);
    let r = fd_get(p, FD_SETOPERATIONSTMT_RARG);
    Ok([u64::from(sop == 1 && all != 0), l, r, 0])
}
pub fn cte(a: *mut c_void, b: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    let cq = fd_get(p, FD_COMMONTABLEEXPR_CTEQUERY);
    let cn = fd_ptr(p, FD_COMMONTABLEEXPR_CTENAME);
    let eq = if !b.is_null() && !cn.is_null() {
        unsafe { CStr::from_ptr(cn.cast::<c_char>()) == CStr::from_ptr(b.cast::<c_char>()) }
    } else {
        false
    };
    Ok([cq, u64::from(eq), 0, 0])
}
pub fn restriction(a: *mut c_void, b: u64) -> Result<[u64; 4], SiftError> {
    let p = a;
    let cl = fd_get(p, FD_RESTRICTINFO_CLAUSE);
    let cj = fd_get(p, FD_RESTRICTINFO_CAN_JOIN);
    let hj = fd_get(p, FD_RESTRICTINFO_HASHJOINOPERATOR);
    let mop = fd_get(p, FD_RESTRICTINFO_MERGEOPFAMILIES);
    let ipd = fd_get(p, FD_RESTRICTINFO_IS_PUSHED_DOWN);
    let pc = fd_get(p, FD_RESTRICTINFO_PSEUDOCONSTANT);
    let icl = fd_get(p, FD_RESTRICTINFO_IS_CLONE);
    let cr = fd_get(p, FD_RESTRICTINFO_CLAUSE_RELIDS);
    let rr = fd_get(p, FD_RESTRICTINFO_REQUIRED_RELIDS);
    let rpd = if b != 0 {
        let ap = pg::pushed_down(p, u2p(b))?;
        ap
    } else {
        0
    };
    Ok([
        cl,
        u64::from(cj != 0)
            | (u64::from(hj != 0 || mop != 0) << 1)
            | (u64::from(ipd != 0) << 2)
            | (u64::from(pc != 0) << 3)
            | (u64::from(icl != 0) << 4)
            | (u64::from(rpd != 0) << 5),
        cr,
        rr,
    ])
}
pub fn restriction_relids(a: *mut c_void, b: u64) -> Result<[u64; 4], SiftError> {
    let p = a;
    let or = fd_get(p, FD_RESTRICTINFO_OUTER_RELIDS);
    let lr = fd_get(p, FD_RESTRICTINFO_LEFT_RELIDS);
    let rr = fd_get(p, FD_RESTRICTINFO_RIGHT_RELIDS);
    let o3 = fd_get(
        p,
        if b == 1 {
            FD_RESTRICTINFO_HASHJOINOPERATOR
        } else if b == 2 {
            FD_RESTRICTINFO_MERGEOPFAMILIES
        } else {
            FD_RESTRICTINFO_PARENT_EC
        },
    );
    Ok([or, lr, rr, o3])
}
pub fn equivalence(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    let hc = fd_get(p, FD_EQUIVALENCECLASS_EC_HAS_CONST);
    let hv = fd_get(p, FD_EQUIVALENCECLASS_EC_HAS_VOLATILE);
    let bk = fd_get(p, FD_EQUIVALENCECLASS_EC_BROKEN);
    let co = fd_get(p, FD_EQUIVALENCECLASS_EC_COLLATION);
    let ms = fd_get(p, FD_EQUIVALENCECLASS_EC_MEMBERS);
    let opf = fd_get(p, FD_EQUIVALENCECLASS_EC_OPFAMILIES);
    let src = fd_get(p, FD_EQUIVALENCECLASS_EC_SOURCES);
    Ok([
        u64::from(hc != 0) | (u64::from(hv != 0) << 1) | (u64::from(bk != 0) << 2) | (co << 32),
        ms,
        opf,
        src,
    ])
}
pub fn member(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    let ex = fd_get(p, FD_EQUIVALENCEMEMBER_EM_EXPR);
    let ic = fd_get(p, FD_EQUIVALENCEMEMBER_EM_IS_CHILD);
    Ok([ex, ic, 0, 0])
}
pub fn planner(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    let pr = fd_get(p, FD_PLANNERINFO_PARSE);
    let par = fd_get(p, FD_PLANNERINFO_PARENT_ROOT);
    let sz = fd_get(p, FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE);
    let hl = fd_get(p, FD_PLANNERINFO_HASLATERALRTES);
    let hpc = fd_get(p, FD_PLANNERINFO_HASPSEUDOCONSTANTQUALS);
    let qsl = fd_get(p, FD_PLANNERINFO_QUAL_SECURITY_LEVEL);
    Ok([
        pr,
        par,
        sz,
        u64::from(hl != 0) | (u64::from(hpc != 0) << 1) | (u64::from(qsl > 0) << 2),
    ])
}
pub fn planner_relids(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    Ok(fd_batch(
        p,
        [
            FD_PLANNERINFO_ALL_BASERELS,
            FD_PLANNERINFO_OUTER_JOIN_RELS,
            FD_PLANNERINFO_JOIN_INFO_LIST,
            FD_PLANNERINFO_EQ_CLASSES,
        ],
    ))
}
pub fn planner_costs(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    Ok(fd_batch(
        p,
        [
            FD_PLANNERINFO_TUPLE_FRACTION,
            FD_PLANNERINFO_PLACEHOLDER_LIST,
            FD_PLANNERINFO_PLANNER_CXT,
            FD_PLANNERINFO_GLOB,
        ],
    ))
}
pub fn planner_keys(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    Ok(fd_batch(p, PLANNER_KEYS_FIELDS))
}
pub fn planner_params(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    Ok(fd_batch(p, PLANNER_PARAMS_FIELDS))
}
pub fn planner_relation(a: *mut c_void, b: u64) -> Result<[*mut c_void; 4], SiftError> {
    let p = a;
    let mut out = [ptr::null_mut::<c_void>(); 4];
    let sra = fd_ptr(p, FD_PLANNERINFO_SIMPLE_REL_ARRAY);
    let srte = fd_ptr(p, FD_PLANNERINFO_SIMPLE_RTE_ARRAY);
    let sz = fd_get(p, FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE);
    let bi = b as i32;
    if bi >= 0 && bi < sz as i32 {
        out[0] = ap_host::arr_rw(sra, 8, b, false, 0) as usize as *mut c_void;
        out[1] = if !srte.is_null() {
            ap_host::arr_rw(srte, 8, b, false, 0) as usize as *mut c_void
        } else {
            ptr::null_mut::<c_void>()
        };
    };
    Ok(out)
}
pub fn relation(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let rok = read::relopt_reloptkind(a);
    let ctp = read::relopt_cheapest_total_path(a);
    Ok([
        rok | (read::relopt_rtekind(a) << 8)
            | (u64::from(!read::relopt_lateral_relids(a).is_null()) << 16)
            | (u64::from(!ctp.is_null()) << 17)
            | (u64::from(!read::path_param(ctp).is_null()) << 18)
            | (read::relopt_parallel(a) << 19)
            | (u64::from(matches!(rok, 2 | 3)) << 20)
            | (read::relopt_relid(a) << 32),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RELOPTINFO_RELIDS),
        crate::plan::host::client::fd_get(
            a,
            crate::plan::host::fields::FD_RELOPTINFO_BASERESTRICTINFO,
        ),
        crate::plan::host::client::fd_get(
            read::relopt_reltarget(a),
            crate::plan::host::fields::FD_PATHTARGET_EXPRS,
        ),
    ])
}
pub fn relation_size(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let other = matches!(read::relopt_reloptkind(a), 2 | 3);
    Ok([
        read::relopt_rows(a),
        read::relopt_tuples(a),
        read::target_width(read::relopt_reltarget(a)),
        if other {
            (read::relopt_top_parent_relids(a)) as usize as u64
        } else {
            crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RELOPTINFO_RELIDS)
        },
    ])
}
pub fn relation_paths(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    Ok([
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RELOPTINFO_PATHLIST),
        crate::plan::join::pg::u64_p(crate::plan::host::client::read::relopt_partial_paths(a)),
        crate::plan::host::client::fd_get(
            a,
            crate::plan::host::fields::FD_RELOPTINFO_CHEAPEST_TOTAL_PATH,
        ),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RELOPTINFO_JOININFO),
    ])
}
pub fn relation_subquery(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let p = a;
    Ok(fd_batch(p, REL_SUBQUERY_FIELDS))
}
pub fn relation_partitions(a: *mut c_void, b: u64) -> Result<[u64; 4], SiftError> {
    let p = a;
    let pr = fd_ptr(p, FD_RELOPTINFO_PART_RELS);
    let tp = fd_get(p, FD_RELOPTINFO_ROOT_PARENT);
    let av = fd_get(p, FD_RELOPTINFO_ALLVISFRAC);
    let rt = fd_get(p, FD_RELOPTINFO_RELTARGET);
    Ok([
        if b > 0 && !pr.is_null() {
            ap_host::arr_rw(pr, 8, b - 1, false, 0)
        } else {
            0
        },
        tp,
        av,
        rt,
    ])
}
const PLANNER_KEYS_FIELDS: [u16; 4] = [
    FD_PLANNERINFO_WINDOW_PATHKEYS,
    FD_PLANNERINFO_DISTINCT_PATHKEYS,
    FD_PLANNERINFO_SORT_PATHKEYS,
    FD_PLANNERINFO_GROUP_PATHKEYS,
];
const PLANNER_PARAMS_FIELDS: [u16; 4] = [
    FD_PLANNERINFO_QUERY_PATHKEYS,
    FD_PLANNERINFO_PLAN_PARAMS,
    FD_PLANNERINFO_INIT_PLANS,
    FD_PLANNERINFO_CTE_PLAN_IDS,
];
const REL_SUBQUERY_FIELDS: [u16; 4] = [
    FD_RELOPTINFO_SUBROOT,
    FD_RELOPTINFO_LATERAL_RELIDS,
    FD_RELOPTINFO_INDEXLIST,
    FD_RELOPTINFO_LIVE_PARTS,
];
