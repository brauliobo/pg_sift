//! Stateful safe Rust session, per-level frame stack, and decision engine for
//! `src/agg/plan/cte_read.c`.
//!
//! Owns the memoization table (`visited`), `ReadWalk` state counters/flags,
//! per-level `walk_level` frame state (eliminating 25+ local bitsets/lists/bools
//! in C), `from_props` tree propagation, raise/barrier synthesis, and `try_readers`
//! final verdict.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::cte_plan::QF_DISTINCT;
use crate::cte_plan::QF_GROUP;
use crate::cte_plan::QF_GSETS;
use crate::cte_plan::QF_HAS_AGGS;
use crate::cte_plan::QF_HAS_JT;
use crate::cte_plan::QF_LIMIT;
use crate::cte_plan::QF_OFFSET;
use crate::cte_plan::QF_ROWMARKS;
use crate::cte_plan::QF_SETOP;
use crate::cte_plan::QF_WINDOW;
use crate::cte_plan::read_walk_from::{ComputeQFlagsArgs, compute_q_flags};

/// `rt_flags` bits matching `cte_read_int.h`.
pub const RT_WHOLE: u8 = 1;
pub const RT_UNCOND: u8 = 2;
pub const RT_UNCOND_W: u8 = 4;
pub const RT_LOCAL_UNCOND_W: u8 = 8;

/// Reader raise state matching `enum ReaderRaise`.
pub const READER_QUIET: u8 = 0;
pub const READER_RAISES_EXCUSED: u8 = 1;
pub const READER_RAISES: u8 = 2;

/// Status returned by [`CteReadSession::begin_level`].
pub const BEGIN_RUN: u8 = 0;
pub const BEGIN_CACHED: u8 = 1;
pub const BEGIN_ABORTED: u8 = 2;

/// Branch selection returned by [`CteReadSession::own_raises_branch`].
pub const OWN_BRANCH_QUIET_OWN: u8 = 1;
pub const OWN_BRANCH_BARRIER: u8 = 2;
pub const OWN_BRANCH_ONLY_HOIST: u8 = 3;
pub const OWN_BRANCH_POSTAGG_MAT: u8 = 4;
pub const OWN_BRANCH_UNEXCUSED: u8 = 5;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct VisitedKey {
    q_id: u64,
    stack: Vec<u64>,
    flags: u8,
    guaranteed_cols: Vec<i32>,
    possible_cols: Vec<i32>,
}

/// Cached outcome of a memoized `walk_level` state.
#[derive(Clone, Debug, Default)]
pub struct VisitedState {
    pub done: bool,
    pub uncovered: bool,
    pub raises: u8,
    pub reads: bool,
    pub bar: bool,
    pub qbar: bool,
    pub uncond_reaches: bool,
    pub copies: i32,
    pub mat_deps: Vec<u64>,
}

/// Per-frame state of an active `walk_level` recursion in safe Rust.
#[derive(Clone, Debug)]
pub(crate) struct LevelFrame {
    pub visit_id: u32,
    pub copies_before: i32,
    pub q_flags: u64,
    pub whole: bool,
    pub uncond: bool,
    pub is_union_all: bool,
    pub no_where_conds: bool,
    pub grouped_bounds: bool,
    pub q_flags_rt: u8,
    pub direct: i32,
    pub uncovered: bool,
    pub reads: bool,
    pub rtable_reads: bool,
    pub all_bar: bool,
    pub has_bar: bool,
    pub all_qbar: bool,
    pub has_qbar: bool,
    pub uncond_reach: bool,
    pub sub_raises: bool,
    pub sub_unexcused: bool,
    pub cte_unexcused: bool,
    pub sub_excused: bool,
    pub union_sib_raises: bool,
    pub sw_reads: bool,
    pub sw_raises: u8,
    pub own_raises: bool,
    pub own_unexcused: bool,
    pub has_post_mat_barrier: bool,
    pub post_join_filter: bool,
    pub lat_raising_rtis: Vec<i32>,
    pub local_mat_deps: Vec<u64>,
    pub mat_bar_ctes: Vec<u64>,
    pub read_ctes: Vec<u64>,
    pub excused_readers: BTreeSet<i32>,
    pub independent_rtis: BTreeSet<i32>,
    pub raising_readers: BTreeSet<i32>,
    pub read_rtis: BTreeSet<i32>,
}

