//! Pure-Rust union semi-probe key/type planning, index OID cache, per-plan
//! match memo cache, and join orientation/cost/cardinality heuristics
//! (`src/agg/scope/union_semi_probe.c`).

use std::collections::HashMap;

/// PostgreSQL type OIDs (`catalog/pg_type_d.h`).
pub const OID_INT2: u32 = 21;
pub const OID_INT4: u32 = 23;
pub const OID_INT8: u32 = 20;

/// PostgreSQL integer equality function OIDs (`utils/fmgroids.h`).
pub const FN_INT2EQ: u32 = 63;
pub const FN_INT4EQ: u32 = 65;
pub const FN_INT8EQ: u32 = 467;

/// Normalized join-type codes passed from C (independent of PG major version's `JoinType` enum).
pub const JT_INNER: i32 = 0;
pub const JT_SEMI: i32 = 1;
pub const JT_UNIQUE_OUTER: i32 = 2;
pub const JT_UNIQUE_INNER: i32 = 3;

/// Returns the PG equality function OID for `int2`/`int4`/`int8`, or `0`.
#[inline]
pub const fn i64_eq_func(typid: u32) -> u32 {
    match typid {
        OID_INT2 => FN_INT2EQ,
        OID_INT4 => FN_INT4EQ,
        OID_INT8 => FN_INT8EQ,
        _ => 0,
    }
}

/// True when `v` fits losslessly in the PG integer type `typid`.
#[inline]
pub const fn i64_fits_type(v: i64, typid: u32) -> bool {
    match typid {
        OID_INT8 => true,
        OID_INT4 => v >= i32::MIN as i64 && v <= i32::MAX as i64,
        OID_INT2 => v >= i16::MIN as i64 && v <= i16::MAX as i64,
        _ => false,
    }
}

/// Finds 1-based index attribute number matching `heap_attno` in `indkeys`, or `0`.
#[inline]
pub fn find_index_attno(indkeys: &[i16], heap_attno: i16) -> i16 {
    for (i, &k) in indkeys.iter().enumerate() {
        if k == heap_attno {
            return (i + 1) as i16;
        }
    }
    0
}

/// Planned sorted 2-column btree probe keys for `probe_pair_index`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct PairProbePlan {
    pub ok: bool,
    pub att0: i16,
    pub eq0: u32,
    pub val0: i64,
    pub typ0: u32,
    pub att1: i16,
    pub eq1: u32,
    pub val1: i64,
    pub typ1: u32,
}

/// Plans a 2-key btree equality probe, sorting keys by index attribute number.
pub fn plan_pair_probe(indkeys: &[i16], a1: i16, v1: i64, t1: u32, a2: i16, v2: i64, t2: u32) -> PairProbePlan {
    let ia1 = find_index_attno(indkeys, a1);
    let ia2 = find_index_attno(indkeys, a2);
    let eq1 = i64_eq_func(t1);
    let eq2 = i64_eq_func(t2);
    if ia1 == 0 || ia2 == 0 || eq1 == 0 || eq2 == 0 || !i64_fits_type(v1, t1) || !i64_fits_type(v2, t2) {
        return PairProbePlan::default();
    }
    if ia1 <= ia2 {
        PairProbePlan { ok: true, att0: ia1, eq0: eq1, val0: v1, typ0: t1, att1: ia2, eq1: eq2, val1: v2, typ1: t2 }
    } else {
        PairProbePlan { ok: true, att0: ia2, eq0: eq2, val0: v2, typ0: t2, att1: ia1, eq1, val1: v1, typ1: t1 }
    }
}

/// Orientation decision for `sift_agg_union_semi_probe_paths`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct UnionJoinOrient {
    pub ok: bool,
    pub swap_sides: bool,
    pub need_unique_outer: bool,
}

/// Decides which side is the UNION subquery and whether `create_unique_path` is needed.
pub const fn orient_union_semi_join(
    jointype: i32,
    outer_is_union: bool,
    inner_is_union: bool,
    has_sjinfo: bool,
    pg19_plus: bool,
) -> UnionJoinOrient {
    let fail = UnionJoinOrient { ok: false, swap_sides: false, need_unique_outer: false };
    let (swap_sides, need_unique_outer) = match jointype {
        JT_INNER | JT_UNIQUE_INNER | JT_UNIQUE_OUTER => {
            if inner_is_union {
                (false, jointype == JT_UNIQUE_OUTER)
            } else if outer_is_union {
                (true, jointype == JT_UNIQUE_INNER)
            } else {
                return fail;
            }
        }
        JT_SEMI => (false, false),
        _ => return fail,
    };
    if need_unique_outer && !has_sjinfo {
        return fail;
    }
    UnionJoinOrient { ok: true, swap_sides, need_unique_outer: need_unique_outer && !pg19_plus }
}

