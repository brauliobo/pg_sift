//! `PBO_JOIN_STAR_PG` (1023) and `PBO_QUAL_FUSE_PG` (1024) over `ap_host`.

#[cfg(feature = "host-pg")]
pub mod fuse;
#[cfg(feature = "host-pg")]
pub mod join_inputs;

use crate::plan::host::inlines::{host_op, new_node, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{bridge, p2u, pb_cb, u2p};
use crate::abi::consts::{PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_DIM};
use crate::plan::abi::unnest::CSiftAggCol;
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_length, list_ptr,
    node_tags, pull_vars, read,
};
use crate::plan::host::fields::*;
use sift_agg_vexpr::pipe_ops::PIPE_SERIES_DIM;

use crate::hooks::sift_agg_join_is_sip_path;
use crate::hooks::sift_agg_join_need_block;
use crate::hooks::sift_agg_join_own_paths;
use crate::hooks::sift_agg_join_path_raises;
use crate::hooks::sift_agg_join_scan_path;
use crate::hooks::sift_agg_join_subquery_blocking;
use crate::hooks::sift_agg_join_whole_input;
use crate::hooks::sift_agg_join_whole_input_block;
use crate::hooks::sift_agg_pair_expr;
use crate::hooks::sift_agg_rels_have_index;
use crate::hooks::sift_store_ops_for_oid;
use crate::hooks::zone_is_utc;
use crate::ile::call_raises::agg_rte_raises_itself;
use crate::ile::call_raises_ops::agg_btree_pair_user_proc;
use crate::ile::call_raises_ops::agg_type_user_compared;
use crate::ile::safety::agg_planned_rinfos_may_raise;
use crate::ile::safety::agg_rinfos_may_raise;
use crate::plan::pb::exports::part3::sift_agg_resolve_tz;
use crate::plan::qual::filter::sift_agg_index_qual;
use crate::plan::rewrites::plan_core::sift_agg_scan_paths;
use crate::plan::unnest::exists::plan::sift_agg_unnest_test_qual;
use crate::plan::unnest::path::sift_agg_unnest_path_doc;
use crate::plan::unnest::path::sift_agg_unnest_path_members;

pub fn make_null_test(arg: *mut c_void, ntt: u64) -> Result<*mut c_void, SiftError> {
    let nt = new_node(
        9,
        [
            (FD_NULLTEST_ARG, p2u(arg)),
            (FD_NULLTEST_NULLTESTTYPE, ntt),
            (FD_NULLTEST_LOCATION, (-1i64) as u64),
        ],
    )?;
    Ok(nt)
}

pub fn member_flags(
    p: *mut c_void,
    c: *mut c_void,
    rs: *mut *mut c_void,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `rs` is valid writable `*mut *mut Expr`.
    unsafe { *rs = ptr::null_mut() };
    if fd_get(p, FD_AGGPLAN_TESTS) == 0 {
        return Ok(ptr::null_mut());
    }
    let ms = u2p(invoke::call!(
        sift_agg_unnest_path_members,
        ptr_ptr_ptr,
        p2u(c),
        p2u(rs.cast())
    )?);
    let mut fl = ptr::null_mut();
    for i in 0..list_length(ms.cast()) as i64 {
        let q = u2p(invoke::call!(
            sift_agg_unnest_test_qual,
            ptr_ptr_ptr,
            p2u(p),
            list_ptr(ms.cast(), i)
        )?);
        if q.is_null() {
            return Ok(ptr::null_mut());
        }
        fl = pg_leaf::append(fl, q)?;
    }
    Ok(fl)
}