impl LevelFrame {
    fn new(visit_id: u32, copies_before: i32, whole: bool, uncond: bool) -> Self {
        Self {
            visit_id,
            copies_before,
            q_flags: 0,
            whole,
            uncond,
            is_union_all: false,
            no_where_conds: false,
            grouped_bounds: false,
            q_flags_rt: 0,
            direct: 0,
            uncovered: false,
            reads: false,
            rtable_reads: false,
            all_bar: true,
            has_bar: false,
            all_qbar: true,
            has_qbar: false,
            uncond_reach: false,
            sub_raises: false,
            sub_unexcused: false,
            cte_unexcused: false,
            sub_excused: false,
            union_sib_raises: false,
            sw_reads: false,
            sw_raises: READER_QUIET,
            own_raises: false,
            own_unexcused: false,
            has_post_mat_barrier: false,
            post_join_filter: false,
            lat_raising_rtis: Vec::new(),
            local_mat_deps: Vec::new(),
            mat_bar_ctes: Vec::new(),
            read_ctes: Vec::new(),
            excused_readers: BTreeSet::new(),
            independent_rtis: BTreeSet::new(),
            raising_readers: BTreeSet::new(),
            read_rtis: BTreeSet::new(),
        }
    }

    #[inline]
    pub(crate) fn skip_tlist(&self) -> bool {
        self.direct == 0 && !self.uncovered && self.all_bar && self.has_bar
    }

    #[inline]
    pub(crate) fn quiet_barrier(&self, quiet_body: bool) -> bool {
        quiet_body
            && ((!self.rtable_reads && !self.sw_reads)
                || (self.direct == 0 && self.all_qbar && self.has_qbar))
    }

    pub(crate) fn push_unique_mat_dep(&mut self, id: u64) {
        if !self.local_mat_deps.contains(&id) {
            self.local_mat_deps.push(id);
        }
    }
}

/// Output summary written back to C by [`CteReadSession::finish_frame`].
#[derive(Clone, Copy, Debug, Default)]
pub struct LevelFinishOutput {
    pub raises: u8,
    pub reads: bool,
    pub bar: bool,
    pub qbar: bool,
    pub uncond_reaches: bool,
    pub uncovered: bool,
}

/// Stateful safe-Rust walk context replacing `ReadWalk` + `HTAB visited`.
#[derive(Debug)]
pub struct CteReadSession {
    pub max_steps: u64,
    pub steps: u64,
    pub max_copies: i32,
    pub copies: i32,
    pub readers: i32,
    pub cte_refcount: i32,
    pub evaluate_all: bool,
    pub inline_dimension: bool,
    pub check_join_order: bool,
    pub full_join_order_needed: bool,
    pub all_covered: bool,
    pub all_uncond: bool,
    pub other_raises: bool,
    pub union_sibling_raises: bool,
    pub where_raises: bool,
    pub exact_where: bool,
    pub used_exact_where: bool,
    pub exact_union_owner: u64,
    pub exact_union_arms: i32,
    pub exact_mixed_readers: bool,
    pub only_hoist_where: bool,
    pub quiet_body: bool,
    pub where_covered: bool,
    pub rest_raises: bool,
    pub rest_whole: bool,
    pub rest_uncond: bool,
    pub aborted: bool,
    pub raising: BTreeSet<i32>,
    pub covered: BTreeSet<i32>,
    pub seen_rtes: HashSet<u64>,
    pub uncond_ctes: HashSet<u64>,
    pub fold_inputs: Vec<u64>,
    pub materialized_readers: HashSet<u64>,
    visited_map: HashMap<VisitedKey, usize>,
    visited_nodes: Vec<VisitedState>,
    frames: Vec<LevelFrame>,
}