/// Evaluates selectivity and cost threshold for union semi-probe; returns `Some(probe_cost)` if viable.
/// `probe_rows` is the estimated count of consecutive key runs (smaller than `outer_rows` when a
/// `NestLoop` expands each outer row without changing the probe key, e.g. `LATERAL jsonb_each`).
#[inline]
pub fn check_union_probe_cost(
    outer_rows: f64,
    probe_rows: f64,
    inner_rows: f64,
    inner_total_cost: f64,
    seq_page_cost: f64,
    cpu_index_tuple_cost: f64,
    cpu_operator_cost: f64,
) -> Option<f64> {
    let probes = probe_rows.min(outer_rows).max(0.0);
    if probes > 2000.0 || (probes > 256.0 && probes >= inner_rows * 0.5) {
        return None;
    }
    let extra_rows = (outer_rows - probes).max(0.0);
    let probe_cost = probes * (0.5 * seq_page_cost + 3.0 * (cpu_index_tuple_cost + cpu_operator_cost))
        + extra_rows * cpu_operator_cost;
    if probe_cost >= inner_total_cost {
        return None;
    }
    Some(probe_cost)
}

/// Computes corrected join row estimate for union semi-probe (`clamp_row_est` semantics).
#[inline]
pub fn estimate_union_probe_rows(outer_rows: f64, inner_rows: f64, joinrel_rows: f64, outer_is_via: bool) -> f64 {
    let cap = outer_rows.max(1.0).min(inner_rows.max(1.0));
    let est = joinrel_rows.max(if outer_is_via { cap } else { cap * 0.5 });
    if est <= 1.0 { 1.0 } else { est.round() }
}

/// Shared blocks one per-member probe of the pair indexes costs.
const BLOCKS_PER_PROBE: u64 = 4;
/// Bytes a member takes while its set is read (its pair and its key).
const LOAD_BYTES_PER_MEMBER: f64 = 32.0;

/// Members probed one by one before the member set of the scope key is read whole:
/// none when the plan already expects more probes than the `load_blocks` of the read
/// are worth, `u64::MAX` when the set is expected not to fit `budget_bytes`.
#[inline]
pub fn probes_before_load(load_blocks: u64, outer_rows: f64, member_rows: f64, budget_bytes: u64) -> u64 {
    if member_rows * LOAD_BYTES_PER_MEMBER > budget_bytes as f64 {
        return u64::MAX;
    }
    let breakeven = load_blocks / BLOCKS_PER_PROBE;
    if outer_rows >= breakeven as f64 { 0 } else { breakeven }
}

/// What a member set read earlier says of a member.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Membership {
    Absent,
    Present,
    /// The journals list the member as changed since the set was read: probe it.
    Changed,
}

/// Looks `member` up in the sorted set and the sorted members changed since it was read.
#[inline]
pub fn member_lookup(members: &[i64], changed: &[i64], member: i64) -> Membership {
    if changed.binary_search(&member).is_ok() {
        Membership::Changed
    } else if members.binary_search(&member).is_ok() {
        Membership::Present
    } else {
        Membership::Absent
    }
}

/// Verifies in O(live.len() + cover.len() + changed.len()) that every member `m`
/// in sorted `live` is covered by sorted `cover` given sorted `changed` members:
/// - if `m` is in `changed`, `check_dirty(m)` must return `true`;
/// - otherwise, `m` must be present in `cover` (if absent, returns `false` immediately).
pub fn sorted_subset_with_dirty<E>(
    live: &[i64],
    cover: &[i64],
    changed: &[i64],
    mut check_dirty: impl FnMut(i64) -> Result<bool, E>,
) -> Result<bool, E> {
    let mut ci = 0usize;
    let mut di = 0usize;
    let mut prev: Option<i64> = None;
    for &m in live {
        if prev == Some(m) {
            continue;
        }
        prev = Some(m);
        di += changed[di..].iter().take_while(|&&v| v < m).count();
        if di < changed.len() && changed[di] == m {
            if !check_dirty(m)? {
                return Ok(false);
            }
            continue;
        }
        ci += cover[ci..].iter().take_while(|&&v| v < m).count();
        if ci < cover.len() && cover[ci] == m {
            continue;
        }
        return Ok(false);
    }
    Ok(true)
}

