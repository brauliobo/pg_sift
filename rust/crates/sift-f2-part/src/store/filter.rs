//! Stage 1 pruning of a `sift_table` scan (`src/col/f2/store/scan_filter.c`):
//! the per-granule verdict from zones, skip indexes and dynamic-JSONB zones,
//! and the per-part preparation of the predicates.

use sift_host::SiftError;

use crate::prune::SiftVariantExcSummary;

/// `SiftStorePrune`.
#[repr(i32)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum StorePrune {
    #[default]
    Keep = 0,
    Silent = 1,
    Zone = 2,
    Skip = 3,
    Bloom = 4,
}

/// What the zone of a granule says of one predicate.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ZoneAnswer {
    NoZones,
    NoRow,
    EveryRow,
    SomeRows,
}

/// What the skip index of a granule says of one predicate.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SkipAnswer {
    MayMatch,
    Prune,
    PruneBloom,
    AllMatch,
}

/// One predicate as the part holds it (`SiftPruneLeaf`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPruneLeaf {
    pub att_bit: u64,
    pub phys_col: i32,
    pub has_query: bool,
}

#[derive(Copy, Clone, Debug)]
pub struct PruneShape<'a> {
    pub leaves: &'a [SiftPruneLeaf],
    pub nzones: usize,
    pub ndyn: usize,
    /// The partition has a column delta the scan does not read granule by granule.
    pub all_patched: bool,
    /// The point index of the part names no row of the granule.
    pub point_excluded: bool,
}

pub trait GranuleFacts {
    /// The attribute bloom of the column-delta patches of the granule.
    fn patch_bloom(&mut self) -> Result<Option<u64>, SiftError>;
    fn has_exception(&mut self, pred: usize) -> Result<bool, SiftError>;
    fn zone_verdict(&mut self, pred: usize, has_exc: bool) -> Result<ZoneAnswer, SiftError>;
    fn zone_admits(&mut self, zone: usize) -> Result<bool, SiftError>;
    fn skip_probe(&mut self, pred: usize) -> Result<SkipAnswer, SiftError>;
    fn dyn_prune(&mut self) -> Result<StorePrune, SiftError>;
}

/// `sift_store_granule_prune`: `decided` and `exceptions` hold one flag per predicate.
pub fn prune_granule(
    facts: &mut impl GranuleFacts,
    shape: &PruneShape<'_>,
    decided: &mut [bool],
    exceptions: &mut [bool],
) -> Result<StorePrune, SiftError> {
    if shape.point_excluded {
        return Ok(StorePrune::Silent);
    }
    let npreds = shape.leaves.len();
    if npreds == 0 && shape.nzones == 0 && shape.ndyn == 0 {
        return Ok(StorePrune::Keep);
    }
    decided.fill(false);
    exceptions.fill(false);
    let patches = facts.patch_bloom()?;
    for (k, leaf) in shape.leaves.iter().enumerate() {
        let patched = shape.all_patched || patches.is_some_and(|b| b & leaf.att_bit != 0);
        let has_exc = leaf.phys_col < 0 || facts.has_exception(k)?;
        exceptions[k] = patched || has_exc;
        if leaf.phys_col < 0 || patched {
            continue;
        }
        match facts.zone_verdict(k, has_exc)? {
            ZoneAnswer::NoRow => return Ok(StorePrune::Zone),
            answer => decided[k] = answer == ZoneAnswer::EveryRow,
        }
    }
    if !shape.all_patched && patches.is_none() {
        for i in 0..shape.nzones {
            if !facts.zone_admits(i)? {
                return Ok(StorePrune::Zone);
            }
        }
    }
    for (k, leaf) in shape.leaves.iter().enumerate() {
        if !leaf.has_query || decided[k] || exceptions[k] || leaf.phys_col < 0 {
            continue;
        }
        match facts.skip_probe(k)? {
            SkipAnswer::Prune => return Ok(StorePrune::Skip),
            SkipAnswer::PruneBloom => return Ok(StorePrune::Bloom),
            SkipAnswer::AllMatch => decided[k] = true,
            SkipAnswer::MayMatch => {}
        }
    }
    if shape.ndyn > 0 {
        return facts.dyn_prune();
    }
    Ok(StorePrune::Keep)
}

