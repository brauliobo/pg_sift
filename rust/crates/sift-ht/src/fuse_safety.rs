//! Safe Rust fuse safety engine (`src/agg/fuse/pg_hooks.c`):
//! plan-time raising checks, batch cast/overflow/float8-boundedness proofs,
//! path-flag packing, recordset probe validation, InitPlan constant-parameter
//! fixed-point reachability, and cursor-execution checks.

use std::collections::BTreeSet;

use sift_host::SiftError;

/// PG built-in OIDs & Sift enum constants matching `agg/fuse/keys.h` and `agg/ext.h`.
pub const FS_OID_TEXT: u32 = 25;
pub const FS_OID_FLOAT8: u32 = 701;
pub const FS_OID_NUMERIC: u32 = 1700;
pub const FS_OID_JSONB: u32 = 3802;

pub const FS_AGG_SUM: u32 = 2;
pub const FS_AGG_AVG: u32 = 3;
pub const FS_AGG_STDDEV_POP: u32 = 10;
pub const FS_AGG_VAR_SAMP: u32 = 13;

pub const FS_SRC_ELEM: u8 = 2;
pub const FS_SDB_OK: u32 = 0;
pub const FS_SVD_ARITH: u32 = 5;
pub const FS_SVD_NUM_EXPR: u32 = 6;
pub const FS_SVD_PG_EXPR: u32 = 7;

pub const FS_OID_FLOAT4: u32 = 700;
pub const FS_AGG_SUM_DISTINCT: u32 = 18;
pub const FS_AGG_AVG_DISTINCT: u32 = 19;

pub const FS_E_UNNEST: u32 = 0;
pub const FS_E_RECORDSET: u32 = 1;
pub const FS_E_PATH: u32 = 2;
pub const FS_E_ELEMS_INT: u32 = 5;
pub const FS_E_MEMBERS: u32 = 6;
pub const FS_E_EACH: u32 = 7;

pub const FS_V_TEXT: u32 = 1;
pub const FS_V_CAST: u32 = 3;
pub const FS_V_NUMBER: u32 = 4;

pub const FS_PATHS_DONE: u8 = 0x01;
pub const FS_PATHS_F8_BOUNDED: u8 = 0x02;
pub const FS_PATHS_EXACT_OK: u8 = 0x04;
pub const FS_PATHS_UNNEST_RAISE: u8 = 0x08;
pub const FS_PATHS_OTHER_RAISE: u8 = 0x10;
pub const FS_PATHS_FAIL: u8 = 0x20;

pub const FS_RAISE_DATE: u8 = 0x01;
pub const FS_RAISE_OVF: u8 = 0x02;
pub const FS_RAISE_UNNEST: u8 = 0x04;
pub const FS_RAISE_OTHER: u8 = 0x08;

/// Compact `SiftAggCol` IR.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FuseColIr {
    pub jmember: i32,
    pub jleaf: i32,
    pub typid: u32,
    pub jint: bool,
    pub jtype: bool,
    pub jsonb_cast: bool,
}

/// Compact `SiftAggXElem` IR.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FuseElemIr {
    pub fn_kind: u32,
    pub vread: u32,
    pub group_leaf: i32,
    pub ncols: i32,
    pub attno: i16,
    pub left: bool,
    pub semi: bool,
    pub col_kind: [u8; 16],
    pub col_leaf: [i32; 16],
    pub col_type: [u32; 16],
    pub col_valid_type: [u32; 16],
}

/// Compact `SiftAggCall` IR.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FuseAggIr {
    pub folds_overflow: bool,
    pub arg_src: u8,
    pub arg_slot: i16,
    pub arg_jleaf: i32,
    pub arg_typid: u32,
    pub arg2_typid: u32,
    pub nxcols: i32,
    pub base_kind: u32,
    pub kind: u32,
}

