//! Helper walkers (`cte_target`, `lateral_nonempty_rarg`, `walk_from_props`,
//! `post_srf_whole_reader`, `child_outputs`) split from `read_engine`.

use super::read_engine::{ReadEngine, ReaderCols, ReaderHost, ReaderOutputs};
use crate::cte_plan::read_walk::{RT_LOCAL_UNCOND_W, RT_UNCOND, RT_UNCOND_W};
use crate::cte_plan::read_walk_from::{PostSrfReaderShapeOkArgs, lateral_rarg_subquery_step, post_srf_reader_shape_ok};
use crate::cte_plan::{JOIN_KIND_FULL, JOIN_KIND_INNER, JOIN_KIND_LEFT, JOIN_KIND_RIGHT};
use sift_plan_ir::cte_leaf_consts::{NK_CONST, NK_FROM, NK_JOIN, NK_RTR};
use sift_plan_ir::pg_ast::{
    PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_LATERAL, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgAstRead,
    find_cte_by_name, rte_at,
};

impl<N: Copy + Eq + std::hash::Hash + std::fmt::Debug> ReadEngine<N> {
    pub(super) fn cte_target<H: ReaderHost<N>>(&self, h: &H, rte: Option<N>) -> Option<N> {
        let ast = h.ast();
        let ri = ast.rte_info(rte);
        if ri.kind != PG_RTE_CTE || ri.flags & PG_RTE_SELF_REF != 0 {
            return None;
        }
        let owner = *self.stack.get(ri.ctelevelsup as usize)?;
        find_cte_by_name(&ast, owner, &ri.ctename)?.0
    }
    pub(crate) fn lateral_nonempty_rarg<H: ReaderHost<N>>(
        &self,
        h: &H,
        q: Option<N>,
        larg: Option<N>,
        n: Option<N>,
    ) -> Result<bool, H::Error> {
        if n.is_none() {
            return Ok(false);
        }
        let t = h.ast().node_kind(n);
        if t == NK_JOIN {
            let jf = h.ast().join_info(n);
            return Ok(jf.jtype as u32 == JOIN_KIND_LEFT && self.lateral_nonempty_rarg(h, q, larg, jf.a)?);
        }
        if t != NK_RTR {
            return Ok(false);
        }
        let lhs = h.lhs_rels(larg)?;
        if lhs.is_none() {
            return Ok(false);
        }
        let rti = h.ast().join_info(n).rti;
        let Some(mut rte) = rte_at(&h.ast(), q, rti as u32).flatten() else {
            return Ok(false);
        };
        for depth in 0..64 {
            let ri = h.ast().rte_info(Some(rte));
            let rf = ri.flags;
            if ri.kind == PG_RTE_FUNCTION {
                if (depth == 0 && (rf & PG_RTE_LATERAL) == 0) || (rf & PG_RTE_SEC_QUALS) != 0 {
                    return Ok(false);
                }
                let Some(folded) = h.fold_constants(ri.aux, depth)? else { return Ok(false) };
                return h.has_lhs_var(q, folded, depth, lhs, Some(rte), &self.stack);
            }
            if ri.kind != PG_RTE_SUBQUERY || (rf & PG_RTE_LATERAL) == 0 || (rf & PG_RTE_SEC_QUALS) != 0 {
                return Ok(false);
            }
            let sub = h.folded_q(ri.subquery)?;
            if sub.is_none() {
                return Ok(false);
            }
            let sqi = h.ast().query_info(sub);
            let sjt_q = if sqi.jointree.is_some() { h.ast().join_info(sqi.jointree).quals } else { None };
            let vol = h.ast().contain_volatile(sub)?;
            let sq_ok = sqi.jointree.is_some() && h.sub_quals_ok(sjt_q)?;
            let step = lateral_rarg_subquery_step(depth, h.flags(sub), vol, sq_ok);
            if step != 2 {
                return Ok(step == 1);
            }
            let fl = h.ast().join_info(sqi.jointree).a;
            let irti = h.ast().join_info(h.ast().list_nth(fl, 0)).rti;
            let Some(next_ri) = rte_at(&h.ast(), sub, irti as u32).flatten() else {
                return Ok(false);
            };
            if h.ast().rte_info(Some(next_ri)).kind != PG_RTE_FUNCTION && sjt_q.is_some() {
                return Ok(false);
            }
            rte = next_ri;
        }
        Ok(false)
    }

