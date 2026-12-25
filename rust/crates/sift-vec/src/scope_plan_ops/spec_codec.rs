//! Pure safe-Rust codec for `ScopeSpec` (`src/agg/scope/spec.c`) and
//! `SiftScopeInputLayout` (`src/agg/scope/path.c`).
//!
//! Preserves exact wire compatibility with `sift_agg_scope_spec_pack` /
//! `sift_agg_scope_spec_unpack` and every invariant check.

use super::{LAYOUT_LC_STR_CAP, LAYOUT_MEAS_CAP, LOOKUP_MAX_KEYS, MAX_BIN_BANDS, MAX_LC_FILTERS};

/// Header word count of the primary packed `ScopeSpec` integer list.
pub const SPEC_HEADER_LEN: usize = 38;

/// Error returned when a packed `ScopeSpec` violates structural invariants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecCodecError {
    HeaderTooShort,
    BodyTooShort,
    ExtraCorrupt,
    MapEachCorrupt,
    PeriodShiftCorrupt,
    LookupsCorrupt,
    LookupCorrupt,
    LookupKeysCorrupt,
    LookupGroupsCorrupt,
    BinBandsCorrupt,
    ListCubeCorrupt,
}

impl SpecCodecError {
    /// Returns the exact diagnostic message matching `src/agg/scope/spec.c`.
    pub const fn message(self) -> &'static str {
        match self {
            Self::HeaderTooShort => "corrupt packed scope spec header",
            Self::BodyTooShort => "corrupt packed scope spec",
            Self::ExtraCorrupt => "corrupt packed scope spec extra",
            Self::MapEachCorrupt => "corrupt packed scope spec map_each",
            Self::PeriodShiftCorrupt => "corrupt packed scope spec period_shift",
            Self::LookupsCorrupt => "corrupt packed scope spec lookups",
            Self::LookupCorrupt => "corrupt packed scope spec lookup",
            Self::LookupKeysCorrupt => "corrupt packed scope spec lookup keys",
            Self::LookupGroupsCorrupt => "corrupt packed scope spec lookup groups",
            Self::BinBandsCorrupt => "corrupt packed scope spec bin_bands",
            Self::ListCubeCorrupt => "corrupt packed scope spec list_cube",
        }
    }
}

/// Scalar fields of `ScopeSpec` (exact order matches the 38-int wire header + extra scalars).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeSpecHeader {
    pub relid: u32,
    pub ord: i32,
    pub by_key: bool,
    pub key_type: u32,
    pub key_given: bool,
    pub ranged: bool,
    pub nlo: i32,
    pub nhi: i32,
    pub time_type: u32,
    pub grouped_const: bool,
    pub by_month: bool,
    pub month_type: u32,
    pub excl_col: i32,
    pub ncols: i32,
    pub naggs: i32,
    pub is_table: bool,
    pub scan: bool,
    pub member_col: i32,
    pub topk: bool,
    pub ring_col: i32,
    pub nulls_first: bool,
    pub leaf_not_null: bool,
    pub limit: i32,
    pub key_array: bool,
    pub tie_col: i32,
    pub tie_desc: bool,
    pub once: bool,
    pub month_utc: bool,
    pub month_zoned: bool,
    pub key_rel: bool,
    pub nperiods: i32,
    pub nlabels: i32,
    pub fetch_index: u32,
    pub fetch_col: i32,
    pub summary_oid: u32,
    pub summary_gen: u64,
    pub offset: i32,
}

/// Packed aggregate call entry (6 ints per agg in `ScopeSpec`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpecAggWire {
    pub kind: i32,
    pub attno: i32,
    pub typid: u32,
    pub restype: u32,
    pub scale: i32,
    pub fclause: i32,
}

/// Key-relation group entry (2 ints).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpecKeyGroupWire {
    pub typid: u32,
    pub coll: u32,
}

/// Top-K dimension entry (5 ints).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpecTopkDimWire {
    pub left: bool,
    pub pk_index: u32,
    pub fk_col: i32,
    pub fk_att: i16,
    pub fk_type: u32,
}

/// Interval wire representation (`month`, `day`, `time`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpecIntervalWire {
    pub month: i32,
    pub day: i32,
    pub time: i64,
}

/// Lookup join key entry (4 ints).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpecLookupKeyWire {
    pub kind: u8,
    pub dim: i32,
    pub typid: u32,
    pub coll: u32,
}

