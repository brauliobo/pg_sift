use super::*;
use crate::plan::host::client::fd_batch;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::field_pointer;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
#[derive(Clone, Copy, Debug, Default)]
pub struct OpFuncInfo {
    pub args: *mut sift_abi::PgNode,
    pub op_or_result_type: u64,
    pub function: u64,
    pub collation: u64,
    pub use_or: u64,
}
pub fn op_func_info(p0: *mut sift_abi::PgNode) -> OpFuncInfo {
    let t = node_tags(p0, false).1;
    if t == 9 {
        let args = fd_ptr(p0, FD_OPEXPR_ARGS);
        let [on, fnid, coll] = fd_batch(
            p0,
            [FD_OPEXPR_OPNO, FD_OPEXPR_OPFUNCID, FD_OPEXPR_INPUTCOLLID],
        );
        OpFuncInfo {
            args: args,
            op_or_result_type: on,
            function: fnid,
            collation: coll,
            ..Default::default()
        }
    } else if t == 10 {
        let args = fd_ptr(p0, FD_FUNCEXPR_ARGS);
        let rt = fd_get(p0, FD_FUNCEXPR_FUNCRESULTTYPE);
        let fid = fd_get(p0, FD_FUNCEXPR_FUNCID);
        OpFuncInfo {
            args: args,
            op_or_result_type: rt,
            function: fid,
            ..Default::default()
        }
    } else {
        let args = fd_ptr(p0, FD_SCALARARRAYOPEXPR_ARGS);
        let on = fd_get(p0, FD_SCALARARRAYOPEXPR_OPNO);
        let fnid = fd_get(p0, FD_SCALARARRAYOPEXPR_OPFUNCID);
        let coll = fd_get(p0, FD_SCALARARRAYOPEXPR_INPUTCOLLID);
        let uo = fd_get(p0, FD_SCALARARRAYOPEXPR_USEOR);
        OpFuncInfo {
            args: args,
            op_or_result_type: on,
            function: fnid,
            collation: coll,
            use_or: uo,
        }
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct AggrefInfo {
    pub args: *mut sift_abi::PgNode,
    pub order: *mut sift_abi::PgNode,
    pub distinct: *mut sift_abi::PgNode,
    pub filter: *mut sift_abi::PgNode,
    pub arg_types: *mut sift_abi::PgNode,
    pub direct_args: *mut sift_abi::PgNode,
    pub function: u64,
    pub kind: u64,
    pub levelsup: u64,
    pub typid: u64,
    pub flags: u64,
    pub location: i64,
}
pub fn aggref_info(p0: *mut sift_abi::PgNode) -> AggrefInfo {
    let args = read::agg_args(p0).cast();
    let ao = read::agg_order(p0).cast();
    let ad = read::agg_distinct(p0).cast();
    let af = read::agg_filter(p0).cast();
    let aat = fd_ptr(p0, FD_AGGREF_AGGARGTYPES);
    let ada = read::agg_directargs(p0).cast();
    let fnid = read::agg_fnoid(p0);
    let ak = read::agg_kind(p0);
    let al = read::agg_levelsup(p0);
    let at = read::agg_type(p0);
    let ast = read::agg_star(p0);
    let av = read::agg_variadic(p0);
    let ap_ = fd_get(p0, FD_AGGREF_AGGPRESORTED);
    let loc = read::agg_location(p0);
    AggrefInfo {
        args,
        order: ao,
        distinct: ad,
        filter: af,
        arg_types: aat,
        direct_args: ada,
        function: fnid,
        kind: ak & 0xFF,
        levelsup: al,
        typid: at,
        flags: ast | (av << 1) | (ap_ << 2),
        location: loc as i64,
    }
}
pub fn aggref_set_loc(p0: *mut sift_abi::PgNode, i0: i64) {
    fd_set(p0, FD_AGGREF_LOCATION, i0 as u64);
}
#[derive(Clone, Copy, Debug, Default)]
pub struct SubscrInfo {
    pub expr: *mut sift_abi::PgNode,
    pub assignment: *mut sift_abi::PgNode,
    pub upper: *mut sift_abi::PgNode,
    pub lower: *mut sift_abi::PgNode,
}
pub fn subscr_info(p0: *mut sift_abi::PgNode) -> SubscrInfo {
    let re = fd_ptr(p0, FD_SUBSCRIPTINGREF_REFEXPR);
    let ra = fd_ptr(p0, FD_SUBSCRIPTINGREF_REFASSGNEXPR);
    let ru = fd_ptr(p0, FD_SUBSCRIPTINGREF_REFUPPERINDEXPR);
    let rl = fd_ptr(p0, FD_SUBSCRIPTINGREF_REFLOWERINDEXPR);
    SubscrInfo {
        expr: re,
        assignment: ra,
        upper: ru,
        lower: rl,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct TleInfo {
    pub expr: *mut sift_abi::PgNode,
    pub sort_ref: u64,
    pub junk: u64,
    pub resno: i64,
}
pub fn tle_info(p0: *mut sift_abi::PgNode) -> TleInfo {
    let ex = fd_ptr(p0, FD_TARGETENTRY_EXPR);
    let sgr = fd_get(p0, FD_TARGETENTRY_RESSORTGROUPREF);
    let rj = fd_get(p0, FD_TARGETENTRY_RESJUNK);
    let rno = fd_get(p0, FD_TARGETENTRY_RESNO);
    TleInfo {
        expr: ex,
        sort_ref: sgr,
        junk: rj,
        resno: rno as i64,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct SgcInfo {
    pub sort_ref: u64,
    pub eq_op: u64,
    pub sort_op: u64,
}
pub fn sgc_info(p0: *mut sift_abi::PgNode) -> SgcInfo {
    let sgr = fd_get(p0, FD_SORTGROUPCLAUSE_TLESORTGROUPREF);
    let eo = fd_get(p0, FD_SORTGROUPCLAUSE_EQOP);
    let so = fd_get(p0, FD_SORTGROUPCLAUSE_SORTOP);
    SgcInfo {
        sort_ref: sgr,
        eq_op: eo,
        sort_op: so,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PathInfo {
    pub parent: *mut sift_abi::HostRelOptInfo,
    pub params: *mut sift_abi::PgNode,
    pub tag: u64,
    pub parallel: u64,
    pub workers: i64,
    pub rows: f64,
    pub startup: f64,
    pub total: f64,
}
pub fn path_info(p0: *mut sift_abi::PgNode) -> PathInfo {
    let par = fd_ptr(p0, FD_PATH_PARENT);
    let pi = fd_ptr(p0, FD_PATH_PARAM_INFO);
    let pt = fd_get(p0, FD_PATH_PATHTYPE);
    let pa = fd_get(p0, FD_PATH_PARALLEL_AWARE);
    let pw = fd_get(p0, FD_PATH_PARALLEL_WORKERS);
    let rw = fd_get(p0, FD_PATH_ROWS);
    let sc = fd_get(p0, FD_PATH_STARTUP_COST);
    let tc = fd_get(p0, FD_PATH_TOTAL_COST);
    let fake_tag: u32 = pt as u32;
    let mapped = map_pb_tag((&raw const fake_tag).cast());
    PathInfo {
        parent: par.cast(),
        params: pi,
        tag: mapped,
        parallel: pa,
        workers: pw as i64,
        rows: f64::from_bits(rw),
        startup: f64::from_bits(sc),
        total: f64::from_bits(tc),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PathExtra {
    pub outer: *mut sift_abi::PgNode,
    pub inner: *mut sift_abi::PgNode,
}
pub fn path_extra(p0: *mut sift_abi::PgNode) -> PathExtra {
    let pt = node_tags(p0, false).3;
    let outer = u2p(match pt {
        22 => fd_get(p0, FD_PROJECTIONPATH_SUBPATH),
        20 => fd_get(p0, FD_GATHERPATH_SUBPATH),
        21 => fd_get(p0, FD_GATHERMERGEPATH_SUBPATH),
        36 => fd_get(p0, FD_LIMITPATH_SUBPATH),
        8 => fd_get(p0, FD_SUBQUERYSCANPATH_SUBPATH),
        24 => fd_get(p0, FD_SORTPATH_SUBPATH),
        25 => fd_get(p0, FD_INCREMENTALSORTPATH_SPATH_SUBPATH),
        18 => fd_get(p0, FD_MEMOIZEPATH_SUBPATH),
        28 => fd_get(p0, FD_AGGPATH_SUBPATH),
        19 => fd_get(p0, FD_UNIQUEPATH_SUBPATH),
        17 => fd_get(p0, FD_MATERIALPATH_SUBPATH),
        3 => fd_get(p0, FD_BITMAPHEAPPATH_BITMAPQUAL),
        2 => fd_get(p0, FD_INDEXPATH_INDEXINFO),
        10 => fd_get(p0, FD_CUSTOMPATH_CUSTOM_PATHS),
        11..=13 => fd_get(p0, FD_JOINPATH_OUTERJOINPATH),
        _ => 0,
    });
    let inner = if pt == 2 {
        fd_ptr(p0, FD_INDEXPATH_INDEXCLAUSES)
    } else if (11..=13).contains(&pt) {
        fd_ptr(p0, FD_JOINPATH_INNERJOINPATH)
    } else {
        ptr::null_mut::<c_void>().cast()
    };
    PathExtra { outer, inner }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PlanInfo {
    pub left: *mut sift_abi::PgNode,
    pub right: *mut sift_abi::PgNode,
    pub targets: *mut PgList,
    pub qual: *mut sift_abi::PgNode,
    pub init_plan: *mut sift_abi::PgNode,
    pub ext_param: *mut sift_abi::PgNode,
    pub parallel: u64,
    pub rows: f64,
    pub total: f64,
}
pub fn plan_info(p0: *mut sift_abi::PgNode) -> PlanInfo {
    let lt = fd_ptr(p0, FD_PLAN_LEFTTREE);
    let rt = fd_ptr(p0, FD_PLAN_RIGHTTREE);
    let tl = fd_ptr(p0, FD_PLAN_TARGETLIST);
    let q = fd_ptr(p0, FD_PLAN_QUAL);
    let ip = fd_ptr(p0, FD_PLAN_INITPLAN);
    let ep = fd_ptr(p0, FD_PLAN_EXTPARAM);
    let pa = fd_get(p0, FD_PLAN_PARALLEL_AWARE);
    let pr = fd_get(p0, FD_PLAN_PLAN_ROWS);
    let tc = fd_get(p0, FD_PLAN_TOTAL_COST);
    PlanInfo {
        left: lt,
        right: rt,
        targets: tl.cast(),
        qual: q,
        init_plan: ip,
        ext_param: ep,
        parallel: pa,
        rows: f64::from_bits(pr),
        total: f64::from_bits(tc),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PlanExtra {
    pub children: *mut sift_abi::PgNode,
    pub join_qual: *mut sift_abi::PgNode,
    pub index_or_join: u64,
    pub relid: u64,
    pub cte_plan_id: i64,
}
pub fn plan_extra(p0: *mut sift_abi::PgNode) -> PlanExtra {
    let pt = node_tags(p0, false).2;
    match pt {
        18 | 19 => {
            let iq = fd_get(
                p0,
                if pt == 18 {
                    FD_INDEXSCAN_INDEXQUAL
                } else {
                    FD_INDEXONLYSCAN_INDEXQUAL
                },
            ) as usize as *mut sift_abi::PgNode;
            let id = fd_get(
                p0,
                if pt == 18 {
                    FD_INDEXSCAN_INDEXID
                } else {
                    FD_INDEXONLYSCAN_INDEXID
                },
            );
            let sr = fd_get(p0, FD_SCAN_SCANRELID);
            PlanExtra {
                children: iq,
                index_or_join: id,
                relid: sr,
                ..Default::default()
            }
        }
        1 | 2 => {
            let cl = fd_get(
                p0,
                if pt == 1 {
                    FD_HASHJOIN_HASHCLAUSES
                } else {
                    FD_MERGEJOIN_MERGECLAUSES
                },
            ) as usize as *mut sift_abi::PgNode;
            let jq = fd_ptr(p0, FD_JOIN_JOINQUAL);
            let jt = fd_get(p0, FD_JOIN_JOINTYPE);
            PlanExtra {
                children: cl,
                join_qual: jq,
                index_or_join: jt,
                ..Default::default()
            }
        }
        28 => PlanExtra {
            children: field_pointer(p0, FD_FUNCTIONSCAN_FUNCTIONS),
            index_or_join: 0,
            relid: fd_get(p0, FD_SCAN_SCANRELID),
            ..Default::default()
        },
        9 => PlanExtra {
            children: p0,
            cte_plan_id: fd_get(p0, FD_CTESCAN_CTEPLANID) as i64,
            ..Default::default()
        },
        33 => PlanExtra {
            children: p0,
            index_or_join: fd_get(p0, FD_BITMAPINDEXSCAN_INDEXID),
            ..Default::default()
        },
        25 => PlanExtra {
            children: p0,
            relid: fd_get(p0, FD_SCAN_SCANRELID),
            ..Default::default()
        },
        _ => PlanExtra {
            children: u2p(match pt {
                20 => fd_get(p0, FD_CUSTOMSCAN_CUSTOM_PLANS),
                7 => fd_get(p0, FD_SUBQUERYSCAN_SUBPLAN),
                21 => fd_get(p0, FD_APPEND_APPENDPLANS),
                22 => fd_get(p0, FD_MERGEAPPEND_MERGEPLANS),
                23 => fd_get(p0, FD_BITMAPAND_BITMAPPLANS),
                24 => fd_get(p0, FD_BITMAPOR_BITMAPPLANS),
                3 => fd_get(p0, FD_NL_NESTPARAMS),
                _ => 0,
            }),
            ..Default::default()
        },
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PstmtInfo {
    pub plan: *mut sift_abi::PgNode,
    pub subplans: *mut PgList,
    pub rtable: *mut PgList,
    pub command: u64,
}
pub fn pstmt_info(p0: *mut sift_abi::PgNode) -> PstmtInfo {
    let pt = fd_ptr(p0, FD_PLANNEDSTMT_PLANTREE);
    let sp = fd_ptr(p0, FD_PLANNEDSTMT_SUBPLANS);
    let rt = fd_ptr(p0, FD_PLANNEDSTMT_RTABLE);
    let ct = fd_get(p0, FD_PLANNEDSTMT_COMMANDTYPE);
    PstmtInfo {
        plan: pt,
        subplans: sp.cast(),
        rtable: rt.cast(),
        command: ct,
    }
}
