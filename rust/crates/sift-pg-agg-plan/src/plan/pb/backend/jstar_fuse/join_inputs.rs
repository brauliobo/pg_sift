use super::*;
use crate::ile::safety_pred;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::inlines::{host_op, new_node};
use crate::plan::host::{invoke, pg};
use core::ffi::c_void;
#[derive(Default)]
pub(crate) struct BlockingPath {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) path: *mut sift_abi::PgNode,
    pub(crate) dimensions: *mut sift_abi::PgBitmapset,
    pub(crate) kind: u64,
    pub(crate) blocking: u64,
}
impl BlockingPath {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [rt, p, dr] = [a.root, a.path, a.dimensions.cast()];
        let nb = a.blocking != 0;
        let pt = node_tags(p, false).3;
        let wi = invoke::ptr_ptr(sift_agg_join_whole_input as *mut sift_abi::PgNode, p)?;
        if invoke::bool_ptr(sift_agg_join_is_sip_path as *mut sift_abi::PgNode, p)? != 0 {
            a.kind = 0;
        } else if !wi.is_null() {
            let blk = invoke::bool_ptr_ptr_bool(
                sift_agg_join_whole_input_block as *mut sift_abi::PgNode,
                rt,
                p,
                u64::from(nb),
            )?;
            *a = Self {
                root: wi,
                kind: 2,
                blocking: blk,
                ..Default::default()
            };
        } else if invoke::bool_ptr(sift_agg_join_scan_path as *mut sift_abi::PgNode, p)? != 0 {
            let pr = crate::plan::host::inlines::sift_agg_join_rels_of(p);
            a.kind = u64::from(
                crate::plan::host::client::bitmap(pr.cast())
                    .equals(crate::plan::host::client::bitmap(dr.cast()))
                    && (!nb
                        || invoke::bool_ptr_ptr(
                            sift_agg_join_subquery_blocking as *mut sift_abi::PgNode,
                            rt,
                            p,
                        )? != 0),
            );
        } else if matches!(pt, 11 | 13) {
            let ou = fd_ptr(p, FD_JOINPATH_OUTERJOINPATH);
            let inn = fd_ptr(p, FD_JOINPATH_INNERJOINPATH);
            let jri = fd_ptr(p, FD_JOINPATH_JOINRESTRICTINFO);
            let jt = fd_get(p, FD_JOINPATH_JOINTYPE);
            if pt == 13 && !crate::plan::host::inlines::sift_agg_join_hash_outer_first(p) {
                *a = Self {
                    root: inn,
                    kind: 2,
                    ..Default::default()
                };
            } else {
                let blk = (pt == 13
                    && !crate::plan::host::inlines::sift_agg_join_keeps_side(jt, true))
                    || nb
                    || invoke::bool_ptr_ptr_ptr(
                        sift_agg_join_path_raises as *mut sift_abi::PgNode,
                        rt,
                        inn,
                        jri,
                    )? != 0;
                *a = Self {
                    root: ou,
                    kind: 2,
                    blocking: u64::from(blk),
                    ..Default::default()
                };
            }
        } else if pt == 12 {
            let ou = fd_ptr(p, FD_JOINPATH_OUTERJOINPATH);
            let blk = !crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(p)?;
            *a = Self {
                root: ou,
                kind: 2,
                blocking: u64::from(blk),
                ..Default::default()
            };
        } else {
            a.kind = 0;
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct OwnedPaths {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) paths: *mut sift_abi::PgNode,
    pub(crate) need_block: u64,
}
impl OwnedPaths {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let ow = invoke::ptr_ptr_ptr(
            sift_agg_join_own_paths as *mut sift_abi::PgNode,
            a.root,
            a.paths,
        )?;
        let nb = invoke::bool_ptr(sift_agg_join_need_block as *mut sift_abi::PgNode, a.root)?;
        *a = Self {
            root: ow,
            need_block: nb,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ProbeQuals {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) shape: *mut sift_abi::PgNode,
}
impl ProbeQuals {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let jt = field_pointer(
            field_pointer(a.root, FD_PLANNERINFO_PARSE),
            FD_QUERY_JOINTREE,
        );
        let jq = if !jt.is_null() {
            field_pointer(jt, FD_FROMEXPR_QUALS)
        } else {
            ptr::null_mut()
        };
        let mut qs = if !jq.is_null() {
            pg::copy_list(pg::ast_ands_implicit(jq)?)?
        } else {
            ptr::null_mut()
        };
        let bri = field_pointer(
            field_pointer(a.shape, FD_SIFTAGGJOINSHAPE_FACT),
            FD_RELOPTINFO_BASERESTRICTINFO,
        );
        if !bri.is_null() {
            let ac = pg::ast_actual_clauses(bri, 0)?;
            qs = pg::concat(qs, ac)?;
        }
        a.root = if !qs.is_null() {
            pg::ast_ands_explicit(qs)?
        } else {
            ptr::null_mut()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct DimensionQuals {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) dimension: *mut sift_abi::PgNode,
    pub(crate) quals: *mut sift_abi::PgNode,
    pub(crate) raises: u64,
}
impl DimensionQuals {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [rt, d, pq] = [a.root, a.dimension, a.quals];
        let on = fd_ptr(d, FD_SIFTAGGJOINDIM_ON);
        let nk = fd_get(d, FD_SIFTAGGJOINDIM_NKEYS);
        let mut rz = invoke::bool_ptr(agg_rinfos_may_raise as *mut sift_abi::PgNode, on)? != 0
            && invoke::bool_ptr_ptr(
                agg_planned_rinfos_may_raise as *mut sift_abi::PgNode,
                rt,
                on,
            )? != 0;
        let probes = fd_addr(d, FD_SIFTAGGJOINDIM_PROBE);
        for k in 0..nk as i64 {
            let pr = arr_rw(probes, 8, k as u64, false, 0) as usize as *mut sift_abi::PgNode;
            rz |= safety_pred::planned_expr_may_raise_after_impl(rt.cast(), pr, pq)?;
        }
        a.raises = u64::from(rz);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ElementColumn {
    pub(crate) shape: *mut sift_abi::PgNode,
    pub(crate) found: u64,
}
impl ElementColumn {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let el = fd_get(a.shape, FD_SIFTAGGJOINSHAPE_ELEM_LEFT);
        let elem = fd_ptr(a.shape, FD_SIFTAGGJOINSHAPE_ELEM);
        let resid = fd_ptr(a.shape, FD_SIFTAGGJOINSHAPE_RESID);
        let bri = fd_ptr(elem, FD_RELOPTINFO_BASERESTRICTINFO);
        let ok = !(el != 0 && !bri.is_null());
        a.found = u64::from(ok);
        if ok {
            let nw = pg::concat_unique(resid, bri)?;
            fd_set_ptr(a.shape, FD_SIFTAGGJOINSHAPE_RESID, nw);
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct Coercion {
    pub(crate) node: *mut sift_abi::PgNode,
    pub(crate) present: u64,
    pub(crate) type_id: u64,
}
impl Coercion {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let n = a.node;
        if node_tags(n, false).1 == 13 {
            let arg = fd_ptr(n, FD_BOOLEANTEST_ARG);
            let bt = fd_get(n, FD_BOOLEANTEST_BOOLTESTTYPE);
            *a = Self {
                node: arg,
                present: 1,
                type_id: bt,
            };
        } else if pg::ast_is_not(n) != 0 {
            let arg = pg::ast_not_arg(n);
            *a = Self {
                node: arg,
                ..Default::default()
            };
        } else {
            *a = Default::default();
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct JoinPasses {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) clause: *mut sift_abi::PgNode,
    pub(crate) rest: *mut sift_abi::PgNode,
    pub(crate) passes: u64,
}
impl JoinPasses {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [p, c, rs] = [a.plan, a.clause, a.rest];
        let ps = a.passes as u32;
        let fl = member_flags(p, c, rs.cast())?;
        if ps == 1 || fl.is_null() {
            a.plan = fl;
            return Ok(());
        }
        if unsafe { !(*rs.cast::<*mut sift_abi::PgNode>()).is_null() } {
            unsafe { *rs.cast::<*mut sift_abi::PgNode>() = ptr::null_mut() };
            a.plan = ptr::null_mut();
            return Ok(());
        }
        let dc = invoke::ptr_ptr(sift_agg_unnest_path_doc as *mut sift_abi::PgNode, c)?;
        let rel_nn = fd_ptr(
            field_pointer(p, FD_AGGPLAN_REL),
            FD_RELOPTINFO_NOTNULLATTNUMS,
        );
        let nb = node_tags(dc, false).1 != 6
            || !crate::plan::host::client::bitmap(rel_nn.cast())
                .member((read::var_attno(dc) as i64) as i32);
        let mut ar = ptr::null_mut();
        for i in 0..list_length(fl.cast()) as i64 {
            let f = list_node(fl.cast(), i).cast();
            let opno = fd_get(f, FD_OPEXPR_OPNO);
            let fargs = fd_ptr(f, FD_OPEXPR_ARGS);
            let fa0 = list_node(fargs.cast(), 0).cast();
            let bf = pg::bool_const(0, 0)?;
            let eqf = pg::make_op(opno, 16, 0, fa0, bf, 0, 0, 0)?;
            let nt = make_null_test(pg::ast_copy(fa0)?, 0)?;
            let l2 = pg::list2(eqf, nt)?;
            ar = pg::append(ar, pg::bool_expr(1, l2, -1)?)?;
        }
        a.plan = if ps == 6 {
            pg::list1(pg::ast_make_or(ar)?)?
        } else if ps == 2 {
            let orc = pg::ast_make_or(ar)?;
            if !nb {
                pg::list1(orc)?
            } else {
                let nt = make_null_test(pg::ast_copy(dc)?, 1)?;
                let q = invoke::ptr_ptr_ptr(sift_agg_index_qual as *mut sift_abi::PgNode, p, nt)?;
                if !q.is_null() {
                    pg::list2(orc, q)?
                } else {
                    ptr::null_mut()
                }
            }
        } else if ps == 5 {
            let ws = fd_get(p, FD_AGGPLAN_IN_FILTER);
            fd_set(p, FD_AGGPLAN_IN_FILTER, 1);
            let q = if nb {
                let nt = make_null_test(pg::ast_copy(dc)?, 0)?;
                invoke::ptr_ptr_ptr(sift_agg_index_qual as *mut sift_abi::PgNode, p, nt)?
            } else {
                ptr::null_mut()
            };
            fd_set(p, FD_AGGPLAN_IN_FILTER, ws);
            if !nb {
                fl
            } else if !q.is_null() {
                let l2 = pg::list2(pg::ast_ands_explicit(fl)?, q)?;
                pg::list1(pg::ast_make_or(l2)?)?
            } else {
                ptr::null_mut()
            }
        } else {
            ptr::null_mut()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct Residuals {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) clause: *mut sift_abi::PgNode,
    pub(crate) flags: u64,
}
impl Residuals {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [p, c] = [a.plan, a.clause];
        let mut rs = ptr::null_mut();
        let pt0 = member_flags(p, c, &mut rs)?;
        if pt0.is_null() {
            a.flags = 0;
            return Ok(());
        }
        let pt = invoke::ptr_ptr_ptr(
            sift_agg_unnest_path_members as *mut sift_abi::PgNode,
            c,
            (&raw mut rs).cast(),
        )?;
        let op0 = list_node(pt.cast(), 0);
        let op1 = list_node(read::op_args(op0).cast::<c_void>().cast(), 0);
        let dc = list_node(read::op_args(op1).cast::<c_void>().cast(), 0);
        let lst = if !rs.is_null() {
            pg::append(pt, rs)?
        } else {
            pt
        };
        let hd = new_node(
            10,
            [
                (
                    FD_BOOLEANTEST_ARG,
                    (pg::ast_ands_explicit(lst)?) as usize as u64,
                ),
                (FD_BOOLEANTEST_BOOLTESTTYPE, 0),
                (FD_BOOLEANTEST_LOCATION, (-1i64) as u64),
            ],
        )?;
        let rel_nn = fd_ptr(
            field_pointer(p, FD_AGGPLAN_REL),
            FD_RELOPTINFO_NOTNULLATTNUMS,
        );
        let res = if node_tags(dc.cast(), false).1 == 6
            && crate::plan::host::client::bitmap(rel_nn.cast())
                .member((read::var_attno(dc) as i64) as i32)
        {
            hd
        } else {
            let nd = pg::make_or_copy(12, core::ptr::null_mut())?;
            let nc = pg::null_const(16, -1, 0)?;
            let nt = make_null_test(pg::ast_copy(dc.cast())?, 0)?;
            fd_set_ptr(nd, FD_CASEWHEN_EXPR, nt);
            fd_set_ptr(nd, FD_CASEWHEN_RESULT, nc);
            fd_set(nd, FD_CASEWHEN_LOCATION, (-1i64) as u64);
            let vl = pg::make_or_copy(11, core::ptr::null_mut())?;
            fd_set(vl, FD_CASEEXPR_CASETYPE, 16);
            fd_set_ptr(vl, FD_CASEEXPR_ARGS, pg::list1(nd)?);
            fd_set_ptr(vl, FD_CASEEXPR_DEFRESULT, hd);
            fd_set(vl, FD_CASEEXPR_LOCATION, (-1i64) as u64);
            vl
        };
        *a = Self {
            plan: res,
            flags: 1,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct IndexColumn {
    pub(crate) column: i64,
    pub(crate) index: *mut sift_abi::PgNode,
    pub(crate) family: u64,
    pub(crate) collation: u64,
}
impl IndexColumn {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ap = crate::plan::host::operations::ApStarExec::default();
        host_op!(ap, star_exec, u = [2], p = [a.index], i = [2])?;
        let idx = a.column as u64;
        *a = Self {
            family: arr_rw(ap.output.cast(), 4, idx, false, 0),
            collation: arr_rw(ap.context.cast(), 4, idx, false, 0),
            column: arr_rw(ap.state.cast(), 2, idx, false, 1) as i64,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ScanKey {
    pub(crate) column: i64,
    pub(crate) key: *mut sift_abi::PgNode,
    pub(crate) constant: *mut sift_abi::PgNode,
    pub(crate) procedure: u64,
    pub(crate) collation: u64,
}
impl ScanKey {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let cv = fd_get(a.constant, FD_CONST_CONSTVALUE);
        let bv = fd_get(a.constant, FD_CONST_CONSTBYVAL);
        let cl = fd_get(a.constant, FD_CONST_CONSTLEN);
        let dc = pg::copy_datum(cv, bv as i64, cl as i64)?;
        bridge::init_equal_key(a.key, a.column, a.collation, a.procedure, dc)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct PlannedVar {
    pub(crate) state: *mut sift_abi::PgNode,
    pub(crate) variable: *mut sift_abi::PgNode,
}
impl PlannedVar {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [ps, v] = [a.state, a.variable];
        let pl = field_pointer(ps, FD_PLANSTATE_PLAN);
        let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
        if !v.is_null() && node_tags(pl, false).2 == 19 && read::var_no(v) == idx_var {
            let te = pg::ast_tle_by_resno(
                field_pointer(pl, FD_INDEXONLYSCAN_INDEXTLIST),
                read::var_attno(v) as i64,
            );
            if !te.is_null() {
                let (_, tg, _, _, e) = node_tags(
                    read::tle_expr(te).cast::<c_void>().cast_const().cast(),
                    true,
                );
                a.state = if tg == 6 { e } else { ptr::null_mut() };
            } else {
                a.state = ptr::null_mut();
            }
        } else {
            a.state = v;
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct IndexMetadata {
    pub(crate) count: i64,
    pub(crate) index: *mut sift_abi::PgNode,
    pub(crate) types: *mut sift_abi::PgNode,
}
impl IndexMetadata {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ap = crate::plan::host::operations::ApStarExec::default();
        host_op!(ap, star_exec, u = [2], p = [a.index], i = [2])?;
        *a = Self {
            index: ap.state.cast(),
            types: ap.context.cast(),
            count: (ap.action & 0xFFFF_FFFF) as i32 as i64,
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct LazyIndex {
    pub(crate) column: i64,
    pub(crate) count: i64,
    pub(crate) lazy: *mut sift_abi::PgNode,
    pub(crate) index: *mut sift_abi::PgNode,
    pub(crate) clause: *mut sift_abi::PgNode,
    pub(crate) expression: *mut sift_abi::PgNode,
    pub(crate) context: *mut sift_abi::PgNode,
}
impl LazyIndex {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [lz, ix, ic, ep, cs] = [a.lazy, a.index, a.clause, a.expression, a.context];
        let ci = fd_get(lz, FD_SIFTSTARLAZY_CLOSE_INDEX);
        let oix = fd_ptr(lz, FD_SIFTSTARLAZY_INDEX);
        if ci != 0 && !oix.is_null() {
            pg::index_close(oix, 1)?;
        }
        let nkeys = fd_get(lz, FD_SIFTSTARLAZY_SPEC_NKEYS) as usize;
        let nc = a.column as usize;
        unsafe {
            ptr::copy_nonoverlapping(
                ic.cast::<u8>(),
                fd_addr(lz, FD_SIFTSTARLAZY_IDX_COL).cast::<u8>(),
                nkeys * 2,
            );
            ptr::copy_nonoverlapping(
                ep.cast::<u8>(),
                fd_addr(lz, FD_SIFTSTARLAZY_KEY_EQ_PROC).cast::<u8>(),
                nkeys * 4,
            );
            if nc > 0 {
                ptr::copy_nonoverlapping(
                    cs.cast::<u8>(),
                    fd_addr(lz, FD_SIFTSTARLAZY_CONST_SKEY).cast::<u8>(),
                    nc * 72,
                ); // sizeof(ScanKeyData) = 72
            }
        }
        fd_set(lz, FD_SIFTSTARLAZY_SPEC_NCONST, nc as u64);
        fd_set_ptr(lz, FD_SIFTSTARLAZY_INDEX, ix);
        fd_set(lz, FD_SIFTSTARLAZY_CLOSE_INDEX, 1);
        fd_set(lz, FD_SIFTSTARLAZY_SPEC_DIR, a.count as u64);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ExpressionSafety {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) expression: *mut sift_abi::PgNode,
    pub(crate) raises: u64,
}
impl ExpressionSafety {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        a.raises = u64::from(safety_pred::planned_expr_may_raise_after_impl(
            a.root.cast(),
            a.expression,
            core::ptr::null_mut(),
        )?);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct JoinTests {
    pub(crate) count: i64,
    pub(crate) shape: *mut sift_abi::PgNode,
    pub(crate) tests: *mut sift_abi::PgNode,
    pub(crate) residuals: *mut sift_abi::PgNode,
    pub(crate) clauses: *mut sift_abi::PgList,
}
impl JoinTests {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let rs = fd_ptr(a.shape, FD_SIFTAGGJOINSHAPE_RESID);
        let fc = fd_ptr(a.shape, FD_SIFTAGGJOINSHAPE_FACT);
        let sr = fd_ptr(a.shape, FD_SIFTAGGJOINSHAPE_SERIES);
        let el = fd_ptr(a.shape, FD_SIFTAGGJOINSHAPE_ELEM);
        let nd = fd_get(a.shape, FD_SIFTAGGJOINSHAPE_ND);
        let ji = fd_ptr(fc, FD_RELOPTINFO_JOININFO);
        let sa = if !sr.is_null() {
            read::func_args(sr).cast::<c_void>()
        } else {
            core::ptr::null_mut()
        };
        *a = Self {
            shape: rs,
            tests: ji,
            residuals: sa.cast(),
            clauses: el.cast(),
            count: nd as i64,
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct DeferredSafety {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) expression: *mut sift_abi::PgNode,
    pub(crate) raises: u64,
}
impl DeferredSafety {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        a.raises = u64::from(safety_pred::planned_expr_may_raise_impl(
            a.root.cast(),
            a.expression,
        )?);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct Dimension {
    pub(crate) count: i64,
    pub(crate) shape: *mut sift_abi::PgNode,
    pub(crate) join_info: *mut sift_abi::PgNode,
}
impl Dimension {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let dim_base = (fd_addr(a.shape, FD_SIFTAGGJOINSHAPE_DIM)) as usize as u64;
        let d = (dim_base + (a.count as u64) * 384) as usize as *mut sift_abi::PgNode;
        let on = fd_ptr(d, FD_SIFTAGGJOINDIM_ON);
        let rel = fd_ptr(d, FD_SIFTAGGJOINDIM_REL);
        let nk = fd_get(d, FD_SIFTAGGJOINDIM_NKEYS);
        let ji = fd_ptr(rel, FD_RELOPTINFO_JOININFO);
        *a = Self {
            shape: on,
            join_info: ji,
            count: nk as i64,
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ProbeSafety {
    pub(crate) dimension: i64,
    pub(crate) key: i64,
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) shape: *mut sift_abi::PgNode,
    pub(crate) quals: *mut sift_abi::PgNode,
    pub(crate) raises: u64,
}
impl ProbeSafety {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let dim_base = (fd_addr(a.shape, FD_SIFTAGGJOINSHAPE_DIM)) as usize as u64;
        let d = (dim_base + (a.dimension as u64) * 384) as usize as *mut sift_abi::PgNode;
        let pr = arr_rw(
            fd_addr(d, FD_SIFTAGGJOINDIM_PROBE),
            8,
            a.key as u64,
            false,
            0,
        ) as usize as *mut sift_abi::PgNode;
        a.raises = u64::from(safety_pred::planned_expr_may_raise_after_impl(
            a.root.cast(),
            pr,
            a.quals,
        )?);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct HasTests {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) present: u64,
}
impl HasTests {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        a.present = u64::from(fd_get(a.plan, FD_AGGPLAN_TESTS) != 0);
        Ok(())
    }
}