#[derive(Debug)]
pub struct BeginLevelArgs<'a0, 'a1, 'a2> {
    pub q_id: u64,
    pub stack: &'a0 [u64],
    pub guaranteed_all: bool,
    pub guaranteed_cols: &'a1 [i32],
    pub possible_all: bool,
    pub possible_cols: &'a2 [i32],
    pub whole: bool,
    pub uncond: bool,
}
pub(crate) struct NoteRtableChildArgs<'a0> {
    pub(crate) rti: i32,
    pub(crate) is_subquery: bool,
    pub(crate) is_lateral: bool,
    pub(crate) rt_flag: u8,
    pub(crate) child_uncovered: bool,
    pub(crate) child_raises: u8,
    pub(crate) child_reads: bool,
    pub(crate) child_bar: bool,
    pub(crate) child_qbar: bool,
    pub(crate) child_uncond_reach: bool,
    pub(crate) child_mat_deps: &'a0 [u64],
    pub(crate) mat_cte_id: u64,
    pub(crate) can_indep: bool,
}
pub(crate) struct NoteCteChildArgs {
    pub(crate) cte_id: u64,
    pub(crate) cte_uncond: bool,
    pub(crate) child_uncovered: bool,
    pub(crate) child_raises: u8,
    pub(crate) child_reads: bool,
    pub(crate) child_bar: bool,
    pub(crate) child_qbar: bool,
    pub(crate) ref_in_reading: bool,
}
impl CteReadSession {
    /// Creates a new walk session initialized for one `try_readers` pass.
    pub fn new(
        max_steps: u64,
        max_copies: i32,
        cte_refcount: i32,
        raising_cols: &[i32],
        flags: u32,
    ) -> Self {
        Self {
            max_steps,
            steps: 0,
            max_copies,
            copies: 0,
            readers: 0,
            cte_refcount,
            evaluate_all: (flags & 1) != 0,
            inline_dimension: (flags & 2) != 0,
            check_join_order: (flags & 4) != 0,
            full_join_order_needed: false,
            all_covered: true,
            all_uncond: true,
            other_raises: false,
            union_sibling_raises: false,
            where_raises: (flags & 8) != 0,
            exact_where: (flags & 16) != 0,
            used_exact_where: false,
            exact_union_owner: 0,
            exact_union_arms: 0,
            exact_mixed_readers: false,
            only_hoist_where: (flags & 32) != 0,
            quiet_body: (flags & 64) != 0,
            where_covered: false,
            rest_raises: (flags & 128) != 0,
            rest_whole: true,
            rest_uncond: false,
            aborted: false,
            raising: raising_cols.iter().copied().collect(),
            covered: BTreeSet::new(),
            seen_rtes: HashSet::new(),
            uncond_ctes: HashSet::new(),
            fold_inputs: Vec::new(),
            materialized_readers: HashSet::new(),
            visited_map: HashMap::with_capacity(64),
            visited_nodes: Vec::with_capacity(64),
            frames: Vec::with_capacity(16),
        }
    }

    /// Memo lookup + step-cap check + pushes a new [`LevelFrame`] when running.
    pub fn begin_level(
        &mut self,
        BeginLevelArgs {
            q_id,
            stack,
            guaranteed_all,
            guaranteed_cols,
            possible_all,
            possible_cols,
            whole,
            uncond,
        }: BeginLevelArgs<'_, '_, '_>,
    ) -> (u8, VisitedState) {
        if self.aborted {
            return (BEGIN_ABORTED, VisitedState::default());
        }
        let flags = (guaranteed_all as u8)
            | ((whole as u8) << 1)
            | ((uncond as u8) << 2)
            | ((possible_all as u8) << 3);
        let key = VisitedKey {
            q_id,
            stack: stack.to_vec(),
            flags,
            guaranteed_cols: guaranteed_cols.to_vec(),
            possible_cols: possible_cols.to_vec(),
        };
        let id = if let Some(&existing) = self.visited_map.get(&key) {
            existing
        } else {
            let new_id = self.visited_nodes.len();
            self.visited_nodes.push(VisitedState::default());
            self.visited_map.insert(key, new_id);
            new_id
        };
        if self.visited_nodes[id].done {
            let st = self.visited_nodes[id].clone();
            self.copies = self
                .copies
                .saturating_add(st.copies)
                .min(self.max_copies.saturating_add(1));
            return (BEGIN_CACHED, st);
        }
        self.steps += 1;
        if self.steps > self.max_steps {
            self.aborted = true;
            self.other_raises = true;
            self.all_covered = false;
            return (BEGIN_ABORTED, VisitedState::default());
        }
        self.frames
            .push(LevelFrame::new(id as u32, self.copies, whole, uncond));
        (BEGIN_RUN, VisitedState::default())
    }