    pub(crate) fn walk_from_props<H: ReaderHost<N>>(
        &self,
        h: &H,
        q: Option<N>,
        n: Option<N>,
        flags: u8,
        rt_flags: &mut [u8],
    ) -> Result<(), H::Error> {
        if n.is_none() {
            return Ok(());
        }
        let t = h.ast().node_kind(n);
        if t == NK_RTR {
            let rti = h.ast().join_info(n).rti as usize;
            if rti >= 1 && rti < rt_flags.len() {
                rt_flags[rti] = flags;
            }
        } else if t == NK_FROM {
            let ff = h.ast().join_info(n);
            if ff.quals.is_none()
                && let Some(c0) = h.ast().list_single(ff.a)
            {
                self.walk_from_props(h, q, c0, flags, rt_flags)?;
            }
        } else if t == NK_JOIN {
            let jf = h.ast().join_info(n);
            let jk = jf.jtype as u32;
            let (larg, rarg, quals) = (jf.a, jf.b, jf.quals);
            let on_true =
                || Ok::<_, H::Error>(quals.is_none() || (h.ast().node_kind(quals) == NK_CONST && h.true_const(quals)?));
            match jk {
                JOIN_KIND_FULL => {
                    self.walk_from_props(h, q, larg, flags, rt_flags)?;
                    self.walk_from_props(h, q, rarg, flags, rt_flags)?;
                }
                JOIN_KIND_LEFT => {
                    self.walk_from_props(h, q, larg, flags, rt_flags)?;
                    if (flags & RT_UNCOND) != 0 {
                        let left_ok = (on_true()? && h.left_nonempty(q, &self.stack, larg)?)
                            || h.left_spine(q, &self.stack, n)?;
                        if left_ok {
                            self.walk_from_props(h, q, rarg, flags, rt_flags)?;
                        }
                    }
                }
                JOIN_KIND_RIGHT => {
                    self.walk_from_props(h, q, rarg, flags, rt_flags)?;
                }
                JOIN_KIND_INNER => {
                    let wmask = flags & (RT_UNCOND_W | RT_LOCAL_UNCOND_W);
                    if wmask != 0 && on_true()? && self.lateral_nonempty_rarg(h, q, larg, rarg)? {
                        self.walk_from_props(h, q, larg, wmask, rt_flags)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn post_srf_whole_reader<H: ReaderHost<N>>(
        &self,
        h: &H,
        q: Option<N>,
        f: Option<N>,
        rti: i32,
        whole: bool,
        grouped_bounds: bool,
        rconds: Option<N>,
    ) -> Result<bool, H::Error> {
        let fi = h.ast().query_info(f);
        let f_fl = h.ast().join_info(fi.jointree).a;
        let from_rti = if let Some(f0) = h.ast().list_single(f_fl)
            && h.ast().node_kind(f0) == NK_RTR
        {
            h.ast().join_info(f0).rti
        } else {
            0
        };
        let f_hav = fi.having;
        let hav_rep = f_hav.is_some() && h.replaces(f_hav)?;
        if !post_srf_reader_shape_ok(PostSrfReaderShapeOkArgs {
            whole,
            rest_raises: self.sess.rest_raises,
            where_raises: self.sess.where_raises,
            has_raising: !self.sess.raising.is_empty(),
            has_rconds: rconds.is_some(),
            having_replaces: hav_rep,
            grouped_bounds,
            q_flags: h.flags(q),
            f_flags: h.flags(f),
            from_rti,
            rti,
            body_flags: h.flags(self.body),
        }) {
            return Ok(false);
        }
        h.post_srf_check(f, rconds, rti, self.body)
    }

    pub(crate) fn child_outputs<H: ReaderHost<N>>(
        &self,
        h: &H,
        f: Option<N>,
        rti: i32,
        parent: &ReaderOutputs<N>,
    ) -> Result<ReaderOutputs<N>, H::Error> {
        let child = |cols: &ReaderCols<N>, guar| {
            let (bms_ptr, all) = h.child_cols(f, cols.bms_ptr, rti, cols.all, guar)?;
            let cols = h.ast().bms_members(bms_ptr).into_iter().map(|v| v as i32).collect();
            Ok::<_, H::Error>(ReaderCols { cols, bms_ptr, all })
        };
        let possible = child(&parent.possible, false)?;
        let guaranteed = if self.sess.raising.is_empty() { possible.clone() } else { child(&parent.guaranteed, true)? };
        Ok(ReaderOutputs { guaranteed, possible })
    }
}
