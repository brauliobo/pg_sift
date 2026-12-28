//! Full safe-Rust engine for `src/agg/plan/cte_read.c` built on [`PgAstHost`]
//! and [`CteReadSession`] (`#![forbid(unsafe_code)]`).

use super::read_walk::{BeginLevelArgs, NoteCteChildArgs, NoteRtableChildArgs};
use std::collections::BTreeSet;

use crate::cte_plan::JOIN_KIND_FULL;
use crate::cte_plan::QF_FROM_ONE_REF;
use crate::cte_plan::QF_LIMIT;
use crate::cte_plan::QF_OFFSET;
use crate::cte_plan::QF_ROWMARKS;
use crate::cte_plan::QF_TARGET_SRFS;
use crate::cte_plan::pg::PgAstExt;
use crate::cte_plan::pg::RF_LATERAL;
use crate::cte_plan::pg::RK_CTE;
use crate::cte_plan::pg::RK_SUBQUERY;
use crate::cte_plan::pg::TAG_JOIN;
use crate::cte_plan::pg::TAG_REF;
use crate::cte_plan::pg::{CteRead, PgAstHost};
use crate::cte_plan::read_walk::BEGIN_ABORTED;
use crate::cte_plan::read_walk::BEGIN_CACHED;
use crate::cte_plan::read_walk::CteReadSession;
use crate::cte_plan::read_walk::OWN_BRANCH_ONLY_HOIST;
use crate::cte_plan::read_walk::OWN_BRANCH_POSTAGG_MAT;
use crate::cte_plan::read_walk::OWN_BRANCH_QUIET_OWN;
use crate::cte_plan::read_walk::READER_QUIET;
use crate::cte_plan::read_walk::READER_RAISES;
use crate::cte_plan::read_walk::RT_LOCAL_UNCOND_W;
use crate::cte_plan::read_walk::RT_UNCOND;
use crate::cte_plan::read_walk::RT_UNCOND_W;
use crate::cte_plan::read_walk::RT_WHOLE;

/// Module-local extension ops for `cte_read.c` (`op >= 200`).
pub(crate) const REXT_FOLDED_Q: u32 = 200;
pub(crate) const REXT_READER_CONDS: u32 = 201;
pub(crate) const REXT_GROUPED_BOUNDS: u32 = 202;
pub(crate) const REXT_UNION_ALL: u32 = 203;
pub(crate) const REXT_SET_COMBINE_PROPS: u32 = 204;
pub(crate) const REXT_FJ_LEAVES: u32 = 205;
pub(crate) const REXT_WIN_SUBQ_PROPS: u32 = 206;
pub(crate) const REXT_FJ_MERGED_OK: u32 = 207;
pub(crate) const REXT_MAT_BAR_PROPS: u32 = 208;
pub(crate) const REXT_READER_COLS: u32 = 209;
pub(crate) const REXT_NOTE_EXACT: u32 = 210;
pub(crate) const REXT_CHILD_COLS: u32 = 211;
pub(crate) const REXT_INDEP_AGG: u32 = 212;
pub(crate) const REXT_REF_IN_READING: u32 = 213;
pub(crate) const REXT_FROM_COVERS_UNCOND: u32 = 214;
pub(crate) const REXT_LAT_SUBQ_OK: u32 = 215;
pub(crate) const REXT_RECORD_FENCE: u32 = 216;
pub(crate) const REXT_COLLECT_SUBLINKS: u32 = 217;
pub(crate) const REXT_QUERY_MAT_BAR: u32 = 218;
pub(crate) const REXT_QUERY_OWN_RAISES: u32 = 219;
pub(crate) const REXT_VALUES_OR_SERIES: u32 = 220;
pub(crate) const REXT_QUIET_OWN_OK: u32 = 221;
pub(crate) const REXT_POSTAGG_MAT_OK: u32 = 222;
pub(crate) const REXT_FJ_READS_BOTH: u32 = 223;
pub(crate) const REXT_HAS_FJ: u32 = 224;
pub(crate) const REXT_LHS_RELS: u32 = 225;
pub(crate) const REXT_HAS_LHS_VAR: u32 = 226;
pub(crate) const REXT_SUB_QUALS_OK: u32 = 227;
pub(crate) const REXT_POST_SRF_CHECK: u32 = 228;
pub(crate) const REXT_RESOLVE_UNCOND: u32 = 229;
pub(crate) const REXT_CHECK_SAFE: u32 = 230;
pub(crate) const REXT_RW_MUT: u32 = 231;
pub(crate) const REXT_RTE_IS_TARGET: u32 = 232;
pub(crate) const REXT_CTE_IS_TARGET: u32 = 233;

