//! Helper walkers (`cte_target`, `lateral_nonempty_rarg`, `walk_from_props`,
//! `post_srf_whole_reader`, `child_outputs`) split from `read_engine`.

use crate::cte_plan::JOIN_KIND_FULL;
use crate::cte_plan::JOIN_KIND_INNER;
use crate::cte_plan::JOIN_KIND_LEFT;
use crate::cte_plan::JOIN_KIND_RIGHT;
use crate::cte_plan::left_engine::run_left_nonempty_walk;
use crate::cte_plan::left_engine::run_left_spine_ok;
use crate::cte_plan::left_spine::SPINE_PROOF_NONEMPTY;
use crate::cte_plan::pg::EX_FOLD_DEPTH;
use crate::cte_plan::pg::EX_REPLACES;
use crate::cte_plan::pg::EX_VOLATILE;
use crate::cte_plan::pg::PG_CTE;
use crate::cte_plan::pg::PG_EXPR;
use crate::cte_plan::pg::PG_FIELDS;
use crate::cte_plan::pg::PG_RTE;
use crate::cte_plan::pg::PgAstExt;
use crate::cte_plan::pg::PgAstHost;
use crate::cte_plan::pg::RF_HAS_SEC;
use crate::cte_plan::pg::RF_LATERAL;
use crate::cte_plan::pg::RF_SELF_REF;
use crate::cte_plan::pg::RK_CTE;
use crate::cte_plan::pg::RK_FUNCTION;
use crate::cte_plan::pg::RK_SUBQUERY;
use crate::cte_plan::pg::TAG_CONST;
use crate::cte_plan::pg::TAG_FROM;
use crate::cte_plan::pg::TAG_JOIN;
use crate::cte_plan::pg::TAG_REF;
use crate::cte_plan::read_engine::REXT_CHILD_COLS;
use crate::cte_plan::read_engine::REXT_FOLDED_Q;
use crate::cte_plan::read_engine::REXT_HAS_LHS_VAR;
use crate::cte_plan::read_engine::REXT_LHS_RELS;
use crate::cte_plan::read_engine::REXT_POST_SRF_CHECK;
use crate::cte_plan::read_engine::REXT_SUB_QUALS_OK;
use crate::cte_plan::read_engine::ReadEngine;
use crate::cte_plan::read_engine::ReaderCols;
use crate::cte_plan::read_engine::ReaderOutputs;
use crate::cte_plan::read_engine::bms_to_vec;
use crate::cte_plan::read_walk::RT_LOCAL_UNCOND_W;
use crate::cte_plan::read_walk::RT_UNCOND;
use crate::cte_plan::read_walk::RT_UNCOND_W;
use crate::cte_plan::read_walk_from::lateral_rarg_subquery_step;
use crate::cte_plan::read_walk_from::post_srf_reader_shape_ok;

fn is_const_true_or_null<H: PgAstHost>(h: &mut H, n: u64) -> Result<bool, H::Error> {
    Ok(n == 0 || (h.tag(n)? == TAG_CONST && h.pg(PG_FIELDS, n, 0, 6)?[3] != 0))
}

impl ReadEngine {
    pub(crate) fn cte_target<H: PgAstHost>(&self, h: &mut H, rte: u64) -> Result<u64, H::Error> {
        let ri = h.pg(PG_RTE, rte, 0, 0)?;
        if (ri[0] & 0xF) != RK_CTE || (ri[0] & RF_SELF_REF) != 0 {
            return Ok(0);
        }
        let lvl = ri[2] as usize;
        if lvl >= self.stack.len() {
            return Ok(0);
        }
        let owner = self.stack[lvl];
        let ctes = h.qinfo2(owner)?[1];
        let n = h.list_len(ctes)?;
        for i in 0..n {
            let cte = h.list_nth(ctes, i)?;
            if (h.pg(PG_CTE, cte, rte, 0)?[0] & 8) != 0 {
                return Ok(cte);
            }
        }
        Ok(0)
    }

