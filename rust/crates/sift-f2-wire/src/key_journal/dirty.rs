//! Key-journal lookup map-spec memo and dirty-key/mapping collector
//! (`src/col/f2/journal_lookup.c`).

use super::{
    DOM_ENTITY, DOM_MAPPING, DOM_UNKEYED, Edit, FL_AFTER, FL_BEFORE, FL_COMPLETE, MAP, MAP_COV,
};

pub const MAP_SPECS_MAX: usize = 8;
pub(crate) const MAP_SPEC_MEMO_SLOTS: usize = 8;
pub(crate) const SPEC_ENC_TAG: u64 = 1;
pub const MULTI_SPEC: u32 = 0x00FF_FFFF;
pub const FL_PREDICATE_CHANGED: u16 = 8;

#[inline]
pub const fn make_spec(lk_attr: i16, key0: i16, key1: i16) -> u64 {
    (SPEC_ENC_TAG << 48)
        | (((lk_attr as u16) as u64) << 32)
        | (((key0 as u16) as u64) << 16)
        | ((key1 as u16) as u64)
}

#[inline]
pub const fn make_kind(base: u32, spec_sig: u32) -> u32 {
    (base & 0xFF) | ((spec_sig & 0x00FF_FFFF) << 8)
}

#[inline]
pub(crate) const fn attr_mask(att: i16) -> u64 {
    if att > 0 && att <= 64 {
        1u64 << ((att - 1) as u32)
    } else {
        u64::MAX
    }
}

/// Mirror of `SiftJournalMapSpec` (`src/col/f2/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct JournalMapSpec {
    pub lk_attr: i16,
    pub key: [i16; 2],
    pub pad0: u16,
    pub sig: u32,
    pub pad1: u32,
    pub spec64: u64,
}

/// Collection of up to `MAP_SPECS_MAX` deduplicated map specs for one journal.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MapSpecSet {
    pub specs: [JournalMapSpec; MAP_SPECS_MAX],
    pub n: usize,
    pub overflow: bool,
}

impl MapSpecSet {
    pub fn add(&mut self, lk_attr: i16, key0: i16, key1: i16, sig: u32) {
        if lk_attr <= 0 || key0 <= 0 {
            return;
        }
        for s in &self.specs[..self.n] {
            if s.lk_attr == lk_attr && s.key[0] == key0 && s.key[1] == key1 {
                return;
            }
        }
        if self.n >= MAP_SPECS_MAX {
            self.overflow = true;
            return;
        }
        self.specs[self.n] = JournalMapSpec {
            lk_attr,
            key: [key0, key1],
            pad0: 0,
            sig,
            pad1: 0,
            spec64: make_spec(lk_attr, key0, key1),
        };
        self.n += 1;
    }

    pub fn as_slice(&self) -> &[JournalMapSpec] {
        &self.specs[..self.n]
    }
}

#[derive(Copy, Clone, Debug, Default)]
struct MemoEntry {
    heap: u32,
    index: u32,
    memo_gen: u64,
    valid: bool,
    set: MapSpecSet,
}

/// Fixed-size ring memo keyed by `(heap_oid, index_oid, catmemo_gen)`.
#[derive(Clone, Debug, Default)]
pub struct MapSpecMemo {
    entries: [MemoEntry; MAP_SPEC_MEMO_SLOTS],
    next_slot: usize,
}

impl MapSpecMemo {
    pub const fn new() -> Self {
        Self {
            entries: [MemoEntry {
                heap: 0,
                index: 0,
                memo_gen: 0,
                valid: false,
                set: MapSpecSet {
                    specs: [JournalMapSpec {
                        lk_attr: 0,
                        key: [0, 0],
                        pad0: 0,
                        sig: 0,
                        pad1: 0,
                        spec64: 0,
                    }; MAP_SPECS_MAX],
                    n: 0,
                    overflow: false,
                },
            }; MAP_SPEC_MEMO_SLOTS],
            next_slot: 0,
        }
    }

    pub fn get(&self, heap: u32, index: u32, memo_gen: u64) -> Option<MapSpecSet> {
        for e in &self.entries {
            if e.valid && e.heap == heap && e.index == index && e.memo_gen == memo_gen {
                return Some(e.set);
            }
        }
        None
    }

    pub fn put(&mut self, heap: u32, index: u32, memo_gen: u64, set: MapSpecSet) {
        self.entries[self.next_slot] = MemoEntry {
            heap,
            index,
            memo_gen,
            valid: true,
            set,
        };
        self.next_slot = (self.next_slot + 1) % MAP_SPEC_MEMO_SLOTS;
    }
}

/// How `sift_f2_journal_capture_maps` should hash old/replacement tuples for one spec.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CaptureHashMode {
    /// No attribute changed on an update: emit coverage without hashing either tuple.
    SkipBoth = 0,
    /// Update did not touch any key column: hash old once and reuse as after-hash.
    ReuseOld = 1,
    /// Hash old (if present) and replacement (if present) independently.
    HashBoth = 2,
}

pub fn capture_map_mode(
    has_old: bool,
    has_replacement: bool,
    attrs: u64,
    key_mask: u64,
) -> CaptureHashMode {
    if has_old && has_replacement && attrs == 0 {
        CaptureHashMode::SkipBoth
    } else if has_old && has_replacement && (attrs & key_mask) == 0 {
        CaptureHashMode::ReuseOld
    } else {
        CaptureHashMode::HashBoth
    }
}