/// Lookup join header + keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpecLookupJoinWire {
    pub left: bool,
    pub nout: i32,
    pub keys: Vec<SpecLookupKeyWire>,
}

/// Lookup group entry (5 ints).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpecLookupGroupWire {
    pub typid: u32,
    pub coll: u32,
    pub lookup: i32,
    pub attr: i32,
    pub is_key: bool,
    pub has_map_key: bool,
}

/// List-cube filter entry (4 ints).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpecLcFilterWire {
    pub str_idx: u8,
    pub op: u8,
    pub is_where: u8,
    pub val_idx: i16,
}

/// Extra section of `ScopeSpec`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeSpecExtra {
    pub nkey_rel_key_groups: i32,
    pub key_rel_groups: Vec<SpecKeyGroupWire>,
    pub topk_dims: Vec<SpecTopkDimWire>,
    pub month_shifted: bool,
    pub shift_months: i32,
    pub shift_days: i32,
    pub shift_time: i64,
    pub by_member: bool,
    pub member_rollup: bool,
    pub map_each: bool,
    pub map_distinct_id: bool,
    pub nmap_groups: i32,
    pub nmap_active: i32,
    pub map_agg_mask: u32,
    pub map_slots: Vec<u8>,
    pub has_period_shift: bool,
    pub period_shifts: Vec<SpecIntervalWire>,
    pub has_member_cover: bool,
    pub has_member_rel: bool,
    pub has_member_subset: bool,
    pub fallback_final: bool,
    pub has_cover_probe: bool,
    pub nlookup_key_groups: i32,
    pub lookups: Vec<SpecLookupJoinWire>,
    pub lookup_groups: Vec<SpecLookupGroupWire>,
    pub nbin_bands: i32,
    pub bin_band_meas: i32,
    pub bin_band_masks: Vec<u8>,
    pub list_cube: bool,
    pub lc_group_idx: u8,
    pub lc_group_str: Vec<u8>,
    pub lc_filters: Vec<SpecLcFilterWire>,
    pub cover_scope_ix: u32,
    pub cover_scope_ord: i32,
    pub cover_key: i64,
}

impl ScopeSpecExtra {
    /// Returns true if any extra feature is active (matching `extra_pack` fast skip).
    pub fn is_empty(&self) -> bool {
        self.key_rel_groups.is_empty()
            && self.topk_dims.is_empty()
            && !self.month_shifted
            && !self.by_member
            && !self.map_each
            && !self.has_period_shift
            && !self.has_member_cover
            && !self.has_member_rel
            && !self.has_member_subset
            && !self.has_cover_probe
            && !self.fallback_final
            && self.lookups.is_empty()
            && self.nbin_bands == 0
            && !self.list_cube
    }

    /// Number of trailing pointer lists in the outer `extra` PG `List` (`0`, `4`, `5`, or `6`).
    pub fn extra_list_arity(&self) -> usize {
        if self.is_empty() {
            0
        } else if self.list_cube {
            6
        } else if self.nbin_bands > 0 {
            5
        } else {
            4
        }
    }
}

/// Encodes the primary `ints` list of `ScopeSpec` identically to `sift_agg_scope_spec_pack`.
pub fn pack_spec_ints(
    h: &ScopeSpecHeader,
    cols: &[i32],
    bound_strat: &[i32],
    aggs: &[SpecAggWire],
) -> Vec<i32> {
    let mut out =
        Vec::with_capacity(SPEC_HEADER_LEN + cols.len() + bound_strat.len() + aggs.len() * 6);
    let b = |v: bool| i32::from(v);
    out.extend_from_slice(&[
        h.relid as i32,
        h.ord,
        b(h.by_key),
        h.key_type as i32,
        b(h.key_given),
        b(h.ranged),
        h.nlo,
        h.nhi,
        h.time_type as i32,
        b(h.grouped_const),
        b(h.by_month),
        h.month_type as i32,
        h.excl_col,
        h.ncols,
        h.naggs,
        b(h.is_table),
        b(h.scan),
        h.member_col,
        b(h.topk),
        h.ring_col,
        b(h.nulls_first),
        b(h.leaf_not_null),
        h.limit,
        b(h.key_array),
        h.tie_col,
        b(h.tie_desc),
        b(h.once),
        b(h.month_utc),
        b(h.month_zoned),
        b(h.key_rel),
        h.nperiods,
        h.nlabels,
        h.fetch_index as i32,
        h.fetch_col,
        h.summary_oid as i32,
        (h.summary_gen >> 32) as u32 as i32,
        h.summary_gen as u32 as i32,
        h.offset,
    ]);
    for i in 0..h.ncols.max(0) as usize {
        out.push(cols.get(i).copied().unwrap_or(0));
    }
    let nb = (h.nlo + h.nhi).max(0) as usize;
    for i in 0..nb {
        out.push(bound_strat.get(i).copied().unwrap_or(0));
    }
    for a in aggs.iter().take(h.naggs.max(0) as usize) {
        out.extend_from_slice(&[
            a.kind,
            a.attno,
            a.typid as i32,
            a.restype as i32,
            a.scale,
            a.fclause,
        ]);
    }
    out
}