/// What the plan of a union semi-probe tells its execution.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct UnionProbePlan {
    pub scope_ix: u32,
    pub scope_ord: i32,
    pub target_key: i64,
    pub probe_rows: f64,
    pub member_rows: f64,
    /// A key of the second path. When it belongs to `target_key`, every row of the outer side matches.
    pub via_key: Option<i64>,
}

const fn halves(value: u64) -> [i32; 2] {
    [(value >> 32) as i32, value as i32]
}

const fn whole(high: i32, low: i32) -> u64 {
    (high as u32 as u64) << 32 | low as u32 as u64
}

impl UnionProbePlan {
    /// The plan as the integers of a list, which PostgreSQL can copy.
    pub fn to_words(&self) -> [i32; 11] {
        let [key_high, key_low] = halves(self.target_key as u64);
        let [probe_high, probe_low] = halves(self.probe_rows.to_bits());
        let [member_high, member_low] = halves(self.member_rows.to_bits());
        let [via_high, via_low] = halves(self.via_key.unwrap_or(0) as u64);
        [
            self.scope_ix as i32,
            self.scope_ord,
            key_high,
            key_low,
            probe_high,
            probe_low,
            member_high,
            member_low,
            self.via_key.is_some() as i32,
            via_high,
            via_low,
        ]
    }

    pub fn from_words(words: &[i32]) -> Option<Self> {
        let &[ix, ord, key_high, key_low, probe_high, probe_low, member_high, member_low, has_via, via_high, via_low] =
            words
        else {
            return None;
        };
        Some(Self {
            scope_ix: ix as u32,
            scope_ord: ord,
            target_key: whole(key_high, key_low) as i64,
            probe_rows: f64::from_bits(whole(probe_high, probe_low)),
            member_rows: f64::from_bits(whole(member_high, member_low)),
            via_key: (has_via != 0).then_some(whole(via_high, via_low) as i64),
        })
    }
}

/// Per-backend cache of `sift_scope` index OIDs (`union_semi_probe.c::ScopeIndexCache`).
#[derive(Clone, Debug, Default)]
pub struct ScopeIndexOidCache {
    oids: Vec<u32>,
    scope_am: u32,
    valid: bool,
}

impl ScopeIndexOidCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate(&mut self) {
        self.valid = false;
    }

    pub fn get(&self, scope_am: u32) -> Option<&[u32]> {
        if self.valid && self.scope_am == scope_am { Some(&self.oids) } else { None }
    }

    pub fn set(&mut self, scope_am: u32, oids: &[u32]) {
        self.oids.clear();
        self.oids.extend_from_slice(oids);
        self.scope_am = scope_am;
        self.valid = true;
    }
}

/// Cached union-probe match result for one `Query*` in one planning cycle.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct UnionProbeMemoEntry {
    pub inval: u64,
    pub cid: u32,
    pub matched: bool,
    pub scope_ix: u32,
    pub scope_ord: i32,
    pub target_key: i64,
    pub key_type: u32,
    pub via_rel: u32,
}

/// Per-plan memo cache for `sift_agg_scope_match_union_probe` keyed by `Query*` address.
#[derive(Clone, Debug, Default)]
pub struct UnionProbeMemoCache {
    epoch: u64,
    entries: HashMap<usize, UnionProbeMemoEntry>,
}

impl UnionProbeMemoCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_epoch(&mut self, plan_epoch: u64) {
        if self.epoch != plan_epoch {
            self.entries.clear();
            self.epoch = plan_epoch;
        }
    }

    pub fn get(&mut self, plan_epoch: u64, subq_addr: usize, inval: u64, cid: u32) -> Option<UnionProbeMemoEntry> {
        self.ensure_epoch(plan_epoch);
        self.entries.get(&subq_addr).copied().filter(|e| e.inval == inval && e.cid == cid)
    }

    pub fn put(&mut self, plan_epoch: u64, subq_addr: usize, entry: UnionProbeMemoEntry) {
        self.ensure_epoch(plan_epoch);
        self.entries.insert(subq_addr, entry);
    }
}
