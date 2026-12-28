//! pure-Rust planner rules: 23-pass CTE rewrite scheduler, order cut
//! encoding/decoding, hybrid parallel scan rules, fuse key span narrowing,
//! grouping-sets constant key bit checks, and path normal-cost helpers.

pub(crate) const FEAT_SUBLINK: u8 = 1 << 0;
pub(crate) const FEAT_SUBQUERY: u8 = 1 << 1;
pub(crate) const FEAT_LATERAL: u8 = 1 << 2;
pub(crate) const FEAT_SETOPS: u8 = 1 << 3;
pub(crate) const FEAT_WINDOW: u8 = 1 << 4;
pub(crate) const FEAT_DISTINCT: u8 = 1 << 5;
pub(crate) const FEAT_LEFT_JOIN: u8 = 1 << 6;
pub(crate) const FEAT_CTE: u8 = 1 << 7;

pub(crate) const ROLE_ROWS: u8 = 0;
pub(crate) const ROLE_PRICED: u8 = 1;
pub(crate) const ROLE_KEYS: u8 = 2;
pub(crate) const ROLE_SCOPE: u8 = 3;

/// Descriptor of one rewrite pass in the 23-pass CTE rewrite pipeline (`src/agg/plan/cte_rewrite.c`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct RewritePassDesc {
    pub pass_id: u8,
    pub role: u8,
    pub required_features: u8,
}

/// Ordered 23-pass rewrite schedule matching `src/agg/plan/cte_rewrite.c`.
pub(crate) const REWRITE_PASSES: [RewritePassDesc; 23] = [
    RewritePassDesc {
        pass_id: 0,
        role: ROLE_PRICED,
        required_features: FEAT_SUBLINK,
    },
    RewritePassDesc {
        pass_id: 1,
        role: ROLE_ROWS,
        required_features: FEAT_SUBLINK,
    },
    RewritePassDesc {
        pass_id: 2,
        role: ROLE_ROWS,
        required_features: 0,
    },
    RewritePassDesc {
        pass_id: 3,
        role: ROLE_ROWS,
        required_features: 0,
    },
    RewritePassDesc {
        pass_id: 4,
        role: ROLE_PRICED,
        required_features: FEAT_CTE | FEAT_SUBLINK,
    },
    RewritePassDesc {
        pass_id: 5,
        role: ROLE_ROWS,
        required_features: FEAT_SUBQUERY,
    },
    RewritePassDesc {
        pass_id: 6,
        role: ROLE_PRICED,
        required_features: FEAT_LATERAL | FEAT_SUBQUERY | FEAT_LEFT_JOIN,
    },
    RewritePassDesc {
        pass_id: 7,
        role: ROLE_PRICED,
        required_features: FEAT_LATERAL | FEAT_LEFT_JOIN,
    },
    RewritePassDesc {
        pass_id: 8,
        role: ROLE_PRICED,
        required_features: 0,
    },
    RewritePassDesc {
        pass_id: 9,
        role: ROLE_PRICED,
        required_features: FEAT_SUBLINK,
    },
    RewritePassDesc {
        pass_id: 10,
        role: ROLE_PRICED,
        required_features: FEAT_SUBLINK,
    },
    RewritePassDesc {
        pass_id: 11,
        role: ROLE_PRICED,
        required_features: FEAT_SUBLINK,
    },
    RewritePassDesc {
        pass_id: 12,
        role: ROLE_PRICED,
        required_features: FEAT_LEFT_JOIN,
    },
    RewritePassDesc {
        pass_id: 13,
        role: ROLE_PRICED,
        required_features: 0,
    },
    RewritePassDesc {
        pass_id: 14,
        role: ROLE_PRICED,
        required_features: FEAT_LATERAL,
    },
    RewritePassDesc {
        pass_id: 15,
        role: ROLE_PRICED,
        required_features: FEAT_CTE | FEAT_SETOPS,
    },
    RewritePassDesc {
        pass_id: 16,
        role: ROLE_PRICED,
        required_features: FEAT_SETOPS,
    },
    RewritePassDesc {
        pass_id: 17,
        role: ROLE_PRICED,
        required_features: FEAT_WINDOW,
    },
    RewritePassDesc {
        pass_id: 18,
        role: ROLE_PRICED,
        required_features: FEAT_WINDOW | FEAT_DISTINCT,
    },
    RewritePassDesc {
        pass_id: 19,
        role: ROLE_KEYS,
        required_features: 0,
    },
    RewritePassDesc {
        pass_id: 20,
        role: ROLE_ROWS,
        required_features: 0,
    },
    RewritePassDesc {
        pass_id: 21,
        role: ROLE_SCOPE,
        required_features: FEAT_SUBLINK,
    },
    RewritePassDesc {
        pass_id: 22,
        role: ROLE_PRICED,
        required_features: FEAT_DISTINCT,
    },
];

/// Returns the pass descriptor for `idx`, or `None` past the end.
#[inline]
pub fn rewrite_pass_at(idx: usize) -> Option<RewritePassDesc> {
    REWRITE_PASSES.get(idx).copied()
}

#[derive(Debug)]
pub struct RewriteApplyRoleArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub pass_id: u8,
    pub role: u8,
    pub scope_keys: i32,
    pub rows: &'a0 mut bool,
    pub priced: &'a1 mut bool,
    pub keyed: &'a2 mut bool,
    pub scoped: &'a3 mut bool,
    pub left_partials: &'a4 mut bool,
}
/// Applies the role flags of a successful rewrite pass (`src/agg/plan/cte_rewrite.c`).
#[inline]
pub fn rewrite_apply_role(
    RewriteApplyRoleArgs {
        pass_id,
        role,
        scope_keys,
        rows,
        priced,
        keyed,
        scoped,
        left_partials,
    }: RewriteApplyRoleArgs<'_, '_, '_, '_, '_>,
) {
    if pass_id == 12 {
        *left_partials = true;
    }
    match role {
        ROLE_ROWS => *rows = true,
        ROLE_PRICED => *priced = true,
        ROLE_KEYS => *keyed = true,
        ROLE_SCOPE => *scoped = !*priced && scope_keys == 0,
        _ => {}
    }
}