/// Decoded primary `ScopeSpec` integer payload.
pub type UnpackedPrimarySpec = (ScopeSpecHeader, Vec<i32>, Vec<i32>, Vec<SpecAggWire>);

/// Decodes and validates the primary `ints` list of `ScopeSpec`.
pub fn unpack_spec_ints(ints: &[i32]) -> Result<UnpackedPrimarySpec, SpecCodecError> {
    if ints.len() < SPEC_HEADER_LEN {
        return Err(SpecCodecError::HeaderTooShort);
    }
    let fl = |i: usize| ints[i] != 0;
    let oid = |i: usize| ints[i] as u32;
    let h = ScopeSpecHeader {
        relid: oid(0),
        ord: ints[1],
        by_key: fl(2),
        key_type: oid(3),
        key_given: fl(4),
        ranged: fl(5),
        nlo: ints[6],
        nhi: ints[7],
        time_type: oid(8),
        grouped_const: fl(9),
        by_month: fl(10),
        month_type: oid(11),
        excl_col: ints[12],
        ncols: ints[13],
        naggs: ints[14],
        is_table: fl(15),
        scan: fl(16),
        member_col: ints[17],
        topk: fl(18),
        ring_col: ints[19],
        nulls_first: fl(20),
        leaf_not_null: fl(21),
        limit: ints[22],
        key_array: fl(23),
        tie_col: ints[24],
        tie_desc: fl(25),
        once: fl(26),
        month_utc: fl(27),
        month_zoned: fl(28),
        key_rel: fl(29),
        nperiods: ints[30],
        nlabels: ints[31],
        fetch_index: oid(32),
        fetch_col: ints[33],
        summary_oid: oid(34),
        summary_gen: (u64::from(oid(35)) << 32) | u64::from(oid(36)),
        offset: ints[37],
    };
    if h.ncols < 0 || h.nlo < 0 || h.nhi < 0 || h.naggs < 0 {
        return Err(SpecCodecError::BodyTooShort);
    }
    let need = SPEC_HEADER_LEN as i64
        + i64::from(h.ncols)
        + i64::from(h.nlo)
        + i64::from(h.nhi)
        + i64::from(h.naggs) * 6;
    if need > ints.len() as i64 {
        return Err(SpecCodecError::BodyTooShort);
    }
    let mut at = SPEC_HEADER_LEN;
    let cols = ints[at..at + h.ncols as usize].to_vec();
    at += h.ncols as usize;
    let nb = (h.nlo + h.nhi) as usize;
    let bound_strat = ints[at..at + nb].to_vec();
    at += nb;
    let mut aggs = Vec::with_capacity(h.naggs as usize);
    for _ in 0..h.naggs as usize {
        aggs.push(SpecAggWire {
            kind: ints[at],
            attno: ints[at + 1],
            typid: ints[at + 2] as u32,
            restype: ints[at + 3] as u32,
            scale: ints[at + 4],
            fclause: ints[at + 5],
        });
        at += 6;
    }
    Ok((h, cols, bound_strat, aggs))
}