/// Summary of `SiftAggSpec` fields queried by fuse safety proofs.
#[derive(Copy, Clone, Debug, Default)]
pub struct FuseSpecSummary {
    pub may_raise: bool,
    pub date_range_raises: bool,
    pub disqualified_spec: bool,
    pub plan_exprs_bad: bool,
    pub plan_date_raises: bool,
    pub group_order_bad: bool,
    pub has_ext: bool,
    pub unnest: bool,
    pub nparts: i32,
    pub relid_valid: bool,
    pub has_ops: bool,
    pub fuse_paths_flags: u8,
    pub ext_probe_bad: bool,
    pub late_probe_raises: bool,
    pub arm_early_bad: bool,
    pub custom_plans_raise: bool,
    pub has_planned: bool,
    pub cursor_exec: bool,
}

/// Result of checking one storage source's float8/exact path bounds.
#[derive(Copy, Clone, Debug, Default)]
pub struct FuseSourceBoundsOut {
    pub plan_not_cheap: bool,
    pub has_f8_hook: bool,
    pub f8_ok: bool,
    pub exact_ok: bool,
}

/// Result of scanning all columns and elements of a `SiftAggSpec`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FuseCastScan {
    pub ok: bool,
    pub col_f8: bool,
    pub unnest_raise: bool,
    pub f8_leaves: Vec<i32>,
    pub exact_leaves: Vec<i32>,
}

/// State of plan-time / exec-time path-bounds proof.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FuseBoundsState {
    pub ok: bool,
    pub col_f8: bool,
    pub f8_bounded: bool,
    pub exact_ok: bool,
    pub unnest_raise: bool,
    pub other_raise: bool,
}

impl FuseBoundsState {
    pub const fn fresh(ok: bool, col_f8: bool, unnest_raise: bool) -> Self {
        Self {
            ok,
            col_f8,
            f8_bounded: true,
            exact_ok: true,
            unnest_raise,
            other_raise: false,
        }
    }

    pub const fn from_flags(flags: u8, other_raise_in: bool) -> Self {
        Self {
            ok: (flags & FS_PATHS_FAIL) == 0,
            col_f8: false,
            f8_bounded: (flags & FS_PATHS_F8_BOUNDED) != 0,
            exact_ok: (flags & FS_PATHS_EXACT_OK) != 0,
            unnest_raise: (flags & FS_PATHS_UNNEST_RAISE) != 0,
            other_raise: other_raise_in || (flags & FS_PATHS_OTHER_RAISE) != 0,
        }
    }

    pub fn apply_source(
        &mut self,
        has_unnest: bool,
        has_f8_paths: bool,
        has_f8_hook: bool,
        f8_check_ok: bool,
        has_exact_paths: bool,
        exact_check_ok: bool,
    ) {
        if has_f8_paths {
            if has_f8_hook {
                if !f8_check_ok {
                    self.f8_bounded = false;
                    if !has_unnest {
                        self.ok = false;
                    } else {
                        self.unnest_raise = true;
                    }
                }
            } else {
                self.f8_bounded = false;
                if !self.col_f8 && has_unnest {
                    self.unnest_raise = true;
                } else {
                    self.other_raise = true;
                }
            }
        }
        if self.ok && has_exact_paths {
            if !self.f8_bounded && self.unnest_raise {
                self.exact_ok = false;
            } else if !exact_check_ok {
                self.exact_ok = false;
                self.unnest_raise = true;
            }
        }
    }

    pub const fn pack_flags(&self) -> u8 {
        let mut f = FS_PATHS_DONE;
        if !self.ok {
            f |= FS_PATHS_FAIL;
        }
        if self.f8_bounded {
            f |= FS_PATHS_F8_BOUNDED;
        }
        if self.exact_ok {
            f |= FS_PATHS_EXACT_OK;
        }
        if self.unnest_raise {
            f |= FS_PATHS_UNNEST_RAISE;
        }
        if self.other_raise {
            f |= FS_PATHS_OTHER_RAISE;
        }
        f
    }
}

