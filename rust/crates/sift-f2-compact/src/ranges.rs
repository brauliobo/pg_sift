//! Granule key-range overlap analysis (`SEC_KEY_MARKS`) and small neighbouring
//! partition merging matching `src/col/f2/compact/{ranges.c,neighbours.c}`.

use std::collections::HashMap;

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons};
use sift_f2_manifest::wire::{SIFT_PART_EXT_KEY_MARKS, SIFT_PARTITION_MERGE_BYTES};
use sift_f2_manifest::{
    ManifestEngine, SIFT_PARTENTRY_HAS_COL_DELTA, SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_part::{PartHost, open_part};
use sift_f2_wire::key_marks::{KeyMarks, SiftKeySpec};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::{BlockNo, Host, RelHandle, SiftError};

/// Lazy per-part `SEC_KEY_MARKS` cache for exact granule overlap and pruning-gain queries
/// (`SiftCompactRanges`).
pub struct CompactRanges<'a, H: PartHost> {
    host: &'a H,
    rel: RelHandle,
    part_id: u32,
    key_spec: SiftKeySpec,
    cache: HashMap<u64, Option<Vec<u8>>>,
}

impl<H: PartHost> core::fmt::Debug for CompactRanges<'_, H> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CompactRanges")
            .field("part_id", &self.part_id)
            .field("cached", &self.cache.len())
            .finish()
    }
}

impl<'a, H: PartHost> CompactRanges<'a, H> {
    pub fn new(host: &'a H, rel: RelHandle, part_id: u32, key_spec: SiftKeySpec) -> Option<Self> {
        if !key_spec.is_valid() {
            return None;
        }
        Some(Self {
            host,
            rel,
            part_id,
            key_spec,
            cache: HashMap::new(),
        })
    }

    fn load_marks_blob(&mut self, desc: &SiftPartDesc) -> Option<&[u8]> {
        let gen_id = desc.part_gen;
        if !self.cache.contains_key(&gen_id) {
            let loaded = (|| -> Option<Vec<u8>> {
                let part = open_part(
                    self.host,
                    self.rel,
                    desc.header_blk,
                    desc.part_gen,
                    self.part_id,
                )
                .ok()?;
                let blob = part
                    .read_section(self.host, self.rel, SiftSectionTag::SecKeyMarks as u16)
                    .ok()??;
                let km = KeyMarks::open(&blob, &self.key_spec, part.hdr.ngranules).ok()?;
                km.check().ok()?;
                (km.has_hi() && km.is_exact()).then_some(blob)
            })();
            self.cache.insert(gen_id, loaded);
        }
        self.cache.get(&gen_id).and_then(Option::as_deref)
    }

    fn marks_overlap(&mut self, a: &SiftPartDesc, b: &SiftPartDesc, pruning: bool) -> bool {
        if (a.ext_flags & b.ext_flags & SIFT_PART_EXT_KEY_MARKS) == 0 {
            return !pruning;
        }
        let Some(ablob) = self.load_marks_blob(a).map(ToOwned::to_owned) else {
            return !pruning;
        };
        let Some(bblob) = self.load_marks_blob(b).map(ToOwned::to_owned) else {
            return !pruning;
        };
        let Ok(x) = KeyMarks::open(&ablob, &self.key_spec, a.ngranules) else {
            return !pruning;
        };
        let Ok(y) = KeyMarks::open(&bblob, &self.key_spec, b.ngranules) else {
            return !pruning;
        };
        if !x.has_hi() || !y.has_hi() {
            return !pruning;
        }
        let (mut i, mut j) = (0u32, 0u32);
        while i < x.ngranules() && j < y.ngranules() {
            let (Some(xhi), Some(yhi)) = (x.hi(i), y.hi(j)) else {
                return !pruning;
            };
            let xlo = x.lo(i);
            let ylo = y.lo(j);
            if xhi < ylo {
                i += 1;
            } else if yhi < xlo {
                j += 1;
            } else if !pruning || (xhi > ylo && yhi > xlo) {
                return true;
            } else if xhi <= yhi {
                i += 1;
            } else {
                j += 1;
            }
        }
        false
    }

    /// Returns `true` when any granule key mark of `a` overlaps one of `b` (`sift_compact_granules_overlap`).
    pub fn granules_overlap(&mut self, a: &SiftPartDesc, b: &SiftPartDesc) -> bool {
        self.marks_overlap(a, b, false)
    }

    /// Returns `true` when merging `a` and `b` yields a strict key-pruning gain (`sift_compact_pruning_gain`).
    pub fn pruning_gain(&mut self, a: &SiftPartDesc, b: &SiftPartDesc) -> bool {
        self.marks_overlap(a, b, true)
    }
}

/// Returns `true` when a partition holds no live L0 slab, pending deletes, or column deltas
/// (`partition_idle`).
pub fn partition_idle(e: &SiftPartitionEntry) -> bool {
    if e.is_tail_backed() {
        return !e.disk_tail_blk().is_valid();
    }
    !BlockNo::new(e.l0_slab_blk).is_valid()
        && !BlockNo::new(e.pend_del_blk).is_valid()
        && (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0
}

/// Returns `true` when two adjacent partitions `a` and `b` can be merged (`can_join`).
pub fn can_join_neighbours(a: &SiftPartitionEntry, b: &SiftPartitionEntry) -> bool {
    partition_idle(a)
        && partition_idle(b)
        && a.total_bytes.saturating_add(b.total_bytes) < SIFT_PARTITION_MERGE_BYTES
        && a.key_hi == b.key_lo
}

/// Returns the index of the first mergeable adjacent pair, if any.
pub fn first_mergeable_pair(entries: &[SiftPartitionEntry]) -> Option<usize> {
    (0..entries.len().saturating_sub(1))
        .find(|&i| can_join_neighbours(&entries[i], &entries[i + 1]))
}

/// Returns `true` if any adjacent partitions in `entries` are due to merge
/// (`sift_compact_neighbours_due`).
#[inline]
pub fn neighbours_due(entries: &[SiftPartitionEntry]) -> bool {
    first_mergeable_pair(entries).is_some()
}

/// Merges all eligible small idle neighbouring partitions via [`ManifestEngine::merge_partitions`],
/// returning the count of merged partitions (`sift_compact_merge_neighbours`).
pub fn merge_neighbours<H: Host, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
    horizons: &FsmHorizons,
    max_merges: usize,
) -> Result<usize, SiftError> {
    let mut merged = 0usize;
    let limit = if max_merges == 0 {
        usize::MAX
    } else {
        max_merges
    };
    while merged < limit {
        let (_, mr) = engine.read_directory()?;
        let Some(idx) = first_mergeable_pair(&mr.entries) else {
            break;
        };
        let keep_id = mr.entries[idx].part_id;
        let drop_id = mr.entries[idx + 1].part_id;
        engine.merge_partitions(keep_id, drop_id, horizons)?;
        merged += 1;
    }
    Ok(merged)
}
