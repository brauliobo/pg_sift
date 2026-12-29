use sift_pg_base::pg::pg_try_call;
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
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_get, fd_set, fd_set_batch, list_length, list_ptr, node_tags, pull_vars,
    read,
};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer, list_node};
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
    let ms = crate::plan::host::invoke::ptr_ptr_ptr(
        sift_agg_unnest_path_members as *mut sift_abi::PgNode,
        c,
        rs.cast(),
    )?;
    let mut fl = ptr::null_mut();
    for i in 0..list_length(ms.cast()) as i64 {
        let q = unsafe {
            pg_try_call(|| {
                (sift_agg_unnest_test_qual(p.cast(), list_ptr(ms.cast(), i).cast()))
                    .cast::<sift_abi::PgNode>()
            })
        }?;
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
    let ops = unsafe {
        pg_try_call(|| {
            (sift_store_ops_for_oid((rid) as u32, true))
                .cast_mut()
                .cast::<sift_abi::PgNode>()
        })
    }?;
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
pub(crate) fn native_type(type_id: u32) -> Result<bool, sift_host::SiftError> {
    let ti = pg::type_len(type_id)?;
    Ok(datum::type_native(type_id)? || ti > 0)
}
pub(crate) fn star_keys(
    root: *mut sift_abi::PgNode,
    index: *mut sift_abi::PgNode,
    keys: *mut sift_abi::PgNode,
    node: *mut sift_abi::PgNode,
    mode: u64,
    count: i64,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    bridge::tail::star_keys(root, index, keys, node, mode, count)
}
pub(crate) fn series_plan(
    p: *mut sift_abi::PgNode,
    sr: *mut sift_abi::PgNode,
    fn_: *mut sift_abi::PgNode,
    left: bool,
) -> Result<bool, sift_host::SiftError> {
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
    fd_set(xs, FD_SIFTAGGEXT_SERIES_LEFT, u64::from(left));
    fd_set(xs, FD_SIFTAGGEXT_SERIES_STEP, step as u64);
    fd_set_ptr(p, FD_AGGPLAN_SERIES_REL, sr);
    if step == 0 {
        return Ok(false);
    }
    let root = fd_ptr(p, FD_AGGPLAN_ROOT).cast::<sift_abi::HostPlannerInfo>();
    let rcol = fd_addr(xs, FD_SIFTAGGEXT_RCOL);
    for sd in 0..2 {
        let bd = list_node(args.cast(), sd);
        let e = unsafe {
            pg_try_call(|| (sift_agg_pair_expr(p.cast(), bd.cast())).cast::<sift_abi::PgNode>())
        }?;
        if e.is_null() {
            return Ok(false);
        }
        let vs = pull_vars(e, PVC_RECURSE_PLACEHOLDERS)?;
        for v in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(vs.cast()) } {
            let att = read::var_attno(v) as i64;
            let col_ptr = rcol.wrapping_byte_offset((att as isize - 1) * 44);
            let ty = fd_get(col_ptr, FD_SIFTAGGCOL_TYPID);
            if crate::plan::host::inlines::sift_agg_class(ty) == 0 {
                return Ok(false);
            }
        }
        let kx = pg::append(field_pointer(xs, FD_SIFTAGGEXT_KEXPR), e)?;
        fd_set_ptr(xs, FD_SIFTAGGEXT_KEXPR, kx);
        let rz = if !root.is_null() {
            safety_pred::planned_expr_may_raise_impl(root, bd)?
        } else {
            safety_pred::node_may_raise_impl(e)?
        };
        if rz {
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
    Ok(true)
}
pub(crate) fn series_column(
    p: *mut sift_abi::PgNode,
    v: *mut sift_abi::PgNode,
    output: *mut sift_abi::PgNode,
) -> bool {
    let srel = field_pointer(p, FD_AGGPLAN_SERIES_REL);
    let ok = !srel.is_null()
        && read::var_no(v) == read::relopt_relid(srel)
        && read::var_levelsup(v) == 0
        && read::var_attno(v) == 1;
    if ok {
        let col = CSiftAggCol {
            typid: read::var_type(v) as u32,
            src: SAGG_SRC_DIM,
            dim: PIPE_SERIES_DIM as i32,
            ..CSiftAggCol::default()
        };
        unsafe { output.cast::<CSiftAggCol>().write(col) };
    }
    ok
}
pub(crate) fn join_inputs(
    rt: *mut sift_abi::PgNode,
    other: *mut sift_abi::HostRelOptInfo,
    ex: *mut sift_abi::PgNode,
) -> Result<Option<*mut sift_abi::PgNode>, sift_host::SiftError> {
    let ot = other.cast::<sift_abi::PgNode>();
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
        return Ok(None);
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
        let det = et.collation == 0 || pg::deterministic(et.collation as u32)? != 0;
        if on >= fno || hc.compatible == 0 || eq >= fno || eq != tc.eq || !det {
            return Ok(None);
        }
    }
    Ok(Some(srel))
}
pub(crate) fn semi_join(
    rt: *mut sift_abi::PgNode,
    jr: *mut sift_abi::PgNode,
    ot: *mut sift_abi::PgNode,
    rl: *mut sift_abi::PgNode,
    ex: *mut sift_abi::PgNode,
    join_type: u64,
) -> Result<(), sift_host::SiftError> {
    let rlist = fd_ptr(ex, FD_JOINPATHEXTRADATA_RESTRICTLIST);
    let sj = fd_ptr(ex, FD_JOINPATHEXTRADATA_SJINFO);
    let sre = field_pointer(sj, FD_SPECIALJOININFO_SEMI_RHS_EXPRS);
    let rtex = field_pointer(
        field_pointer(rl, FD_RELOPTINFO_RELTARGET),
        FD_PATHTARGET_EXPRS,
    );
    for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(rtex.cast()) } {
        if pg::list_member(sre, item)? == 0 {
            return Ok(());
        }
    }
    let rids = field_pointer(rl, FD_RELOPTINFO_RELIDS);
    if unsafe { pg_try_call(|| u64::from(sift_agg_rels_have_index(rt.cast(), rids.cast()))) }? == 0
    {
        return Ok(());
    }
    let ks = pg::make_or_copy(26, ptr::null_mut())?;
    let krt = pg::empty_target()?;
    for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(sre.cast()) } {
        pg::add_column(krt, item, 0)?;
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
    unsafe {
        pg_try_call(|| {
            sift_agg_scan_paths(sb.cast(), rl.cast(), ks.cast(), ptr::null_mut(), sre.cast());
        })
    }?;
    if fd_ptr(ks, FD_RELOPTINFO_PATHLIST).is_null() {
        return Ok(());
    }
    pg::cheapest(ks)?;
    let (ou, inn) = if join_type == sift_pg_sys::pg_layout().join_unique_inner as u64 {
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
    for ri in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(rlist.cast()) } {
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
pub(crate) fn rte_safety(
    root: *mut sift_abi::PgNode,
    relation: *mut sift_abi::PgNode,
    entry: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
    context: *mut sift_abi::PgNode,
    is_subquery: bool,
) -> Result<bool, sift_host::SiftError> {
    Ok(call_raises::rte_raises_itself_impl(relation)?
        || safety_pred::planned_dim_may_raise_impl(root.cast(), entry)?
        || (is_subquery
            && if !quals.is_null() {
                safety_pred::planned_query_may_raise_impl(quals.cast())?
            } else {
                safety_pred::planned_dim_may_raise_impl(root.cast(), context)?
            }))
}
pub(crate) fn equivalences(
    rt: *mut sift_abi::PgNode,
    relation: *mut sift_abi::PgBitmapset,
) -> Result<bool, sift_host::SiftError> {
    let ecs = field_pointer(rt, FD_PLANNERINFO_EQ_CLASSES);
    let mut exprs: sift_host::StackVec<*mut sift_abi::PgNode, 32> = sift_host::StackVec::new();
    let mut rz = false;
    let rl_bms = crate::plan::host::client::bitmap(relation.cast());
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
                && !r_cl.is_null()
            {
                exprs.push(r_cl);
            }
        }
        if inn >= 2 || (inn > 0 && hc != 0) {
            for opf in unsafe { sift_pg_base::pg::ast::list_iter_oid(opfs.cast()) } {
                if rz {
                    break;
                }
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
    Ok(rz)
}
