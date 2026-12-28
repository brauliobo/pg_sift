//! Safe Rust planner rules, tie/gate classification, native-order selection,
//! and cost/probed-dimension decisions for lateral sub-selects (`src/agg/lateral_plan.c`).

/// Constants matching `agg/star/star.h`, `agg/join/shape.h`, and PG `transam.h`.
pub(crate) const LAT_MAX_KEYS: usize = 8;
pub(crate) const LAT_FIRST_NORMAL_OID: u32 = 16384;
pub const LAT_J_LEFT_EQUI: i32 = 2;
pub const LAT_ROLE_NONE: i32 = -3;
pub const LAT_ROLE_FACT: i32 = -2;
pub const LAT_ROLE_ELEM: i32 = -1;

/// Classification outcomes for a lateral WHERE conjunct (`tie_clause`).
pub const LAT_Q_REJECT: u8 = 0;
pub const LAT_Q_REST: u8 = 1;
pub const LAT_Q_TIE_0: u8 = 2;
pub const LAT_Q_TIE_1: u8 = 3;
pub const LAT_Q_GATE: u8 = 4;

pub const LAT_SCAN_SEQ: u8 = 1;
pub const LAT_SCAN_INDEX: u8 = 2;
pub const LAT_SCAN_BITMAP_IDX: u8 = 3;

/// `lat_native_order` result codes.
pub const LAT_ORD_REJECT: u8 = 0;
pub const LAT_ORD_HEAP: u8 = 1;
pub const LAT_ORD_INDEX: u8 = 2;

/// `lat_dim_strategy` result codes.
pub const LAT_STRAT_REJECT: u8 = 0;
pub const LAT_STRAT_RANKED: u8 = 1;
pub const LAT_STRAT_UNIQUE: u8 = 2;
pub const LAT_STRAT_DISTINCT_HEAP: u8 = 3;
pub const LAT_STRAT_DISTINCT_IDX: u8 = 4;

/// `lat_choose_dim` result codes.
pub const LAT_PICK_REJECT: u8 = 0;
pub const LAT_PICK_UNKEYED: u8 = 1;
pub const LAT_PICK_PROBED: u8 = 2;

/// Compact query shape inputs for `one_row_table` & `ranked_rows`.
#[derive(Copy, Clone, Debug, Default)]
pub struct LatShapeIn {
    pub flags: u32,
    pub limit_count: i64,
    pub offset_count: i64,
}

/// Bit positions in `LatShapeIn.flags`.
pub const LAT_SF_BASIC_OK: u32 = 1 << 0;
pub const LAT_SF_HAS_OFFSET: u32 = 1 << 1;
pub const LAT_SF_HAS_SORT: u32 = 1 << 2;
pub const LAT_SF_RTE_OK: u32 = 1 << 3;

/// Output of `lat_check_shape`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LatShapeOut {
    pub ok: bool,
    pub is_ranked: bool,
    pub limit_is_one: bool,
    pub from: i64,
    pub to: i64,
}

/// Compact per-side equality candidate extracted from a PG `OpExpr` / `DistinctExpr`.
#[derive(Copy, Clone, Debug, Default)]
pub struct LatSideIr {
    pub inner_var: bool,
    pub outer_local: bool,
    pub outer_up1: bool,
    pub outer_up2: bool,
    pub outer_deeper: bool,
    pub outer_vol: bool,
    pub lift_ok: bool,
    pub types_agree: bool,
    pub inner_varno: u32,
    pub inner_attno: i16,
}

/// Compact WHERE conjunct IR for `lat_classify_qual`.
#[derive(Copy, Clone, Debug, Default)]
pub struct LatQualIr {
    pub local: bool,
    pub up1: bool,
    pub up2: bool,
    pub deeper: bool,
    pub has_map: bool,
    pub is_op_or_ns: bool,
    pub hashjoinable: bool,
    pub qual_vol: bool,
    pub gate_lift_ok: bool,
    pub nargs: i32,
    pub opno: u32,
    pub s0: LatSideIr,
    pub s1: LatSideIr,
}

/// Validates `one_row_table` query flags and computes `(limit_is_one, ranked_rows(from, to))`.
pub const fn lat_check_shape(inp: &LatShapeIn) -> LatShapeOut {
    let has_offset = (inp.flags & LAT_SF_HAS_OFFSET) != 0;
    let has_sort = (inp.flags & LAT_SF_HAS_SORT) != 0;
    let limit_is_one = !has_offset && inp.limit_count == 1;
    let from = if has_offset { inp.offset_count } else { 0 };
    let (to, to_gt_from) = match from.checked_add(inp.limit_count) {
        Some(t) => (t, t > from),
        None => (i64::MAX, false),
    };
    let is_ranked = has_sort
        && inp.limit_count >= 1
        && from >= 0
        && to_gt_from
        && !(inp.limit_count == 1 && from == 0);
    let ok = (inp.flags & LAT_SF_BASIC_OK) != 0
        && (inp.flags & LAT_SF_RTE_OK) != 0
        && (limit_is_one || is_ranked);
    LatShapeOut {
        ok,
        is_ranked,
        limit_is_one,
        from,
        to,
    }
}