pub fn rel_opf(rel: *mut c_void, tb: bool, att: i64, ty: u64) -> Result<u64, SiftError> {
    if !tb {
        let mut r2 = SiftApArgs::default();
        host_op!(r2, star_exec, u = [2], p = [rel], i = [2])?;
        return Ok(arr_rw(r2.p[3], 4, (att - 1) as u64, false, 0));
    }
    let relation_info = inspect::relation_info(rel);
    let rid = relation_info.oid;
    let ops = u2p(invoke::call!(sift_store_ops_for_oid, ptr_u32_bool, rid, 1)?);
    if !ops.is_null() {
        let sfn = u2p(fd_get(ops, FD_SIFTSTOREOPS_SCHEMA));
        let mut sch = [0u64; 32];
        if !sfn.is_null()
            && invoke::bool_u32_bool_ptr(sfn, rid, 1, p2u(sch.as_mut_ptr().cast()))? != 0
        {
            let [natts, opfs] = fd_batch(
                sch.as_ptr().cast(),
                [FD_SIFTSTORESCHEMA_NATTS, FD_SIFTSTORESCHEMA_ATT_OPFAMILY],
            );
            if opfs != 0 && att <= natts as i64 {
                let opf = arr_rw(u2p(opfs), 4, att as u64, false, 0);
                if opf != 0 {
                    return Ok(opf);
                }
            }
        }
    }
    let tc = pg_leaf::type_cache(ty, 0x200)?;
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

        let ti = pg_leaf::type_len(a.type_id as u32)?;
        a.supported = u64::from(crate::plan::node::datum::type_native(a.type_id as u32)? || ti > 0);

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct StarKeys {
    pub(crate) count: i64,
    pub(crate) root: *mut c_void,
    pub(crate) index: *mut c_void,
    pub(crate) keys: *mut c_void,
    pub(crate) node: *mut c_void,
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
    pub(crate) plan: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) function: *mut c_void,
    pub(crate) accepted: u64,
    pub(crate) left: u64,
}
impl SeriesPlan {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [p, sr, fn_] = [a.plan, a.relation, a.function];
        let [args, rt] = fd_batch(fn_, [FD_FUNCEXPR_ARGS, FD_FUNCEXPR_FUNCRESULTTYPE]);
        let sc = if list_length(u2p(args).cast()) == 3 {
            u2p(list_ptr(u2p(args).cast(), 2))
        } else {
            ptr::null_mut()
        };
        let mut xs = u2p(fd_get(p, FD_AGGPLAN_XSEED));
        if xs.is_null() {
            xs = crate::ile::host_spec::ext_new_impl()?.cast();
            fd_set(p, FD_AGGPLAN_XSEED, p2u(xs));
        }
        let step: i64 = if sc.is_null() {
            1
        } else if node_tags(sc, false).1 == 7 && read::const_isnull(sc as u64) == 0 {
            let [ct, cv] = fd_batch(sc, [FD_CONST_CONSTTYPE, FD_CONST_CONSTVALUE]);
            if ct == 23 {
                cv as i32 as i64
            } else {
                cv as i64
            }
        } else {
            0
        };
        fd_set_batch(
            xs,
            [
                (FD_SIFTAGGEXT_SERIES_TYPE, rt),
                (FD_SIFTAGGEXT_SERIES_LEFT, u64::from(a.left != 0)),
                (FD_SIFTAGGEXT_SERIES_STEP, step as u64),
            ],
        );
        fd_set(p, FD_AGGPLAN_SERIES_REL, p2u(sr));
        if step == 0 {
            a.accepted = 0;
            return Ok(());
        }
        let root = fd_get(p, FD_AGGPLAN_ROOT);
        let rcol = fd_addr(xs, FD_SIFTAGGEXT_RCOL);

