#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{host_op, new_node, pack, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

#[derive(Default)]
pub(crate) struct BlockingPath {
    pub(crate) root: *mut c_void,
    pub(crate) path: *mut c_void,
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
        let wi = u2p(invoke::call!(sift_agg_join_whole_input, ptr_ptr, p2u(p))?);
        if invoke::call!(sift_agg_join_is_sip_path, bool_ptr, p2u(p))? != 0 {
            a.kind = 0;
        } else if !wi.is_null() {
            let blk = invoke::call!(
                sift_agg_join_whole_input_block,
                bool_ptr_ptr_bool,
                p2u(rt),
                p2u(p),
                u64::from(nb)
            )?;
            *a = Self {
                root: wi,
                kind: 2,
                blocking: blk,
                ..Default::default()
            };
        } else if invoke::call!(sift_agg_join_scan_path, bool_ptr, p2u(p))? != 0 {
            let pr = crate::plan::host::inlines::sift_agg_join_rels_of(p);
            a.kind = u64::from(
                crate::plan::host::client::bitmap(pr.cast())
                    .equals(crate::plan::host::client::bitmap(dr.cast()))
                    && (!nb
                        || invoke::call!(
                            sift_agg_join_subquery_blocking,
                            bool_ptr_ptr,
                            p2u(rt),
                            p2u(p)
                        )? != 0),
            );
        } else if matches!(pt, 11 | 13) {
            read_fields!(
                p,
                ou = FD_JOINPATH_OUTERJOINPATH,
                inn = FD_JOINPATH_INNERJOINPATH,
                jri = FD_JOINPATH_JOINRESTRICTINFO,
                jt = FD_JOINPATH_JOINTYPE
            );
            if pt == 13 && !crate::plan::host::inlines::sift_agg_join_hash_outer_first(p) {
                *a = Self {
                    root: u2p(inn),
                    kind: 2,
                    ..Default::default()
                };
            } else {
                let blk = (pt == 13
                    && !crate::plan::host::inlines::sift_agg_join_keeps_side(jt, true))
                    || nb
                    || invoke::call!(
                        sift_agg_join_path_raises,
                        bool_ptr_ptr_ptr,
                        p2u(rt),
                        inn,
                        jri
                    )? != 0;
                *a = Self {
                    root: u2p(ou),
                    kind: 2,
                    blocking: u64::from(blk),
                    ..Default::default()
                };
            }
        } else if pt == 12 {
            let ou = fd_get(p, FD_JOINPATH_OUTERJOINPATH);
            let blk = !crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(p)?;
            *a = Self {
                root: u2p(ou),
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
    pub(crate) root: *mut c_void,
    pub(crate) paths: *mut c_void,
    pub(crate) need_block: u64,
}
impl OwnedPaths {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let ow = u2p(invoke::call!(
            sift_agg_join_own_paths,
            ptr_ptr_ptr,
            p2u(a.root),
            p2u(a.paths)
        )?);
        let nb = invoke::call!(sift_agg_join_need_block, bool_ptr, p2u(a.root))?;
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
    pub(crate) root: *mut c_void,
    pub(crate) shape: *mut c_void,
}
impl ProbeQuals {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let jt = u2p(fd_get(
            u2p(fd_get(a.root, FD_PLANNERINFO_PARSE)),
            FD_QUERY_JOINTREE,
        ));
        let jq = if !jt.is_null() {
            u2p(fd_get(jt, FD_FROMEXPR_QUALS))
        } else {
            ptr::null_mut()
        };
        let mut qs = if !jq.is_null() {
            pg_leaf::copy_list(pg_leaf::ast_ands_implicit(jq)?)?
        } else {
            ptr::null_mut()
        };
        let bri = u2p(fd_get(
            u2p(fd_get(a.shape, FD_SIFTAGGJOINSHAPE_FACT)),
            FD_RELOPTINFO_BASERESTRICTINFO,
        ));
        if !bri.is_null() {
            let ac = pg_leaf::ast_actual_clauses(bri, 0)?;
            qs = pg_leaf::concat(qs, ac)?;
        }
        a.root = if !qs.is_null() {
            pg_leaf::ast_ands_explicit(qs)?
        } else {
            ptr::null_mut()
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct DimensionQuals {
    pub(crate) root: *mut c_void,
    pub(crate) dimension: *mut c_void,
    pub(crate) quals: *mut c_void,
    pub(crate) raises: u64,
}
impl DimensionQuals {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [rt, d, pq] = [a.root, a.dimension, a.quals];
        let [on, nk] = fd_batch(d, [FD_SIFTAGGJOINDIM_ON, FD_SIFTAGGJOINDIM_NKEYS]);
        let mut rz = invoke::call!(agg_rinfos_may_raise, bool_ptr, on)? != 0
            && invoke::call!(agg_planned_rinfos_may_raise, bool_ptr_ptr, p2u(rt), on)? != 0;
        let probes = fd_addr(d, FD_SIFTAGGJOINDIM_PROBE);
        for k in 0..nk as i64 {
            let pr = arr_rw(probes, 8, k as u64, false, 0);
            rz |= crate::ile::safety_pred::planned_expr_may_raise_after_impl(
                rt.cast(),
                pr as *mut _,
                pq,
            )?;
        }
        a.raises = u64::from(rz);

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ElementColumn {
    pub(crate) shape: *mut c_void,
    pub(crate) found: u64,
}
impl ElementColumn {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        read_fields!(
            a.shape,
            el = FD_SIFTAGGJOINSHAPE_ELEM_LEFT,
            elem = FD_SIFTAGGJOINSHAPE_ELEM,
            resid = FD_SIFTAGGJOINSHAPE_RESID
        );
        let bri = fd_get(u2p(elem), FD_RELOPTINFO_BASERESTRICTINFO);
        let ok = !(el != 0 && bri != 0);
        a.found = u64::from(ok);
        if ok {
            let nw = pg_leaf::concat_unique(u2p(resid), u2p(bri))?;
            fd_set(a.shape, FD_SIFTAGGJOINSHAPE_RESID, p2u(nw));
        }

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Coercion {
    pub(crate) node: *mut c_void,
    pub(crate) present: u64,
    pub(crate) type_id: u64,
}
impl Coercion {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let n = a.node;
        if node_tags(n, false).1 == 13 {
            let [arg, bt] = fd_batch(n, [FD_BOOLEANTEST_ARG, FD_BOOLEANTEST_BOOLTESTTYPE]);
            *a = Self {
                node: u2p(arg),
                present: 1,
                type_id: bt,
            };
        } else if pg_leaf::ast_is_not(n) != 0 {
            let arg = pg_leaf::ast_not_arg(n);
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
    pub(crate) plan: *mut c_void,
    pub(crate) clause: *mut c_void,
    pub(crate) rest: *mut c_void,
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
        if unsafe { !(*rs.cast::<*mut c_void>()).is_null() } {
            unsafe { *rs.cast::<*mut c_void>() = ptr::null_mut() };
            a.plan = ptr::null_mut();
            return Ok(());
        }
        let dc = u2p(invoke::call!(sift_agg_unnest_path_doc, ptr_ptr, p2u(c))?);
        let rel_nn = fd_get(u2p(fd_get(p, FD_AGGPLAN_REL)), FD_RELOPTINFO_NOTNULLATTNUMS);
        let nb = node_tags(dc, false).1 != 6
            || !crate::plan::host::client::bitmap(u2p(rel_nn).cast())
                .member((read::var_attno(dc as u64) as i64) as i32);
        let mut ar = ptr::null_mut();
        for i in 0..list_length(fl.cast()) as i64 {
            let f = u2p(list_ptr(fl.cast(), i));
            let [opno, fargs] = fd_batch(f, [FD_OPEXPR_OPNO, FD_OPEXPR_ARGS]);
            let fa0 = u2p(list_ptr(u2p(fargs).cast(), 0));
            let bf = pg_leaf::bool_const(0, 0)?;
            let eqf = pg_leaf::make_op(opno, 16, 0, fa0, bf, 0, 0, 0)?;
            let nt = make_null_test(pg_leaf::ast_copy(fa0)?, 0)?;
            let l2 = pg_leaf::list2(eqf, nt)?;
            ar = pg_leaf::append(ar, pg_leaf::bool_expr(1, l2, -1)?)?;
        }
        a.plan = if ps == 6 {
            pg_leaf::list1(pg_leaf::ast_make_or(ar)?)?
        } else if ps == 2 {
            let orc = pg_leaf::ast_make_or(ar)?;
            if !nb {
                pg_leaf::list1(orc)?
            } else {
                let nt = make_null_test(pg_leaf::ast_copy(dc)?, 1)?;
                let q = u2p(invoke::call!(
                    sift_agg_index_qual,
                    ptr_ptr_ptr,
                    p2u(p),
                    p2u(nt)
                )?);
                if !q.is_null() {
                    pg_leaf::list2(orc, q)?
                } else {
                    ptr::null_mut()
                }
            }
        } else if ps == 5 {
            let ws = fd_get(p, FD_AGGPLAN_IN_FILTER);
            fd_set(p, FD_AGGPLAN_IN_FILTER, 1);
            let q = if nb {
                let nt = make_null_test(pg_leaf::ast_copy(dc)?, 0)?;
                u2p(invoke::call!(
                    sift_agg_index_qual,
                    ptr_ptr_ptr,
                    p2u(p),
                    p2u(nt)
                )?)
            } else {
                ptr::null_mut()
            };
            fd_set(p, FD_AGGPLAN_IN_FILTER, ws);
            if !nb {
                fl
            } else if !q.is_null() {
                let l2 = pg_leaf::list2(pg_leaf::ast_ands_explicit(fl)?, q)?;
                pg_leaf::list1(pg_leaf::ast_make_or(l2)?)?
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
    pub(crate) plan: *mut c_void,
    pub(crate) clause: *mut c_void,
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
        let pt = u2p(invoke::call!(
            sift_agg_unnest_path_members,
            ptr_ptr_ptr,
            p2u(c),
            p2u((&mut rs as *mut *mut c_void).cast())
        )?);
        let op0 = u2p(list_ptr(pt.cast(), 0));
        let op1 = u2p(crate::plan::host::client::list_ptr(
            u2p(read::op_args(op0 as u64)).cast(),
            0,
        ));
        let dc = u2p(crate::plan::host::client::list_ptr(
            u2p(read::op_args(op1 as u64)).cast(),
            0,
        ));
        let lst = if !rs.is_null() {
            pg_leaf::append(pt, rs)?
        } else {
            pt
        };
        let hd = new_node(
            10,
            [
                (FD_BOOLEANTEST_ARG, p2u(pg_leaf::ast_ands_explicit(lst)?)),
                (FD_BOOLEANTEST_BOOLTESTTYPE, 0),
                (FD_BOOLEANTEST_LOCATION, (-1i64) as u64),
            ],
        )?;
        let rel_nn = fd_get(u2p(fd_get(p, FD_AGGPLAN_REL)), FD_RELOPTINFO_NOTNULLATTNUMS);
        let res = if node_tags(dc, false).1 == 6
            && crate::plan::host::client::bitmap(u2p(rel_nn).cast())
                .member((read::var_attno(dc as u64) as i64) as i32)
        {
            hd
        } else {
            let nd = pg_leaf::make_or_copy(12, core::ptr::null_mut())?;
            let nc = pg_leaf::null_const(16, -1, 0)?;
            let nt = make_null_test(pg_leaf::ast_copy(dc)?, 0)?;
            fd_set_batch(
                nd,
                [
                    (FD_CASEWHEN_EXPR, p2u(nt)),
                    (FD_CASEWHEN_RESULT, p2u(nc)),
                    (FD_CASEWHEN_LOCATION, (-1i64) as u64),
                ],
            );
            let vl = pg_leaf::make_or_copy(11, core::ptr::null_mut())?;
            fd_set_batch(
                vl,
                [
                    (FD_CASEEXPR_CASETYPE, 16),
                    (FD_CASEEXPR_ARGS, p2u(pg_leaf::list1(nd)?)),
                    (FD_CASEEXPR_DEFRESULT, p2u(hd)),
                    (FD_CASEEXPR_LOCATION, (-1i64) as u64),
                ],
            );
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
    pub(crate) index: *mut c_void,
    pub(crate) family: u64,
    pub(crate) collation: u64,
}
impl IndexColumn {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ap = SiftApArgs::default();

        host_op!(ap, star_exec, u = [2], p = [a.index], i = [2])?;
        let idx = a.column as u64;
        *a = Self {
            family: arr_rw(ap.p[3], 4, idx, false, 0),
            collation: arr_rw(ap.p[2], 4, idx, false, 0),
            column: arr_rw(ap.p[0], 2, idx, false, 1) as i64,
            ..Default::default()
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ScanKey {
    pub(crate) column: i64,
    pub(crate) key: *mut c_void,
    pub(crate) constant: *mut c_void,
    pub(crate) procedure: u64,
    pub(crate) collation: u64,
}
impl ScanKey {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        read_fields!(
            a.constant,
            cv = FD_CONST_CONSTVALUE,
            bv = FD_CONST_CONSTBYVAL,
            cl = FD_CONST_CONSTLEN
        );
        let dc = pg_leaf::copy_datum(cv, bv as i64, cl as i64)?;
        bridge::init_equal_key(a.key, a.column, a.collation, a.procedure, dc)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct PlannedVar {
    pub(crate) state: *mut c_void,
    pub(crate) variable: *mut c_void,
}
impl PlannedVar {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [ps, v] = [a.state, a.variable];
        let pl = u2p(fd_get(ps, FD_PLANSTATE_PLAN));
        let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
        if !v.is_null() && node_tags(pl, false).2 == 19 && read::var_no(v as u64) == idx_var {
            let te = pg_leaf::ast_tle_by_resno(
                u2p(fd_get(pl, FD_INDEXONLYSCAN_INDEXTLIST)),
                read::var_attno(v as u64) as i64,
            );
            if !te.is_null() {
                let (_, tg, _, _, e) = node_tags(u2p(read::tle_expr(te as u64)), true);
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
    pub(crate) index: *mut c_void,
    pub(crate) types: *mut c_void,
    pub(crate) families: *mut c_void,
}
impl IndexMetadata {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ap = SiftApArgs::default();

        host_op!(ap, star_exec, u = [2], p = [a.index], i = [2])?;
        *a = Self {
            index: ap.p[0],
            types: ap.p[2],
            families: pb_cb(12),
            count: (ap.u[0] & 0xFFFF_FFFF) as i32 as i64,
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct LazyIndex {
    pub(crate) column: i64,
    pub(crate) count: i64,
    pub(crate) lazy: *mut c_void,
    pub(crate) index: *mut c_void,
    pub(crate) clause: *mut c_void,
    pub(crate) expression: *mut c_void,
    pub(crate) context: *mut c_void,
}
impl LazyIndex {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [lz, ix, ic, ep, cs] = [a.lazy, a.index, a.clause, a.expression, a.context];
        let [ci, oix] = fd_batch(lz, [FD_SIFTSTARLAZY_CLOSE_INDEX, FD_SIFTSTARLAZY_INDEX]);
        if ci != 0 && oix != 0 {
            pg_leaf::index_close(u2p(oix), 1)?;
        }
        let nk = fd_get(fd_addr(lz, FD_SIFTSTARLAZY_SPEC), FD_SIFTAGGSPEC_NKEYS) as usize; // wait: SiftStarLazy.spec.nkeys!
        let _ = nk;
        // Forward to existing `sift_star_lazy_set_index`? No, this IS `sift_star_lazy_set_index`!
        // Read `lz->spec.nkeys` via FD_SIFTSTARLAZY_SPEC_NKEYS and copy!
        let nkeys = fd_get(lz, FD_SIFTSTARLAZY_SPEC_NKEYS) as usize;
        let nc = a.column as usize;
        // SAFETY: caller provides valid buffers of lengths `nkeys` and `nc`.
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
        fd_set_batch(
            lz,
            [
                (FD_SIFTSTARLAZY_SPEC_NCONST, nc as u64),
                (FD_SIFTSTARLAZY_INDEX, p2u(ix)),
                (FD_SIFTSTARLAZY_CLOSE_INDEX, 1),
                (FD_SIFTSTARLAZY_SPEC_DIR, a.count as u64),
            ],
        );

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ExpressionSafety {
    pub(crate) root: *mut c_void,
    pub(crate) expression: *mut c_void,
    pub(crate) raises: u64,
}
impl ExpressionSafety {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.raises = u64::from(crate::ile::safety_pred::planned_expr_may_raise_after_impl(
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
    pub(crate) shape: *mut c_void,
    pub(crate) tests: *mut c_void,
    pub(crate) residuals: *mut c_void,
    pub(crate) clauses: *mut sift_abi::PgList,
}
impl JoinTests {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        read_fields!(
            a.shape,
            rs = FD_SIFTAGGJOINSHAPE_RESID,
            fc = FD_SIFTAGGJOINSHAPE_FACT,
            sr = FD_SIFTAGGJOINSHAPE_SERIES,
            el = FD_SIFTAGGJOINSHAPE_ELEM,
            nd = FD_SIFTAGGJOINSHAPE_ND
        );
        let ji = fd_get(u2p(fc), FD_RELOPTINFO_JOININFO);
        let sa = if sr != 0 { read::func_args(sr) } else { 0 };
        *a = Self {
            shape: u2p(rs),
            tests: u2p(ji),
            residuals: u2p(sa),
            clauses: u2p(el).cast(),
            count: nd as i64,
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct DeferredSafety {
    pub(crate) root: *mut c_void,
    pub(crate) expression: *mut c_void,
    pub(crate) raises: u64,
}
impl DeferredSafety {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.raises = u64::from(crate::ile::safety_pred::planned_expr_may_raise_impl(
            a.root.cast(),
            a.expression,
        )?);

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Dimension {
    pub(crate) count: i64,
    pub(crate) shape: *mut c_void,
    pub(crate) join_info: *mut c_void,
}
impl Dimension {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        // Access `sh->dim[a.count]` using `FD_SIFTAGGJOINSHAPE_DIM` and `sizeof(SiftAggJoinDim)`
        let dim_base = p2u(fd_addr(a.shape, FD_SIFTAGGJOINSHAPE_DIM));
        let d = (dim_base + (a.count as u64) * 384) as usize as *mut c_void;

        read_fields!(
            d,
            on = FD_SIFTAGGJOINDIM_ON,
            rel = FD_SIFTAGGJOINDIM_REL,
            nk = FD_SIFTAGGJOINDIM_NKEYS
        );
        let ji = fd_get(u2p(rel), FD_RELOPTINFO_JOININFO);
        *a = Self {
            shape: u2p(on),
            join_info: u2p(ji),
            count: nk as i64,
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ProbeSafety {
    pub(crate) dimension: i64,
    pub(crate) key: i64,
    pub(crate) root: *mut c_void,
    pub(crate) shape: *mut c_void,
    pub(crate) quals: *mut c_void,
    pub(crate) raises: u64,
}
impl ProbeSafety {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        // Access `sh->dim[a.dimension]` using `FD_SIFTAGGJOINSHAPE_DIM` and `sizeof(SiftAggJoinDim)`
        let dim_base = p2u(fd_addr(a.shape, FD_SIFTAGGJOINSHAPE_DIM));
        let d = (dim_base + (a.dimension as u64) * 384) as usize as *mut c_void;

        let pr = arr_rw(
            fd_addr(d, FD_SIFTAGGJOINDIM_PROBE),
            8,
            a.key as u64,
            false,
            0,
        );
        a.raises = u64::from(crate::ile::safety_pred::planned_expr_may_raise_after_impl(
            a.root.cast(),
            pr as *mut _,
            a.quals,
        )?);

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct HasTests {
    pub(crate) plan: *mut c_void,
    pub(crate) present: u64,
}
impl HasTests {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        a.present = u64::from(fd_get(a.plan, FD_AGGPLAN_TESTS) != 0);
        Ok(())
    }
}