/// Order cut encoding/decoding (`src/agg/order/cut.c`).
pub(crate) const CUT_FIRST: i32 = -2;

#[inline]
pub fn cut_decode(location: i32) -> (u32, i32) {
    if location > CUT_FIRST {
        return (0, 0);
    }
    let code = CUT_FIRST - location;
    ((code & 3) as u32, code >> 2)
}

#[inline]
pub fn cut_encode(kind: u32, n: i32) -> i32 {
    CUT_FIRST - ((n << 2) | (kind as i32))
}

/// Parallel hybrid scan shape check (`src/agg/hybrid/par_plan.c::sift_hybrid_par_shape_ok`).
#[inline]
pub fn hybrid_par_shape_ok(
    base_ok: bool,
    for_agg: bool,
    is_baserel: bool,
    is_other_member: bool,
    is_singleton: bool,
    f21: bool,
) -> bool {
    if !base_ok {
        return false;
    }
    if for_agg {
        return is_baserel && is_singleton;
    }
    let rel_ok = is_baserel || (f21 && is_other_member);
    let scope_ok = is_singleton || f21;
    rel_ok && scope_ok
}

/// Parallel hybrid scan worker divisor and scaled rows/costs (`src/agg/hybrid/par_plan.c`).
#[inline]
pub fn hybrid_par_scale(
    nworkers: i32,
    leader_participation: bool,
    cost: f64,
    rows: f64,
) -> (f64, f64, f64) {
    let eff = if leader_participation {
        f64::from(nworkers)
    } else {
        f64::from((nworkers - 1).max(0))
    };
    let divisor = 1.0 + eff * 0.7;
    (rows / divisor, (cost * 0.1) / divisor, cost / divisor)
}

/// Narrows `[lo, hi)` by a btree strategy `1=<, 2=<=, 3==, 4=>=, 5=>` (`src/agg/fuse/keys.c`).
pub fn fuse_narrow_bound(strategy: i32, v: i64, lo: &mut i64, hi: &mut i64) -> bool {
    if !(1..=5).contains(&strategy)
        || (v == i64::MAX && (strategy == 3 || strategy == 2 || strategy == 5))
    {
        return false;
    }
    if strategy >= 3 {
        let cand = v + i64::from(strategy == 5);
        *lo = (*lo).max(cand);
    }
    if strategy <= 3 {
        let cand = v + i64::from(strategy != 1);
        *hi = (*hi).min(cand);
    }
    true
}

/// Filters array spans by `[lo, hi)` or emits `[lo, hi)` and sorts by `lo` (`src/agg/fuse/keys.c`).
pub fn fuse_finalize_spans(
    has_array: bool,
    lo: i64,
    hi: i64,
    spans_lo: &mut [i64],
    spans_hi: &mut [i64],
    n: usize,
) -> usize {
    let mut out_n = 0usize;
    if has_array {
        for i in 0..n {
            if spans_lo[i] >= lo && spans_lo[i] < hi {
                spans_lo[out_n] = spans_lo[i];
                spans_hi[out_n] = spans_hi[i];
                out_n += 1;
            }
        }
    } else if lo > i64::MIN && hi < i64::MAX && lo < hi && !spans_lo.is_empty() {
        spans_lo[0] = lo;
        spans_hi[0] = hi;
        out_n = 1;
    }
    // Sort by `lo` ascending (insertion sort; `out_n <= SIFT_FUSE_MAX_SPANS`).
    for i in 1..out_n {
        let klo = spans_lo[i];
        let khi = spans_hi[i];
        let mut j = i;
        while j > 0 && spans_lo[j - 1] > klo {
            spans_lo[j] = spans_lo[j - 1];
            spans_hi[j] = spans_hi[j - 1];
            j -= 1;
        }
        spans_lo[j] = klo;
        spans_hi[j] = khi;
    }
    out_n
}

/// Checks whether all grouping sets contain `bit` (`src/agg/plan/const_keys.c`).
pub fn const_key_all_sets_have(set_masks: &[u32], bit: i32) -> bool {
    if !(0..32).contains(&bit) || set_masks.is_empty() {
        return false;
    }
    let m = 1u32 << (bit as u32);
    set_masks.iter().all(|&sm| (sm & m) != 0)
}

/// Checks whether two grouping-set key bits appear in the exact same subset of sets
/// (`src/agg/plan/const_keys.c`).
pub fn const_key_same_set_presence(set_masks: &[u32], bit_a: i32, bit_b: i32) -> bool {
    if !(0..32).contains(&bit_a) || !(0..32).contains(&bit_b) {
        return bit_a == bit_b;
    }
    let ma = 1u32 << (bit_a as u32);
    let mb = 1u32 << (bit_b as u32);
    set_masks
        .iter()
        .all(|&sm| ((sm & ma) != 0) == ((sm & mb) != 0))
}

/// Path cost evaluated at `k` rows (`pathlist_normal_cost` in `src/agg/plan/arm_note.c`).
#[inline]
pub fn path_cost_at_k(startup: f64, total: f64, rows: f64, k: f64) -> f64 {
    if k < 0.0 {
        total
    } else {
        startup + (total - startup) * (k / rows.max(1.0)).min(1.0)
    }
}