#[derive(Clone, Debug)]
pub(crate) struct ReaderCols {
    pub(crate) cols: Vec<i32>,
    pub(crate) bms_ptr: u64,
    pub(crate) all: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ReaderOutputs {
    pub(crate) guaranteed: ReaderCols,
    pub(crate) possible: ReaderCols,
}

/// Active safe-Rust execution engine for one `try_readers` pass.
#[derive(Debug)]
pub struct ReadEngine {
    pub sess: CteReadSession,
    pub owner: u64,
    pub body: u64,
    pub stack: Vec<u64>,
    pub exact_union_owner: u64,
    pub exact_union_arms: i32,
    pub exact_mixed_readers: bool,
}

pub(crate) fn bms_to_vec<H: PgAstHost>(h: &mut H, bms: u64) -> Result<Vec<i32>, H::Error> {
    let mut out = Vec::new();
    if bms == 0 {
        return Ok(out);
    }
    let mut x: i32 = -1;
    loop {
        let nxt = h.ast().bitmap_next(bms, x)?;
        if nxt < 0 {
            break;
        }
        out.push(nxt);
        x = nxt;
    }
    Ok(out)
}

fn vec_to_bms<H: PgAstHost>(h: &mut H, items: &BTreeSet<i32>) -> Result<u64, H::Error> {
    let mut b = 0u64;
    for &x in items {
        b = h.ast().bitmap_add(b, x)?;
    }
    Ok(b)
}

impl ReadEngine {
    /// Creates a new engine for one `try_readers` pass.
    pub fn new(
        max_steps: u64,
        max_copies: i32,
        cte_refcount: i32,
        raising_cols: &[i32],
        flags: u32,
        owner: u64,
        body: u64,
    ) -> Self {
        Self {
            sess: CteReadSession::new(max_steps, max_copies, cte_refcount, raising_cols, flags),
            owner,
            body,
            stack: Vec::with_capacity(16),
            exact_union_owner: 0,
            exact_union_arms: 0,
            exact_mixed_readers: false,
        }
    }