const TAG_ABSENT: u16 = 1 << 0;
const TAG_NULL: u16 = 1 << 1;
const TAG_INT64: u16 = 1 << 3;
const TAG_STRING: u16 = 1 << 5;
const TAG_BLOB: u16 = 1 << 8;
const STR_ONLY: u16 = TAG_ABSENT | TAG_NULL | TAG_STRING | TAG_BLOB;
const INT_ONLY: u16 = TAG_ABSENT | TAG_NULL | TAG_INT64;

/// `SiftDynPredKind` with the constants the integer forms compare to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DynTest {
    StrEq,
    I64Eq(i64),
    I64Range(i64, i64),
}

#[derive(Copy, Clone, Debug)]
pub struct DynQual {
    pub attno: i16,
    pub test: DynTest,
    pub guarded_num: bool,
    pub unambig_str: bool,
}

/// The type summary of one dynamic subcolumn in one granule.
#[derive(Copy, Clone, Debug)]
pub struct DynZoneTypes {
    pub type_mask: u16,
    pub has_float: bool,
}

/// How an attribute of the heap bears on a dynamic part written without its attribute number.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AttShape {
    Other,
    Dropped,
    Jsonb,
}

pub trait DynGranule {
    fn natts(&mut self) -> Result<i16, SiftError>;
    fn att_shape(&mut self, attno: i16) -> Result<AttShape, SiftError>;
    /// Whether a column-delta patch of the granule touches the attribute.
    fn delta_hits(&mut self, attno: i16) -> Result<bool, SiftError>;
    fn subcol(&mut self, pred: usize) -> Result<Option<i32>, SiftError>;
    fn zone(&mut self, subcol: i32) -> Result<Option<DynZoneTypes>, SiftError>;
    fn str_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError>;
    fn range_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError>;
    fn int_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError>;
}

/// The only JSONB attribute of the heap, with no dropped attribute before it.
fn legacy_att_safe(host: &mut impl DynGranule, attno: i16) -> Result<bool, SiftError> {
    let mut njsonb = 0;
    for a in 1..=host.natts()? {
        match host.att_shape(a)? {
            AttShape::Dropped if a < attno => return Ok(false),
            AttShape::Jsonb => njsonb += 1,
            AttShape::Dropped | AttShape::Other => {}
        }
    }
    Ok(njsonb == 1)
}

fn dyn_verdict(
    host: &mut impl DynGranule,
    i: usize,
    q: &DynQual,
    sc: i32,
) -> Result<StorePrune, SiftError> {
    let Some(z) = host.zone(sc)? else {
        return Ok(StorePrune::Keep);
    };
    if q.test == DynTest::StrEq {
        let typed = q.unambig_str || z.type_mask & !STR_ONLY == 0;
        return Ok(if typed && !host.str_may_match(i, sc)? {
            StorePrune::Skip
        } else {
            StorePrune::Keep
        });
    }
    if z.has_float || !(q.guarded_num || z.type_mask & !INT_ONLY == 0) {
        return Ok(StorePrune::Keep);
    }
    if !host.range_may_match(i, sc)? {
        return Ok(StorePrune::Zone);
    }
    if matches!(q.test, DynTest::I64Eq(_)) && !host.int_may_match(i, sc)? {
        return Ok(StorePrune::Skip);
    }
    Ok(StorePrune::Keep)
}

/// `sift_f2_dyn_prune_granule` past its part checks. `part_attno` is 0 for a part
/// that does not name its attribute; `complete_keys` when a missing subcolumn
/// means no row holds the key; `skip_all` when every attribute is patched.
pub fn prune_dyn_granule(
    host: &mut impl DynGranule,
    quals: &[DynQual],
    part_attno: i16,
    complete_keys: bool,
    all_patched: bool,
) -> Result<StorePrune, SiftError> {
    for (i, q) in quals.iter().enumerate() {
        let ours = if part_attno > 0 {
            q.attno == part_attno
        } else {
            legacy_att_safe(host, q.attno)?
        };
        if !ours || all_patched || host.delta_hits(q.attno)? {
            continue;
        }
        let Some(sc) = host.subcol(i)? else {
            if complete_keys {
                return Ok(StorePrune::Zone);
            }
            continue;
        };
        let verdict = dyn_verdict(host, i, q, sc)?;
        if verdict != StorePrune::Keep {
            return Ok(verdict);
        }
    }
    Ok(StorePrune::Keep)
}