/// Safe host trait for `sift-ht::fuse_safety` orchestration.
pub trait FuseSafetyHost {
    fn spec_summary(&mut self, check_arm: bool) -> Result<FuseSpecSummary, SiftError>;
    fn spec_cols(&mut self, rcol_only: bool) -> Result<Vec<FuseColIr>, SiftError>;
    fn spec_aggs(&mut self) -> Result<Vec<FuseAggIr>, SiftError>;
    fn spec_elems(&mut self) -> Result<Vec<FuseElemIr>, SiftError>;
    fn check_source_bounds(
        &mut self,
        src_idx: i32,
        f8_leaves: &[i32],
        exact_leaves: &[i32],
        has_unnest: bool,
    ) -> Result<FuseSourceBoundsOut, SiftError>;
    fn exec_unconditional(
        &mut self,
        raise_mask: u8,
        check_siblings: bool,
    ) -> Result<bool, SiftError>;
    fn probe_recordset_pair(&mut self) -> Result<Option<(FuseElemIr, FuseElemIr)>, SiftError>;
    fn probe_recordset_exact(&mut self, leaves: &[i32]) -> Result<bool, SiftError>;
    #[allow(clippy::type_complexity)]
    fn const_param_sets(&mut self) -> Result<(Vec<u32>, Vec<Vec<u32>>, Vec<Vec<u32>>), SiftError>;
}

#[inline]
const fn col_cast_leaf(c: &FuseColIr) -> (bool, Option<i32>) {
    if c.jint {
        return (false, None);
    }
    if c.jmember > 0 {
        if c.typid == FS_OID_TEXT || c.typid == FS_OID_JSONB || c.jtype {
            return (!c.jsonb_cast, None);
        }
        if c.typid != FS_OID_FLOAT8 || c.jleaf <= 0 {
            return (false, None);
        }
        return (true, Some(c.jleaf - 1));
    }
    if c.jleaf > 0 && !c.jtype && c.typid != FS_OID_TEXT && c.typid != FS_OID_JSONB {
        if c.typid != FS_OID_FLOAT8 {
            return (false, None);
        }
        return (true, Some(c.jleaf - 1));
    }
    (true, None)
}

#[inline]
const fn agg_ovf(a: &FuseAggIr) -> bool {
    a.folds_overflow
        || (a.arg_typid == FS_OID_NUMERIC
            && (a.base_kind == FS_AGG_SUM
                || a.base_kind == FS_AGG_AVG
                || (a.kind >= FS_AGG_STDDEV_POP && a.kind <= FS_AGG_VAR_SAMP)))
}

/// Scans all spec columns and optional unnest elements, collecting deduplicated
/// `f8_leaves` and `exact_leaves`.
pub fn fuse_scan_casts(cols: &[FuseColIr], elems: &[FuseElemIr]) -> FuseCastScan {
    let mut f8 = BTreeSet::new();
    let mut exact = BTreeSet::new();
    let mut ok = true;
    let mut unnest_raise = false;

    for c in cols {
        let (cok, leaf) = col_cast_leaf(c);
        if !cok {
            ok = false;
            break;
        }
        if let Some(l) = leaf {
            f8.insert(l);
        }
    }
    let col_f8 = !f8.is_empty();
    if ok {
        for el in elems {
            if matches!(el.fn_kind, FS_E_UNNEST | FS_E_PATH | FS_E_ELEMS_INT) {
                continue;
            }
            if el.group_leaf < 0 {
                ok = false;
                break;
            }
            let nc = el.ncols.clamp(0, 16) as usize;
            let vleaf = if el.fn_kind == FS_E_EACH && nc > 1 {
                el.col_leaf[1]
            } else {
                el.group_leaf
            };
            if el.vread >= FS_V_CAST && el.vread != FS_V_NUMBER {
                if el.vread == FS_V_CAST && vleaf >= 0 {
                    f8.insert(vleaf);
                } else {
                    unnest_raise = true;
                }
            }
            exact.insert(el.group_leaf);
            if matches!(el.fn_kind, FS_E_RECORDSET | FS_E_MEMBERS | FS_E_EACH) {
                for c in 0..nc {
                    if el.col_kind[c] == 0
                        && el.col_leaf[c] >= 0
                        && el.col_type[c] != FS_OID_TEXT
                        && el.col_type[c] != FS_OID_JSONB
                    {
                        exact.insert(el.col_leaf[c]);
                        if (el.fn_kind == FS_E_RECORDSET
                            || (el.fn_kind == FS_E_EACH && el.vread == FS_V_TEXT))
                            && el.col_type[c] == FS_OID_FLOAT8
                        {
                            f8.insert(el.col_leaf[c]);
                        }
                    }
                }
            }
        }
    }
    FuseCastScan {
        ok,
        col_f8,
        unnest_raise,
        f8_leaves: f8.into_iter().collect(),
        exact_leaves: exact.into_iter().collect(),
    }
}