pub fn spec_key_mask(spec: &JournalMapSpec) -> u64 {
    attr_mask(spec.lk_attr)
        | attr_mask(spec.key[0])
        | if spec.key[1] > 0 {
            attr_mask(spec.key[1])
        } else {
            0
        }
}

/// Computes `(kind, edit_flags)` for a mapping-domain journal hold entry.
pub fn classify_map_edit(
    has_old: bool,
    has_new: bool,
    is_update: bool,
    attrs: u64,
    key_mask: u64,
    sig: u32,
) -> (u32, u16) {
    let eflags = FL_COMPLETE
        | if has_old { FL_BEFORE } else { 0 }
        | if has_new { FL_AFTER } else { 0 }
        | if is_update && (attrs & !key_mask) != 0 {
            FL_PREDICATE_CHANGED
        } else {
            0
        };
    let base = if !has_old && !has_new { MAP_COV } else { MAP };
    (make_kind(base, sig), eflags)
}

/// Accumulator for `sift_f2_journal_dirty` (`DirtyCollect` in `journal_lookup.c`).
#[derive(Clone, Debug, Default)]
pub struct DirtyCollector {
    spec_sig: u32,
    spec64: u64,
    has_unkeyed_add: bool,
    map_exact: bool,
    keys: Vec<i64>,
    maps: Vec<i64>,
    multi_xids: Vec<i64>,
    cov_xids: Vec<i64>,
}

/// Finalized result of [`DirtyCollector::finish`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DirtySummary {
    pub has_unkeyed_add: bool,
    pub map_exact: bool,
    pub unchanged: bool,
    pub keys: Vec<i64>,
    pub maps: Vec<i64>,
}

fn sort_dedup(v: &mut Vec<i64>) {
    if v.len() <= 1 {
        return;
    }
    v.sort_unstable();
    v.dedup();
}

fn all_sorted_covered(need: &[i64], have: &[i64]) -> bool {
    let mut j = 0usize;
    for &x in need {
        while j < have.len() && have[j] < x {
            j += 1;
        }
        if j == have.len() || have[j] != x {
            return false;
        }
    }
    true
}

impl DirtyCollector {
    pub fn new(spec_sig: u32, spec64: u64) -> Self {
        Self {
            spec_sig,
            spec64,
            has_unkeyed_add: false,
            map_exact: spec_sig != 0 || spec64 != 0,
            keys: Vec::new(),
            maps: Vec::new(),
            multi_xids: Vec::new(),
            cov_xids: Vec::new(),
        }
    }

    pub fn push_edit(&mut self, edit: &Edit) {
        let v2_spec = (edit.spec >> 48) == SPEC_ENC_TAG;
        if edit.domain == DOM_UNKEYED {
            self.has_unkeyed_add = true;
            self.map_exact = false;
        } else if edit.domain == DOM_ENTITY {
            if (edit.flags & FL_BEFORE) != 0 {
                self.keys.push(edit.before_key);
            }
            if (edit.flags & FL_AFTER) != 0
                && ((edit.flags & FL_BEFORE) == 0 || edit.after_key != edit.before_key)
            {
                self.keys.push(edit.after_key);
            }
            if self.spec64 != 0 || self.spec_sig != 0 {
                if (edit.flags & FL_COMPLETE) == 0 {
                    self.map_exact = false;
                } else if v2_spec {
                    if edit.spec != self.spec64 {
                        self.map_exact = false;
                    }
                } else if edit.spec == 0 || edit.spec == u64::from(MULTI_SPEC) {
                    self.multi_xids.push(i64::from(edit.xid));
                } else if edit.spec != u64::from(self.spec_sig) {
                    self.map_exact = false;
                }
            }
        } else if edit.domain == DOM_MAPPING {
            if (edit.flags & FL_COMPLETE) == 0 {
                if edit.spec == 0 || edit.spec == self.spec64 {
                    self.map_exact = false;
                }
            } else if (self.spec64 != 0 && edit.spec == self.spec64)
                || (self.spec_sig != 0 && !v2_spec && edit.spec == u64::from(self.spec_sig))
            {
                self.cov_xids.push(i64::from(edit.xid));
                if (edit.flags & FL_BEFORE) != 0 {
                    self.maps.push(edit.before_key);
                }
                if (edit.flags & FL_AFTER) != 0
                    && ((edit.flags & FL_BEFORE) == 0 || edit.after_key != edit.before_key)
                {
                    self.maps.push(edit.after_key);
                }
            }
        }
    }

    pub fn finish(mut self) -> DirtySummary {
        sort_dedup(&mut self.keys);
        sort_dedup(&mut self.maps);
        if self.map_exact {
            if !self.multi_xids.is_empty() {
                sort_dedup(&mut self.multi_xids);
                sort_dedup(&mut self.cov_xids);
            }
            if !all_sorted_covered(&self.multi_xids, &self.cov_xids) {
                self.map_exact = false;
            }
        }
        let unchanged = !self.has_unkeyed_add && self.keys.is_empty() && self.maps.is_empty();
        DirtySummary {
            has_unkeyed_add: self.has_unkeyed_add,
            map_exact: self.map_exact,
            unchanged,
            keys: self.keys,
            maps: self.maps,
        }
    }
}
