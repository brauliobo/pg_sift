#[cfg(feature = "host-pg")]
pub mod fuse;
#[cfg(feature = "host-pg")]
pub mod join_inputs;
use super::{bridge, p2u, pb_cb, u2p};
use crate::abi::consts::{PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_DIM};
use crate::hooks::{
    sift_agg_join_is_sip_path, sift_agg_join_need_block, sift_agg_join_own_paths,
    sift_agg_join_path_raises, sift_agg_join_scan_path, sift_agg_join_subquery_blocking,
    sift_agg_join_whole_input, sift_agg_join_whole_input_block, sift_agg_pair_expr,
    sift_agg_rels_have_index, sift_store_ops_for_oid, zone_is_utc,
};
use crate::ile::call_raises;
use crate::ile::call_raises_ops::{btree_pair_user_proc_impl, type_user_compared_impl};
use crate::ile::host_spec;
use crate::ile::safety::{agg_planned_rinfos_may_raise, agg_rinfos_may_raise};
use crate::ile::safety_pred;
use crate::plan::abi::unnest::CSiftAggCol;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_get, fd_set, fd_set_batch, list_length, list_ptr, node_tags, pull_vars,
    read,
};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{host_op, new_node};
use crate::plan::host::{inspect, invoke, pg};
use crate::plan::node::datum;
use crate::plan::pb::exports::join::sift_agg_resolve_tz;
use crate::plan::qual::filter::sift_agg_index_qual;
use crate::plan::rewrites::plan::sift_agg_scan_paths;
use crate::plan::unnest::exists::plan::sift_agg_unnest_test_qual;
use crate::plan::unnest::path::{sift_agg_unnest_path_doc, sift_agg_unnest_path_members};
use core::ffi::c_void;
use core::ptr;
use sift_agg_vexpr::pipe::PIPE_SERIES_DIM;
use sift_host::SiftError;
pub fn make_null_test(
    arg: *mut sift_abi::PgNode,
    ntt: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let nt = new_node(
        9,
        [
            (FD_NULLTEST_ARG, (arg) as usize as u64),
            (FD_NULLTEST_NULLTESTTYPE, ntt),
            (FD_NULLTEST_LOCATION, (-1i64) as u64),
        ],
    )?;
    Ok(nt)
}
pub fn member_flags(
    p: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    rs: *mut *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe { *rs = ptr::null_mut() };
    if fd_get(p, FD_AGGPLAN_TESTS) == 0 {
        return Ok(ptr::null_mut());
    }
    let ms = invoke::ptr_ptr_ptr(
        sift_agg_unnest_path_members as *mut sift_abi::PgNode,
        c,
        rs.cast(),
    )?;
    let mut fl = ptr::null_mut();
    for i in 0..list_length(ms.cast()) as i64 {
        let q = invoke::ptr_ptr_ptr(
            sift_agg_unnest_test_qual as *mut sift_abi::PgNode,
            p,
            list_ptr(ms.cast(), i).cast(),
        )?;
        if q.is_null() {
            return Ok(ptr::null_mut());
        }
        fl = pg::append(fl, q)?;
    }
    Ok(fl)
}
pub fn rel_opf(rel: *mut sift_abi::PgNode, tb: bool, att: i64, ty: u64) -> Result<u64, SiftError> {
    if !tb {
        let mut r2 = crate::plan::host::operations::ApStarExec::default();
        host_op!(r2, star_exec, u = [2], p = [rel], i = [2])?;
        return Ok(arr_rw(r2.output.cast(), 4, (att - 1) as u64, false, 0));
    }
    let relation_info = inspect::relation_info(rel);
    let rid = relation_info.oid;
    let ops = invoke::ptr_u32_bool(sift_store_ops_for_oid as *mut sift_abi::PgNode, rid, 1)?;
    if !ops.is_null() {
        let sfn = field_pointer(ops, FD_SIFTSTOREOPS_SCHEMA);
        let mut sch = [0u64; 32];
        if !sfn.is_null() && invoke::bool_u32_bool_ptr(sfn, rid, 1, sch.as_mut_ptr().cast())? != 0 {
            let base = sch.as_ptr().cast();
            let natts = fd_get(base, FD_SIFTSTORESCHEMA_NATTS);
            let opfs = fd_ptr(base, FD_SIFTSTORESCHEMA_ATT_OPFAMILY);
            if !opfs.is_null() && att <= natts as i64 {
                let opf = arr_rw(opfs, 4, att as u64, false, 0);
                if opf != 0 {
                    return Ok(opf);
                }
            }
        }
    }
    let tc = pg::type_cache(ty, 0x200)?;
    Ok(tc.btree_family)
}
#[derive(Default)]
pub(crate) struct NativeType {
    pub(crate) supported: u64,
    pub(crate) type_id: u64,
}
impl NativeType {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let ti = pg::type_len(a.type_id as u32)?;
        a.supported = u64::from(datum::type_native(a.type_id as u32)? || ti > 0);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct StarKeys {
    pub(crate) count: i64,
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) index: *mut sift_abi::PgNode,
    pub(crate) keys: *mut sift_abi::PgNode,
    pub(crate) node: *mut sift_abi::PgNode,
    pub(crate) mode: u64,
}
impl StarKeys {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        a.root = bridge::tail::star_keys(a.root, a.index, a.keys, a.node, a.mode, a.count)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct SeriesPlan {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) function: *mut sift_abi::PgNode,
    pub(crate) accepted: u64,
    pub(crate) left: u64,
}
impl SeriesPlan {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [p, sr, fn_] = [a.plan, a.relation, a.function];
        let args = fd_ptr(fn_, FD_FUNCEXPR_ARGS);
        let rt = fd_get(fn_, FD_FUNCEXPR_FUNCRESULTTYPE);
        let sc = if list_length(args.cast()) == 3 {
            list_node(args.cast(), 2)
        } else {
            ptr::null_mut()
        };
        let mut xs = field_pointer(p, FD_AGGPLAN_XSEED);
        if xs.is_null() {
            xs = host_spec::ext_new_impl()?.cast();
            fd_set_ptr(p, FD_AGGPLAN_XSEED, xs);
        }
        let step: i64 = if sc.is_null() {
            1
        } else if node_tags(sc.cast(), false).1 == 7 && read::const_isnull(sc) == 0 {
            let ct = fd_get(sc.cast(), FD_CONST_CONSTTYPE);
            let cv = fd_get(sc.cast(), FD_CONST_CONSTVALUE);
            if ct == 23 {
                cv as i32 as i64
            } else {
                cv as i64
            }
        } else {
            0
        };
        fd_set(xs, FD_SIFTAGGEXT_SERIES_TYPE, rt);
        fd_set(xs, FD_SIFTAGGEXT_SERIES_LEFT, u64::from(a.left != 0));
        fd_set(xs, FD_SIFTAGGEXT_SERIES_STEP, step as u64);
        fd_set_ptr(p, FD_AGGPLAN_SERIES_REL, sr);
        if step == 0 {
            a.accepted = 0;
            return Ok(());
        }
        let root = fd_ptr(p, FD_AGGPLAN_ROOT).cast::<sift_abi::HostPlannerInfo>();
        let rcol = fd_addr(xs, FD_SIFTAGGEXT_RCOL);
        for sd in 0..2 {
            let bd = list_node(args.cast(), sd).cast();
            let e = invoke::ptr_ptr_ptr(sift_agg_pair_expr as *mut sift_abi::PgNode, p, bd)?;
            if e.is_null() {
                a.accepted = 0;
                return Ok(());
            }
            let vs = pull_vars(e, PVC_RECURSE_PLACEHOLDERS)?;
            for j in 0..list_length(vs.cast()) as i64 {
                let v = list_node(vs.cast(), j);
                let att = read::var_attno(v) as i64;
                let col_ptr = rcol.wrapping_byte_offset((att as isize - 1) * 44);
                let ty = fd_get(col_ptr, FD_SIFTAGGCOL_TYPID);
                if crate::plan::host::inlines::sift_agg_class(ty) == 0 {
                    a.accepted = 0;
                    return Ok(());
                }
            }
            let kx = pg::append(field_pointer(xs, FD_SIFTAGGEXT_KEXPR), e)?;
            fd_set_ptr(xs, FD_SIFTAGGEXT_KEXPR, kx);
            let rz = if !root.is_null() {
                u64::from(safety_pred::planned_expr_may_raise_impl(root, bd)?)
            } else {
                u64::from(safety_pred::node_may_raise_impl(e)?)
            };
            if rz != 0 {
                fd_set(p, FD_AGGPLAN_KEXPR_RAISES, 1);
            }
            let n = list_length(kx.cast());
            fd_set(
                xs,
                if sd == 0 {
                    FD_SIFTAGGEXT_SERIES_LO
                } else {
                    FD_SIFTAGGEXT_SERIES_HI
                },
                n,
            );
        }
        a.accepted = 1;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct SeriesColumn {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) variable: *mut sift_abi::PgNode,
    pub(crate) output: *mut sift_abi::PgNode,
    pub(crate) found: u64,
}
impl SeriesColumn {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [p, v] = [a.plan, a.variable];
        let srel = field_pointer(p, FD_AGGPLAN_SERIES_REL);
        let ok = !srel.is_null()
            && read::var_no(v) == read::relopt_relid(srel)
            && read::var_levelsup(v) == 0
            && read::var_attno(v) == 1;
        a.found = u64::from(ok);
        if ok {
            let col = CSiftAggCol {
                typid: read::var_type(v) as u32,
                src: SAGG_SRC_DIM,
                dim: PIPE_SERIES_DIM as i32,
                ..CSiftAggCol::default()
            };
            unsafe { a.output.cast::<CSiftAggCol>().write(col) };
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct JoinInputs {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) other: *mut sift_abi::HostRelOptInfo,
    pub(crate) extra: *mut sift_abi::PgNode,
    pub(crate) flags: u64,
}
impl JoinInputs {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [rt, ot, ex] = [a.root, a.other.cast(), a.extra];
        let ctp = field_pointer(ot, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH);
        let sj = field_pointer(ex, FD_JOINPATHEXTRADATA_SJINFO);
        let sre = fd_ptr(sj, FD_SPECIALJOININFO_SEMI_RHS_EXPRS);
        let sop = fd_ptr(sj, FD_SPECIALJOININFO_SEMI_OPERATORS);
        let sr = fd_ptr(sj, FD_SPECIALJOININFO_SYN_RIGHTHAND);
        let relids = crate::plan::host::client::bitmap(sr.cast());
        let is_sing = relids.membership() == 1;
        let rid = i64::from(relids.next(-1));
        let sras = fd_get(rt, FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE);
        let srels = fd_ptr(rt, FD_PLANNERINFO_SIMPLE_REL_ARRAY);
        let srel = if is_sing && rid >= 0 && rid < sras as i64 {
            u2p(arr_rw(srels, 8, rid as u64, false, 0))
        } else {
            ptr::null_mut()
        };
        if ctp.is_null()
            || !fd_ptr(ctp, FD_PATH_PARAM_INFO).is_null()
            || sre.is_null()
            || srel.is_null()
        {
            a.flags = 0;
            return Ok(());
        }
        let fno = u64::from(sift_abi::pg::FIRST_NORMAL_OID);
        let n = list_length(sop.cast()).min(list_length(sre.cast())) as i64;
        for i in 0..n {
            let on = crate::plan::host::client::list_oid(sop.cast(), i);
            let e = list_node(sre.cast(), i).cast();
            let et = pg::expression_info(e)?;
            let hc = pg::hash_operators(on)?;
            let eq = hc.rhs;
            let tc = pg::type_cache(et.ty, 1)?;
            let det = if et.collation != 0 {
                let da = pg::deterministic(et.collation as u32)?;
                da != 0
            } else {
                true
            };
            if on >= fno || hc.compatible == 0 || eq >= fno || eq != tc.eq || !det {
                a.flags = 0;
                return Ok(());
            }
        }
        a.flags = 1;
        a.root = srel;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct SemiJoin {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) join: *mut sift_abi::PgNode,
    pub(crate) other: *mut sift_abi::PgNode,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) extra: *mut sift_abi::PgNode,
    pub(crate) join_type: u64,
}
impl SemiJoin {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [rt, jr, ot, rl, ex] = [a.root, a.join, a.other, a.relation, a.extra];
        let rlist = fd_ptr(ex, FD_JOINPATHEXTRADATA_RESTRICTLIST);
        let sj = fd_ptr(ex, FD_JOINPATHEXTRADATA_SJINFO);
        let sre = field_pointer(sj, FD_SPECIALJOININFO_SEMI_RHS_EXPRS);
        let rtex = field_pointer(
            field_pointer(rl, FD_RELOPTINFO_RELTARGET),
            FD_PATHTARGET_EXPRS,
        );
        for i in 0..list_length(rtex.cast()) as i64 {
            if pg::list_member(sre, list_node(rtex.cast(), i).cast())? == 0 {
                return Ok(());
            }
        }
        let rids = field_pointer(rl, FD_RELOPTINFO_RELIDS);
        if invoke::bool_ptr_ptr(sift_agg_rels_have_index as *mut sift_abi::PgNode, rt, rids)? == 0 {
            return Ok(());
        }
        let ks = pg::make_or_copy(26, ptr::null_mut())?;
        let et = pg::empty_target()?;
        let krt = et;
        for i in 0..list_length(sre.cast()) as i64 {
            pg::add_column(krt, list_node(sre.cast(), i).cast(), 0)?;
        }
        pg::cost_target(rt, krt)?;
        fd_set(ks, FD_RELOPTINFO_RELOPTKIND, 4);
        fd_set_ptr(ks, FD_RELOPTINFO_RELIDS, pg::bms_copy(rids)?);
        fd_set_ptr(ks, FD_RELOPTINFO_RELTARGET, krt);
        let sb = pg::make_or_copy(35, rt)?;
        let q = pg::make_or_copy(1, read::planner_parse(rt).cast())?;
        for fields in [
            [
                FD_QUERY_GROUPCLAUSE,
                FD_QUERY_GROUPINGSETS,
                FD_QUERY_SORTCLAUSE,
                FD_QUERY_DISTINCTCLAUSE,
            ],
            [
                FD_QUERY_WINDOWCLAUSE,
                FD_QUERY_LIMITCOUNT,
                FD_QUERY_LIMITOFFSET,
                FD_QUERY_HAVINGQUAL,
            ],
            [
                FD_QUERY_HASAGGS,
                FD_QUERY_HASWINDOWFUNCS,
                FD_QUERY_HASDISTINCTON,
                FD_QUERY_HASTARGETSRFS,
            ],
        ] {
            fd_set_batch(q, fields.map(|field| (field, 0)));
        }
        fd_set_ptr(sb, FD_PLANNERINFO_PARSE, q);
        fd_set_ptr(
            sb,
            FD_PLANNERINFO_PROCESSED_GROUPCLAUSE,
            ptr::null_mut::<c_void>(),
        );
        fd_set(sb, FD_PLANNERINFO_PROCESSED_DISTINCTCLAUSE, 0);
        invoke::void_ptr_ptr_ptr_ptr_ptr(
            sift_agg_scan_paths as *mut sift_abi::PgNode,
            sb,
            rl,
            ks,
            ptr::null_mut(),
            sre,
        )?;
        if fd_ptr(ks, FD_RELOPTINFO_PATHLIST).is_null() {
            return Ok(());
        }
        pg::cheapest(ks)?;
        let (ou, inn) = if a.join_type == sift_pg_sys::pg_layout().join_unique_inner as u64 {
            (
                field_pointer(ot, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH),
                field_pointer(ks, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH),
            )
        } else {
            (
                field_pointer(ks, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH),
                field_pointer(ot, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH),
            )
        };
        let (ou_r, in_r) = (
            field_pointer(read::path_parent(ou), FD_RELOPTINFO_RELIDS),
            field_pointer(read::path_parent(inn), FD_RELOPTINFO_RELIDS),
        );
        let fno = u64::from(sift_abi::pg::FIRST_NORMAL_OID);
        let mut cl = ptr::null_mut();
        for i in 0..list_length(rlist.cast()) as i64 {
            let ri = list_node(rlist.cast(), i).cast();
            let cj = fd_get(ri, FD_RESTRICTINFO_CAN_JOIN);
            let ho = fd_get(ri, FD_RESTRICTINFO_HASHJOINOPERATOR);
            let lr = fd_ptr(ri, FD_RESTRICTINFO_LEFT_RELIDS);
            let rr = fd_ptr(ri, FD_RESTRICTINFO_RIGHT_RELIDS);
            if cj == 0 || ho == 0 || ho >= fno {
                continue;
            }
            if crate::plan::host::client::bitmap(lr.cast())
                .subset(crate::plan::host::client::bitmap(ou_r.cast()))
                && crate::plan::host::client::bitmap(rr.cast())
                    .subset(crate::plan::host::client::bitmap(in_r.cast()))
            {
                fd_set(ri, FD_RESTRICTINFO_OUTER_IS_LEFT, 1);
            } else if crate::plan::host::client::bitmap(lr.cast())
                .subset(crate::plan::host::client::bitmap(in_r.cast()))
                && crate::plan::host::client::bitmap(rr.cast())
                    .subset(crate::plan::host::client::bitmap(ou_r.cast()))
            {
                fd_set(ri, FD_RESTRICTINFO_OUTER_IS_LEFT, 0);
            } else {
                continue;
            }
            cl = pg::append(cl, ri)?;
        }
        if !cl.is_null() {
            let hj = pg::hashjoin_path(rt, jr, 0, ou, inn, ex, cl, 0, 0, rlist, ptr::null_mut())?;
            pg::add_path(jr, hj)?;
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct RteSafety {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) entry: *mut sift_abi::PgNode,
    pub(crate) quals: *mut sift_abi::PgNode,
    pub(crate) context: *mut sift_abi::PgNode,
    pub(crate) raises: u64,
    pub(crate) flags: u64,
}
impl RteSafety {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let rz = call_raises::rte_raises_itself_impl(a.relation)?
            || safety_pred::planned_dim_may_raise_impl(a.root.cast(), a.entry)?
            || (a.flags != 0
                && if !a.quals.is_null() {
                    safety_pred::planned_query_may_raise_impl(a.quals.cast())?
                } else {
                    safety_pred::planned_dim_may_raise_impl(a.root.cast(), a.context)?
                });
        a.raises = u64::from(rz);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct Equivalences {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) relation: *mut sift_abi::PgBitmapset,
    pub(crate) found: u64,
}
impl Equivalences {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [rt, rl] = [a.root, a.relation.cast()];
        let ecs = field_pointer(rt, FD_PLANNERINFO_EQ_CLASSES);
        let mut exprs: sift_host::StackVec<*mut sift_abi::PgNode, 32> = sift_host::StackVec::new();
        let mut rz = false;
        let rl_bms = crate::plan::host::client::bitmap(rl.cast());
        for &ec_u in crate::plan::host::client::ptr_list_slice(ecs.cast()) {
            let ec = ec_u as usize as *mut sift_abi::PgNode;
            let srcs = fd_ptr(ec, FD_EQUIVALENCECLASS_EC_SOURCES);
            let hc = fd_get(ec, FD_EQUIVALENCECLASS_EC_HAS_CONST);
            let opfs = fd_ptr(ec, FD_EQUIVALENCECLASS_EC_OPFAMILIES);
            let ms = if !srcs.is_null() {
                u2p(inspect::parent_members(ec)?)
            } else {
                ptr::null_mut()
            };
            let ms_slice = crate::plan::host::client::ptr_list_slice(ms.cast());
            let mut inn = 0i32;
            for &em_u in ms_slice {
                let em = em_u as usize as *mut sift_abi::PgNode;
                let er = fd_ptr(em, FD_EQUIVALENCEMEMBER_EM_RELIDS);
                let ex = fd_ptr(em, FD_EQUIVALENCEMEMBER_EM_EXPR);
                if !er.is_null() && crate::plan::host::client::bitmap(er.cast()).subset(rl_bms) {
                    if !ex.is_null() {
                        exprs.push(ex);
                    }
                    inn += 1;
                }
            }
            for &ri_u in crate::plan::host::client::ptr_list_slice(srcs.cast()) {
                let ri = ri_u as usize as *mut sift_abi::PgNode;
                let cr = fd_ptr(ri, FD_RESTRICTINFO_CLAUSE_RELIDS);
                let pc = fd_get(ri, FD_RESTRICTINFO_PSEUDOCONSTANT);
                let rr = fd_ptr(ri, FD_RESTRICTINFO_REQUIRED_RELIDS);
                let r_cl = fd_ptr(ri, FD_RESTRICTINFO_CLAUSE);
                if crate::plan::host::client::bitmap(cr.cast()).subset(rl_bms)
                    && (pc == 0 || crate::plan::host::client::bitmap(rr.cast()).subset(rl_bms))
                {
                    if !r_cl.is_null() {
                        exprs.push(r_cl);
                    }
                }
            }
            if inn >= 2 || (inn > 0 && hc != 0) {
                for oi in 0..list_length(opfs.cast()) as i64 {
                    if rz {
                        break;
                    }
                    let opf = crate::plan::host::client::list_oid(opfs.cast(), oi) as u32;
                    for &em_a in ms_slice {
                        if rz {
                            break;
                        }
                        let da = fd_get(
                            em_a as usize as *mut sift_abi::PgNode,
                            FD_EQUIVALENCEMEMBER_EM_DATATYPE,
                        ) as u32;
                        for &em_b in ms_slice {
                            let db = fd_get(
                                em_b as usize as *mut sift_abi::PgNode,
                                FD_EQUIVALENCEMEMBER_EM_DATATYPE,
                            ) as u32;
                            if btree_pair_user_proc_impl(opf, da, db)? {
                                rz = true;
                                break;
                            }
                        }
                    }
                }
                if !rz {
                    for &em_u in ms_slice {
                        let dt = fd_get(
                            em_u as usize as *mut sift_abi::PgNode,
                            FD_EQUIVALENCEMEMBER_EM_DATATYPE,
                        ) as u32;
                        if type_user_compared_impl(dt)? {
                            rz = true;
                            break;
                        }
                    }
                }
            }
            if rz {
                break;
            }
        }
        if !rz {
            for &ex in exprs.as_slice() {
                if safety_pred::planned_dim_may_raise_impl(rt.cast(), ex)? {
                    rz = true;
                    break;
                }
            }
        }
        a.found = u64::from(rz);
        Ok(())
    }
}