    pub(crate) fn lateral_nonempty_rarg<H: PgAstHost>(
        &self,
        h: &mut H,
        q: u64,
        larg: u64,
        n: u64,
    ) -> Result<bool, H::Error> {
        if n == 0 {
            return Ok(false);
        }
        let t = h.tag(n)?;
        if t == TAG_JOIN {
            let jf = h.pg(PG_FIELDS, n, 0, 2)?;
            return Ok(
                jf[0] as u32 == JOIN_KIND_LEFT && self.lateral_nonempty_rarg(h, q, larg, jf[1])?
            );
        }
        if t != TAG_REF {
            return Ok(false);
        }
        let lhs = h.ext(REXT_LHS_RELS, larg, 0, 0, &[], &[], &mut [])?[0];
        if lhs == 0 {
            return Ok(false);
        }
        let rti = h.pg(PG_FIELDS, n, 0, 0)?[0] as i32;
        let Some(mut ri) = h.rt_fetch(q, rti)? else {
            return Ok(false);
        };
        for depth in 0..64 {
            let rf = ri[0];
            if (rf & 0xF) == RK_FUNCTION {
                if (depth == 0 && (rf & RF_LATERAL) == 0) || (rf & RF_HAS_SEC) != 0 {
                    return Ok(false);
                }
                let fr = h.pg(PG_EXPR, ri[1], depth as u64, EX_FOLD_DEPTH)?;
                if fr[0] == 0 {
                    return Ok(false);
                }
                let mut st_args = Vec::with_capacity(self.stack.len() + 2);
                st_args.push(lhs);
                st_args.push(ri[3]);
                st_args.extend_from_slice(&self.stack);
                let ok = h.ext(REXT_HAS_LHS_VAR, q, fr[1], depth, &st_args, &[], &mut [])?[0] != 0;
                return Ok(ok);
            }
            if (rf & 0xF) != RK_SUBQUERY || (rf & RF_LATERAL) == 0 || (rf & RF_HAS_SEC) != 0 {
                return Ok(false);
            }
            let sub = h.ext(REXT_FOLDED_Q, ri[1], 0, 0, &[], &[], &mut [])?[0];
            if sub == 0 {
                return Ok(false);
            }
            let sqi = h.qinfo(sub)?;
            let sjt_q = if sqi[2] != 0 {
                h.pg(PG_FIELDS, sqi[2], 0, 1)?[1]
            } else {
                0
            };
            let vol = h.expr_bool(EX_VOLATILE, sub, 0)?;
            let sq_ok =
                sqi[2] != 0 && h.ext(REXT_SUB_QUALS_OK, sjt_q, 0, 0, &[], &[], &mut [])?[0] != 0;
            let step = lateral_rarg_subquery_step(depth, sqi[0], vol, sq_ok);
            if step != 2 {
                return Ok(step == 1);
            }
            let fl = h.pg(PG_FIELDS, sqi[2], 0, 1)?[0];
            let irti = h.pg(PG_FIELDS, h.list_nth(fl, 0)?, 0, 0)?[0] as i32;
            let Some(next_ri) = h.rt_fetch(sub, irti)? else {
                return Ok(false);
            };
            if (next_ri[0] & 0xF) != RK_FUNCTION && sjt_q != 0 {
                return Ok(false);
            }
            ri = next_ri;
        }
        Ok(false)
    }