    /// Pops frame on fold failure (`sift_cte_folded_query_cached == NULL`).
    pub(crate) fn mark_fold_failed(&mut self) {
        self.frames.pop();
        self.other_raises = true;
        self.all_covered = false;
    }

    /// Initializes the current frame's query flags and computes `q_flags_rt`.
    pub fn init_frame(
        &mut self,
        q_flags: u64,
        no_where_conds: bool,
        grouped_bounds: bool,
        is_union_all: bool,
        tlist_replaces: bool,
    ) -> u8 {
        let Some(fr) = self.frames.last_mut() else {
            return 0;
        };
        fr.q_flags = q_flags;
        fr.no_where_conds = no_where_conds;
        fr.grouped_bounds = grouped_bounds;
        fr.is_union_all = is_union_all;
        let qrt = compute_q_flags(ComputeQFlagsArgs {
            whole: fr.whole,
            uncond: fr.uncond,
            no_where_conds,
            has_limit_offset: (q_flags & (QF_LIMIT | QF_OFFSET)) != 0,
            grouped_bounds,
            has_rowmarks: (q_flags & QF_ROWMARKS) != 0,
            has_setop: (q_flags & QF_SETOP) != 0,
            tlist_replaces,
        });
        fr.q_flags_rt = qrt;
        qrt
    }

    /// Records a direct reference to the target CTE inside the active frame.
    ///
    /// Returns `(is_new_rte, is_uncovered, readers_count)`.
    pub fn note_direct_cte(
        &mut self,
        rti: i32,
        rte_id: u64,
        rt_flag: u8,
        whole_reader: bool,
        post_srf_whole: bool,
        covered_cols: &[i32],
    ) -> (bool, bool, i32) {
        let u = (rt_flag & RT_UNCOND) != 0;
        self.copies = self
            .copies
            .saturating_add(1)
            .min(self.max_copies.saturating_add(1));
        self.rest_whole &= whole_reader || post_srf_whole;
        self.rest_uncond |= u && whole_reader;
        self.all_uncond &= u;
        let is_new = self.seen_rtes.insert(rte_id);
        if is_new {
            self.readers += 1;
        }
        let col_set: BTreeSet<i32> = covered_cols.iter().copied().collect();
        let uncovered = !self.raising.is_subset(&col_set);
        if uncovered {
            self.all_covered = false;
        }
        if u {
            self.covered.extend(col_set);
        }
        if self.where_raises && (rt_flag & RT_UNCOND_W) != 0 {
            self.where_covered = true;
        }
        if let Some(fr) = self.frames.last_mut() {
            fr.direct = rti;
            fr.reads = true;
            fr.rtable_reads = true;
            if uncovered {
                fr.uncovered = true;
            }
            if (rt_flag & RT_LOCAL_UNCOND_W) != 0 {
                fr.uncond_reach = true;
            }
        }
        (is_new, uncovered, self.readers)
    }

    /// Marks `other_raises` when an uncovered direct reader may read a raising col.
    pub(crate) fn note_uncovered_reads(&mut self, rall: bool, read_cols: &[i32]) {
        if rall || read_cols.iter().any(|c| self.raising.contains(c)) {
            self.other_raises = true;
        }
    }

    /// Updates exact-reader tracking metadata after `sift_cte_note_exact_reader`.
    pub(crate) fn sync_exact_reader(&mut self, union_owner: u64, union_arms: i32, mixed: bool) {
        self.exact_union_owner = union_owner;
        self.exact_union_arms = union_arms;
        self.exact_mixed_readers = mixed;
    }

