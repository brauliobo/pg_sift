//! Pure-Rust analytical planner arm pricing, trial save/restore stack, and
//! refusal attribution state machine (`#![forbid(unsafe_code)]`).

use crate::{
    RefusalSlug, arm_cost_within_fuzz, arm_restore_classify, arm_restore_should_replace,
    refusal_cat_name,
};

pub const REFUSE_NONE: u32 = 0;

pub fn slug_to_c_enum(slug: RefusalSlug) -> u32 {
    RefusalSlug::ALL
        .iter()
        .position(|&s| s == slug)
        .map_or(0, |i| (i + 1) as u32)
}

#[derive(Clone, Debug)]
pub struct ArmPrice {
    pub name: String,
    pub scan: f64,
    pub normal: f64,
    pub used: bool,
    pub why: u32,
    pub detail: Option<String>,
    pub spill: f64,
    pub spill_detail: Option<String>,
    pub of_shape: bool,
    pub placed: bool,
    pub cost_note: Option<String>,
    pub why_rows: f64,
    pub scan_rows: f64,
    pub level: i32,
    pub candidate_oid: u32,
    pub candidate_am: u32,
    pub cube_ordinal: i32,
    pub coverage: f64,
    pub linked_ratio: f64,
}

#[derive(Clone, Debug)]
pub struct TrialRefusal {
    pub arm: String,
    pub detail: Option<String>,
    pub why: u32,
    pub scan: f64,
    pub normal: f64,
}

#[derive(Clone, Debug)]
pub struct SavedArms {
    pub arms: Vec<ArmPrice>,
    pub deferred: Vec<TrialRefusal>,
}

#[derive(Debug)]
pub struct ArmTracker {
    pub arms: Vec<ArmPrice>,
    pub trial_refusals: Vec<TrialRefusal>,
    pub trial_depth: i32,
    pub cur_query_level: i32,
    pub saved_stack: Vec<Option<SavedArms>>,
}

