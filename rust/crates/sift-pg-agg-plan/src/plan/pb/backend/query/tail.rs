#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::read_fields;

#[derive(Clone, Copy, Debug, Default)]
pub struct OpFuncInfo {
    pub args: *mut c_void,
    pub op_or_result_type: u64,
    pub function: u64,
    pub collation: u64,
    pub use_or: u64,
}
pub fn op_func_info(p0: *mut c_void) -> OpFuncInfo {
    let t = node_tags(p0, false).1;
    if t == 9 {
        read_fields!(
            p0,
            args = FD_OPEXPR_ARGS,
            on = FD_OPEXPR_OPNO,
            fnid = FD_OPEXPR_OPFUNCID,
            coll = FD_OPEXPR_INPUTCOLLID
        );
        OpFuncInfo {
            args: u2p(args),
            op_or_result_type: on,
            function: fnid,
            collation: coll,
            ..Default::default()
        }
    } else if t == 10 {
        read_fields!(
            p0,
            args = FD_FUNCEXPR_ARGS,
            rt = FD_FUNCEXPR_FUNCRESULTTYPE,
            fid = FD_FUNCEXPR_FUNCID
        );
        OpFuncInfo {
            args: u2p(args),
            op_or_result_type: rt,
            function: fid,
            ..Default::default()
        }
    } else {
        read_fields!(
            p0,
            args = FD_SCALARARRAYOPEXPR_ARGS,
            on = FD_SCALARARRAYOPEXPR_OPNO,
            fnid = FD_SCALARARRAYOPEXPR_OPFUNCID,
            coll = FD_SCALARARRAYOPEXPR_INPUTCOLLID,
            uo = FD_SCALARARRAYOPEXPR_USEOR
        );
        OpFuncInfo {
            args: u2p(args),
            op_or_result_type: on,
            function: fnid,
            collation: coll,
            use_or: uo,
        }
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct AggrefInfo {
    pub args: *mut c_void,
    pub order: *mut c_void,
    pub distinct: *mut c_void,
    pub filter: *mut c_void,
    pub arg_types: *mut c_void,
    pub direct_args: *mut c_void,
    pub function: u64,
    pub kind: u64,
    pub levelsup: u64,
    pub typid: u64,
    pub flags: u64,
    pub location: i64,
}
pub fn aggref_info(p0: *mut c_void) -> AggrefInfo {
    let [args, ao, ad, af, aat, ada, fnid, ak] = fd_batch(p0, AGG_INPUTS_FIELDS);
    let [al, at, ast, av, ap_, loc] = fd_batch(p0, BRIDGE_AGG_PROPERTIES_FIELDS);
    AggrefInfo {
        args: u2p(args),
        order: u2p(ao),
        distinct: u2p(ad),
        filter: u2p(af),
        arg_types: u2p(aat),
        direct_args: u2p(ada),
        function: fnid,
        kind: ak & 0xFF,
        levelsup: al,
        typid: at,
        flags: ast | (av << 1) | (ap_ << 2),
        location: loc as i64,
    }
}
pub fn aggref_set_loc(p0: *mut c_void, i0: i64) {
    fd_set(p0, FD_AGGREF_LOCATION, i0 as u64);
}
#[derive(Clone, Copy, Debug, Default)]
pub struct SubscrInfo {
    pub expr: *mut c_void,
    pub assignment: *mut c_void,
    pub upper: *mut c_void,
    pub lower: *mut c_void,
}
pub fn subscr_info(p0: *mut c_void) -> SubscrInfo {
    read_fields!(
        p0,
        re = FD_SUBSCRIPTINGREF_REFEXPR,
        ra = FD_SUBSCRIPTINGREF_REFASSGNEXPR,
        ru = FD_SUBSCRIPTINGREF_REFUPPERINDEXPR,
        rl = FD_SUBSCRIPTINGREF_REFLOWERINDEXPR
    );
    SubscrInfo {
        expr: u2p(re),
        assignment: u2p(ra),
        upper: u2p(ru),
        lower: u2p(rl),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct TleInfo {
    pub expr: *mut c_void,
    pub sort_ref: u64,
    pub junk: u64,
    pub resno: i64,
}
pub fn tle_info(p0: *mut c_void) -> TleInfo {
    read_fields!(
        p0,
        ex = FD_TARGETENTRY_EXPR,
        sgr = FD_TARGETENTRY_RESSORTGROUPREF,
        rj = FD_TARGETENTRY_RESJUNK,
        rno = FD_TARGETENTRY_RESNO
    );
    TleInfo {
        expr: u2p(ex),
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
pub fn sgc_info(p0: *mut c_void) -> SgcInfo {
    read_fields!(
        p0,
        sgr = FD_SORTGROUPCLAUSE_TLESORTGROUPREF,
        eo = FD_SORTGROUPCLAUSE_EQOP,
        so = FD_SORTGROUPCLAUSE_SORTOP
    );
    SgcInfo {
        sort_ref: sgr,
        eq_op: eo,
        sort_op: so,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PathInfo {
    pub parent: *mut sift_abi::HostRelOptInfo,
    pub params: *mut c_void,
    pub tag: u64,
    pub parallel: u64,
    pub workers: i64,
    pub rows: f64,
    pub startup: f64,
    pub total: f64,
}
pub fn path_info(p0: *mut c_void) -> PathInfo {
    read_fields!(
        p0,
        par = FD_PATH_PARENT,
        pi = FD_PATH_PARAM_INFO,
        pt = FD_PATH_PATHTYPE,
        pa = FD_PATH_PARALLEL_AWARE,
        pw = FD_PATH_PARALLEL_WORKERS,
        rw = FD_PATH_ROWS,
        sc = FD_PATH_STARTUP_COST,
        tc = FD_PATH_TOTAL_COST
    );
    // Note: `pt` is a NodeTag enum value; decode via node_tags on a dummy Node { type: pt }? No — map_pb_tag on stack NodeTag!
    let fake_tag: u32 = pt as u32;
    let mapped = map_pb_tag((&raw const fake_tag).cast());
    PathInfo {
        parent: u2p(par).cast(),
        params: u2p(pi),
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
    pub outer: *mut c_void,
    pub inner: *mut c_void,
}
pub fn path_extra(p0: *mut c_void) -> PathExtra {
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
    let inner = u2p(if pt == 2 {
        fd_get(p0, FD_INDEXPATH_INDEXCLAUSES)
    } else if (11..=13).contains(&pt) {
        fd_get(p0, FD_JOINPATH_INNERJOINPATH)
    } else {
        0
    });
    PathExtra { outer, inner }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PlanInfo {
    pub left: *mut c_void,
    pub right: *mut c_void,
    pub targets: *mut sift_abi::PgList,
    pub qual: *mut c_void,
    pub init_plan: *mut c_void,
    pub ext_param: *mut c_void,
    pub parallel: u64,
    pub rows: f64,
    pub total: f64,
}
pub fn plan_info(p0: *mut c_void) -> PlanInfo {
    read_fields!(
        p0,
        lt = FD_PLAN_LEFTTREE,
        rt = FD_PLAN_RIGHTTREE,
        tl = FD_PLAN_TARGETLIST,
        q = FD_PLAN_QUAL,
        ip = FD_PLAN_INITPLAN,
        ep = FD_PLAN_EXTPARAM,
        pa = FD_PLAN_PARALLEL_AWARE,
        pr = FD_PLAN_PLAN_ROWS
    );
    let tc = fd_get(p0, FD_PLAN_TOTAL_COST);
    PlanInfo {
        left: u2p(lt),
        right: u2p(rt),
        targets: u2p(tl).cast(),
        qual: u2p(q),
        init_plan: u2p(ip),
        ext_param: u2p(ep),
        parallel: pa,
        rows: f64::from_bits(pr),
        total: f64::from_bits(tc),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PlanExtra {
    pub children: *mut c_void,
    pub join_qual: *mut c_void,
    pub index_or_join: u64,
    pub relid: u64,
    pub cte_plan_id: i64,
}
pub fn plan_extra(p0: *mut c_void) -> PlanExtra {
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
            );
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
                children: u2p(iq),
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
            );
            let [jq, jt] = fd_batch(p0, [FD_JOIN_JOINQUAL, FD_JOIN_JOINTYPE]);
            PlanExtra {
                children: u2p(cl),
                join_qual: u2p(jq),
                index_or_join: jt,
                ..Default::default()
            }
        }
        28 => PlanExtra {
            children: u2p(fd_get(p0, FD_FUNCTIONSCAN_FUNCTIONS)),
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
                3 => fd_get(p0, FD_NESTLOOP_NESTPARAMS),
                _ => 0,
            }),
            ..Default::default()
        },
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PstmtInfo {
    pub plan: *mut c_void,
    pub subplans: *mut sift_abi::PgList,
    pub rtable: *mut sift_abi::PgList,
    pub command: u64,
}
pub fn pstmt_info(p0: *mut c_void) -> PstmtInfo {
    let [pt, sp, rt, ct] = fd_batch(p0, PLANNED_STMT_FIELDS);
    PstmtInfo {
        plan: u2p(pt),
        subplans: u2p(sp).cast(),
        rtable: u2p(rt).cast(),
        command: ct,
    }
}

const AGG_INPUTS_FIELDS: [u16; 8] = [
    FD_AGGREF_ARGS,
    FD_AGGREF_AGGORDER,
    FD_AGGREF_AGGDISTINCT,
    FD_AGGREF_AGGFILTER,
    FD_AGGREF_AGGARGTYPES,
    FD_AGGREF_AGGDIRECTARGS,
    FD_AGGREF_AGGFNOID,
    FD_AGGREF_AGGKIND,
];
const BRIDGE_AGG_PROPERTIES_FIELDS: [u16; 6] = [
    FD_AGGREF_AGGLEVELSUP,
    FD_AGGREF_AGGTYPE,
    FD_AGGREF_AGGSTAR,
    FD_AGGREF_AGGVARIADIC,
    FD_AGGREF_AGGPRESORTED,
    FD_AGGREF_LOCATION,
];
const PLANNED_STMT_FIELDS: [u16; 4] = [
    FD_PLANNEDSTMT_PLANTREE,
    FD_PLANNEDSTMT_SUBPLANS,
    FD_PLANNEDSTMT_RTABLE,
    FD_PLANNEDSTMT_COMMANDTYPE,
];