/// Encodes the `extra` ints list identically to `extra_pack` in `src/agg/scope/spec.c`.
pub fn pack_spec_extra(e: &ScopeSpecExtra, nperiods: i32) -> Vec<i32> {
    if e.is_empty() {
        return Vec::new();
    }
    let mut ints = Vec::new();
    ints.extend_from_slice(&[
        e.key_rel_groups.len() as i32,
        e.nkey_rel_key_groups,
        e.topk_dims.len() as i32,
    ]);
    for kg in &e.key_rel_groups {
        ints.push(kg.typid as i32);
        ints.push(kg.coll as i32);
    }
    for td in &e.topk_dims {
        ints.extend_from_slice(&[
            i32::from(td.left),
            td.pk_index as i32,
            td.fk_col,
            i32::from(td.fk_att),
            td.fk_type as i32,
        ]);
    }
    let tail_after_shift = e.has_period_shift
        || e.has_member_cover
        || e.has_member_rel
        || e.has_member_subset
        || e.has_cover_probe
        || e.fallback_final
        || !e.lookups.is_empty()
        || e.nbin_bands > 0
        || e.list_cube;
    let tail_after_member = e.map_each || tail_after_shift;
    let tail_after_topk = e.month_shifted || e.by_member || tail_after_member;
    if tail_after_topk {
        let st = e.shift_time as u64;
        ints.extend_from_slice(&[
            i32::from(e.month_shifted),
            e.shift_months,
            e.shift_days,
            (st >> 32) as u32 as i32,
            st as u32 as i32,
            i32::from(e.by_member) | (i32::from(e.member_rollup) << 1),
        ]);
    }
    if tail_after_member {
        let nslots = if e.map_each {
            e.nmap_active.max(1) as usize
        } else {
            0
        };
        ints.extend_from_slice(&[
            i32::from(e.map_each) | (i32::from(e.map_distinct_id) << 1),
            e.nmap_groups,
            e.nmap_active,
            e.map_agg_mask as i32,
        ]);
        for i in 0..nslots {
            ints.push(i32::from(e.map_slots.get(i).copied().unwrap_or(0)));
        }
    }
    let tail_period_block = e.has_period_shift
        || e.has_member_cover
        || e.has_member_rel
        || e.has_cover_probe
        || e.fallback_final
        || !e.lookups.is_empty()
        || e.nbin_bands > 0
        || e.list_cube;
    if tail_period_block {
        let np = if e.has_period_shift { nperiods } else { 0 };
        ints.push(np);
        for i in 0..np.max(0) as usize {
            let iv = e.period_shifts.get(i).copied().unwrap_or_default();
            let t = iv.time as u64;
            ints.extend_from_slice(&[iv.month, iv.day, (t >> 32) as u32 as i32, t as u32 as i32]);
        }
        if e.has_member_cover
            || e.has_member_rel
            || e.has_member_subset
            || e.has_cover_probe
            || e.fallback_final
            || !e.lookups.is_empty()
            || e.nbin_bands > 0
            || e.list_cube
        {
            let mr = i32::from(e.has_member_rel)
                | (i32::from(e.has_member_subset) << 1)
                | (i32::from(e.fallback_final) << 2)
                | (i32::from(e.has_cover_probe) << 3);
            ints.push(i32::from(e.has_member_cover));
            ints.push(mr);
        }
        if !e.lookups.is_empty() || e.nbin_bands > 0 || e.list_cube || e.has_cover_probe {
            ints.extend_from_slice(&[
                e.lookups.len() as i32,
                e.lookup_groups.len() as i32,
                e.nlookup_key_groups,
            ]);
            for lk in &e.lookups {
                ints.extend_from_slice(&[i32::from(lk.left), lk.keys.len() as i32, lk.nout]);
                for k in &lk.keys {
                    ints.extend_from_slice(&[
                        i32::from(k.kind),
                        k.dim,
                        k.typid as i32,
                        k.coll as i32,
                    ]);
                }
            }
            for g in &e.lookup_groups {
                let fl = i32::from(g.is_key) | (i32::from(g.has_map_key) << 1);
                ints.extend_from_slice(&[g.typid as i32, g.coll as i32, g.lookup, g.attr, fl]);
            }
        }
        if e.nbin_bands > 0 || e.list_cube || e.has_cover_probe {
            ints.push(e.nbin_bands);
            ints.push(e.bin_band_meas);
            for i in 0..e.nbin_bands.max(0) as usize {
                ints.push(i32::from(e.bin_band_masks.get(i).copied().unwrap_or(0)));
            }
        }
        if e.list_cube || e.has_cover_probe {
            ints.extend_from_slice(&[
                i32::from(e.list_cube),
                i32::from(e.lc_group_idx),
                e.lc_group_str.len() as i32,
                e.lc_filters.len() as i32,
            ]);
            for &s in &e.lc_group_str {
                ints.push(i32::from(s));
            }
            for f in &e.lc_filters {
                ints.extend_from_slice(&[
                    i32::from(f.str_idx),
                    i32::from(f.op),
                    i32::from(f.is_where),
                    i32::from(f.val_idx),
                ]);
            }
        }
        if e.has_cover_probe {
            let ck = e.cover_key as u64;
            ints.extend_from_slice(&[
                e.cover_scope_ix as i32,
                e.cover_scope_ord,
                (ck >> 32) as u32 as i32,
                ck as u32 as i32,
            ]);
        }
    }
    ints
}