    /// Records the outcome of walking an `rtable` child (subquery, inlined CTE, or mat CTE ref).
    pub(crate) fn note_rtable_child(
        &mut self,
        NoteRtableChildArgs {
            rti,
            is_subquery,
            is_lateral,
            rt_flag,
            child_uncovered,
            child_raises,
            child_reads,
            child_bar,
            child_qbar,
            child_uncond_reach,
            child_mat_deps,
            mat_cte_id,
            can_indep,
        }: NoteRtableChildArgs<'_>,
    ) {
        if mat_cte_id != 0 && (rt_flag & RT_UNCOND) != 0 {
            self.uncond_ctes.insert(mat_cte_id);
        }
        let where_raises = self.where_raises;
        let raising_empty = self.raising.is_empty();
        let rest_raises = self.rest_raises;
        let quiet_body = self.quiet_body;
        let Some(fr) = self.frames.last_mut() else {
            return;
        };
        if mat_cte_id != 0 {
            if (rt_flag & RT_LOCAL_UNCOND_W) != 0 {
                fr.push_unique_mat_dep(mat_cte_id);
            }
        } else {
            fr.uncovered |= child_uncovered;
            if (rt_flag & RT_LOCAL_UNCOND_W) != 0 {
                fr.uncond_reach |= child_uncond_reach;
                for &d in child_mat_deps {
                    fr.push_unique_mat_dep(d);
                }
            }
        }
        if child_raises == READER_RAISES && !child_reads {
            let lat_shape = ((where_raises && raising_empty && !rest_raises && fr.uncond)
                || quiet_body)
                && (fr.q_flags & (QF_LIMIT | QF_OFFSET | QF_SETOP | QF_ROWMARKS)) == 0
                && is_subquery
                && is_lateral;
            if fr.is_union_all && is_subquery {
                fr.union_sib_raises = true;
            } else if lat_shape {
                fr.lat_raising_rtis.push(rti);
            } else if quiet_body && can_indep {
                fr.independent_rtis.insert(rti);
            } else {
                fr.sub_unexcused = true;
            }
        } else {
            fr.sub_raises |= child_raises == READER_RAISES;
        }
        fr.sub_excused |= child_raises == READER_RAISES_EXCUSED;
        if child_reads {
            if child_raises != READER_QUIET {
                fr.raising_readers.insert(rti);
            }
            if child_raises == READER_RAISES_EXCUSED {
                fr.excused_readers.insert(rti);
            }
            fr.reads = true;
            fr.rtable_reads = true;
            if (fr.q_flags & QF_SETOP) != 0 && is_subquery {
                fr.read_rtis.insert(rti);
            }
            fr.all_bar &= child_bar;
            fr.has_bar |= child_bar;
            fr.all_qbar &= child_qbar;
            fr.has_qbar |= child_qbar;
        }
    }

    /// Records the outcome of walking a materialized CTE in `q->cteList`.
    pub(crate) fn note_cte_child(
        &mut self,
        NoteCteChildArgs {
            cte_id,
            cte_uncond,
            child_uncovered,
            child_raises,
            child_reads,
            child_bar,
            child_qbar,
            ref_in_reading,
        }: NoteCteChildArgs,
    ) {
        if self.where_raises && child_reads && cte_uncond {
            self.materialized_readers.insert(cte_id);
        }
        let Some(fr) = self.frames.last_mut() else {
            return;
        };
        fr.uncovered |= child_uncovered;
        if child_raises == READER_RAISES && !child_reads {
            if fr.is_union_all && !ref_in_reading {
                fr.union_sib_raises = true;
            } else {
                fr.cte_unexcused = true;
            }
        } else {
            fr.sub_raises |= child_raises == READER_RAISES;
        }
        fr.sub_excused |= child_raises == READER_RAISES_EXCUSED;
        if child_reads {
            let mat_bar = cte_uncond && child_bar;
            let mat_qbar = cte_uncond && child_qbar;
            fr.read_ctes.push(cte_id);
            if mat_bar {
                fr.mat_bar_ctes.push(cte_id);
            }
            fr.all_bar &= mat_bar;
            fr.has_bar |= mat_bar;
            fr.all_qbar &= mat_qbar;
            fr.has_qbar |= mat_qbar;
        }
        fr.reads |= child_reads;
    }

