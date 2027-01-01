use super::read_walk::{BeginLevelArgs, NoteCteChildArgs, NoteRtableChildArgs};
use sift_plan_ir::pg_ast::rte_at;
use std::collections::BTreeSet;

use crate::cte_plan::read_walk::{
    BEGIN_ABORTED, BEGIN_CACHED, CteReadSession, OWN_BRANCH_ONLY_HOIST, OWN_BRANCH_POSTAGG_MAT, OWN_BRANCH_QUIET_OWN,
    READER_QUIET, READER_RAISES, RT_LOCAL_UNCOND_W, RT_UNCOND, RT_UNCOND_W, RT_WHOLE,
};
use crate::cte_plan::{JOIN_KIND_FULL, QF_FROM_ONE_REF, QF_LIMIT, QF_OFFSET, QF_ROWMARKS, QF_TARGET_SRFS};
use sift_plan_ir::cte_leaf_consts::{NK_JOIN, NK_RTR};
use sift_plan_ir::pg_ast::{PG_Q_HAS_SORT, PG_RTE_CTE, PG_RTE_LATERAL, PG_RTE_SUBQUERY, PgAstRead};

#[derive(Clone, Debug)]
pub(crate) struct ReaderCols<N> {
    pub(crate) cols: Vec<i32>,
    pub(crate) bms_ptr: Option<N>,
    pub(crate) all: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ReaderOutputs<N> {
    pub(crate) guaranteed: ReaderCols<N>,
    pub(crate) possible: ReaderCols<N>,
}

/// Active safe-Rust execution engine for one `try_readers` pass.
#[derive(Debug)]
pub struct ReadEngine<N> {
    pub sess: CteReadSession<N>,
    pub owner: Option<N>,
    pub body: Option<N>,
    pub stack: Vec<Option<N>>,
    pub exact_union_owner: Option<N>,
    pub exact_union_arms: i32,
    pub exact_mixed_readers: bool,
}

#[derive(Debug)]
pub struct AggregateBranch<N> {
    pub query: Option<N>,
    pub rte: Option<N>,
    pub rti: i32,
    pub cte: Option<N>,
    pub full_join_leaves: Option<N>,
    pub flags: u8,
}

#[derive(Debug)]
pub struct QuietReader<N> {
    pub query: Option<N>,
    pub folded: Option<N>,
    pub unconditional: bool,
    pub exact: bool,
    pub required: Option<N>,
    pub possible: Option<N>,
}

pub trait ReaderHost<N> {
    type Error;
    fn ast(&self) -> impl PgAstRead<Node = N, Error = Self::Error>;
    fn flags(&self, query: Option<N>) -> u64;
    fn free_list(&self, list: Option<N>);
    fn free_bitmap(&self, set: Option<N>);
    fn folded_q(&self, a: Option<N>) -> Result<Option<N>, Self::Error>;
    fn reader_conds(&self, a: Option<N>) -> Result<Option<N>, Self::Error>;
    fn grouped_bounds(&self, a: Option<N>) -> Result<bool, Self::Error>;
    fn union_all(&self, a: Option<N>) -> Result<bool, Self::Error>;
    fn set_combine_props(&self, a: Option<N>, c: i32, io_u8: &mut [u8]) -> Result<(), Self::Error>;
    fn fj_leaves(&self, a: Option<N>, b: Option<N>) -> Result<Option<N>, Self::Error>;
    fn win_subq_props(
        &self,
        a: Option<N>,
        b: Option<N>,
        whole: bool,
        stack: &[Option<N>],
        want_pjf: bool,
        io_u8: &mut [u8],
    ) -> Result<(bool, bool), Self::Error>;
    fn fj_merged_ok(&self, a: Option<N>, b: Option<N>) -> Result<bool, Self::Error>;
    fn mat_bar_props(
        &self,
        a: Option<N>,
        b: Option<N>,
        whole: bool,
        stack: &[Option<N>],
        io_u8: &mut [u8],
    ) -> Result<(), Self::Error>;
    fn reader_cols(
        &self,
        a: Option<N>,
        b: Option<N>,
        c: i32,
        is_cov: bool,
        all: bool,
        whole: bool,
    ) -> Result<Vec<i32>, Self::Error>;
    fn note_exact(
        &self,
        a: Option<N>,
        b: Option<N>,
        c: i32,
        stack: &[Option<N>],
        arms: i32,
        mixed: bool,
    ) -> Result<(Option<N>, i32, bool), Self::Error>;
    fn child_cols(
        &self,
        a: Option<N>,
        b: Option<N>,
        c: i32,
        all: bool,
        guar: bool,
    ) -> Result<(Option<N>, bool), Self::Error>;
    fn indep_agg(&self, reader: AggregateBranch<N>, stack: &[Option<N>]) -> Result<bool, Self::Error>;
    fn ref_in_reading(
        &self,
        a: Option<N>,
        b: Option<N>,
        stack: &[Option<N>],
        in_i32: &[i32],
    ) -> Result<bool, Self::Error>;
    fn from_covers_uncond(&self, a: Option<N>, b: Option<N>) -> Result<bool, Self::Error>;
    fn lat_subq_ok(&self, a: Option<N>, b: Option<N>, c: i32, stack: &[Option<N>])
    -> Result<(bool, bool), Self::Error>;
    fn record_fence(&self, a: Option<N>, b: Option<N>, join: bool) -> Result<(), Self::Error>;
    fn sublinks(&self, query: Option<N>) -> Result<Vec<(Option<N>, bool)>, Self::Error>;
    fn query_mat_bar(&self, a: Option<N>, b: Option<N>, stack: &[Option<N>]) -> Result<Option<N>, Self::Error>;
    fn query_own_raises(
        &self,
        a: Option<N>,
        b: Option<N>,
        c: i32,
        stack: &[Option<N>],
        rest_cov: bool,
        skip_tlist: bool,
    ) -> Result<(bool, bool), Self::Error>;
    fn values_or_series(&self, a: Option<N>, series: bool, stack: &[Option<N>]) -> Result<bool, Self::Error>;
    fn quiet_own_ok(&self, reader: QuietReader<N>, stack: &[Option<N>]) -> Result<(bool, bool), Self::Error>;
    fn postagg_mat_ok(&self, a: Option<N>, stack: &[Option<N>]) -> Result<bool, Self::Error>;
    fn fj_reads_both(&self, a: Option<N>, b: Option<N>) -> Result<bool, Self::Error>;
    fn has_fj(&self, a: Option<N>) -> Result<bool, Self::Error>;
    fn lhs_rels(&self, a: Option<N>) -> Result<Option<N>, Self::Error>;
    fn has_lhs_var(
        &self,
        a: Option<N>,
        b: Option<N>,
        c: i32,
        lhs: Option<N>,
        fn_rte: Option<N>,
        stack: &[Option<N>],
    ) -> Result<bool, Self::Error>;
    fn sub_quals_ok(&self, a: Option<N>) -> Result<bool, Self::Error>;
    fn post_srf_check(&self, a: Option<N>, b: Option<N>, c: i32, body: Option<N>) -> Result<bool, Self::Error>;
    fn resolve_uncond(&self) -> Result<bool, Self::Error>;
    fn check_safe(&self, a: Option<N>) -> Result<bool, Self::Error>;
    fn record_unconditional(&self, a: Option<N>) -> Result<(), Self::Error>;
    fn rte_is_target(&self, a: Option<N>) -> Result<bool, Self::Error>;
    fn cte_is_target(&self, a: Option<N>) -> Result<bool, Self::Error>;
    fn record_edge(&self, a: Option<N>, stack: &[Option<N>]) -> Result<(), Self::Error>;
    fn record_barrier(&self, a: Option<N>) -> Result<(), Self::Error>;
    fn require_group(&self, stack: &[Option<N>]) -> Result<(), Self::Error>;
    fn replaces(&self, a: Option<N>) -> Result<bool, Self::Error>;
    fn unnullable(&self, a: Option<N>, rti: i32) -> Result<bool, Self::Error>;
    fn sorts_raise(&self, a: Option<N>) -> Result<bool, Self::Error>;
    fn qual_raise(&self, a: Option<N>, b: Option<N>) -> Result<bool, Self::Error>;
    fn left_nonempty(&self, q: Option<N>, stack: &[Option<N>], larg: Option<N>) -> Result<bool, Self::Error>;
    fn left_spine(&self, q: Option<N>, stack: &[Option<N>], join: Option<N>) -> Result<bool, Self::Error>;
    fn fold_constants(&self, a: Option<N>, depth: i32) -> Result<Option<Option<N>>, Self::Error>;
    fn true_const(&self, a: Option<N>) -> Result<bool, Self::Error>;
}
fn vec_to_bms<N: Copy + Eq + std::hash::Hash + std::fmt::Debug, H: ReaderHost<N>>(
    h: &H,
    items: &BTreeSet<i32>,
) -> Result<Option<N>, H::Error> {
    items.iter().try_fold(None, |b, &x| h.ast().bms_add(b, x))
}
impl<N: Copy + Eq + std::hash::Hash + std::fmt::Debug> ReadEngine<N> {
    /// Creates a new engine for one `try_readers` pass.
    pub fn new(
        max_steps: u64,
        max_copies: i32,
        cte_refcount: i32,
        raising_cols: &[i32],
        flags: u32,
        owner: Option<N>,
        body: Option<N>,
    ) -> Self {
        Self {
            sess: CteReadSession::new(max_steps, max_copies, cte_refcount, raising_cols, flags),
            owner,
            body,
            stack: Vec::with_capacity(16),
            exact_union_owner: None,
            exact_union_arms: 0,
            exact_mixed_readers: false,
        }
    }