/// Decodes and validates the `extra` ints list identically to `extra_unpack`.
pub fn unpack_spec_extra(
    ints: &[i32],
    quals_len: usize,
    nperiods: i32,
) -> Result<ScopeSpecExtra, SpecCodecError> {
    let mut e = ScopeSpecExtra::default();
    if ints.is_empty() {
        return Ok(e);
    }
    if ints.len() < 3 {
        return Err(SpecCodecError::ExtraCorrupt);
    }
    let nkr = ints[0];
    e.nkey_rel_key_groups = ints[1];
    let ntd = ints[2];
    let mut at: usize = 3;
    if nkr < 0
        || ntd < 0
        || ntd as usize != quals_len
        || (at as i64) + i64::from(nkr) * 2 + i64::from(ntd) * 5 > ints.len() as i64
    {
        return Err(SpecCodecError::ExtraCorrupt);
    }
    for _ in 0..nkr as usize {
        e.key_rel_groups.push(SpecKeyGroupWire {
            typid: ints[at] as u32,
            coll: ints[at + 1] as u32,
        });
        at += 2;
    }
    for _ in 0..ntd as usize {
        e.topk_dims.push(SpecTopkDimWire {
            left: ints[at] != 0,
            pk_index: ints[at + 1] as u32,
            fk_col: ints[at + 2],
            fk_att: ints[at + 3] as i16,
            fk_type: ints[at + 4] as u32,
        });
        at += 5;
    }
    if at + 6 <= ints.len() {
        let hi = ints[at + 3] as u32 as u64;
        let lo = ints[at + 4] as u32 as u64;
        e.month_shifted = ints[at] != 0;
        e.shift_months = ints[at + 1];
        e.shift_days = ints[at + 2];
        e.shift_time = ((hi << 32) | lo) as i64;
        e.by_member = (ints[at + 5] & 1) != 0;
        e.member_rollup = (ints[at + 5] & 2) != 0;
        at += 6;
    }
    if at + 4 <= ints.len() {
        let mf = ints[at];
        e.map_each = (mf & 1) != 0;
        e.map_distinct_id = (mf & 2) != 0;
        e.nmap_groups = ints[at + 1];
        e.nmap_active = ints[at + 2];
        e.map_agg_mask = ints[at + 3] as u32;
        at += 4;
        let nslots = if e.map_each { e.nmap_active.max(1) } else { 0 };
        if e.nmap_groups < 0
            || e.nmap_active < 0
            || e.nmap_active as usize > LAYOUT_MEAS_CAP
            || (at as i64) + i64::from(nslots) > ints.len() as i64
        {
            return Err(SpecCodecError::MapEachCorrupt);
        }
        for _ in 0..nslots as usize {
            e.map_slots.push(ints[at] as u8);
            at += 1;
        }
    }
    if at < ints.len() {
        let np = ints[at];
        at += 1;
        if np < 0
            || (np != 0 && np != nperiods)
            || (at as i64) + i64::from(np) * 4 > ints.len() as i64
        {
            return Err(SpecCodecError::PeriodShiftCorrupt);
        }
        if np > 0 {
            e.has_period_shift = true;
            for _ in 0..np as usize {
                let hi = ints[at + 2] as u32 as u64;
                let lo = ints[at + 3] as u32 as u64;
                e.period_shifts.push(SpecIntervalWire {
                    month: ints[at],
                    day: ints[at + 1],
                    time: ((hi << 32) | lo) as i64,
                });
                at += 4;
            }
        }
        if at + 2 <= ints.len() {
            let mr = ints[at + 1];
            e.has_member_cover = ints[at] != 0;
            e.has_member_rel = (mr & 1) != 0;
            e.has_member_subset = (mr & 2) != 0;
            e.fallback_final = (mr & 4) != 0;
            e.has_cover_probe = (mr & 8) != 0;
            at += 2;
        }
        if at + 3 <= ints.len() {
            let nlk = ints[at];
            let nlkg = ints[at + 1];
            let nlkk = ints[at + 2];
            at += 3;
            if nlk < 0 || nlkg < 0 || nlkk < 0 || nlkk > nlkg {
                return Err(SpecCodecError::LookupsCorrupt);
            }
            e.nlookup_key_groups = nlkk;
            for _ in 0..nlk as usize {
                if at + 3 > ints.len() {
                    return Err(SpecCodecError::LookupCorrupt);
                }
                let left = ints[at] != 0;
                let nkeys = ints[at + 1];
                let nout = ints[at + 2];
                at += 3;
                if nkeys < 1
                    || nkeys as usize > LOOKUP_MAX_KEYS
                    || nout < 0
                    || (at as i64) + i64::from(nkeys) * 4 > ints.len() as i64
                {
                    return Err(SpecCodecError::LookupKeysCorrupt);
                }
                let mut keys = Vec::with_capacity(nkeys as usize);
                for _ in 0..nkeys as usize {
                    keys.push(SpecLookupKeyWire {
                        kind: ints[at] as u8,
                        dim: ints[at + 1],
                        typid: ints[at + 2] as u32,
                        coll: ints[at + 3] as u32,
                    });
                    at += 4;
                }
                e.lookups.push(SpecLookupJoinWire { left, nout, keys });
            }
            if (at as i64) + i64::from(nlkg) * 5 > ints.len() as i64 {
                return Err(SpecCodecError::LookupGroupsCorrupt);
            }
            for _ in 0..nlkg as usize {
                let fl = ints[at + 4];
                e.lookup_groups.push(SpecLookupGroupWire {
                    typid: ints[at] as u32,
                    coll: ints[at + 1] as u32,
                    lookup: ints[at + 2],
                    attr: ints[at + 3],
                    is_key: (fl & 1) != 0,
                    has_map_key: (fl & 2) != 0,
                });
                at += 5;
            }
        }
        if at + 2 <= ints.len() {
            let nb = ints[at];
            let meas = ints[at + 1];
            at += 2;
            if nb < 0
                || nb as usize > MAX_BIN_BANDS
                || (at as i64) + i64::from(nb) > ints.len() as i64
            {
                return Err(SpecCodecError::BinBandsCorrupt);
            }
            e.nbin_bands = nb;
            e.bin_band_meas = meas;
            for _ in 0..nb as usize {
                e.bin_band_masks.push(ints[at] as u8);
                at += 1;
            }
        }
        if at + 4 <= ints.len() {
            e.list_cube = ints[at] != 0;
            e.lc_group_idx = ints[at + 1] as u8;
            let ngs = ints[at + 2];
            let nfl = ints[at + 3];
            at += 4;
            if ngs < 0
                || nfl < 0
                || ngs as usize > LAYOUT_LC_STR_CAP
                || nfl as usize > MAX_LC_FILTERS
                || (at as i64) + i64::from(ngs) + i64::from(nfl) * 4 > ints.len() as i64
            {
                return Err(SpecCodecError::ListCubeCorrupt);
            }
            for _ in 0..ngs as usize {
                e.lc_group_str.push(ints[at] as u8);
                at += 1;
            }
            for _ in 0..nfl as usize {
                e.lc_filters.push(SpecLcFilterWire {
                    str_idx: ints[at] as u8,
                    op: ints[at + 1] as u8,
                    is_where: ints[at + 2] as u8,
                    val_idx: ints[at + 3] as i16,
                });
                at += 4;
            }
        }
        if at + 4 <= ints.len() {
            let hi = ints[at + 2] as u32 as u64;
            let lo = ints[at + 3] as u32 as u64;
            e.cover_scope_ix = ints[at] as u32;
            e.cover_scope_ord = ints[at + 1];
            e.cover_key = ((hi << 32) | lo) as i64;
        }
    }
    Ok(e)
}