pub(crate) const SIFT_BIND_EXT_OP: u32 = 2;
pub(crate) const SIFT_BIND_CF_STR: u32 = 4;
pub(crate) const SIFT_BIND_UNDECIDED: u32 = 8;
pub(crate) const SIFT_BIND_FSST_OP: u32 = 16;

/// A predicate bound to the physical column of a part.
#[derive(Copy, Clone, Debug)]
pub struct BoundPred {
    pub phys_col: u32,
    pub flags: u32,
}

pub trait PartFilter {
    /// Binds predicate `pred` to the part; `None` when the part lacks its column.
    fn bind(&mut self, pred: usize) -> Result<Option<BoundPred>, SiftError>;
    /// Attaches the string dictionary of the part; the number of its entries that may match.
    fn load_dict(&mut self, pred: usize) -> Result<Option<u64>, SiftError>;
    fn load_fsst(&mut self, pred: usize) -> Result<(), SiftError>;
    fn open_skip(&mut self) -> Result<bool, SiftError>;
    fn skip_query(&mut self, pred: usize) -> Result<(), SiftError>;
    fn point_candidates(&mut self) -> Result<(), SiftError>;
    fn seed_order(&mut self) -> Result<(), SiftError>;
    /// Whether `col_delta` modified predicate `pred`'s column in this part.
    /// Defaults to `true` (conservative) when a host does not track per-part blooms.
    fn pred_patched(&self, _pred: usize) -> bool {
        true
    }
}

#[derive(Copy, Clone, Debug)]
pub struct PartShape<'a> {
    pub npreds: usize,
    pub exceptions: &'a [SiftVariantExcSummary],
    pub has_col_delta: bool,
    pub remapped: bool,
    pub replaying: bool,
    pub unseeded: bool,
}

fn attach_dict(
    host: &mut impl PartFilter,
    shape: &PartShape<'_>,
    pred: usize,
    b: BoundPred,
) -> Result<bool, SiftError> {
    if b.flags & (SIFT_BIND_EXT_OP | SIFT_BIND_CF_STR) == 0 || b.flags & SIFT_BIND_UNDECIDED != 0 {
        return Ok(true);
    }
    if let Some(matches) = host.load_dict(pred)? {
        let excepted = shape
            .exceptions
            .iter()
            .any(|e| u32::from(e.col) == b.phys_col);
        return Ok(matches > 0 || excepted);
    }
    if b.flags & SIFT_BIND_CF_STR != 0 && b.flags & SIFT_BIND_FSST_OP != 0 {
        host.load_fsst(pred)?;
    }
    Ok(true)
}

/// `sift_store_filter_part_init`: false when the dictionaries rule out every row.
pub fn prepare_part(host: &mut impl PartFilter, shape: &PartShape<'_>) -> Result<bool, SiftError> {
    let mut impossible = false;
    let mut any_pred_patched = false;
    let mut bound = Vec::with_capacity(shape.npreds);
    for k in 0..shape.npreds {
        let b = host.bind(k)?;
        let patched_k = shape.has_col_delta && host.pred_patched(k);
        any_pred_patched |= patched_k;
        if let Some(b) = b {
            let ok = attach_dict(host, shape, k, b)?;
            if !ok && !patched_k {
                impossible = true;
            }
        }
        bound.push(b.is_some());
    }
    if impossible && !shape.remapped {
        return Ok(false);
    }
    if host.open_skip()? {
        for (k, _) in bound.iter().enumerate().filter(|(_, b)| **b) {
            host.skip_query(k)?;
        }
    }
    if !shape.remapped && !any_pred_patched && !shape.replaying {
        host.point_candidates()?;
    }
    if shape.unseeded && !shape.remapped {
        host.seed_order()?;
    }
    Ok(true)
}