    /// Safe-Rust implementation of `walk_level`.
    fn walk_level<H: ReaderHost<N>>(
        &mut self,
        h: &H,
        q: Option<N>,
        outputs: &ReaderOutputs<N>,
        whole: bool,
        uncond: bool,
    ) -> Result<(bool, u8, bool, bool, bool, bool, Vec<Option<N>>), H::Error> {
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
        let f = h.folded_q(q)?;
        if f.is_none() {
            self.sess.mark_fold_failed();
            return Ok((true, READER_RAISES, true, false, false, false, Vec::new()));
        }
        let qi = h.ast().query_info(q);
        let qbits = h.flags(q);
        let fi = h.ast().query_info(f);
        let fbits = h.flags(f);
        let nrtable = h.ast().list_len(qi.rtable);
        let mut rt_flags = vec![0u8; nrtable + 1];
        let rconds = if fi.jointree.is_some() { h.reader_conds(f)? } else { None };
        let grouped_bounds = h.grouped_bounds(q)?;
        let no_where_conds = fi.jointree.is_some() && rconds.is_none() && !h.replaces(fi.having)?;
        let has_lo = (qbits & (QF_LIMIT | QF_OFFSET)) != 0;
        let is_union_all = qi.setops.is_some() && !has_lo && h.union_all(qi.setops)?;
        let tlist_rep = h.replaces(qi.tlist)?;
        let q_flags = self.sess.init_frame(qbits, no_where_conds, grouped_bounds, is_union_all, tlist_rep);

        self.stack.insert(0, q);
        let mut full_join = None;
        let mut fj_leaves_bms = None;
        let mut post_join_filter = false;
        if qi.setops.is_some() {
            let sflags = (if whole { RT_WHOLE } else { 0 })
                | (if !has_lo { (if uncond { RT_UNCOND } else { 0 }) | RT_LOCAL_UNCOND_W } else { 0 });
            h.set_combine_props(qi.setops, sflags as i32, &mut rt_flags)?;
        } else if fi.jointree.is_some() {
            let ff = h.ast().join_info(fi.jointree);
            if let Some(f0) = h.ast().list_single(ff.a)
                && h.ast().node_kind(f0) == NK_JOIN
                && h.ast().join_info(f0).jtype as u32 == JOIN_KIND_FULL
            {
                full_join = f0;
            }
            fj_leaves_bms = h.fj_leaves(f, full_join)?;
            if ff.quals.is_none() {
                self.walk_from_props(h, f, fi.jointree, q_flags, &mut rt_flags)?;
            } else if uncond {
                let wr = h.win_subq_props(q, f, whole, &self.stack, self.sess.check_join_order, &mut rt_flags)?;
                post_join_filter = wr.1;
                if !wr.0 {
                    if !has_lo
                        && fi.having.is_none()
                        && qi.setops.is_none()
                        && (qbits & (QF_ROWMARKS | QF_TARGET_SRFS)) == 0
                        && h.fj_merged_ok(f, fj_leaves_bms)?
                    {
                        let mflags = RT_UNCOND
                            | (if whole { RT_WHOLE } else { 0 })
                            | (if !tlist_rep { RT_UNCOND_W | RT_LOCAL_UNCOND_W } else { 0 });
                        self.walk_from_props(h, f, full_join, mflags, &mut rt_flags)?;
                    }
                    h.mat_bar_props(q, f, whole, &self.stack, &mut rt_flags)?;
                }
            }
        }

        let mut direct = 0i32;
        let mut uncond_reach_rtis = BTreeSet::new();
        let mut child_uncond_rtis = BTreeSet::new();
        let mut read_reach_rtis = BTreeSet::new();
        let mut all_read_rtis = BTreeSet::new();

        for (idx, rte) in h.ast().list_items(qi.rtable).into_iter().enumerate() {
            if self.sess.aborted {
                break;
            }
            let rti = (idx + 1) as i32;
            let ri = h.ast().rte_info(rte);
            let rkind = ri.kind;
            let rtf = rt_flags[rti as usize];
            let is_target = rkind == PG_RTE_CTE
                && (ri.ctelevelsup as usize) < self.stack.len()
                && self.stack[ri.ctelevelsup as usize] == self.owner
                && h.rte_is_target(rte)?;

            if is_target {
                let cols = h.reader_cols(
                    f,
                    outputs.guaranteed.bms_ptr,
                    rti,
                    self.sess.evaluate_all,
                    outputs.guaranteed.all,
                    whole,
                )?;
                let f_fl = if fi.jointree.is_some() { h.ast().join_info(fi.jointree).a } else { None };
                let from_single_self = matches!(
                    h.ast().list_single(f_fl),
                    Some(f0) if h.ast().node_kind(f0) == NK_RTR && h.ast().join_info(f0).rti == rti
                );
                let whole_reader = (rtf & RT_WHOLE) != 0
                    && fi.jointree.is_some()
                    && rconds.is_none()
                    && (!has_lo || grouped_bounds)
                    && from_single_self;
                let psrf = whole_reader || self.post_srf_whole_reader(h, q, f, rti, whole, grouped_bounds, rconds)?;
                direct = rti;
                let (is_new, uncovered, readers) = self.sess.note_direct_cte(rti, rte, rtf, whole_reader, psrf, &cols);
                if is_new {
                    let er = h.note_exact(
                        q,
                        self.exact_union_owner,
                        readers,
                        &self.stack,
                        self.exact_union_arms,
                        self.exact_mixed_readers,
                    )?;
                    self.exact_union_owner = er.0;
                    self.exact_union_arms = er.1;
                    self.exact_mixed_readers = er.2;
                    self.sess.sync_exact_reader(
                        self.exact_union_owner,
                        self.exact_union_arms,
                        self.exact_mixed_readers,
                    );
                }
                if uncovered {
                    let (set, all) = h.child_cols(f, outputs.possible.bms_ptr, rti, outputs.possible.all, false)?;
                    let rcols: Vec<_> = h.ast().bms_members(set).into_iter().map(|v| v as i32).collect();
                    h.free_bitmap(set);
                    self.sess.note_uncovered_reads(all, &rcols);
                }
                if (rtf & RT_LOCAL_UNCOND_W) != 0 {
                    uncond_reach_rtis.insert(rti);
                }
                child_uncond_rtis.insert(rti);
                if h.unnullable(fi.jointree, rti)? {
                    read_reach_rtis.insert(rti);
                }
                all_read_rtis.insert(rti);
                continue;
            }

            let mcte = if rkind != PG_RTE_SUBQUERY { self.cte_target(h, rte) } else { None };
            let mcte_info = h.ast().cte_info(mcte);
            let mcte_inlined = mcte.is_some() && h.ast().cte_inlined(mcte)?;
            if rkind == PG_RTE_SUBQUERY || mcte_inlined {
                let setop = rkind == PG_RTE_SUBQUERY && qi.setops.is_some();
                let mut child = if setop { outputs.clone() } else { self.child_outputs(h, f, rti, outputs)? };
                if setop && !h.union_all(qi.setops)? {
                    child.guaranteed.all = true;
                    child.possible.all = true;
                }
                let saved_stack = if mcte.is_some() {
                    let old = self.stack.clone();
                    let trim = (ri.ctelevelsup as usize).min(old.len());
                    self.stack = old[trim..].to_vec();
                    Some(old)
                } else {
                    None
                };
                let child_q = if mcte.is_some() { mcte_info.ctequery } else { ri.subquery };
                let (cunc, cr, crd, cb, cqb, cur, cdeps) =
                    self.walk_level(h, child_q, &child, (rtf & RT_WHOLE) != 0, (rtf & RT_UNCOND) != 0)?;
                if let Some(old) = saved_stack {
                    self.stack = old;
                }
                if !setop {
                    if child.guaranteed.bms_ptr != child.possible.bms_ptr {
                        h.free_bitmap(child.guaranteed.bms_ptr);
                    }
                    h.free_bitmap(child.possible.bms_ptr);
                }
                if (rtf & RT_LOCAL_UNCOND_W) != 0 && cur {
                    uncond_reach_rtis.insert(rti);
                }
                if cur {
                    child_uncond_rtis.insert(rti);
                }
                if crd {
                    all_read_rtis.insert(rti);
                    if h.unnullable(fi.jointree, rti)? {
                        read_reach_rtis.insert(rti);
                    }
                }
                let can_indep = cr == READER_RAISES && !crd && self.sess.quiet_body && {
                    h.indep_agg(
                        AggregateBranch { query: f, rte, rti, cte: mcte, full_join_leaves: fj_leaves_bms, flags: rtf },
                        &self.stack,
                    )?
                };
                self.sess.note_rtable_child(NoteRtableChildArgs {
                    rti,
                    is_subquery: rkind == PG_RTE_SUBQUERY,
                    is_lateral: (ri.flags & PG_RTE_LATERAL) != 0,
                    rt_flag: rtf,
                    child_uncovered: cunc,
                    child_raises: cr,
                    child_reads: crd,
                    child_bar: cb,
                    child_qbar: cqb,
                    child_uncond_reach: cur,
                    child_mat_deps: &cdeps,
                    mat_cte_id: None,
                    can_indep,
                });
            } else if mcte.is_some() && !mcte_info.recursive {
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

        for cte in h.ast().list_items(qi.ctes).into_iter().rev() {
            if self.sess.aborted {
                break;
            }
            let cinfo = h.ast().cte_info(cte);
            let refcnt = cinfo.refcount;
            let is_self = q == self.owner && h.cte_is_target(cte)?;
            if refcnt > 0 && !is_self && !h.ast().cte_inlined(cte)? {
                let cte_u = !cinfo.recursive && self.sess.uncond_ctes.contains(&cte);
                let all_out = ReaderOutputs {
                    guaranteed: ReaderCols { cols: Vec::new(), bms_ptr: None, all: true },
                    possible: ReaderCols { cols: Vec::new(), bms_ptr: None, all: true },
                };
                let (cunc, cr, crd, cb, cqb, cur, cdeps) = self.walk_level(h, cinfo.ctequery, &all_out, true, cte_u)?;
                let mut ref_in = false;
                if cr == READER_RAISES && !crd && is_union_all {
                    let (rrtis, rctes) = self
                        .sess
                        .active_frame()
                        .map(|fr| (fr.read_rtis.iter().copied().collect::<Vec<_>>(), fr.read_ctes.clone()))
                        .unwrap_or_default();
                    ref_in = h.ref_in_reading(q, cte, &rctes, &rrtis)?;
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
                    h.record_unconditional(cte)?;
                }
                if !cdeps.is_empty() {
                    h.record_edge(cte, &cdeps)?;
                }
            }
        }

        if qi.setops.is_none()
            && fi.jointree.is_some()
            && (q_flags & RT_LOCAL_UNCOND_W) != 0
            && !child_uncond_rtis.is_empty()
        {
            let cbms = vec_to_bms(h, &child_uncond_rtis)?;
            let cov = h.from_covers_uncond(fi.jointree, cbms)?;
            h.free_bitmap(cbms);
            if cov {
                self.sess.note_from_covers_uncond();
            }
        }

        if !self.sess.aborted {
            let lat_rtis = self.sess.active_frame().map(|fr| fr.lat_raising_rtis.clone()).unwrap_or_default();
            let mut lat_fail = false;
            if !lat_rtis.is_empty() {
                let reach_bms =
                    vec_to_bms(h, if self.sess.only_hoist_where { &uncond_reach_rtis } else { &read_reach_rtis })?;
                let all_bms = vec_to_bms(h, &all_read_rtis)?;
                for lrti in lat_rtis {
                    let lr = h.lat_subq_ok(f, reach_bms, lrti, &self.stack)?;
                    if !lr.0 {
                        lat_fail = true;
                        break;
                    }
                    h.record_fence(q, all_bms, lr.1)?;
                }
                h.free_bitmap(reach_bms);
                h.free_bitmap(all_bms);
            }

            let mut sw_unc = false;
            let mut sw_raises = READER_QUIET;
            let mut sw_reads = false;
            for (sub_q, keep) in h.sublinks(f)? {
                let sout = ReaderOutputs {
                    guaranteed: ReaderCols { cols: Vec::new(), bms_ptr: None, all: keep },
                    possible: ReaderCols { cols: Vec::new(), bms_ptr: None, all: keep },
                };
                let (cu, cr, crd, _, _, _, _) = self.walk_level(h, sub_q, &sout, false, false)?;
                sw_unc |= cu;
                sw_raises = sw_raises.max(cr);
                sw_reads |= crd;
            }

            let is_safe_q = h.check_safe(q)?;
            let (check_mbar, skip_own_tlist, rest_cov, need_own) =
                self.sess.note_post_sublinks(sw_unc, sw_raises, sw_reads, is_safe_q, post_join_filter, lat_fail);
            let mbar = if check_mbar { h.query_mat_bar(q, f, &self.stack)? } else { None };
            if self.sess.note_mat_barrier(mbar) {
                h.record_barrier(mbar)?;
            }
            let mut pre_scan_raises = true;
            let mut own_raises = false;
            if need_own {
                let or = h.query_own_raises(q, f, direct, &self.stack, rest_cov, skip_own_tlist)?;
                own_raises = or.0;
                pre_scan_raises = or.1;
            }
            if skip_own_tlist && !own_raises {
                let mbars = self.sess.active_frame().map(|fr| fr.mat_bar_ctes.clone()).unwrap_or_default();
                for m in mbars {
                    h.record_barrier(m)?;
                }
            }
            if own_raises {
                let outer = if self.stack.len() > 1 { &self.stack[1..] } else { &[] };
                let q_reads = self.sess.active_frame().is_some_and(|fr| fr.reads);
                if h.values_or_series(f, !q_reads && !sw_reads, outer)? {
                    own_raises = false;
                }
            }
            if own_raises {
                let f_fl = if fi.jointree.is_some() { h.ast().join_info(fi.jointree).a } else { None };
                let f_jt_q = if fi.jointree.is_some() { h.ast().join_info(fi.jointree).quals } else { None };
                let fref = (fbits & QF_FROM_ONE_REF) != 0;
                let (mut br, ef, pm, mut nu) = self.sess.eval_frame_own_raises(
                    h.sorts_raise(f)?,
                    fi.jointree.is_some(),
                    fi.having.is_some(),
                    fi.flags & PG_Q_HAS_SORT != 0,
                    f_jt_q.is_some() && h.qual_raise(f_jt_q, f)?,
                    fref,
                    pre_scan_raises,
                );
                if br == OWN_BRANCH_QUIET_OWN {
                    let rr_bms = vec_to_bms(h, &read_reach_rtis)?;
                    let ar_bms = vec_to_bms(h, &all_read_rtis)?;
                    let qr = h.quiet_own_ok(
                        QuietReader {
                            query: q,
                            folded: f,
                            unconditional: uncond,
                            exact: ef,
                            required: rr_bms,
                            possible: ar_bms,
                        },
                        &self.stack,
                    )?;
                    h.free_bitmap(rr_bms);
                    h.free_bitmap(ar_bms);
                    if qr.0 {
                        self.sess.record_quiet_own_result(ef, qr.1, pm);
                        br = 0;
                    } else {
                        let (nbr, _, _, nnu) = self.sess.eval_frame_own_fallback(fref, pre_scan_raises, false);
                        br = nbr;
                        nu = nnu;
                    }
                }
                if br == OWN_BRANCH_ONLY_HOIST && nu {
                    let deps = self.sess.active_frame().map(|fr| fr.local_mat_deps.clone()).unwrap_or_default();
                    h.require_group(&deps)?;
                } else if br == OWN_BRANCH_POSTAGG_MAT {
                    let drti = h.ast().join_info(h.ast().list_nth(f_fl, 0)).rti;
                    let mcte = self.cte_target(h, rte_at(&h.ast(), f, drti as u32).flatten());
                    let mci = h.ast().cte_info(mcte);
                    if mcte.is_some()
                        && !mci.recursive
                        && !h.ast().cte_inlined(mcte)?
                        && h.postagg_mat_ok(f, &self.stack)?
                    {
                        h.require_group(&[mcte])?;
                    } else {
                        self.sess.mark_own_unexcused();
                    }
                }
            }
        }
        let fj_vec: Vec<_> = h.ast().bms_members(fj_leaves_bms).into_iter().map(|v| v as i32).collect();
        let fj_wu = !fj_vec.is_empty()
            && (fj_vec[0] as usize) < rt_flags.len()
            && (rt_flags[fj_vec[0] as usize] & (RT_WHOLE | RT_UNCOND)) == (RT_WHOLE | RT_UNCOND);
        let has_fj = full_join.is_some() || (fi.jointree.is_some() && h.has_fj(fi.jointree)?);
        let rrs = self.sess.active_frame().map(|fr| fr.raising_readers.clone()).unwrap_or_default();
        let (out, deps) = self.sess.finish_frame(has_fj, &fj_vec, fj_wu);
        if !self.sess.aborted && !self.sess.full_join_order_needed && rrs.len() > 1 {
            let rbms = vec_to_bms(h, &rrs)?;
            if h.fj_reads_both(fi.jointree, rbms)? {
                self.sess.full_join_order_needed = true;
            }
            h.free_bitmap(rbms);
        }
        h.free_bitmap(fj_leaves_bms);
        h.free_list(rconds);
        self.stack.remove(0);
        Ok((out.uncovered, out.raises, out.reads, out.bar, out.qbar, out.uncond_reaches, deps))
    }

    /// Runs `try_readers` from `top` and returns `(ok, copies, serial_append, fj_order, keep_mat, fold_inputs)`.
    pub fn run_try_readers<H: ReaderHost<N>>(
        &mut self,
        h: &H,
        top: Option<N>,
        has_full_join_out: bool,
    ) -> Result<(bool, i32, bool, bool, bool, Vec<Option<N>>), H::Error> {
        let init = ReaderOutputs {
            guaranteed: ReaderCols { cols: Vec::new(), bms_ptr: None, all: true },
            possible: ReaderCols { cols: Vec::new(), bms_ptr: None, all: true },
        };
        let _ = self.walk_level(h, top, &init, true, true)?;
        let resolved = self.sess.quiet_body || h.resolve_uncond()?;
        let (ok, copies, serial_append, fj_order, keep_mat) = self.sess.finalize(has_full_join_out, resolved);
        Ok((ok, copies, serial_append, fj_order, keep_mat, self.sess.fold_inputs.clone()))
    }
}