#[inline]
const fn side_matches(s: &LatSideIr, has_map: bool) -> bool {
    s.inner_var
        && s.inner_varno == 1
        && s.inner_attno > 0
        && (s.outer_up1 || s.outer_up2)
        && !s.outer_local
        && !s.outer_deeper
        && !(s.outer_up2 && !has_map)
        && !s.outer_vol
        && s.lift_ok
        && s.types_agree
}

/// Classifies one conjunct of a lateral sub-select's WHERE clause (`tie_clause`).
pub const fn lat_classify_qual(q: &LatQualIr) -> u8 {
    if q.deeper {
        return LAT_Q_REJECT;
    }
    if !q.up1 && !q.up2 {
        return LAT_Q_REST;
    }
    if q.is_op_or_ns && q.nargs == 2 && q.opno < LAT_FIRST_NORMAL_OID && q.hashjoinable {
        if side_matches(&q.s0, q.has_map) {
            return LAT_Q_TIE_0;
        }
        if side_matches(&q.s1, q.has_map) {
            return LAT_Q_TIE_1;
        }
    }
    if !q.local && !(q.up2 && !q.has_map) && !q.qual_vol && q.gate_lift_ok {
        return LAT_Q_GATE;
    }
    LAT_Q_REJECT
}

/// Checks whether a split tie set is valid and whether a synthetic `gate_key` is needed.
#[inline]
pub const fn lat_ties_finalize(nkeys: usize, ngates: usize) -> (bool, bool) {
    if nkeys == 0 && ngates > 0 {
        (true, true)
    } else {
        (nkeys > 0 && nkeys <= LAT_MAX_KEYS, false)
    }
}

#[derive(Debug)]
pub struct LatNativeOrderArgs<'a0, 'a1, 'a2, 'a3> {
    pub scan_kind: u8,
    pub forward: bool,
    pub nkeys: i32,
    pub idx_has_sortop: bool,
    pub idx_nkeycols: i32,
    pub path_rows: f64,
    pub tbm_max_entries: f64,
    pub idx_keys: &'a0 [i32],
    pub rev_sort: &'a1 [bool],
    pub nulls_first: &'a2 [bool],
    pub tie_attnos: &'a3 [i16],
}
/// Evaluates `entry_order` + `native_order` for an unordered `LIMIT 1` lateral sub-select.
pub fn lat_native_order(
    LatNativeOrderArgs {
        scan_kind,
        forward,
        nkeys,
        idx_has_sortop,
        idx_nkeycols,
        path_rows,
        tbm_max_entries,
        idx_keys,
        rev_sort,
        nulls_first,
        tie_attnos,
    }: LatNativeOrderArgs<'_, '_, '_, '_>,
) -> u8 {
    let has_idx = match scan_kind {
        LAT_SCAN_INDEX => forward,
        LAT_SCAN_BITMAP_IDX => idx_nkeycols == nkeys && path_rows < tbm_max_entries,
        _ => false,
    };
    if !has_idx || !idx_has_sortop || idx_nkeycols < nkeys {
        return if scan_kind == LAT_SCAN_SEQ {
            LAT_ORD_HEAP
        } else {
            LAT_ORD_REJECT
        };
    }
    let nk = idx_nkeycols.max(0) as usize;
    if nk > idx_keys.len() || nk > rev_sort.len() || nk > nulls_first.len() {
        return LAT_ORD_REJECT;
    }
    for c in 0..nk {
        let att = idx_keys[c];
        let is_tie = tie_attnos.iter().any(|&t| i32::from(t) == att);
        if att == 0 || rev_sort[c] || nulls_first[c] || is_tie != ((c as i32) < nkeys) {
            return if scan_kind == LAT_SCAN_SEQ {
                LAT_ORD_HEAP
            } else {
                LAT_ORD_REJECT
            };
        }
    }
    LAT_ORD_INDEX
}

/// Selects the lateral dimension query strategy (`sift_agg_lateral_dim`).
#[inline]
pub const fn lat_dim_strategy(
    unique: bool,
    has_sort: bool,
    native_backward: bool,
    total_order: bool,
    is_ranked: bool,
    reads_row: bool,
    native_ord: u8,
) -> u8 {
    if !unique && has_sort && native_backward && !total_order {
        return LAT_STRAT_REJECT;
    }
    if is_ranked {
        return LAT_STRAT_RANKED;
    }
    if unique {
        return LAT_STRAT_UNIQUE;
    }
    if !has_sort && reads_row {
        return match native_ord {
            LAT_ORD_INDEX => LAT_STRAT_DISTINCT_IDX,
            LAT_ORD_HEAP => LAT_STRAT_DISTINCT_HEAP,
            _ => LAT_STRAT_REJECT,
        };
    }
    LAT_STRAT_DISTINCT_HEAP
}