    /// Safe-Rust implementation of `walk_level`.
    fn walk_level<H: PgAstHost>(
        &mut self,
        h: &mut H,
        q: u64,
        outputs: &ReaderOutputs,
        whole: bool,
        uncond: bool,
    ) -> Result<(bool, u8, bool, bool, bool, bool, Vec<u64>), H::Error> {
        let (st, cached) = self.sess.begin_level(BeginLevelArgs {
            q_id: q,
            stack: &self.stack,
            guaranteed_all: outputs.guaranteed.all,
            guaranteed_cols: &outputs.guaranteed.cols,
            possible_all: outputs.possible.all,
            possible_cols: &outputs.possible.cols,
            whole,
            uncond,
        });
        if st == BEGIN_CACHED {
            return Ok((
                cached.uncovered,
                cached.raises,
                cached.reads,
                cached.bar,
                cached.qbar,
                cached.uncond_reaches,
                cached.mat_deps,
            ));
        }
        if st == BEGIN_ABORTED {
            return Ok((true, READER_RAISES, true, false, false, false, Vec::new()));
        }
        let f = h.ext(REXT_FOLDED_Q, q, 0, 0, &[], &[], &mut [])?[0];
        if f == 0 {
            self.sess.mark_fold_failed();
            return Ok((true, READER_RAISES, true, false, false, false, Vec::new()));
        }
        let qi = h.qinfo(q)?;
        let qi2 = h.qinfo2(q)?;
        let fi = h.qinfo(f)?;
        let fi2 = h.qinfo2(f)?;
        let nrtable = h.list_len(qi[1])? as usize;
        let mut rt_flags = vec![0u8; nrtable + 1];
        let rconds = if fi[2] != 0 {
            h.ext(REXT_READER_CONDS, f, 0, 0, &[], &[], &mut [])?[0]
        } else {
            0
        };
        let grouped_bounds = h.ext(REXT_GROUPED_BOUNDS, q, 0, 0, &[], &[], &mut [])?[0] != 0;
        let no_where_conds = fi[2] != 0 && rconds == 0 && !h.ast().replaces(fi2[2])?;
        let has_lo = (qi[0] & (QF_LIMIT | QF_OFFSET)) != 0;
        let is_union_all = qi2[0] != 0
            && !has_lo
            && h.ext(REXT_UNION_ALL, qi2[0], 0, 0, &[], &[], &mut [])?[0] != 0;
        let tlist_rep = h.ast().replaces(qi[3])?;
        let q_flags = self.sess.init_frame(
            qi[0],
            no_where_conds,
            grouped_bounds,
            is_union_all,
            tlist_rep,
        );

        self.stack.insert(0, q);
        let mut full_join = 0u64;
        let mut fj_leaves_bms = 0u64;
        let mut post_join_filter = false;
        if qi2[0] != 0 {
            let sflags = (if whole { RT_WHOLE } else { 0 })
                | (if !has_lo {
                    (if uncond { RT_UNCOND } else { 0 }) | RT_LOCAL_UNCOND_W
                } else {
                    0
                });
            let _ = h.ext(
                REXT_SET_COMBINE_PROPS,
                qi2[0],
                0,
                sflags as i32,
                &[],
                &[nrtable as i32],
                &mut rt_flags,
            )?;
        } else if fi[2] != 0 {
            let ff = h.ast().from_fields(fi[2])?;
            if h.list_len(ff[0])? == 1 {
                let f0 = h.list_nth(ff[0], 0)?;
                if h.tag(f0)? == TAG_JOIN && h.ast().join_fields(f0)?[0] as u32 == JOIN_KIND_FULL {
                    full_join = f0;
                }
            }
            fj_leaves_bms = h.ext(REXT_FJ_LEAVES, f, full_join, 0, &[], &[], &mut [])?[0];
            if ff[1] == 0 {
                self.walk_from_props(h, f, fi[2], q_flags, &mut rt_flags)?;
            } else if uncond {
                let wr = h.ext(
                    REXT_WIN_SUBQ_PROPS,
                    q,
                    f,
                    i32::from(whole),
                    &self.stack,
                    &[nrtable as i32, i32::from(self.sess.check_join_order)],
                    &mut rt_flags,
                )?;
                post_join_filter = wr[1] != 0;
                if wr[0] == 0 {
                    if !has_lo
                        && fi2[2] == 0
                        && qi2[0] == 0
                        && (qi[0] & (QF_ROWMARKS | QF_TARGET_SRFS)) == 0
                        && h.ext(REXT_FJ_MERGED_OK, f, fj_leaves_bms, 0, &[], &[], &mut [])?[0] != 0
                    {
                        let mflags = RT_UNCOND
                            | (if whole { RT_WHOLE } else { 0 })
                            | (if !tlist_rep {
                                RT_UNCOND_W | RT_LOCAL_UNCOND_W
                            } else {
                                0
                            });
                        self.walk_from_props(h, f, full_join, mflags, &mut rt_flags)?;
                    }
                    let _ = h.ext(
                        REXT_MAT_BAR_PROPS,
                        q,
                        f,
                        i32::from(whole),
                        &self.stack,
                        &[nrtable as i32],
                        &mut rt_flags,
                    )?;
                }
            }
        }

        let mut direct = 0i32;
        let mut uncond_reach_rtis = BTreeSet::new();
        let mut child_uncond_rtis = BTreeSet::new();
        let mut read_reach_rtis = BTreeSet::new();
        let mut all_read_rtis = BTreeSet::new();

        for idx in 0..nrtable {
            if self.sess.aborted {
                break;
            }
            let rti = (idx + 1) as i32;
            let rte = h.list_nth(qi[1], idx as i32)?;
            let ri = h.ast().rte_fields(rte)?;
            let rkind = ri[0] & 0xF;
            let rtf = rt_flags[rti as usize];
            let is_target = rkind == RK_CTE
                && (ri[2] as usize) < self.stack.len()
                && self.stack[ri[2] as usize] == self.owner
                && h.ext(REXT_RTE_IS_TARGET, rte, 0, 0, &[], &[], &mut [])?[0] != 0;

            if is_target {
                let cols_bms = h.ext(
                    REXT_READER_COLS,
                    f,
                    outputs.guaranteed.bms_ptr,
                    rti,
                    &[
                        u64::from(self.sess.evaluate_all),
                        u64::from(outputs.guaranteed.all),
                        u64::from(whole),
                    ],
                    &[],
                    &mut [],
                )?[0];
                let cols = bms_to_vec(h, cols_bms)?;
                h.bms_free(cols_bms)?;
                let f_fl = if fi[2] != 0 {
                    h.ast().from_fields(fi[2])?[0]
                } else {
                    0
                };
                let from_single_self = h.list_len(f_fl)? == 1 && {
                    let f0 = h.list_nth(f_fl, 0)?;
                    h.tag(f0)? == TAG_REF && h.ast().range_ref(f0)? == rti
                };
                let whole_reader = (rtf & RT_WHOLE) != 0
                    && fi[2] != 0
                    && rconds == 0
                    && (!has_lo || grouped_bounds)
                    && from_single_self;
                let psrf = whole_reader
                    || self.post_srf_whole_reader(h, q, f, rti, whole, grouped_bounds, rconds)?;
                direct = rti;
                let (is_new, uncovered, readers) =
                    self.sess
                        .note_direct_cte(rti, rte, rtf, whole_reader, psrf, &cols);
                if is_new {
                    let er = h.ext(
                        REXT_NOTE_EXACT,
                        q,
                        self.exact_union_owner,
                        readers,
                        &self.stack,
                        &[self.exact_union_arms, i32::from(self.exact_mixed_readers)],
                        &mut [],
                    )?;
                    self.exact_union_owner = er[0];
                    self.exact_union_arms = er[1] as i32;
                    self.exact_mixed_readers = er[2] != 0;
                    self.sess.sync_exact_reader(
                        self.exact_union_owner,
                        self.exact_union_arms,
                        self.exact_mixed_readers,
                    );
                }
                if uncovered {
                    let rd = h.ext(
                        REXT_CHILD_COLS,
                        f,
                        outputs.possible.bms_ptr,
                        rti,
                        &[u64::from(outputs.possible.all), 0],
                        &[],
                        &mut [],
                    )?;
                    let rcols = bms_to_vec(h, rd[0])?;
                    h.bms_free(rd[0])?;
                    self.sess.note_uncovered_reads(rd[1] != 0, &rcols);
                }
                if (rtf & RT_LOCAL_UNCOND_W) != 0 {
                    uncond_reach_rtis.insert(rti);
                }
                child_uncond_rtis.insert(rti);
                if h.ast().unnullable(fi[2], rti as u64)? {
                    read_reach_rtis.insert(rti);
                }
                all_read_rtis.insert(rti);
                continue;
            }

            let mcte = if rkind != RK_SUBQUERY {
                self.cte_target(h, rte)?
            } else {
                0
            };
            let mcte_info = if mcte != 0 {
                h.ast().cte_fields(mcte, 0)?
            } else {
                [0; 4]
            };
            let mcte_inlined = mcte != 0 && h.cte_inlined(mcte)?;
            if rkind == RK_SUBQUERY || mcte_inlined {
                let setop = rkind == RK_SUBQUERY && qi2[0] != 0;
                let mut child = if setop {
                    outputs.clone()
                } else {
                    self.child_outputs(h, f, rti, outputs)?
                };
                if setop && h.ext(REXT_UNION_ALL, qi2[0], 0, 0, &[], &[], &mut [])?[0] == 0 {
                    child.guaranteed.all = true;
                    child.possible.all = true;
                }
                let saved_stack = if mcte != 0 {
                    let old = self.stack.clone();
                    let trim = (ri[2] as usize).min(old.len());
                    self.stack = old[trim..].to_vec();
                    Some(old)
                } else {
                    None
                };
                let child_q = if mcte != 0 { mcte_info[1] } else { ri[1] };
                let (cunc, cr, crd, cb, cqb, cur, cdeps) = self.walk_level(
                    h,
                    child_q,
                    &child,
                    (rtf & RT_WHOLE) != 0,
                    (rtf & RT_UNCOND) != 0,
                )?;
                if let Some(old) = saved_stack {
                    self.stack = old;
                }
                if !setop {
                    if child.guaranteed.bms_ptr != child.possible.bms_ptr {
                        h.bms_free(child.guaranteed.bms_ptr)?;
                    }
                    h.bms_free(child.possible.bms_ptr)?;
                }
                if (rtf & RT_LOCAL_UNCOND_W) != 0 && cur {
                    uncond_reach_rtis.insert(rti);
                }
                if cur {
                    child_uncond_rtis.insert(rti);
                }
                if crd {
                    all_read_rtis.insert(rti);
                    if h.ast().unnullable(fi[2], rti as u64)? {
                        read_reach_rtis.insert(rti);
                    }
                }
                let can_indep = cr == READER_RAISES && !crd && self.sess.quiet_body && {
                    let mut st2 = Vec::with_capacity(self.stack.len() + 2);
                    st2.push(mcte);
                    st2.push(fj_leaves_bms);
                    st2.extend_from_slice(&self.stack);
                    h.ext(REXT_INDEP_AGG, f, rte, rti, &st2, &[rtf as i32], &mut [])?[0] != 0
                };
                self.sess.note_rtable_child(NoteRtableChildArgs {
                    rti,
                    is_subquery: rkind == RK_SUBQUERY,
                    is_lateral: (ri[0] & RF_LATERAL) != 0,
                    rt_flag: rtf,
                    child_uncovered: cunc,
                    child_raises: cr,
                    child_reads: crd,
                    child_bar: cb,
                    child_qbar: cqb,
                    child_uncond_reach: cur,
                    child_mat_deps: &cdeps,
                    mat_cte_id: 0,
                    can_indep,
                });
            } else if mcte != 0 && (mcte_info[0] & 1) != 0 {
                self.sess.note_rtable_child(NoteRtableChildArgs {
                    rti,
                    is_subquery: false,
                    is_lateral: false,
                    rt_flag: rtf,
                    child_uncovered: false,
                    child_raises: READER_QUIET,
                    child_reads: false,
                    child_bar: false,
                    child_qbar: false,
                    child_uncond_reach: false,
                    child_mat_deps: &[],
                    mat_cte_id: mcte,
                    can_indep: false,
                });
            }
        }

        let nctes = h.list_len(qi2[1])?;
        for ci in (0..nctes).rev() {
            if self.sess.aborted {
                break;
            }
            let cte = h.list_nth(qi2[1], ci)?;
            let cinfo = h.ast().cte_fields(cte, 0)?;
            let refcnt = cinfo[2] as i32;
            let is_self =
                q == self.owner && h.ext(REXT_CTE_IS_TARGET, cte, 0, 0, &[], &[], &mut [])?[0] != 0;
            if refcnt > 0 && !is_self && !h.cte_inlined(cte)? {
                let cte_u = (cinfo[0] & 1) != 0 && self.sess.uncond_ctes.contains(&cte);
                let all_out = ReaderOutputs {
                    guaranteed: ReaderCols {
                        cols: Vec::new(),
                        bms_ptr: 0,
                        all: true,
                    },
                    possible: ReaderCols {
                        cols: Vec::new(),
                        bms_ptr: 0,
                        all: true,
                    },
                };
                let (cunc, cr, crd, cb, cqb, cur, cdeps) =
                    self.walk_level(h, cinfo[1], &all_out, true, cte_u)?;
                let mut ref_in = false;
                if cr == READER_RAISES && !crd && is_union_all {
                    let (rrtis, rctes) = self
                        .sess
                        .active_frame()
                        .map(|fr| {
                            (
                                fr.read_rtis.iter().copied().collect::<Vec<_>>(),
                                fr.read_ctes.clone(),
                            )
                        })
                        .unwrap_or_default();
                    ref_in =
                        h.ext(REXT_REF_IN_READING, q, cte, 0, &rctes, &rrtis, &mut [])?[0] != 0;
                }
                self.sess.note_cte_child(NoteCteChildArgs {
                    cte_id: cte,
                    cte_uncond: cte_u,
                    child_uncovered: cunc,
                    child_raises: cr,
                    child_reads: crd,
                    child_bar: cb,
                    child_qbar: cqb,
                    ref_in_reading: ref_in,
                });
                if cur {
                    let _ = h.ext(REXT_RW_MUT, cte, 0, 1, &[], &[], &mut [])?;
                }
                if !cdeps.is_empty() {
                    let _ = h.ext(REXT_RW_MUT, cte, 0, 2, &cdeps, &[], &mut [])?;
                }
            }
        }

        if qi2[0] == 0
            && fi[2] != 0
            && (q_flags & RT_LOCAL_UNCOND_W) != 0
            && !child_uncond_rtis.is_empty()
        {
            let cbms = vec_to_bms(h, &child_uncond_rtis)?;
            let cov = h.ext(REXT_FROM_COVERS_UNCOND, fi[2], cbms, 0, &[], &[], &mut [])?[0] != 0;
            h.bms_free(cbms)?;
            if cov {
                self.sess.note_from_covers_uncond();
            }
        }

        if !self.sess.aborted {
            let lat_rtis = self
                .sess
                .active_frame()
                .map(|fr| fr.lat_raising_rtis.clone())
                .unwrap_or_default();
            let mut lat_fail = false;
            if !lat_rtis.is_empty() {
                let reach_bms = vec_to_bms(
                    h,
                    if self.sess.only_hoist_where {
                        &uncond_reach_rtis
                    } else {
                        &read_reach_rtis
                    },
                )?;
                let all_bms = vec_to_bms(h, &all_read_rtis)?;
                for lrti in lat_rtis {
                    let lr = h.ext(
                        REXT_LAT_SUBQ_OK,
                        f,
                        reach_bms,
                        lrti,
                        &self.stack,
                        &[],
                        &mut [],
                    )?;
                    if lr[0] == 0 {
                        lat_fail = true;
                        break;
                    }
                    let _ = h.ext(
                        REXT_RECORD_FENCE,
                        q,
                        all_bms,
                        lr[1] as i32,
                        &[],
                        &[],
                        &mut [],
                    )?;
                }
                h.bms_free(reach_bms)?;
                h.bms_free(all_bms)?;
            }

            let sl_list = h.ext(REXT_COLLECT_SUBLINKS, f, 0, 0, &[], &[], &mut [])?[0];
            let nsl = h.list_len(sl_list)?;
            let mut sw_unc = false;
            let mut sw_raises = READER_QUIET;
            let mut sw_reads = false;
            for i in (0..nsl).step_by(2) {
                let sub_q = h.list_nth(sl_list, i)?;
                let keep = h.list_nth(sl_list, i + 1)? != 0;
                let sout = ReaderOutputs {
                    guaranteed: ReaderCols {
                        cols: Vec::new(),
                        bms_ptr: 0,
                        all: keep,
                    },
                    possible: ReaderCols {
                        cols: Vec::new(),
                        bms_ptr: 0,
                        all: keep,
                    },
                };
                let (cu, cr, crd, _, _, _, _) = self.walk_level(h, sub_q, &sout, false, false)?;
                sw_unc |= cu;
                sw_raises = sw_raises.max(cr);
                sw_reads |= crd;
            }
            h.list_free(sl_list)?;

            let is_safe_q = h.ext(REXT_CHECK_SAFE, q, 0, 0, &[], &[], &mut [])?[0] != 0;
            let (check_mbar, skip_own_tlist, rest_cov, need_own) = self.sess.note_post_sublinks(
                sw_unc,
                sw_raises,
                sw_reads,
                is_safe_q,
                post_join_filter,
                lat_fail,
            );
            let mbar = if check_mbar {
                h.ext(REXT_QUERY_MAT_BAR, q, f, 0, &self.stack, &[], &mut [])?[0]
            } else {
                0
            };
            if self.sess.note_mat_barrier(mbar) {
                let _ = h.ext(REXT_RW_MUT, mbar, 0, 3, &[], &[], &mut [])?;
            }
            let mut pre_scan_raises = true;
            let mut own_raises = false;
            if need_own {
                let or = h.ext(
                    REXT_QUERY_OWN_RAISES,
                    q,
                    f,
                    direct,
                    &self.stack,
                    &[i32::from(rest_cov), i32::from(skip_own_tlist)],
                    &mut [],
                )?;
                own_raises = or[0] != 0;
                pre_scan_raises = or[1] != 0;
            }
            if skip_own_tlist && !own_raises {
                let mbars = self
                    .sess
                    .active_frame()
                    .map(|fr| fr.mat_bar_ctes.clone())
                    .unwrap_or_default();
                for m in mbars {
                    let _ = h.ext(REXT_RW_MUT, m, 0, 3, &[], &[], &mut [])?;
                }
            }
            if own_raises {
                let outer = if self.stack.len() > 1 {
                    &self.stack[1..]
                } else {
                    &[]
                };
                let q_reads = self.sess.active_frame().is_some_and(|fr| fr.reads);
                if h.ext(
                    REXT_VALUES_OR_SERIES,
                    f,
                    0,
                    i32::from(!q_reads && !sw_reads),
                    outer,
                    &[],
                    &mut [],
                )?[0]
                    != 0
                {
                    own_raises = false;
                }
            }
            if own_raises {
                let f_fl = if fi[2] != 0 {
                    h.ast().from_fields(fi[2])?[0]
                } else {
                    0
                };
                let f_jt_q = if fi[2] != 0 {
                    h.ast().from_fields(fi[2])?[1]
                } else {
                    0
                };
                let fref = (fi[0] & QF_FROM_ONE_REF) != 0;
                let (mut br, ef, pm, mut nu) = self.sess.eval_frame_own_raises(
                    h.ast().sorts_raise(f)?,
                    fi[2] != 0,
                    fi2[2] != 0,
                    fi2[3] != 0,
                    f_jt_q != 0 && h.ast().qual_raise(f_jt_q, f)?,
                    fref,
                    pre_scan_raises,
                );
                if br == OWN_BRANCH_QUIET_OWN {
                    let rr_bms = vec_to_bms(h, &read_reach_rtis)?;
                    let ar_bms = vec_to_bms(h, &all_read_rtis)?;
                    let mut st2 = Vec::with_capacity(self.stack.len() + 2);
                    st2.push(rr_bms);
                    st2.push(ar_bms);
                    st2.extend_from_slice(&self.stack);
                    let qr = h.ext(
                        REXT_QUIET_OWN_OK,
                        q,
                        f,
                        i32::from(uncond) | (i32::from(ef) << 1),
                        &st2,
                        &[],
                        &mut [],
                    )?;
                    h.bms_free(rr_bms)?;
                    h.bms_free(ar_bms)?;
                    if qr[0] != 0 {
                        self.sess.record_quiet_own_result(ef, qr[1] != 0, pm);
                        br = 0;
                    } else {
                        let (nbr, _, _, nnu) =
                            self.sess
                                .eval_frame_own_fallback(fref, pre_scan_raises, false);
                        br = nbr;
                        nu = nnu;
                    }
                }
                if br == OWN_BRANCH_ONLY_HOIST && nu {
                    let deps = self
                        .sess
                        .active_frame()
                        .map(|fr| fr.local_mat_deps.clone())
                        .unwrap_or_default();
                    let _ = h.ext(REXT_RW_MUT, 0, 0, 4, &deps, &[], &mut [])?;
                } else if br == OWN_BRANCH_POSTAGG_MAT {
                    let drti = h.ast().range_ref(h.list_nth(f_fl, 0)?)?;
                    let mcte = if let Some(ri) = h.rt_fetch(f, drti)? {
                        self.cte_target(h, ri[3])?
                    } else {
                        0
                    };
                    let mci = if mcte != 0 {
                        h.ast().cte_fields(mcte, 0)?
                    } else {
                        [0; 4]
                    };
                    if mcte != 0
                        && (mci[0] & 1) != 0
                        && !h.cte_inlined(mcte)?
                        && h.ext(REXT_POSTAGG_MAT_OK, f, 0, 0, &self.stack, &[], &mut [])?[0] != 0
                    {
                        let _ = h.ext(REXT_RW_MUT, 0, 0, 4, &[mcte], &[], &mut [])?;
                    } else {
                        self.sess.mark_own_unexcused();
                    }
                }
            }
        }
        let fj_vec = bms_to_vec(h, fj_leaves_bms)?;
        let fj_wu = !fj_vec.is_empty()
            && (fj_vec[0] as usize) < rt_flags.len()
            && (rt_flags[fj_vec[0] as usize] & (RT_WHOLE | RT_UNCOND)) == (RT_WHOLE | RT_UNCOND);
        let has_fj = full_join != 0
            || (fi[2] != 0 && h.ext(REXT_HAS_FJ, fi[2], 0, 0, &[], &[], &mut [])?[0] != 0);
        let rrs = self
            .sess
            .active_frame()
            .map(|fr| fr.raising_readers.clone())
            .unwrap_or_default();
        let (out, deps) = self.sess.finish_frame(has_fj, &fj_vec, fj_wu);
        if !self.sess.aborted && !self.sess.full_join_order_needed && rrs.len() > 1 {
            let rbms = vec_to_bms(h, &rrs)?;
            if h.ext(REXT_FJ_READS_BOTH, fi[2], rbms, 0, &[], &[], &mut [])?[0] != 0 {
                self.sess.full_join_order_needed = true;
            }
            h.bms_free(rbms)?;
        }
        h.bms_free(fj_leaves_bms)?;
        h.list_free(rconds)?;
        self.stack.remove(0);
        Ok((
            out.uncovered,
            out.raises,
            out.reads,
            out.bar,
            out.qbar,
            out.uncond_reaches,
            deps,
        ))
    }

    /// Runs `try_readers` from `top` and returns `(ok, copies, serial_append, fj_order, keep_mat, fold_inputs)`.
    pub fn run_try_readers<H: PgAstHost>(
        &mut self,
        h: &mut H,
        top: u64,
        has_full_join_out: bool,
    ) -> Result<(bool, i32, bool, bool, bool, Vec<u64>), H::Error> {
        let init = ReaderOutputs {
            guaranteed: ReaderCols {
                cols: Vec::new(),
                bms_ptr: 0,
                all: true,
            },
            possible: ReaderCols {
                cols: Vec::new(),
                bms_ptr: 0,
                all: true,
            },
        };
        let _ = self.walk_level(h, top, &init, true, true)?;
        let resolved =
            self.sess.quiet_body || h.ext(REXT_RESOLVE_UNCOND, 0, 0, 0, &[], &[], &mut [])?[0] != 0;
        let (ok, copies, serial_append, fj_order, keep_mat) =
            self.sess.finalize(has_full_join_out, resolved);
        Ok((
            ok,
            copies,
            serial_append,
            fj_order,
            keep_mat,
            self.sess.fold_inputs.clone(),
        ))
    }
}