/// Checked `custom_plans`/`custom_exprs` slice layout computed from `ScopeSpec`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScopeInputLayout {
    pub ps_dim_joins: (i32, i32),
    pub ps_key_rel: i32,
    pub ps_member_rel: i32,
    pub ps_lookups: (i32, i32),
    pub expr_key: i32,
    pub expr_lo: (i32, i32),
    pub expr_hi: (i32, i32),
    pub expr_dim_sets: (i32, i32),
    pub expr_dim_nulls: (i32, i32),
    pub expr_dim_flt_nulls: (i32, i32),
    pub expr_lookup_nulls: (i32, i32),
    pub expr_limit: i32,
    pub expr_offset: i32,
    pub expr_member_cover: i32,
    pub expr_scan_params: (i32, i32),
    pub n_exprs: i32,
}

/// Error returned when `custom_ps` or `custom_exprs` counts mismatch `ScopeInputLayout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputLayoutError {
    PsMismatch { actual: i32, expected: i32 },
    ScanExprTooSmall { actual: i32, prefix: i32 },
    ExprMismatch { actual: i32, expected: i32 },
}

/// Input parameters for [`compute_input_layout`].
#[derive(Debug, Clone, Copy, Default)]
pub struct InputLayoutParams {
    pub nperiods: i32,
    pub ndim_joins: i32,
    pub key_rel: bool,
    pub has_member_rel: bool,
    pub nlookups: i32,
    pub key_given: bool,
    pub nlo: i32,
    pub nhi: i32,
    pub n_sets: i32,
    pub n_dim_nulls: i32,
    pub n_dim_flt_nulls: i32,
    pub n_lookup_nulls: i32,
    pub topk: bool,
    pub limit: i32,
    pub offset: i32,
    pub has_member_cover: bool,
    pub scan: bool,
    pub n_ps: i32,
    pub n_exprs: i32,
}

