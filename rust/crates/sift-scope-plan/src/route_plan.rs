//! Pure-Rust scope route selectivity (Yao granule spread), memoization caches,
//! and multi-route candidate ranking (`src/agg/scope/route_plan.c`).

use std::collections::HashMap;

/// Above this share, scope routing does not activate and every granule is read.
pub const ROUTE_SHARE_MAX: f64 = 0.60;

/// Refusal reason codes matching the EXPLAIN (SIFT) strings in `agg/scope/route_plan.c`.
#[repr(u8)]
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum RouteWhyCode {
    None = 0,
    NoRouter = 1,
    NoCardStats = 2,
    EstShareGeOne = 3,
    EstShareGtMax = 4,
    NoKeys = 5,
    OrdNonZero = 6,
}

impl RouteWhyCode {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::NoRouter,
            2 => Self::NoCardStats,
            3 => Self::EstShareGeOne,
            4 => Self::EstShareGtMax,
            5 => Self::NoKeys,
            6 => Self::OrdNonZero,
            _ => Self::None,
        }
    }
}

/// Estimates the share of granules kept by scope routing from index card stats without
/// opening the summary (Yao formula blended by zone overlap spread).
pub fn card_route_share(
    has_stats: bool,
    total_granules: u32,
    total_live_rows: u64,
    zone_overlap_ratio: f64,
    row_share: f64,
) -> (f64, RouteWhyCode) {
    if !has_stats || total_granules == 0 {
        return (1.0, RouteWhyCode::NoCardStats);
    }
    if !(0.0..1.0).contains(&row_share) {
        return (1.0, RouteWhyCode::EstShareGeOne);
    }
    let granules = f64::from(total_granules);
    let spread = if granules > 1.0 {
        ((zone_overlap_ratio - 1.0 / granules) / (1.0 - 1.0 / granules)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let rows_per_granule = (total_live_rows as f64).max(1.0) / granules;
    let est =
        (1.0 - spread) * row_share - spread * (rows_per_granule * (-row_share).ln_1p()).exp_m1();
    let est = (est + 1.0 / granules).min(1.0);
    if est > ROUTE_SHARE_MAX {
        (1.0, RouteWhyCode::EstShareGtMax)
    } else {
        (est, RouteWhyCode::None)
    }
}

/// Key for per-plan-epoch route share and exact-share memoization tables.
#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub struct RouteMemoKey {
    pub relid: u32,
    pub summary_oid: u32,
    pub ord: i32,
    pub member_col: i32,
    pub keys: Vec<i64>,
}

#[derive(Copy, Clone, Debug)]
pub struct RouteShareMemoEntry {
    pub inval: u64,
    pub cid: u32,
    pub join_share_bp: i32,
    pub used_join_share: bool,
    pub share: f64,
    pub why: RouteWhyCode,
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct RouteExactMemoEntry {
    pub inval: u64,
    pub cid: u32,
    pub exact: f64,
}

#[derive(Debug)]
struct EpochMap<V> {
    epoch: u64,
    map: HashMap<RouteMemoKey, V>,
}

impl<V> Default for EpochMap<V> {
    fn default() -> Self {
        Self {
            epoch: 0,
            map: HashMap::new(),
        }
    }
}

impl<V> EpochMap<V> {
    fn ensure(&mut self, cache_epoch: u64, max_entries: usize) -> bool {
        if self.epoch != cache_epoch || self.map.len() >= max_entries.max(1) {
            self.map.clear();
            self.epoch = cache_epoch;
            false
        } else {
            true
        }
    }

    fn get(&mut self, cache_epoch: u64, max_entries: usize, key: &RouteMemoKey) -> Option<&V> {
        if !self.ensure(cache_epoch, max_entries) {
            return None;
        }
        self.map.get(key)
    }

    fn insert(&mut self, cache_epoch: u64, max_entries: usize, key: RouteMemoKey, val: V) {
        let _ = self.ensure(cache_epoch, max_entries);
        self.map.insert(key, val);
    }
}

/// Epoch-bound memoization caches replacing the two PG `HTAB` tables in `route_plan.c`.
#[derive(Debug, Default)]
pub struct RouteMemoCaches {
    share: EpochMap<RouteShareMemoEntry>,
    exact: EpochMap<RouteExactMemoEntry>,
}

impl RouteMemoCaches {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_share(
        &mut self,
        cache_epoch: u64,
        max_entries: usize,
        inval: u64,
        cid: u32,
        key: &RouteMemoKey,
        jsbp: i32,
    ) -> Option<RouteShareMemoEntry> {
        let e = self.share.get(cache_epoch, max_entries, key)?;
        if e.inval == inval && e.cid == cid && (!e.used_join_share || e.join_share_bp == jsbp) {
            Some(*e)
        } else {
            None
        }
    }

    pub fn put_share(
        &mut self,
        cache_epoch: u64,
        max_entries: usize,
        key: RouteMemoKey,
        entry: RouteShareMemoEntry,
    ) {
        self.share.insert(cache_epoch, max_entries, key, entry);
    }

    pub fn get_exact(
        &mut self,
        cache_epoch: u64,
        max_entries: usize,
        inval: u64,
        cid: u32,
        key: &RouteMemoKey,
    ) -> Option<f64> {
        let e = self.exact.get(cache_epoch, max_entries, key)?;
        if e.inval == inval && e.cid == cid {
            Some(e.exact)
        } else {
            None
        }
    }

    pub fn put_exact(
        &mut self,
        cache_epoch: u64,
        max_entries: usize,
        key: RouteMemoKey,
        inval: u64,
        cid: u32,
        exact: f64,
    ) {
        self.exact.insert(
            cache_epoch,
            max_entries,
            key,
            RouteExactMemoEntry { inval, cid, exact },
        );
    }
}

/// Returns true if candidate `(share_a, once_a)` ranks strictly ahead of `(share_b, once_b)`.
#[inline]
pub fn route_cand_better(share_a: f64, once_a: bool, share_b: f64, once_b: bool) -> bool {
    share_a < share_b || (share_a == share_b && once_a && !once_b)
}

/// Ranks route candidates into `order_out` (stable insertion order matching `route_plan.c`)
/// and computes the combined multi-route share and whether the combined route clears `why`.
pub fn rank_and_combine_routes(
    shares: &[f64],
    onces: &[bool],
    needs_join_share: &[bool],
    order_out: &mut [i32],
) -> (f64, bool) {
    let n = shares
        .len()
        .min(onces.len())
        .min(needs_join_share.len())
        .min(order_out.len());
    for (i, slot) in order_out.iter_mut().enumerate().take(n) {
        *slot = i as i32;
    }
    for i in 1..n {
        let cur = order_out[i];
        let cs = shares[cur as usize];
        let co = onces[cur as usize];
        let mut j = i;
        while j > 0 {
            let prev = order_out[j - 1] as usize;
            if route_cand_better(cs, co, shares[prev], onces[prev]) {
                order_out[j] = order_out[j - 1];
                j -= 1;
            } else {
                break;
            }
        }
        order_out[j] = cur;
    }
    if n == 0 {
        return (1.0, false);
    }
    let first = order_out[0] as usize;
    if needs_join_share[first] {
        return (-1.0, true);
    }
    let mut share = shares[first];
    let mut clear_why = false;
    for &idx in order_out.iter().take(n).skip(1) {
        let ns = shares[idx as usize];
        if ns < 1.0 {
            share = if share < 1.0 { share * ns } else { ns };
            clear_why = true;
        }
    }
    (share, clear_why)
}