fn agg_bounded_f8(a: &FuseAggIr, unnest_elem: Option<&FuseElemIr>, f8_leaves: &[i32]) -> bool {
    if a.arg_typid != FS_OID_FLOAT8 || f8_leaves.is_empty() || a.nxcols > 0 || a.arg2_typid != 0 {
        return false;
    }
    if a.arg_jleaf > 0 {
        return f8_leaves.binary_search(&(a.arg_jleaf - 1)).is_ok();
    }
    if a.arg_src == FS_SRC_ELEM
        && let Some(el) = unnest_elem
    {
        let nc = el.ncols.clamp(0, 16) as usize;
        let slot = a.arg_slot.max(0) as usize;
        let vleaf = if el.fn_kind == FS_E_RECORDSET
            && slot < nc
            && el.col_kind[slot] == 0
            && el.col_type[slot] == FS_OID_FLOAT8
        {
            el.col_leaf[slot]
        } else if el.fn_kind == FS_E_EACH && nc > 1 {
            el.col_leaf[1]
        } else {
            el.group_leaf
        };
        let mode_ok = el.fn_kind == FS_E_RECORDSET
            || el.vread == FS_V_CAST
            || (el.fn_kind == FS_E_EACH
                && el.vread == FS_V_TEXT
                && nc > 1
                && el.col_type[1] == FS_OID_FLOAT8);
        return vleaf >= 0 && mode_ok && f8_leaves.binary_search(&vleaf).is_ok();
    }
    false
}

/// Checks structural compatibility for `probe_recordset_safe` and returns deduplicated leaves.
pub fn fuse_probe_recordset_leaves(
    basic_match: bool,
    el: &FuseElemIr,
    covered: &FuseElemIr,
) -> Option<Vec<i32>> {
    if !basic_match
        || el.fn_kind != FS_E_RECORDSET
        || covered.fn_kind != FS_E_RECORDSET
        || el.attno != covered.attno
        || el.group_leaf < 0
        || el.group_leaf != covered.group_leaf
        || el.ncols != covered.ncols
        || el.left != covered.left
        || el.semi != covered.semi
    {
        return None;
    }
    let nc = el.ncols.clamp(0, 16) as usize;
    let mut leaves = BTreeSet::new();
    leaves.insert(el.group_leaf);
    for c in 0..nc {
        if el.col_leaf[c] < 0
            || el.col_leaf[c] != covered.col_leaf[c]
            || el.col_type[c] != covered.col_type[c]
            || el.col_kind[c] != covered.col_kind[c]
            || el.col_valid_type[c] != covered.col_valid_type[c]
        {
            return None;
        }
        leaves.insert(el.col_leaf[c]);
    }
    Some(leaves.into_iter().collect())
}

/// Full `sift_agg_fuse_spec_may_raise` / `spec_may_raise` orchestration.
pub fn fuse_run_spec_may_raise<H: FuseSafetyHost>(
    h: &mut H,
    target_raise_mask: u8,
    unnest_covered: bool,
) -> Result<(bool, bool), SiftError> {
    let s = h.spec_summary(false)?;
    let skip_kids = !s.has_ext;
    if s.may_raise
        || s.plan_exprs_bad
        || s.group_order_bad
        || s.disqualified_spec
        || (s.has_ext && s.unnest && !unnest_covered)
    {
        return Ok((true, skip_kids));
    }
    let cols = h.spec_cols(false)?;
    let scan = fuse_scan_casts(&cols, &[]);
    if !scan.ok || !scan.f8_leaves.is_empty() {
        return Ok((true, skip_kids));
    }
    let aggs = h.spec_aggs()?;
    let mut mask = if s.date_range_raises || s.plan_date_raises {
        FS_RAISE_DATE
    } else {
        0
    };
    if aggs.iter().any(agg_ovf) {
        mask |= FS_RAISE_OVF;
    }
    Ok(((mask & !target_raise_mask) != 0, skip_kids))
}