        for sd in 0..2 {
            let bd = u2p(list_ptr(u2p(args).cast(), sd));
            let e = u2p(invoke::call!(
                sift_agg_pair_expr,
                ptr_ptr_ptr,
                p2u(p),
                p2u(bd)
            )?);
            if e.is_null() {
                a.accepted = 0;
                return Ok(());
            }
            let vs = pull_vars(e, PVC_RECURSE_PLACEHOLDERS)?;
            for j in 0..list_length(vs.cast()) as i64 {
                let v = u2p(list_ptr(vs.cast(), j));
                let att = read::var_attno(v as u64) as i64;
                let col_ptr = (p2u(rcol) + ((att - 1) as u64) * 44) as usize as *mut c_void;
                let ty = fd_get(col_ptr, FD_SIFTAGGCOL_TYPID);
                if crate::plan::host::inlines::sift_agg_class(ty) == 0 {
                    a.accepted = 0;
                    return Ok(());
                }
            }
            let kx = pg_leaf::append(u2p(fd_get(xs, FD_SIFTAGGEXT_KEXPR)), e)?;
            fd_set(xs, FD_SIFTAGGEXT_KEXPR, p2u(kx));
            let rz = if root != 0 {
                u64::from(crate::ile::safety_pred::planned_expr_may_raise_impl(
                    root as *mut _,
                    bd,
                )?)
            } else {
                u64::from(crate::ile::safety_pred::node_may_raise_impl(e)?)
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
    pub(crate) plan: *mut c_void,
    pub(crate) variable: *mut c_void,
    pub(crate) output: *mut c_void,
    pub(crate) found: u64,
}
impl SeriesColumn {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [p, v] = [a.plan, a.variable];
        let srel = u2p(fd_get(p, FD_AGGPLAN_SERIES_REL));
        let ok = !srel.is_null()
            && read::var_no(v as u64) == read::relopt_relid(srel as u64)
            && read::var_levelsup(v as u64) == 0
            && read::var_attno(v as u64) == 1;
        a.found = u64::from(ok);
        if ok {
            let col = CSiftAggCol {
                typid: read::var_type(v as u64) as u32,
                src: SAGG_SRC_DIM,
                dim: PIPE_SERIES_DIM as i32,
                ..CSiftAggCol::zeroed()
            };
            unsafe { a.output.cast::<CSiftAggCol>().write(col) };
        }

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct JoinInputs {
    pub(crate) root: *mut c_void,
    pub(crate) other: *mut sift_abi::HostRelOptInfo,
    pub(crate) extra: *mut c_void,
    pub(crate) flags: u64,
}
impl JoinInputs {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [rt, ot, ex] = [a.root, a.other.cast(), a.extra];
        let ctp = u2p(fd_get(ot, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH));
        let sj = u2p(fd_get(ex, FD_JOINPATHEXTRADATA_SJINFO));
        read_fields!(
            sj,
            sre = FD_SPECIALJOININFO_SEMI_RHS_EXPRS,
            sop = FD_SPECIALJOININFO_SEMI_OPERATORS,
            sr = FD_SPECIALJOININFO_SYN_RIGHTHAND
        );
        let relids = crate::plan::host::client::bitmap(u2p(sr).cast());
        let is_sing = relids.membership() == 1;
        let rid = i64::from(relids.next(-1));
        let [sras, srels] = fd_batch(
            rt,
            [
                FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
                FD_PLANNERINFO_SIMPLE_REL_ARRAY,
            ],
        );
        let srel = if is_sing && rid >= 0 && rid < sras as i64 {
            u2p(arr_rw(u2p(srels), 8, rid as u64, false, 0))
        } else {
            ptr::null_mut()
        };
        if ctp.is_null() || fd_get(ctp, FD_PATH_PARAM_INFO) != 0 || sre == 0 || srel.is_null() {
            a.flags = 0;
            return Ok(());
        }
        let fno = u64::from(sift_abi::pg::FIRST_NORMAL_OID);
        let n = list_length(u2p(sop).cast()).min(list_length(u2p(sre).cast())) as i64;
        for i in 0..n {
            let on = crate::plan::host::client::list_oid(u2p(sop).cast(), i);
            let e = u2p(list_ptr(u2p(sre).cast(), i));
            let et = pg_leaf::expression_info(e)?;
            let hc = pg_leaf::hash_operators(on)?;
            let eq = hc.rhs;
            let tc = pg_leaf::type_cache(et.ty, 1)?;
            let det = if et.collation != 0 {
                let da = pg_leaf::deterministic(et.collation as u32)?;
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
    pub(crate) root: *mut c_void,
    pub(crate) join: *mut c_void,
    pub(crate) other: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) extra: *mut c_void,
    pub(crate) join_type: u64,
}
impl SemiJoin {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [rt, jr, ot, rl, ex] = [a.root, a.join, a.other, a.relation, a.extra];
        let [rlist, sj] = fd_batch(
            ex,
            [
                FD_JOINPATHEXTRADATA_RESTRICTLIST,
                FD_JOINPATHEXTRADATA_SJINFO,
            ],
        );
        let sre = u2p(fd_get(u2p(sj), FD_SPECIALJOININFO_SEMI_RHS_EXPRS));
        let rtex = u2p(fd_get(
            u2p(fd_get(rl, FD_RELOPTINFO_RELTARGET)),
            FD_PATHTARGET_EXPRS,
        ));
        for i in 0..list_length(rtex.cast()) as i64 {
            if pg_leaf::list_member(sre, u2p(list_ptr(rtex.cast(), i)))? == 0 {
                return Ok(());
            }
        }
        let rids = u2p(fd_get(rl, FD_RELOPTINFO_RELIDS));
        if invoke::call!(sift_agg_rels_have_index, bool_ptr_ptr, p2u(rt), p2u(rids))? == 0 {
            return Ok(());
        }
        let ks = pg_leaf::make_or_copy(26, core::ptr::null_mut())?;
        let et = pg_leaf::empty_target()?;
        let krt = et;
        for i in 0..list_length(sre.cast()) as i64 {
            pg_leaf::add_column(krt, u2p(list_ptr(sre.cast(), i)), 0)?;
        }
        pg_leaf::cost_target(rt, krt)?;
        fd_set_batch(
            ks,
            [
                (FD_RELOPTINFO_RELOPTKIND, 4),
                (FD_RELOPTINFO_RELIDS, p2u(pg_leaf::bms_copy(rids)?)),
                (FD_RELOPTINFO_RELTARGET, p2u(krt)),
            ],
        );
        let sb = pg_leaf::make_or_copy(35, rt)?;
        let q = pg_leaf::make_or_copy(1, u2p(read::planner_parse(rt as u64)))?;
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
        fd_set_batch(
            sb,
            [
                (FD_PLANNERINFO_PARSE, p2u(q)),
                (FD_PLANNERINFO_PROCESSED_GROUPCLAUSE, 0),
                (FD_PLANNERINFO_PROCESSED_DISTINCTCLAUSE, 0),
            ],
        );
        invoke::call!(
            sift_agg_scan_paths,
            void_ptr_ptr_ptr_ptr_ptr,
            p2u(sb),
            p2u(rl),
            p2u(ks),
            0,
            p2u(sre)
        )?;
        if fd_get(ks, FD_RELOPTINFO_PATHLIST) == 0 {
            return Ok(());
        }
        pg_leaf::cheapest(ks)?;
        let (ou, inn) = if a.join_type == 9 {
            (
                u2p(fd_get(ot, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH)),
                u2p(fd_get(ks, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH)),
            )
        } else {
            (
                u2p(fd_get(ks, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH)),
                u2p(fd_get(ot, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH)),
            )
        };
        let (ou_r, in_r) = (
            u2p(fd_get(
                u2p(read::path_parent(ou as u64)),
                FD_RELOPTINFO_RELIDS,
            )),
            u2p(fd_get(
                u2p(read::path_parent(inn as u64)),
                FD_RELOPTINFO_RELIDS,
            )),
        );
        let fno = u64::from(sift_abi::pg::FIRST_NORMAL_OID);
        let mut cl = ptr::null_mut();
        for i in 0..list_length(u2p(rlist).cast()) as i64 {
            let ri = u2p(list_ptr(u2p(rlist).cast(), i));
            read_fields!(
                ri,
                cj = FD_RESTRICTINFO_CAN_JOIN,
                ho = FD_RESTRICTINFO_HASHJOINOPERATOR,
                lr = FD_RESTRICTINFO_LEFT_RELIDS,
                rr = FD_RESTRICTINFO_RIGHT_RELIDS
            );
            if cj == 0 || ho == 0 || ho >= fno {
                continue;
            }
            if crate::plan::host::client::bitmap(u2p(lr).cast())
                .subset(crate::plan::host::client::bitmap(ou_r.cast()))
                && crate::plan::host::client::bitmap(u2p(rr).cast())
                    .subset(crate::plan::host::client::bitmap(in_r.cast()))
            {
                fd_set(ri, FD_RESTRICTINFO_OUTER_IS_LEFT, 1);
            } else if crate::plan::host::client::bitmap(u2p(lr).cast())
                .subset(crate::plan::host::client::bitmap(in_r.cast()))
                && crate::plan::host::client::bitmap(u2p(rr).cast())
                    .subset(crate::plan::host::client::bitmap(ou_r.cast()))
            {
                fd_set(ri, FD_RESTRICTINFO_OUTER_IS_LEFT, 0);
            } else {
                continue;
            }
            cl = pg_leaf::append(cl, ri)?;
        }
        if !cl.is_null() {
            let hj = pg_leaf::hashjoin_path(
                rt,
                jr,
                0,
                ou,
                inn,
                ex,
                cl,
                0,
                0,
                u2p(rlist),
                core::ptr::null_mut(),
            )?;
            pg_leaf::add_path(jr, hj)?;
        }

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct RteSafety {
    pub(crate) root: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) entry: *mut c_void,
    pub(crate) quals: *mut c_void,
    pub(crate) context: *mut c_void,
    pub(crate) raises: u64,
    pub(crate) flags: u64,
}
impl RteSafety {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let rz = invoke::call!(agg_rte_raises_itself, bool_ptr, p2u(a.relation))? != 0
            || crate::ile::safety_pred::planned_dim_may_raise_impl(a.root.cast(), a.entry)?
            || (a.flags != 0
                && if !a.quals.is_null() {
                    crate::ile::safety_pred::planned_query_may_raise_impl(a.quals.cast())?
                } else {
                    crate::ile::safety_pred::planned_dim_may_raise_impl(a.root.cast(), a.context)?
                });
        a.raises = u64::from(rz);

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Equivalences {
    pub(crate) root: *mut c_void,
    pub(crate) relation: *mut sift_abi::PgBitmapset,
    pub(crate) found: u64,
}
impl Equivalences {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [rt, rl] = [a.root, a.relation.cast()];
        let ecs = u2p(fd_get(rt, FD_PLANNERINFO_EQ_CLASSES));
        let (mut cl, mut rz) = (ptr::null_mut(), false);
        for i in 0..list_length(ecs.cast()) as i64 {
            let ec = u2p(list_ptr(ecs.cast(), i));
            read_fields!(
                ec,
                srcs = FD_EQUIVALENCECLASS_EC_SOURCES,
                hc = FD_EQUIVALENCECLASS_EC_HAS_CONST,
                opfs = FD_EQUIVALENCECLASS_EC_OPFAMILIES
            );
            let ms = if srcs != 0 {
                u2p(inspect::parent_members(ec)?)
            } else {
                ptr::null_mut()
            };
            let nm = list_length(ms.cast()) as i64;
            let mut inn = 0i32;
            for j in 0..nm {
                let em = u2p(list_ptr(ms.cast(), j));
                let [er, ex] = fd_batch(
                    em,
                    [FD_EQUIVALENCEMEMBER_EM_RELIDS, FD_EQUIVALENCEMEMBER_EM_EXPR],
                );
                if !u2p(er).is_null()
                    && crate::plan::host::client::bitmap(u2p(er).cast())
                        .subset(crate::plan::host::client::bitmap(rl.cast()))
                {
                    cl = pg_leaf::append(cl, u2p(ex))?;
                    inn += 1;
                }
            }
            for j in 0..list_length(u2p(srcs).cast()) as i64 {
                let ri = u2p(list_ptr(u2p(srcs).cast(), j));
                read_fields!(
                    ri,
                    cr = FD_RESTRICTINFO_CLAUSE_RELIDS,
                    pc = FD_RESTRICTINFO_PSEUDOCONSTANT,
                    rr = FD_RESTRICTINFO_REQUIRED_RELIDS,
                    r_cl = FD_RESTRICTINFO_CLAUSE
                );
                if crate::plan::host::client::bitmap(u2p(cr).cast())
                    .subset(crate::plan::host::client::bitmap(rl.cast()))
                    && (pc == 0
                        || crate::plan::host::client::bitmap(u2p(rr).cast())
                            .subset(crate::plan::host::client::bitmap(rl.cast())))
                {
                    cl = pg_leaf::append(cl, u2p(r_cl))?;
                }
            }
            if inn >= 2 || (inn > 0 && hc != 0) {
                for oi in 0..list_length(u2p(opfs).cast()) as i64 {
                    let opf = crate::plan::host::client::list_oid(u2p(opfs).cast(), oi);
                    for ja in 0..nm {
                        let da = fd_get(
                            u2p(list_ptr(ms.cast(), ja)),
                            FD_EQUIVALENCEMEMBER_EM_DATATYPE,
                        );
                        for jb in 0..nm {
                            let db = fd_get(
                                u2p(list_ptr(ms.cast(), jb)),
                                FD_EQUIVALENCEMEMBER_EM_DATATYPE,
                            );
                            rz |= invoke::call!(
                                agg_btree_pair_user_proc,
                                bool_u32_u32_u32,
                                opf,
                                da,
                                db
                            )? != 0;
                        }
                    }
                }
                for j in 0..nm {
                    let dt = fd_get(
                        u2p(list_ptr(ms.cast(), j)),
                        FD_EQUIVALENCEMEMBER_EM_DATATYPE,
                    );
                    rz |= invoke::call!(agg_type_user_compared, bool_u32, dt)? != 0;
                }
            }
        }
        a.found =
            u64::from(rz || crate::ile::safety_pred::planned_dim_may_raise_impl(rt.cast(), cl)?);

        Ok(())
    }
}