    /// Notes sublink walk outcome and returns `(check_mat_barrier, skip_own_tlist, rest_covered, need_own_raises)`.
    pub(crate) fn note_post_sublinks(
        &mut self,
        sw_uncovered: bool,
        sw_raises: u8,
        sw_reads: bool,
        is_safe_q: bool,
        post_join_filter: bool,
        sub_lat_failed: bool,
    ) -> (bool, bool, bool, bool) {
        let quiet_body = self.quiet_body;
        let rest_raises = self.rest_raises;
        let Some(fr) = self.frames.last_mut() else {
            return (false, false, false, false);
        };
        let skip_tlist_before = fr.skip_tlist();
        if sub_lat_failed {
            fr.sub_unexcused = true;
        }
        fr.uncovered |= sw_uncovered;
        fr.sub_raises |= sw_raises == READER_RAISES;
        fr.sub_excused |= sw_raises == READER_RAISES_EXCUSED;
        if sw_raises == READER_RAISES && !is_safe_q {
            fr.sub_unexcused = true;
        }
        fr.reads |= sw_reads;
        fr.sw_reads = sw_reads;
        fr.sw_raises = sw_raises;
        fr.all_bar &= !sw_reads;
        fr.all_qbar &= !sw_reads;
        fr.post_join_filter = post_join_filter;
        let check_mbar = fr.reads
            && skip_tlist_before
            && !sw_reads
            && sw_raises == READER_QUIET
            && !fr.mat_bar_ctes.is_empty();
        let skip_own_tlist = skip_tlist_before && !sw_reads;
        let rest_covered = (fr.direct != 0 && !fr.uncovered && rest_raises) || quiet_body;
        let need_own = !(fr.reads && post_join_filter) && !is_safe_q;
        let reads = fr.reads;
        self.full_join_order_needed |= reads && post_join_filter;
        (check_mbar, skip_own_tlist, rest_covered, need_own)
    }

    /// Notes whether a materialized barrier matched `mat_bar_ctes` and folds `cte_unexcused`.
    pub(crate) fn note_mat_barrier(&mut self, mbar_id: u64) -> bool {
        let Some(fr) = self.frames.last_mut() else {
            return false;
        };
        let hit = mbar_id != 0 && fr.mat_bar_ctes.contains(&mbar_id);
        if hit {
            fr.has_post_mat_barrier = true;
            fr.sub_unexcused = false;
        }
        fr.sub_unexcused |= fr.cte_unexcused;
        hit
    }

    /// Evaluates `own_raises` policy branch for the current frame.
    ///
    /// Returns `(branch_code, exact_fold, plain_mat_reader, need_uncond_append)`.
    pub fn eval_frame_own_raises(
        &mut self,
        sorts_raise: bool,
        has_jt: bool,
        has_having: bool,
        has_sort: bool,
        jt_quals_raise: bool,
        from_one_ref: bool,
        pre_scan_raises: bool,
    ) -> (u8, bool, bool, bool) {
        let Some(fr) = self.frames.last_mut() else {
            return (OWN_BRANCH_UNEXCUSED, false, false, false);
        };
        fr.own_raises = true;
        let exact_fold = self.exact_where
            && !self.exact_mixed_readers
            && (self.exact_union_owner == 0 || self.exact_union_arms == self.cte_refcount);
        let grouped_stage_ok = fr.uncond && fr.grouped_bounds && !sorts_raise;
        let where_only = self.where_raises
            && self.raising.is_empty()
            && !self.rest_raises
            && (fr.uncond || exact_fold)
            && has_jt
            && (!has_having || grouped_stage_ok)
            && (!has_sort || grouped_stage_ok)
            && (!jt_quals_raise || exact_fold);
        let plain_mat_reader =
            !fr.reads && fr.no_where_conds && fr.local_mat_deps.len() == 1 && from_one_ref;

        if (fr.reads && (self.quiet_body || where_only))
            || (where_only && (plain_mat_reader || exact_fold))
        {
            return (OWN_BRANCH_QUIET_OWN, exact_fold, plain_mat_reader, false);
        }
        self.eval_frame_own_fallback(from_one_ref, pre_scan_raises, false)
    }