/// Computes and validates `SiftScopeInputLayout` identically to `sift_agg_scope_input_layout`.
pub fn compute_input_layout(p: InputLayoutParams) -> Result<ScopeInputLayout, InputLayoutError> {
    let periods = p.nperiods.max(1);
    let mut ps = 1;
    let ps_dim_joins = (ps, p.ndim_joins);
    ps += p.ndim_joins;
    let ps_key_rel = if p.key_rel {
        let cur = ps;
        ps += 1;
        cur
    } else {
        -1
    };
    let ps_member_rel = if p.has_member_rel {
        let cur = ps;
        ps += 1;
        cur
    } else {
        -1
    };
    let ps_lookups = (ps, p.nlookups);
    ps += p.nlookups;
    if p.n_ps >= 0 && ps != p.n_ps {
        return Err(InputLayoutError::PsMismatch {
            actual: p.n_ps,
            expected: ps,
        });
    }
    let mut e = 0;
    let expr_key = if p.key_given {
        let cur = e;
        e += 1;
        cur
    } else {
        -1
    };
    let expr_lo = (e, periods * p.nlo);
    e += expr_lo.1;
    let expr_hi = (e, periods * p.nhi);
    e += expr_hi.1;
    let expr_dim_sets = (e, p.n_sets);
    e += p.n_sets;
    let (dn, dfn, lkn) = if !p.topk && !p.scan {
        (p.n_dim_nulls, p.n_dim_flt_nulls, p.n_lookup_nulls)
    } else {
        (0, 0, 0)
    };
    let expr_dim_nulls = (e, dn);
    e += dn;
    let expr_dim_flt_nulls = (e, dfn);
    e += dfn;
    let expr_lookup_nulls = (e, lkn);
    e += lkn;
    let expr_limit = if p.topk && p.limit == 0 {
        let cur = e;
        e += 1;
        cur
    } else {
        -1
    };
    let expr_offset = if p.topk && p.offset < 0 {
        let cur = e;
        e += 1;
        cur
    } else {
        -1
    };
    let expr_member_cover = if p.has_member_cover {
        let cur = e;
        e += 1;
        cur
    } else {
        -1
    };
    let (expr_scan_params, n_exprs) = if p.scan {
        let tail = if p.n_exprs >= 0 { p.n_exprs - e } else { 0 };
        if tail < 0 {
            return Err(InputLayoutError::ScanExprTooSmall {
                actual: p.n_exprs,
                prefix: e,
            });
        }
        ((e, tail), e + tail)
    } else {
        if p.n_exprs >= 0 && e != p.n_exprs {
            return Err(InputLayoutError::ExprMismatch {
                actual: p.n_exprs,
                expected: e,
            });
        }
        ((e, 0), e)
    };
    Ok(ScopeInputLayout {
        ps_dim_joins,
        ps_key_rel,
        ps_member_rel,
        ps_lookups,
        expr_key,
        expr_lo,
        expr_hi,
        expr_dim_sets,
        expr_dim_nulls,
        expr_dim_flt_nulls,
        expr_lookup_nulls,
        expr_limit,
        expr_offset,
        expr_member_cover,
        expr_scan_params,
        n_exprs,
    })
}