    pub(crate) fn walk_from_props<H: PgAstHost>(
        &self,
        h: &mut H,
        q: u64,
        n: u64,
        flags: u8,
        rt_flags: &mut [u8],
    ) -> Result<(), H::Error> {
        if n == 0 {
            return Ok(());
        }
        let t = h.tag(n)?;
        if t == TAG_REF {
            let rti = h.pg(PG_FIELDS, n, 0, 0)?[0] as usize;
            if rti >= 1 && rti < rt_flags.len() {
                rt_flags[rti] = flags;
            }
        } else if t == TAG_FROM {
            let ff = h.pg(PG_FIELDS, n, 0, 1)?;
            if ff[1] == 0 && h.list_len(ff[0])? == 1 {
                let c0 = h.list_nth(ff[0], 0)?;
                self.walk_from_props(h, q, c0, flags, rt_flags)?;
            }
        } else if t == TAG_JOIN {
            let jf = h.pg(PG_FIELDS, n, 0, 2)?;
            let jk = jf[0] as u32;
            let (larg, rarg, quals) = (jf[1], jf[2], jf[3]);
            match jk {
                JOIN_KIND_FULL => {
                    self.walk_from_props(h, q, larg, flags, rt_flags)?;
                    self.walk_from_props(h, q, rarg, flags, rt_flags)?;
                }
                JOIN_KIND_LEFT => {
                    self.walk_from_props(h, q, larg, flags, rt_flags)?;
                    if (flags & RT_UNCOND) != 0 {
                        let left_ok = (is_const_true_or_null(h, quals)?
                            && run_left_nonempty_walk(
                                h,
                                q,
                                &self.stack,
                                larg,
                                SPINE_PROOF_NONEMPTY,
                                &[],
                            )?)
                            || run_left_spine_ok(h, q, &self.stack, n)?;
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
                    if wmask != 0
                        && is_const_true_or_null(h, quals)?
                        && self.lateral_nonempty_rarg(h, q, larg, rarg)?
                    {
                        self.walk_from_props(h, q, larg, wmask, rt_flags)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn post_srf_whole_reader<H: PgAstHost>(
        &self,
        h: &mut H,
        q: u64,
        f: u64,
        rti: i32,
        whole: bool,
        grouped_bounds: bool,
        rconds: u64,
    ) -> Result<bool, H::Error> {
        let qi = h.qinfo(q)?;
        let fi = h.qinfo(f)?;
        let bi = h.qinfo(self.body)?;
        let f_fl = if fi[2] != 0 {
            h.pg(PG_FIELDS, fi[2], 0, 1)?[0]
        } else {
            0
        };
        let from_rti = if h.list_len(f_fl)? == 1 {
            let f0 = h.list_nth(f_fl, 0)?;
            if h.tag(f0)? == TAG_REF {
                h.pg(PG_FIELDS, f0, 0, 0)?[0] as i32
            } else {
                0
            }
        } else {
            0
        };
        let f_hav = h.qinfo2(f)?[2];
        let hav_rep = f_hav != 0 && h.expr_bool(EX_REPLACES, f_hav, 0)?;
        if !post_srf_reader_shape_ok(
            whole,
            self.sess.rest_raises,
            self.sess.where_raises,
            !self.sess.raising.is_empty(),
            rconds != 0,
            hav_rep,
            grouped_bounds,
            qi[0],
            fi[0],
            from_rti,
            rti,
            bi[0],
        ) {
            return Ok(false);
        }
        Ok(h.ext(
            REXT_POST_SRF_CHECK,
            f,
            rconds,
            rti,
            &[self.body],
            &[],
            &mut [],
        )?[0]
            != 0)
    }

    pub(crate) fn child_outputs<H: PgAstHost>(
        &self,
        h: &mut H,
        f: u64,
        rti: i32,
        parent: &ReaderOutputs,
    ) -> Result<ReaderOutputs, H::Error> {
        let p = h.ext(
            REXT_CHILD_COLS,
            f,
            parent.possible.bms_ptr,
            rti,
            &[u64::from(parent.possible.all), 0],
            &[],
            &mut [],
        )?;
        let poss = ReaderCols {
            cols: bms_to_vec(h, p[0])?,
            bms_ptr: p[0],
            all: p[1] != 0,
        };
        let guar = if !self.sess.raising.is_empty() {
            let g = h.ext(
                REXT_CHILD_COLS,
                f,
                parent.guaranteed.bms_ptr,
                rti,
                &[u64::from(parent.guaranteed.all), 1],
                &[],
                &mut [],
            )?;
            ReaderCols {
                cols: bms_to_vec(h, g[0])?,
                bms_ptr: g[0],
                all: g[1] != 0,
            }
        } else {
            poss.clone()
        };
        Ok(ReaderOutputs {
            guaranteed: guar,
            possible: poss,
        })
    }
}