impl Default for ArmTracker {
    fn default() -> Self {
        Self {
            arms: Vec::new(),
            trial_refusals: Vec::new(),
            trial_depth: 0,
            cur_query_level: 1,
            saved_stack: Vec::new(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn compute_arm_why(
    used: bool,
    scan: f64,
    normal: f64,
    spill: f64,
    placed: bool,
    why_rows: f64,
    scan_rows: f64,
    raw_why: u32,
) -> u32 {
    if used {
        return 0;
    }
    let refused_larger = why_rows > scan_rows;
    if scan.is_infinite() || placed || refused_larger {
        return if raw_why != 0 {
            raw_why
        } else {
            slug_to_c_enum(RefusalSlug::Other)
        };
    }
    if spill > 0.0 && normal >= 0.0 && (scan - spill) <= normal {
        slug_to_c_enum(RefusalSlug::GroupMemory)
    } else {
        slug_to_c_enum(RefusalSlug::Cost)
    }
}

pub fn arm_why(a: &ArmPrice) -> u32 {
    compute_arm_why(
        a.used,
        a.scan,
        a.normal,
        a.spill,
        a.placed,
        a.why_rows,
        a.scan_rows,
        a.why,
    )
}

pub fn arm_detail(a: &ArmPrice, explaining: bool) -> Option<String> {
    let cost_why = slug_to_c_enum(RefusalSlug::Cost);
    let mem_why = slug_to_c_enum(RefusalSlug::GroupMemory);
    let why = arm_why(a);
    if why == cost_why && why != a.why && explaining && a.normal >= 0.0 {
        let fuzz_s = if arm_cost_within_fuzz(a.scan, a.normal) {
            ", equal within PostgreSQL's fuzz factor of 1%"
        } else {
            ""
        };
        let note_sep = if a.cost_note.is_some() { ", " } else { "" };
        let note_s = a.cost_note.as_deref().unwrap_or("");
        return Some(format!(
            "sift_cost={:.2} vs pg_cost={:.2}{fuzz_s}{note_sep}{note_s}",
            a.scan, a.normal
        ));
    }
    if why == mem_why {
        a.spill_detail.clone()
    } else if why == a.why {
        a.detail.clone()
    } else {
        None
    }
}

pub fn apply_cand(
    a: &mut ArmPrice,
    amoid: u32,
    cube_ordinal: i32,
    coverage: f64,
    linked_ratio: f64,
) {
    if amoid != 0 {
        a.candidate_am = amoid;
    }
    if cube_ordinal >= 0 {
        a.cube_ordinal = cube_ordinal;
    }
    if coverage >= 0.0 {
        a.coverage = coverage;
    }
    if linked_ratio >= 0.0 {
        a.linked_ratio = linked_ratio;
    }
}

impl ArmTracker {
    pub fn reset(&mut self) {
        self.arms.clear();
        self.trial_refusals.clear();
        self.trial_depth = 0;
        self.cur_query_level = 1;
        self.saved_stack.clear();
    }

    pub fn enter_level(&mut self, level: i32) -> i32 {
        let prev = self.cur_query_level;
        self.cur_query_level = if level > 0 { level } else { 1 };
        prev
    }

    pub fn leave_level(&mut self, prev: i32) {
        self.cur_query_level = if prev > 0 { prev } else { 1 };
    }

    pub fn find_or_add_arm(&mut self, name: &str, candidate_oid: u32) -> usize {
        if let Some(idx) = self.arms.iter().position(|x| {
            x.level == self.cur_query_level && x.candidate_oid == candidate_oid && x.name == name
        }) {
            return idx;
        }
        self.arms.push(ArmPrice {
            name: name.to_string(),
            scan: f64::INFINITY,
            normal: -1.0,
            used: false,
            why: REFUSE_NONE,
            detail: None,
            spill: 0.0,
            spill_detail: None,
            of_shape: false,
            placed: false,
            cost_note: None,
            why_rows: 0.0,
            scan_rows: 0.0,
            level: self.cur_query_level,
            candidate_oid,
            candidate_am: 0,
            cube_ordinal: -1,
            coverage: -1.0,
            linked_ratio: -1.0,
        });
        self.arms.len() - 1
    }

    pub fn drain_trial_refusals(&mut self) -> Vec<TrialRefusal> {
        self.trial_depth = 0;
        core::mem::take(&mut self.trial_refusals)
    }

    pub fn record_cost_note(&mut self, arm: &str, scan: f64, note: &str) {
        let idx = self.find_or_add_arm(arm, 0);
        if scan <= self.arms[idx].scan {
            self.arms[idx].cost_note = Some(note.to_string());
        }
    }

    pub fn record_refused(
        &mut self,
        arm: &str,
        why: u32,
        detail: Option<&str>,
        of_shape: bool,
        rows: f64,
    ) {
        let idx = self.find_or_add_arm(arm, 0);
        let a = &mut self.arms[idx];
        if a.why != REFUSE_NONE && (of_shape || !a.of_shape) && rows <= a.why_rows {
            return;
        }
        a.why = why;
        a.detail = detail.map(ToOwned::to_owned);
        a.of_shape = of_shape;
        a.why_rows = rows;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_candidate_refused(
        &mut self,
        arm: &str,
        cand_oid: u32,
        amoid: u32,
        cube_ordinal: i32,
        coverage: f64,
        linked_ratio: f64,
        why: u32,
        detail: Option<&str>,
        of_shape: bool,
    ) {
        let idx = self.find_or_add_arm(arm, cand_oid);
        let a = &mut self.arms[idx];
        apply_cand(a, amoid, cube_ordinal, coverage, linked_ratio);
        if a.why != REFUSE_NONE && (of_shape || !a.of_shape) {
            return;
        }
        a.why = why;
        a.detail = detail.map(ToOwned::to_owned);
        a.of_shape = of_shape;
    }

    pub fn save_snapshot(&mut self) -> usize {
        let saved = SavedArms {
            arms: self.arms.clone(),
            deferred: self.trial_refusals.clone(),
        };
        self.arms.clear();
        self.trial_refusals.clear();
        self.trial_depth += 1;
        self.saved_stack.push(Some(saved));
        self.saved_stack.len()
    }

    pub fn restore_snapshot(
        &mut self,
        token: usize,
        cost_arm: Option<&str>,
        propagate_mask: u32,
        scan_cost: f64,
        normal_cost: f64,
    ) {
        let cost_why = slug_to_c_enum(RefusalSlug::Cost);
        let trial = core::mem::take(&mut self.arms);
        if token > 0 && token <= self.saved_stack.len() {
            if let Some(prev) = self.saved_stack[token - 1].take() {
                self.arms = prev.arms;
                self.trial_refusals = prev.deferred;
            } else {
                self.arms.clear();
                self.trial_refusals.clear();
            }
            if self.trial_depth > 0 {
                self.trial_depth -= 1;
            }
        } else {
            self.arms.clear();
            self.trial_refusals.clear();
        }
        for t in trial {
            let (cost, shape) = arm_restore_classify(
                t.name == "scope",
                t.name == "single",
                t.scan.is_infinite(),
                arm_why(&t),
                t.of_shape,
                cost_arm.is_some(),
                propagate_mask,
                cost_why,
                REFUSE_NONE,
            );
            if !cost && !shape {
                continue;
            }
            let pos = self
                .arms
                .iter()
                .position(|x| x.level == t.level && x.name == t.name);
            if pos.is_none() && cost {
                let prev = self.cur_query_level;
                self.cur_query_level = if t.level > 0 { t.level } else { 1 };
                let idx = self.find_or_add_arm(&t.name, 0);
                self.cur_query_level = prev;
                self.arms[idx] = t;
            } else if let Some(idx) = pos {
                let sa = &self.arms[idx];
                if arm_restore_should_replace(
                    sa.used,
                    arm_why(sa),
                    sa.of_shape,
                    sa.scan.is_infinite(),
                    cost,
                    shape,
                    propagate_mask,
                    cost_why,
                ) {
                    self.arms[idx] = t;
                }
            }
        }
        if let Some(ca) = cost_arm {
            let idx = self.find_or_add_arm(ca, 0);
            let old = self.arms[idx].clone();
            self.arms[idx] = ArmPrice {
                name: ca.to_string(),
                scan: scan_cost,
                normal: normal_cost,
                used: false,
                why: cost_why,
                detail: None,
                spill: 0.0,
                spill_detail: None,
                of_shape: false,
                placed: false,
                cost_note: None,
                why_rows: old.scan_rows,
                scan_rows: old.scan_rows,
                level: old.level,
                candidate_oid: old.candidate_oid,
                candidate_am: old.candidate_am,
                cube_ordinal: old.cube_ordinal,
                coverage: old.coverage,
                linked_ratio: old.linked_ratio,
            };
        }
    }

    pub fn push_trial_refusal(
        &mut self,
        arm: &str,
        why: u32,
        detail: Option<&str>,
        scan: f64,
        normal: f64,
    ) {
        self.trial_refusals.push(TrialRefusal {
            arm: arm.to_string(),
            detail: detail.map(ToOwned::to_owned),
            why,
            scan,
            normal,
        });
    }

    pub fn record_priced_spill(
        &mut self,
        arm: &str,
        rows: f64,
        scan: f64,
        normal: f64,
        spill: f64,
        detail: Option<&str>,
    ) {
        let idx = self.find_or_add_arm(arm, 0);
        let ap = &mut self.arms[idx];
        ap.scan_rows = ap.scan_rows.max(rows);
        if scan < ap.scan {
            ap.scan = scan;
            ap.spill = spill;
            ap.spill_detail = detail.map(ToOwned::to_owned);
        }
        if normal >= 0.0 {
            ap.normal = if ap.normal < 0.0 {
                normal
            } else {
                ap.normal.min(normal)
            };
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_cand_priced(
        &mut self,
        arm: &str,
        oid: u32,
        amoid: u32,
        cube_ord: i32,
        cov: f64,
        lr: f64,
        sc: f64,
        nm: f64,
    ) {
        let idx = self.find_or_add_arm(arm, oid);
        let ap = &mut self.arms[idx];
        apply_cand(ap, amoid, cube_ord, cov, lr);
        if sc < ap.scan {
            ap.scan = sc;
        }
        if nm >= 0.0 {
            ap.normal = if ap.normal < 0.0 {
                nm
            } else {
                ap.normal.min(nm)
            };
        }
    }

    pub fn record_refused_cat(&mut self, arm: &str, why: u32, detail: Option<&str>, ct: u32) {
        let cat_name = refusal_cat_name(ct);
        let combined = match detail {
            Some(d) => format!("{cat_name}: {d}"),
            None => cat_name.to_string(),
        };
        let idx = self.find_or_add_arm(arm, 0);
        let ap = &mut self.arms[idx];
        if ap.why != REFUSE_NONE && ap.detail.is_some() {
            return;
        }
        ap.why = why;
        ap.detail = Some(combined);
        ap.of_shape = false;
        ap.why_rows = f64::INFINITY;
    }
}