/// Full `sift_agg_fuse_probe_spec_may_raise` orchestration.
pub fn fuse_run_probe_spec_may_raise<H: FuseSafetyHost>(
    h: &mut H,
    has_fact: bool,
) -> Result<bool, SiftError> {
    let (raises, _) = fuse_run_spec_may_raise(h, 0, has_fact)?;
    if raises {
        return Ok(true);
    }
    let s = h.spec_summary(false)?;
    if !s.has_ext {
        return Ok(false);
    }
    if s.ext_probe_bad {
        return Ok(true);
    }
    let rcols = h.spec_cols(true)?;
    let rscan = fuse_scan_casts(&rcols, &[]);
    if !rscan.ok || !rscan.f8_leaves.is_empty() {
        return Ok(true);
    }
    if s.unnest {
        let flags_safe = (s.fuse_paths_flags & FS_PATHS_DONE) != 0
            && (s.fuse_paths_flags & FS_PATHS_EXACT_OK) != 0
            && (s.fuse_paths_flags & (FS_PATHS_FAIL | FS_PATHS_UNNEST_RAISE)) == 0;
        if !flags_safe {
            let Some((el, cov)) = h.probe_recordset_pair()? else {
                return Ok(true);
            };
            let Some(leaves) = fuse_probe_recordset_leaves(true, &el, &cov) else {
                return Ok(true);
            };
            if !h.probe_recordset_exact(&leaves)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Full `sift_agg_fuse_plan_paths` orchestration (returns packed `fuse_paths_flags`).
pub fn fuse_run_plan_paths<H: FuseSafetyHost>(h: &mut H) -> Result<u8, SiftError> {
    let s = h.spec_summary(false)?;
    if s.nparts > 0 || !s.relid_valid || !s.has_ops {
        return Ok(0);
    }
    let cols = h.spec_cols(false)?;
    let elems = if s.has_ext && s.unnest {
        h.spec_elems()?
    } else {
        Vec::new()
    };
    let scan = fuse_scan_casts(&cols, &elems);
    let mut st = FuseBoundsState::fresh(scan.ok, scan.col_f8, scan.unnest_raise);
    if st.ok && (!scan.f8_leaves.is_empty() || !scan.exact_leaves.is_empty()) {
        let b = h.check_source_bounds(
            -1,
            &scan.f8_leaves,
            &scan.exact_leaves,
            s.has_ext && s.unnest,
        )?;
        if b.plan_not_cheap {
            return Ok(0);
        }
        st.apply_source(
            s.has_ext && s.unnest,
            !scan.f8_leaves.is_empty(),
            b.has_f8_hook,
            b.f8_ok,
            !scan.exact_leaves.is_empty(),
            b.exact_ok,
        );
    }
    Ok(st.pack_flags())
}

/// Full `sift_agg_fuse_arm_ok` orchestration (returns `(ok, raise_mask)`).
pub fn fuse_run_arm_ok<H: FuseSafetyHost>(
    h: &mut H,
    nsources: i32,
) -> Result<(bool, u8), SiftError> {
    let s = h.spec_summary(true)?;
    if s.arm_early_bad {
        return Ok((false, 0));
    }
    let other_init = s.custom_plans_raise || s.group_order_bad;
    let cached = (s.fuse_paths_flags & FS_PATHS_DONE) != 0;
    let has_unnest = s.has_ext && s.unnest;
    let aggs = h.spec_aggs()?;
    let (mut st, f8_leaves, elems) = if cached {
        let st = FuseBoundsState::from_flags(s.fuse_paths_flags, other_init);
        let need_f8 = st.ok && st.f8_bounded && st.exact_ok && aggs.iter().any(agg_ovf);
        if need_f8 {
            let cols = h.spec_cols(false)?;
            let elems = if has_unnest {
                h.spec_elems()?
            } else {
                Vec::new()
            };
            let scan = fuse_scan_casts(&cols, &elems);
            (st, scan.f8_leaves, elems)
        } else {
            (st, Vec::new(), Vec::new())
        }
    } else {
        let cols = h.spec_cols(false)?;
        let elems = if has_unnest {
            h.spec_elems()?
        } else {
            Vec::new()
        };
        let scan = fuse_scan_casts(&cols, &elems);
        let mut st = FuseBoundsState::fresh(scan.ok, scan.col_f8, scan.unnest_raise);
        st.other_raise = other_init;
        for k in 0..nsources {
            if !st.ok {
                break;
            }
            let b = h.check_source_bounds(k, &scan.f8_leaves, &scan.exact_leaves, has_unnest)?;
            st.apply_source(
                has_unnest,
                !scan.f8_leaves.is_empty(),
                b.has_f8_hook,
                b.f8_ok,
                !scan.exact_leaves.is_empty(),
                b.exact_ok,
            );
        }
        (st, scan.f8_leaves, elems)
    };
    let unnest_elem = if has_unnest { elems.first() } else { None };
    let mut mask = if s.date_range_raises {
        FS_RAISE_DATE
    } else {
        0
    };
    if st.ok {
        for a in &aggs {
            if agg_ovf(a)
                && !(st.f8_bounded && st.exact_ok && agg_bounded_f8(a, unnest_elem, &f8_leaves))
            {
                mask |= FS_RAISE_OVF;
            }
        }
    }
    if has_unnest
        && s.late_probe_raises
        && (!st.exact_ok || !st.f8_bounded || st.unnest_raise || st.other_raise)
    {
        st.unnest_raise = true;
    }
    if st.unnest_raise {
        mask |= FS_RAISE_UNNEST;
    }
    if st.other_raise {
        mask |= FS_RAISE_OTHER;
    }
    let mut ok = st.ok;
    if ok && mask != 0 {
        ok = s.has_planned && !s.cursor_exec && h.exec_unconditional(mask, true)?;
    }
    Ok((ok, mask))
}

/// Evaluates `sift_agg_fuse_const_params` via unconditional check + fixed-point reachability.
pub fn fuse_run_const_params<H: FuseSafetyHost>(
    h: &mut H,
    has_ext_param: bool,
    has_planned: bool,
) -> Result<bool, SiftError> {
    if !has_ext_param {
        return Ok(true);
    }
    if !has_planned || !h.exec_unconditional(0, false)? {
        return Ok(false);
    }
    let (arm_ext, init_ext, init_set) = h.const_param_sets()?;
    if arm_ext.is_empty() {
        return Ok(true);
    }
    let mut const_params = BTreeSet::new();
    let n = init_ext.len().min(init_set.len());
    let mut changed = true;
    while changed {
        changed = false;
        for i in 0..n {
            if init_ext[i].iter().all(|p| const_params.contains(p)) {
                for &pid in &init_set[i] {
                    if const_params.insert(pid) {
                        changed = true;
                    }
                }
            }
        }
    }
    Ok(arm_ext.iter().all(|p| const_params.contains(p)))
}

/// Evaluates `gen_agg_raises` decision for one PG `Aggref` given extracted flags.
#[inline]
pub const fn fuse_gen_agg_raises(
    expr_or_sort_raises: bool,
    is_string_agg: bool,
    is_pct_osa_1arg: bool,
    pct_const_ok: bool,
    pct_val: f64,
    aggref_raises: bool,
) -> bool {
    if expr_or_sort_raises {
        return true;
    }
    if is_string_agg {
        return false;
    }
    if is_pct_osa_1arg && pct_const_ok && pct_val.is_finite() && pct_val >= 0.0 && pct_val <= 1.0 {
        return false;
    }
    aggref_raises
}

/// Evaluates `sift_agg_fuse_cursor_exec`.
#[inline]
pub const fn fuse_cursor_exec_check(
    eflags_rescan: bool,
    top_rescan: bool,
    portal_valid: bool,
    estate_matches: bool,
    is_declare_cursor: bool,
    has_portal_name: bool,
    has_cursor_opts: bool,
) -> bool {
    eflags_rescan
        || top_rescan
        || (portal_valid
            && estate_matches
            && (is_declare_cursor || has_portal_name || has_cursor_opts))
}