#[derive(Debug)]
pub struct LatUnreadLeftArgs {
    pub mode: i32,
    pub is_subquery: bool,
    pub has_offset: bool,
    pub limit_is_one: bool,
    pub has_baserestrict: bool,
    pub needs_whole_row: bool,
    pub any_visible_needed: bool,
    pub joininfo_bad: bool,
    pub sub_bad: bool,
}
/// Checks `unread_left` eligibility.
#[inline]
pub const fn lat_unread_left(
    LatUnreadLeftArgs {
        mode,
        is_subquery,
        has_offset,
        limit_is_one,
        has_baserestrict,
        needs_whole_row,
        any_visible_needed,
        joininfo_bad,
        sub_bad,
    }: LatUnreadLeftArgs,
) -> bool {
    mode == LAT_J_LEFT_EQUI
        && is_subquery
        && !has_offset
        && limit_is_one
        && !has_baserestrict
        && !needs_whole_row
        && !any_visible_needed
        && !joininfo_bad
        && !sub_bad
}

/// Computes `dim_load` cost for a candidate lateral dimension.
#[inline]
pub fn lat_dim_load(
    total_cost: f64,
    read_cost: f64,
    sub_total_cost: f64,
    rows: f64,
    cpu_op_cost: f64,
    keyed: bool,
) -> f64 {
    let base = if keyed {
        total_cost
    } else {
        read_cost + total_cost - sub_total_cost
    };
    base + rows * cpu_op_cost * 2.0
}

/// Checks whether planning a keyed dimension should be skipped (`lateral_skip_keyed_plan`).
#[inline]
pub fn lat_skip_keyed(check_raise: bool, dim_rel_ok: bool, unkeyed_load: f64) -> bool {
    !check_raise && dim_rel_ok && unkeyed_load <= 2.0
}

#[derive(Debug)]
pub struct LatChooseDimArgs {
    pub has_keyed: bool,
    pub keyed_load: f64,
    pub unkeyed_load: f64,
    pub unkeyed_ok: bool,
    pub check_raise: bool,
    pub keyed_ok: bool,
    pub keyed_raises: bool,
    pub unkeyed_raises: bool,
}
/// Chooses between probed (`kld`) and unkeyed (`ld`) lateral dimension, applying raise fallbacks.
pub fn lat_choose_dim(
    LatChooseDimArgs {
        has_keyed,
        keyed_load,
        unkeyed_load,
        unkeyed_ok,
        check_raise,
        keyed_ok,
        keyed_raises,
        unkeyed_raises,
    }: LatChooseDimArgs,
) -> u8 {
    let mut probed = has_keyed && (keyed_load < unkeyed_load || !unkeyed_ok);
    if probed && check_raise && (!keyed_ok || keyed_raises) {
        if !unkeyed_ok || unkeyed_raises {
            return LAT_PICK_REJECT;
        }
        probed = false;
    }
    if probed {
        LAT_PICK_PROBED
    } else {
        LAT_PICK_UNKEYED
    }
}

/// Selects the key slot to attach lateral `gates` to (`-1` if none eligible).
pub fn lat_pick_gate_key(has_map: bool, null_safe: &[bool], roles: &[i32]) -> i32 {
    let n = null_safe.len().min(roles.len());
    let mut gk = -1i32;
    for k in 0..n {
        let r = if has_map { roles[k] } else { LAT_ROLE_FACT };
        let good_role = r != LAT_ROLE_NONE && r != LAT_ROLE_ELEM;
        if !null_safe[k] && (gk < 0 || good_role) {
            gk = k as i32;
            if !has_map || good_role {
                break;
            }
        }
    }
    gk
}

/// Validates probe roles and expression plan-safety for all keys of a lateral dimension.
pub fn lat_validate_dim_keys(at: i32, roles: &[i32], is_var: &[bool], pgexpr_ok: &[bool]) -> bool {
    let n = roles.len().min(is_var.len()).min(pgexpr_ok.len());
    for k in 0..n {
        if roles[k] == LAT_ROLE_NONE || roles[k] >= at || (!is_var[k] && !pgexpr_ok[k]) {
            return false;
        }
    }
    true
}

/// Computes `(rows, total_cost)` for a `keyed_dim` path.
#[inline]
pub fn lat_keyed_path_cost(
    keys_rows: f64,
    outer_rows: f64,
    dim_cost: f64,
    run_cost: f64,
    cpu_tuple_cost: f64,
) -> (f64, f64) {
    let rows = keys_rows.min(outer_rows);
    let total = dim_cost + rows * (run_cost + cpu_tuple_cost);
    (rows, total)
}
