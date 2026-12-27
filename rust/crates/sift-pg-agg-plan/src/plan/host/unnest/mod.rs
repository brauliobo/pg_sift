#[cfg(feature = "host-pg")]
pub mod ops;
#[cfg(feature = "host-pg")]
pub mod plan_exec;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{fd_batch, fd_get, list_length, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::unnest::host::SiftUnPgNode;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_host::SiftError;
#[inline]
pub fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}
pub use crate::pg::p2u;
fn inspect_plan_or_state(n: *const c_void, hint: u32, plan_tag: u8, out: &mut SiftUnPgNode) {
    let field_ptr = |id| field_pointer(n, id);
    let plan_sk = match plan_tag {
        17 => 1,
        18 => 2,
        19 => 3,
        25 => 4,
        3 => 5,
        30 => 6,
        8 => 7,
        7 => 8,
        5 => 9,
        20 => 10,
        _ => 0,
    };
    let state_sk = match plan_tag {
        34 => 1,
        35 => 2,
        36 => 3,
        37 => 4,
        38 => 5,
        39 | 40 => 6,
        _ => 0,
    };
    if hint == 1 || plan_sk != 0 {
        read_fields!(
            n,
            cost = FD_PLAN_TOTAL_COST,
            tl = FD_PLAN_TARGETLIST,
            ql = FD_PLAN_QUAL
        );
        let a1 = match plan_sk {
            1..=4 | 8 => fd_get(n, FD_SCAN_SCANRELID) as i32,
            5 => fd_get(n, FD_JOIN_JOINTYPE) as i32,
            6 => fd_get(n, FD_LIMIT_LIMITOPTION) as i32,
            _ => 0,
        };
        let p2 = match plan_sk {
            2 => field_ptr(FD_INDEXSCAN_INDEXQUALORIG),
            3 => {
                let [rc, iq] = fd_batch(
                    n,
                    [FD_INDEXONLYSCAN_RECHECKQUAL, FD_INDEXONLYSCAN_INDEXQUAL],
                );
                u2p(if rc != 0 { rc } else { iq })
            }
            4 => field_ptr(FD_BITMAPHEAPSCAN_BITMAPQUALORIG),
            5 => field_ptr(FD_NL_NESTPARAMS),
            6 => field_ptr(FD_LIMIT_LIMITCOUNT),
            7 => field_ptr(FD_RESULT_RESCONSTANTQUAL),
            _ => ptr::null_mut(),
        };
        let p3 = match plan_sk {
            3 => field_ptr(FD_INDEXONLYSCAN_INDEXTLIST),
            5 => field_ptr(FD_JOIN_JOINQUAL),
            6 => field_ptr(FD_LIMIT_LIMITOFFSET),
            _ => ptr::null_mut(),
        };
        out.tag = 42;
        out.f64 = f64::from_bits(cost);
        pack!(out, i32s = [plan_sk, a1]);
        pack!(out, ptrs = [u2p(tl), u2p(ql), p2, p3]);
    } else if hint == 2 || state_sk != 0 {
        read_fields!(
            n,
            pl = FD_PLANSTATE_PLAN,
            lt = FD_PLANSTATE_LEFTTREE,
            rt = FD_PLANSTATE_RIGHTTREE
        );
        let p3 = match state_sk {
            1 => field_ptr(FD_SUBQUERYSCANSTATE_SUBPLAN),
            2 => {
                let cps = field_ptr(FD_CUSTOMSCANSTATE_CUSTOM_PS);
                if !cps.is_null() {
                    list_node(cps.cast(), 0).cast()
                } else {
                    ptr::null_mut()
                }
            }
            _ => ptr::null_mut(),
        };
        let p4 = match state_sk {
            3 | 4 | 6 => field_ptr(FD_SCANSTATE_SS_CURRENTRELATION),
            _ => ptr::null_mut(),
        };
        let p5 = if (3..=5).contains(&state_sk) {
            field_ptr(
                [
                    FD_INDEXSCANSTATE_ISS_RELATIONDESC,
                    FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC,
                    FD_BITMAPINDEXSCANSTATE_BISS_RELATIONDESC,
                ][(state_sk - 3) as usize],
            )
        } else {
            ptr::null_mut()
        };
        out.tag = 43;
        out.i32s[0] = state_sk;
        pack!(out, ptrs = [u2p(pl), u2p(lt), u2p(rt), p3, p4, p5]);
    } else {
        out.tag = 44;
    }
}
pub fn node_inspect_hint(n: *const c_void, hint: u32) -> Result<SiftUnPgNode, SiftError> {
    let mut out = SiftUnPgNode::default();
    if n.is_null() {
        return Ok(out);
    }
    let (_, ast_tag, plan_tag, _, _) = node_tags(n, false);
    if hint != 0 {
        inspect_plan_or_state(n, hint, plan_tag, &mut out);
        return Ok(out);
    }
    let nu = n as usize as u64;
    match ast_tag {
        6 => {
            out.tag = 1;
            out.i32s[0] = read::var_no(nu) as i32;
            out.i32s[1] = read::var_attno(nu) as i32;
            out.i32s[2] = read::var_levelsup(nu) as i32;
            out.i32s[3] = read::var_typmod(nu) as i32;
            out.u32s[0] = read::var_type(nu) as u32;
            out.u32s[1] = read::var_collid(nu) as u32;
            out.ptrs[0] = u2p(read::var_nulling(nu));
        }
        7 => {
            out.tag = 2;
            out.i32s[0] = read::const_typmod(nu) as i32;
            out.i32s[1] = read::const_len(nu) as i32;
            out.i32s[2] = read::const_isnull(nu) as i32;
            out.i32s[3] = read::const_byval(nu) as i32;
            out.u32s[0] = read::const_type(nu) as u32;
            out.u32s[1] = read::const_collid(nu) as u32;
            out.u64s[0] = read::const_value(nu);
        }
        8 => decode(n, &mut out, 3, PARAM_NODE),
        9 => {
            out.tag = 4;
            out.i32s[0] = fd_get(n, FD_OPEXPR_LOCATION) as i32;
            out.u32s[0] = read::op_no(nu) as u32;
            out.u32s[1] = read::op_funcid(nu) as u32;
            out.u32s[2] = read::op_resulttype(nu) as u32;
            out.u32s[3] = read::op_inputcollid(nu) as u32;
            out.ptrs[0] = u2p(read::op_args(nu));
        }
        10 => {
            out.tag = 5;
            out.i32s[0] = fd_get(n, FD_FUNCEXPR_FUNCFORMAT) as i32;
            out.i32s[1] = fd_get(n, FD_FUNCEXPR_FUNCVARIADIC) as i32;
            out.i32s[2] = fd_get(n, FD_FUNCEXPR_LOCATION) as i32;
            out.u32s[0] = read::func_id(nu) as u32;
            out.u32s[1] = read::func_resulttype(nu) as u32;
            out.u32s[2] = read::func_inputcollid(nu) as u32;
            out.ptrs[0] = u2p(read::func_args(nu));
        }
        12 => {
            out.tag = 6;
            out.i32s[0] = read::bool_op(nu) as i32;
            out.i32s[1] = fd_get(n, FD_BOOLEXPR_LOCATION) as i32;
            out.ptrs[0] = u2p(read::bool_args(nu));
        }
        11 => decode(n, &mut out, 7, NULLTEST_NODE),
        13 => decode(n, &mut out, 8, BOOLEANTEST_NODE),
        30 => decode(n, &mut out, 9, CASEEXPR_NODE),
        31 => {
            decode(
                n,
                &mut out,
                10,
                [Ptr(FD_CASEWHEN_EXPR), Ptr(FD_CASEWHEN_RESULT)],
            );
        }
        32 => out.tag = 11,
        14 => decode(n, &mut out, 12, SCALARARRAYOPEXPR_NODE),
        38 => decode(n, &mut out, 13, DISTINCTEXPR_NODE),
        16 => decode(n, &mut out, 14, RELABELTYPE_NODE),
        33 => decode(n, &mut out, 15, COERCEVIAIO_NODE),
        21 => decode(n, &mut out, 16, PLACEHOLDERVAR_NODE),
        15 => decode(n, &mut out, 17, SUBLINK_NODE),
        27 => decode(n, &mut out, 18, SUBPLAN_NODE),
        28 => out.tag = 19,
        17 => decode(n, &mut out, 20, AGGREF_NODE),
        29 => out.tag = 21,
        19 => {
            out.tag = 22;
            out.i32s[0] = read::tle_resno(nu) as i32;
            out.i32s[1] = read::tle_resjunk(nu) as i32;
            out.ptrs[0] = u2p(read::tle_expr(nu));
        }
        42 => decode(n, &mut out, 23, RESTRICTINFO_NODE),
        1 => {
            let [cmd, jt, rt, tl, hv, cte, pm, gc] = fd_batch(n, UNNEST_QUERY_TREE_FIELDS);
            let [ha, hw, hs, hf, hm, hsl, gs, lc] = fd_batch(n, UNNEST_QUERY_FLAGS_FIELDS);
            let [lo, dc, rm, so] = fd_batch(n, QUERY_LIMITS_FIELDS);
            let fl = (u32::from(ha != 0))
                | (u32::from(hw != 0) << 1)
                | (u32::from(hs != 0) << 2)
                | (u32::from(hf != 0) << 3)
                | (u32::from(hm != 0) << 4)
                | (u32::from(hsl != 0) << 5)
                | (u32::from(gc != 0) << 6)
                | (u32::from(gs != 0) << 7)
                | (u32::from(hv != 0) << 8)
                | (u32::from(lc != 0) << 9)
                | (u32::from(lo != 0) << 10)
                | (u32::from(dc != 0) << 11)
                | (u32::from(rm != 0) << 12)
                | (u32::from(so != 0) << 13)
                | (u32::from(cte != 0) << 14);
            out.tag = 24;
            out.i32s[0] = cmd as i32;
            out.u32s[0] = fl;
            out.ptrs[0..7].copy_from_slice(&[jt, rt, tl, hv, cte, pm, gc].map(u2p));
        }
        3 => {
            decode(
                n,
                &mut out,
                25,
                [Ptr(FD_FROMEXPR_FROMLIST), Ptr(FD_FROMEXPR_QUALS)],
            );
        }
        4 => decode(n, &mut out, 26, JOINEXPR_NODE),
        23 => {
            let [rk, rkd, fo, sb, inh, lat, ifc, pi] = fd_batch(n, UNNEST_RTE_FLAGS_FIELDS);
            let [rid, jt, fns, sq, ts, sqls, al, er] = fd_batch(n, RTE_CONTENT_FIELDS);
            out.tag = 27;
            out.i32s = [
                rk as i32,
                rkd as u8 as i32,
                fo as i32,
                sb as i32,
                inh as i32,
                lat as i32,
                ifc as i32,
                pi as i32,
            ];
            out.u32s[0..2].copy_from_slice(&[rid as u32, jt as u32]);
            out.ptrs[0..6].copy_from_slice(&[fns, sq, ts, sqls, al, er].map(u2p));
        }
        26 => decode(n, &mut out, 28, RANGETBLFUNCTION_NODE),
        2 => {
            out.tag = 29;
            out.i32s[0] = fd_get(n, FD_RANGETBLREF_RTINDEX) as i32;
        }
        20 => {
            out.tag = 30;
            out.i32s[0] = list_length(n.cast()) as i32;
        }
        43 => {
            out.tag = 31;
            out.cstr = inspect::string_value(n) as usize as *const c_char;
        }
        18 => {
            out.tag = 32;
            out.ptrs[0] = field_pointer(n, FD_COALESCEEXPR_ARGS);
        }
        44 => out.tag = 33,
        40 => {
            decode(
                n,
                &mut out,
                34,
                [Ptr(FD_ROWCOMPAREEXPR_LARGS), Ptr(FD_ROWCOMPAREEXPR_RARGS)],
            );
        }
        45 => {
            read_fields!(
                n,
                fe = FD_JSONEXPR_FORMATTED_EXPR,
                ps = FD_JSONEXPR_PATH_SPEC,
                pv = FD_JSONEXPR_PASSING_VALUES,
                oe = FD_JSONEXPR_ON_EMPTY,
                oer = FD_JSONEXPR_ON_ERROR
            );
            out.tag = 35;
            pack!(out, ptrs = [u2p(fe), u2p(ps), u2p(pv)]);
            out.ptrs[3] = if oe != 0 {
                field_pointer(u2p(oe), FD_JSONBEHAVIOR_EXPR)
            } else {
                ptr::null_mut()
            };
            out.ptrs[4] = if oer != 0 {
                field_pointer(u2p(oer), FD_JSONBEHAVIOR_EXPR)
            } else {
                ptr::null_mut()
            };
        }
        46 => {
            out.tag = 36;
            out.ptrs[0] = field_pointer(n, FD_ARRAYEXPR_ELEMENTS);
        }
        37 => out.tag = 37,
        47 => {
            let [jt, mr] = fd_batch(
                n,
                [
                    FD_SPECIALJOININFO_JOINTYPE,
                    FD_SPECIALJOININFO_MIN_RIGHTHAND,
                ],
            );
            out.tag = 38;
            out.i32s[0] = jt as i32;
            out.ptrs[0] = u2p(mr);
        }
        25 => {
            out.tag = 39;
            out.ptrs[0] = field_pointer(n, FD_COMMONTABLEEXPR_CTEQUERY);
        }
        48 => {
            out.tag = 40;
            out.i32s[0] = fd_get(n, FD_PLANNERPARAMITEM_PARAMID) as i32;
        }
        49 => {
            let [no, val] = fd_batch(n, [FD_NESTLOOPPARAM_PARAMNO, FD_NESTLOOPPARAM_PARAMVAL]);
            out.tag = 41;
            out.i32s[0] = no as i32;
            out.ptrs[0] = u2p(val);
        }
        _ => inspect_plan_or_state(n, 0, plan_tag, &mut out),
    }
    Ok(out)
}
enum NodeField {
    Int(u16),
    Oid(u16),
    Ptr(u16),
}
fn decode<const N: usize>(
    n: *const c_void,
    out: &mut SiftUnPgNode,
    tag: u16,
    fields: [NodeField; N],
) {
    const {
        assert!(N <= 8);
    }
    let ids = fields.each_ref().map(|field| match field {
        Int(id) | Oid(id) | Ptr(id) => *id,
    });
    out.tag = tag;
    let mut ints = out.i32s.iter_mut();
    let mut oids = out.u32s.iter_mut();
    let mut pointers = out.ptrs.iter_mut();
    for (field, value) in fields.into_iter().zip(fd_batch(n, ids)) {
        match field {
            Int(_) => *ints.next().unwrap() = value as i32,
            Oid(_) => *oids.next().unwrap() = value as u32,
            Ptr(_) => *pointers.next().unwrap() = u2p(value),
        }
    }
}
const UNNEST_QUERY_TREE_FIELDS: [u16; 8] = [
    FD_QUERY_COMMANDTYPE,
    FD_QUERY_JOINTREE,
    FD_QUERY_RTABLE,
    FD_QUERY_TARGETLIST,
    FD_QUERY_HAVINGQUAL,
    FD_QUERY_CTELIST,
    FD_QUERY_RTEPERMINFOS,
    FD_QUERY_GROUPCLAUSE,
];
const UNNEST_QUERY_FLAGS_FIELDS: [u16; 8] = [
    FD_QUERY_HASAGGS,
    FD_QUERY_HASWINDOWFUNCS,
    FD_QUERY_HASTARGETSRFS,
    FD_QUERY_HASFORUPDATE,
    FD_QUERY_HASMODIFYINGCTE,
    FD_QUERY_HASSUBLINKS,
    FD_QUERY_GROUPINGSETS,
    FD_QUERY_LIMITCOUNT,
];
const QUERY_LIMITS_FIELDS: [u16; 4] = [
    FD_QUERY_LIMITOFFSET,
    FD_QUERY_DISTINCTCLAUSE,
    FD_QUERY_ROWMARKS,
    FD_QUERY_SETOPERATIONS,
];
const UNNEST_RTE_FLAGS_FIELDS: [u16; 8] = [
    FD_RANGETBLENTRY_RTEKIND,
    FD_RANGETBLENTRY_RELKIND,
    FD_RANGETBLENTRY_FUNCORDINALITY,
    FD_RANGETBLENTRY_SECURITY_BARRIER,
    FD_RANGETBLENTRY_INH,
    FD_RANGETBLENTRY_LATERAL,
    FD_RANGETBLENTRY_INFROMCL,
    FD_RANGETBLENTRY_PERMINFOINDEX,
];
const RTE_CONTENT_FIELDS: [u16; 8] = [
    FD_RANGETBLENTRY_RELID,
    FD_RANGETBLENTRY_JOINTYPE,
    FD_RANGETBLENTRY_FUNCTIONS,
    FD_RANGETBLENTRY_SUBQUERY,
    FD_RANGETBLENTRY_TABLESAMPLE,
    FD_RANGETBLENTRY_SECURITYQUALS,
    FD_RANGETBLENTRY_ALIAS,
    FD_RANGETBLENTRY_EREF,
];
use NodeField::*;
const PARAM_NODE: [NodeField; 5] = [
    Int(FD_PARAM_PARAMKIND),
    Int(FD_PARAM_PARAMID),
    Int(FD_PARAM_PARAMTYPMOD),
    Oid(FD_PARAM_PARAMTYPE),
    Oid(FD_PARAM_PARAMCOLLID),
];
const NULLTEST_NODE: [NodeField; 4] = [
    Int(FD_NULLTEST_NULLTESTTYPE),
    Int(FD_NULLTEST_ARGISROW),
    Int(FD_NULLTEST_LOCATION),
    Ptr(FD_NULLTEST_ARG),
];
const BOOLEANTEST_NODE: [NodeField; 3] = [
    Int(FD_BOOLEANTEST_BOOLTESTTYPE),
    Int(FD_BOOLEANTEST_LOCATION),
    Ptr(FD_BOOLEANTEST_ARG),
];
const CASEEXPR_NODE: [NodeField; 6] = [
    Int(FD_CASEEXPR_LOCATION),
    Oid(FD_CASEEXPR_CASETYPE),
    Oid(FD_CASEEXPR_CASECOLLID),
    Ptr(FD_CASEEXPR_ARG),
    Ptr(FD_CASEEXPR_ARGS),
    Ptr(FD_CASEEXPR_DEFRESULT),
];
const SCALARARRAYOPEXPR_NODE: [NodeField; 6] = [
    Int(FD_SCALARARRAYOPEXPR_USEOR),
    Int(FD_SCALARARRAYOPEXPR_LOCATION),
    Oid(FD_SCALARARRAYOPEXPR_OPNO),
    Oid(FD_SCALARARRAYOPEXPR_OPFUNCID),
    Oid(FD_SCALARARRAYOPEXPR_INPUTCOLLID),
    Ptr(FD_SCALARARRAYOPEXPR_ARGS),
];
const DISTINCTEXPR_NODE: [NodeField; 4] = [
    Oid(FD_DISTINCTEXPR_OPNO),
    Oid(FD_DISTINCTEXPR_OPFUNCID),
    Oid(FD_DISTINCTEXPR_INPUTCOLLID),
    Ptr(FD_DISTINCTEXPR_ARGS),
];
const RELABELTYPE_NODE: [NodeField; 4] = [
    Int(FD_RELABELTYPE_RESULTTYPMOD),
    Oid(FD_RELABELTYPE_RESULTTYPE),
    Oid(FD_RELABELTYPE_RESULTCOLLID),
    Ptr(FD_RELABELTYPE_ARG),
];
const COERCEVIAIO_NODE: [NodeField; 3] = [
    Oid(FD_COERCEVIAIO_RESULTTYPE),
    Oid(FD_COERCEVIAIO_RESULTCOLLID),
    Ptr(FD_COERCEVIAIO_ARG),
];
const PLACEHOLDERVAR_NODE: [NodeField; 4] = [
    Int(FD_PLACEHOLDERVAR_PHLEVELSUP),
    Int(FD_PLACEHOLDERVAR_PHID),
    Ptr(FD_PLACEHOLDERVAR_PHEXPR),
    Ptr(FD_PLACEHOLDERVAR_PHNULLINGRELS),
];
const SUBLINK_NODE: [NodeField; 4] = [
    Int(FD_SUBLINK_SUBLINKTYPE),
    Int(FD_SUBLINK_LOCATION),
    Ptr(FD_SUBLINK_TESTEXPR),
    Ptr(FD_SUBLINK_SUBSELECT),
];
const SUBPLAN_NODE: [NodeField; 8] = [
    Int(FD_SUBPLAN_SUBLINKTYPE),
    Int(FD_SUBPLAN_USEHASHTABLE),
    Int(FD_SUBPLAN_PLAN_ID),
    Ptr(FD_SUBPLAN_TESTEXPR),
    Ptr(FD_SUBPLAN_PARPARAM),
    Ptr(FD_SUBPLAN_ARGS),
    Ptr(FD_SUBPLAN_SETPARAM),
    Ptr(FD_SUBPLAN_PARAMIDS),
];
const AGGREF_NODE: [NodeField; 6] = [
    Oid(FD_AGGREF_AGGFNOID),
    Oid(FD_AGGREF_AGGTYPE),
    Ptr(FD_AGGREF_ARGS),
    Ptr(FD_AGGREF_AGGFILTER),
    Ptr(FD_AGGREF_AGGORDER),
    Ptr(FD_AGGREF_AGGDISTINCT),
];
const RESTRICTINFO_NODE: [NodeField; 6] = [
    Int(FD_RESTRICTINFO_PSEUDOCONSTANT),
    Int(FD_RESTRICTINFO_IS_PUSHED_DOWN),
    Int(FD_RESTRICTINFO_IS_CLONE),
    Ptr(FD_RESTRICTINFO_CLAUSE),
    Ptr(FD_RESTRICTINFO_OUTER_RELIDS),
    Ptr(FD_RESTRICTINFO_REQUIRED_RELIDS),
];
const JOINEXPR_NODE: [NodeField; 5] = [
    Int(FD_JOINEXPR_JOINTYPE),
    Int(FD_JOINEXPR_RTINDEX),
    Ptr(FD_JOINEXPR_LARG),
    Ptr(FD_JOINEXPR_RARG),
    Ptr(FD_JOINEXPR_QUALS),
];
const RANGETBLFUNCTION_NODE: [NodeField; 5] = [
    Int(FD_RANGETBLFUNCTION_FUNCCOLCOUNT),
    Ptr(FD_RANGETBLFUNCTION_FUNCEXPR),
    Ptr(FD_RANGETBLFUNCTION_FUNCCOLNAMES),
    Ptr(FD_RANGETBLFUNCTION_FUNCCOLTYPES),
    Ptr(FD_RANGETBLFUNCTION_FUNCCOLTYPMODS),
];