    /// Fallback branch after `quiet_own_raises_ok` returned false (or was skipped).
    pub(crate) fn eval_frame_own_fallback(
        &mut self,
        from_one_ref: bool,
        pre_scan_raises: bool,
        quiet_ok_succeeded: bool,
    ) -> (u8, bool, bool, bool) {
        if quiet_ok_succeeded {
            return (OWN_BRANCH_BARRIER, false, false, false);
        }
        let quiet_body = self.quiet_body;
        let only_hoist = self.only_hoist_where;
        let Some(fr) = self.frames.last_mut() else {
            return (OWN_BRANCH_UNEXCUSED, false, false, false);
        };
        let qb = fr.quiet_barrier(quiet_body);
        if fr.reads && (qb || fr.has_post_mat_barrier) {
            return (OWN_BRANCH_BARRIER, false, false, false);
        }
        let has_lo = (fr.q_flags & (QF_LIMIT | QF_OFFSET)) != 0;
        if only_hoist
            && !pre_scan_raises
            && (!has_lo || fr.grouped_bounds)
            && (fr.uncond_reach || !fr.local_mat_deps.is_empty())
        {
            return (OWN_BRANCH_ONLY_HOIST, false, false, !fr.uncond_reach);
        }
        if !fr.reads
            && !pre_scan_raises
            && (fr.q_flags & QF_HAS_AGGS) != 0
            && (fr.q_flags & QF_HAS_JT) != 0
            && from_one_ref
        {
            return (OWN_BRANCH_POSTAGG_MAT, false, false, false);
        }
        fr.own_unexcused = true;
        (OWN_BRANCH_UNEXCUSED, false, false, false)
    }

    /// Records the outcome of `sift_cte_quiet_own_raises_ok`.
    pub(crate) fn record_quiet_own_result(
        &mut self,
        exact_fold: bool,
        where_float_fold: bool,
        plain_mat_reader: bool,
    ) {
        if exact_fold {
            self.used_exact_where = true;
        }
        if where_float_fold && !plain_mat_reader && !exact_fold {
            if let Some(fr) = self.frames.last_mut() {
                fr.own_unexcused = true;
            }
        } else if where_float_fold
            && plain_mat_reader
            && !exact_fold
            && let Some(first_id) = self
                .frames
                .last()
                .and_then(|f| f.local_mat_deps.first())
                .copied()
            && !self.fold_inputs.contains(&first_id)
        {
            self.fold_inputs.push(first_id);
        }
    }

    /// Marks `own_unexcused = true` on the active frame.
    pub(crate) fn mark_own_unexcused(&mut self) {
        if let Some(fr) = self.frames.last_mut() {
            fr.own_unexcused = true;
        }
    }

    /// Marks `uncond_reach = true` (and `where_covered` if `uncond && where_raises`).
    pub(crate) fn note_from_covers_uncond(&mut self) {
        if let Some(fr) = self.frames.last_mut() {
            fr.uncond_reach = true;
            if fr.uncond && self.where_raises {
                self.where_covered = true;
            }
        }
    }

    /// Pops the active frame, synthesizes raise/barrier/memo state, and returns `(out, local_mat_deps)`.
    pub fn finish_frame(
        &mut self,
        has_full_join: bool,
        fj_leaves: &[i32],
        fj_leaf_whole_uncond: bool,
    ) -> (LevelFinishOutput, Vec<u64>) {
        let Some(fr) = self.frames.pop() else {
            return (
                LevelFinishOutput {
                    raises: READER_RAISES,
                    reads: true,
                    bar: false,
                    qbar: false,
                    uncond_reaches: false,
                    uncovered: true,
                },
                Vec::new(),
            );
        };
        if self.aborted {
            return (
                LevelFinishOutput {
                    raises: READER_RAISES,
                    reads: true,
                    bar: false,
                    qbar: false,
                    uncond_reaches: false,
                    uncovered: true,
                },
                Vec::new(),
            );
        }
        let independent_raises = !fr.independent_rtis.is_empty();
        let multi_raises = fr.excused_readers.len() > 1
            || fr.independent_rtis.len() > 1
            || (fr.sub_excused && (fr.sub_raises || fr.sub_unexcused));
        let competing = independent_raises && (fr.own_raises || fr.sub_raises || fr.sub_excused);
        let unexcused =
            (fr.own_unexcused || fr.sub_unexcused) && !fr.quiet_barrier(self.quiet_body);
        let full_order = fr.reads && (multi_raises || competing || unexcused) && has_full_join;

        if fr.reads && (full_order || competing || unexcused) {
            let fj_set: BTreeSet<i32> = fj_leaves.iter().copied().collect();
            self.full_join_order_needed |= full_order;
            if fj_set.is_empty()
                || !self.quiet_body
                || fr.own_raises
                || fr.own_unexcused
                || fr.sub_raises
                || fr.sub_unexcused
                || fr.union_sib_raises
                || self.inline_dimension
                || fr.sw_raises != READER_QUIET
                || (fr.sub_excused && fr.excused_readers.is_empty())
                || !fr.excused_readers.is_subset(&fj_set)
                || !fr.independent_rtis.is_subset(&fj_set)
                || !fj_leaf_whole_uncond
            {
                self.other_raises = true;
            }
        }
        self.union_sibling_raises |= fr.union_sib_raises && fr.reads;
        let sub_raises = fr.sub_raises || fr.union_sib_raises;

        let raises = if fr.own_unexcused || sub_raises || fr.sub_unexcused || independent_raises {
            READER_RAISES
        } else if fr.own_raises || fr.sub_excused {
            READER_RAISES_EXCUSED
        } else {
            READER_QUIET
        };

        let has_lo = (fr.q_flags & (QF_LIMIT | QF_OFFSET)) != 0;
        let has_setop = (fr.q_flags & QF_SETOP) != 0;
        let has_aggs = (fr.q_flags & QF_HAS_AGGS) != 0;
        let has_group = (fr.q_flags & QF_GROUP) != 0;
        let has_gsets = (fr.q_flags & QF_GSETS) != 0;
        let has_window = (fr.q_flags & QF_WINDOW) != 0;
        let has_distinct = (fr.q_flags & QF_DISTINCT) != 0;

        let bar = fr.reads
            && !fr.uncovered
            && !fr.sw_reads
            && ((fr.direct == 0 && fr.all_bar && fr.has_bar)
                || ((has_aggs || has_group || has_gsets)
                    && fr.no_where_conds
                    && (!has_lo || fr.grouped_bounds)
                    && !has_setop));
        let qbar = fr.reads
            && !fr.sw_reads
            && ((fr.direct == 0 && fr.all_qbar && fr.has_qbar)
                || has_lo
                || (has_aggs
                    && !has_group
                    && !has_gsets
                    && !has_window
                    && !has_distinct
                    && !has_setop));

        let id = fr.visit_id as usize;
        if id < self.visited_nodes.len() {
            self.visited_nodes[id] = VisitedState {
                done: true,
                uncovered: fr.uncovered,
                raises,
                reads: fr.reads,
                bar,
                qbar,
                uncond_reaches: fr.uncond_reach,
                copies: self.copies - fr.copies_before,
                mat_deps: fr.local_mat_deps.clone(),
            };
        }
        (
            LevelFinishOutput {
                raises,
                reads: fr.reads,
                bar,
                qbar,
                uncond_reaches: fr.uncond_reach,
                uncovered: fr.uncovered,
            },
            fr.local_mat_deps,
        )
    }

    /// Accessor for active frame's `lat_raising_rtis`, `read_rtis`, `read_ctes`, `mat_bar_ctes`, `local_mat_deps`, `raising_readers`.
    pub(crate) fn active_frame(&self) -> Option<&LevelFrame> {
        self.frames.last()
    }

    /// Computes the final `try_readers` verdict and output flags.
    pub fn finalize(
        &self,
        has_full_join_out: bool,
        uncond_reach_resolved: bool,
    ) -> (bool, i32, bool, bool, bool) {
        let mut ok = !self.aborted
            && (self.max_copies == 0 || self.copies <= self.max_copies)
            && !self.other_raises
            && (self.exact_where || !self.full_join_order_needed || has_full_join_out)
            && (!self.used_exact_where
                || (!self.exact_mixed_readers
                    && (self.exact_union_owner == 0
                        || self.exact_union_arms == self.cte_refcount)))
            && (self.quiet_body
                || (self.readers == self.cte_refcount
                    && (!self.where_raises || self.where_covered || self.used_exact_where)
                    && (!self.rest_raises || self.rest_uncond)
                    && (!self.union_sibling_raises
                        || (self.all_covered && self.rest_whole && self.all_uncond))
                    && (self.all_covered || self.raising.is_subset(&self.covered))
                    && uncond_reach_resolved));
        if ok {
            for id in &self.fold_inputs {
                if !self.materialized_readers.contains(id) {
                    ok = false;
                    break;
                }
            }
        }
        let serial_append = ok && !self.quiet_body && self.union_sibling_raises;
        let fj_order = ok && !self.exact_where && self.full_join_order_needed;
        let keep_mat = ok && !self.quiet_body && !self.exact_where;
        (ok, self.copies, serial_append, fj_order, keep_mat)
    }
}
