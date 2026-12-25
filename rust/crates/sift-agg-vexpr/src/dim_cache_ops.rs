//! Safe dimension cache registry, LRU eviction, pin/retire lifecycle,
//! syscache invalidation, identity key formatting, and plan-tree walk
//! orchestration moved out of `src/agg/dim_cache.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use std::fmt::Write as _;

/// Plan node classification tags exchanged with the thin PG host in `src/agg/dim_cache.c`.
pub const PLAN_KIND_UNSUPPORTED: i32 = 0;
pub const PLAN_KIND_SCAN: i32 = 1;
pub const PLAN_KIND_UNARY_OUTER: i32 = 2;
pub const PLAN_KIND_SUBQUERY_SCAN: i32 = 3;
pub const PLAN_KIND_BITMAP_HEAP: i32 = 4;
pub const PLAN_KIND_APPEND: i32 = 5;
pub const PLAN_KIND_MERGE_APPEND: i32 = 6;
pub const PLAN_KIND_JOIN: i32 = 7;

pub const BMAP_KIND_UNSUPPORTED: i32 = 0;
pub const BMAP_KIND_INDEX: i32 = 1;
pub const BMAP_KIND_AND: i32 = 2;
pub const BMAP_KIND_OR: i32 = 3;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DimCacheRefuse {
    Ok = 0,
    UnsupportedPlan = 1,
    HasSubplan = 2,
    UnstableExpr = 3,
    NoJournal = 4,
    Rls = 5,
}

/// Metadata tracked per cached `DimEnt` in the backend-local dimension cache.
#[derive(Clone, Debug)]
pub struct DimCacheEntry {
    pub ent_ptr: usize,
    pub cx_ptr: usize,
    pub key: String,
    pub used: u64,
    pub pins: u32,
    pub dead: bool,
    pub stale: bool,
    pub hashes: Vec<(u32, u32)>,
}

/// Backend-local dimension cache registry replacing static C `dlist_head` + `SiftPinLru`.
#[derive(Default, Debug)]
pub struct DimCacheRegistry {
    entries: Vec<DimCacheEntry>,
    expr_epoch: u64,
    type_epoch: u64,
}

impl DimCacheRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn expr_epoch(&self) -> u64 {
        self.expr_epoch
    }

    #[inline]
    pub fn type_epoch(&self) -> u64 {
        self.type_epoch
    }

    #[inline]
    pub fn bump_expr_epoch(&mut self) -> u64 {
        self.expr_epoch = self.expr_epoch.wrapping_add(1);
        self.expr_epoch
    }

    #[inline]
    pub fn bump_type_epoch(&mut self) -> u64 {
        self.type_epoch = self.type_epoch.wrapping_add(1);
        self.type_epoch
    }

    #[inline]
    pub fn expr_changed(
        &self,
        ent_expr_epoch: u64,
        ent_type_epoch: u64,
        type_sensitive: bool,
    ) -> bool {
        ent_expr_epoch != self.expr_epoch || (type_sensitive && ent_type_epoch != self.type_epoch)
    }

    /// Marks entries matching `hash` (or all entries if `hash == 0`) stale;
    /// returns the `ent_ptr`s whose C `DimEnt.stale` flag should be set.
    pub fn invalidate(&mut self, hash: u32) -> Vec<usize> {
        let mut marked = Vec::new();
        for e in &mut self.entries {
            let hit = hash == 0 || e.hashes.iter().any(|&(rh, ih)| rh == hash || ih == hash);
            if hit {
                e.stale = true;
                marked.push(e.ent_ptr);
            }
        }
        marked
    }

    /// Finds the first non-dead entry matching `key`.
    pub fn find_live(&self, key: &str) -> Option<usize> {
        self.entries
            .iter()
            .find(|e| !e.dead && e.key == key)
            .map(|e| e.ent_ptr)
    }

    /// Marks matching live entries dead; returns `(ent_ptr, cx_ptr)` for those with 0 pins to drop immediately,
    /// plus `ent_ptr`s of pinned entries whose C `DimEnt.dead` flag should be set.
    pub fn retire_by_key(&mut self, key: &str) -> (Vec<usize>, Vec<usize>) {
        let mut mark_dead = Vec::new();
        let mut drop_cxs = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            if !self.entries[i].dead && self.entries[i].key == key {
                self.entries[i].dead = true;
                mark_dead.push(self.entries[i].ent_ptr);
                if self.entries[i].pins == 0 {
                    let removed = self.entries.remove(i);
                    drop_cxs.push(removed.cx_ptr);
                    continue;
                }
            }
            i += 1;
        }
        (mark_dead, drop_cxs)
    }

    /// Publishes a newly created entry at the tail with timestamp `used`.
    pub fn publish(&mut self, entry: DimCacheEntry) {
        self.entries.push(entry);
    }

    /// Pins `ent_ptr`, bumping `pins` and updating `used`.
    pub fn pin(&mut self, ent_ptr: usize, tick: u64) -> Option<u32> {
        let e = self.entries.iter_mut().find(|e| e.ent_ptr == ent_ptr)?;
        e.pins = e.pins.saturating_add(1);
        e.used = tick;
        Some(e.pins)
    }

    /// Releases a pin on `ent_ptr`; if `c_dead` is set (e.g. `probe_abort`), marks dead too.
    /// Returns `Some(cx_ptr)` if the entry reached 0 pins while dead and was removed.
    pub fn unpin(&mut self, ent_ptr: usize, c_dead: bool, tick: u64) -> (Option<usize>, u32) {
        let Some(pos) = self.entries.iter().position(|e| e.ent_ptr == ent_ptr) else {
            return (None, 0);
        };
        if c_dead {
            self.entries[pos].dead = true;
        }
        let pins = self.entries[pos].pins.saturating_sub(1);
        self.entries[pos].pins = pins;
        if pins == 0 {
            if self.entries[pos].dead {
                let removed = self.entries.remove(pos);
                return (Some(removed.cx_ptr), 0);
            }
            let mut e = self.entries.remove(pos);
            e.used = tick;
            self.entries.push(e);
        }
        (None, pins)
    }

    /// Returns the oldest `used` timestamp among unpinned entries, or `u64::MAX`.
    pub fn oldest_unpinned_used(&self) -> u64 {
        self.entries
            .iter()
            .filter(|e| e.pins == 0)
            .map(|e| e.used)
            .min()
            .unwrap_or(u64::MAX)
    }

    /// Evicts the oldest unpinned entry and returns its `cx_ptr` to delete.
    pub fn evict_oldest_unpinned(&mut self) -> Option<usize> {
        let (pos, _) = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.pins == 0)
            .min_by_key(|(_, e)| e.used)?;
        Some(self.entries.remove(pos).cx_ptr)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Shape fields used in cache identity strings.
#[derive(Copy, Clone, Debug, Default)]
pub struct DimShapeId {
    pub mode: i32,
    pub nkeys: i32,
    pub npay: i32,
    pub on: bool,
    pub lo_inc: bool,
    pub hi_inc: bool,
    pub sparse: bool,
    pub null_safe: u32,
    pub date_to_ts_mask: u32,
    pub dim_date_to_ts_mask: u32,
}

fn write_shape_common(out: &mut String, sh: &DimShapeId) {
    let _ = write!(
        out,
        ":{}:{}:{}:{}{}{}{}:{}:{}:{}",
        sh.mode,
        sh.nkeys,
        sh.npay,
        i32::from(sh.on),
        i32::from(sh.lo_inc),
        i32::from(sh.hi_inc),
        i32::from(sh.sparse),
        sh.null_safe,
        sh.date_to_ts_mask,
        sh.dim_date_to_ts_mask
    );
}

/// Formats the plain-scan identity key matching `identity()` in `src/agg/dim_cache.c`.
pub fn format_plain_identity(
    relid: u32,
    userid: u32,
    indexid: u32,
    sh: &DimShapeId,
    keys: &[(i32, &str)],
    pays: &[(i32, u8, &str)],
    filters_str: &str,
) -> String {
    let mut out = String::with_capacity(128 + filters_str.len());
    let _ = write!(out, "{relid}:{userid}:{indexid}");
    write_shape_common(&mut out, sh);
    for &(cls, expr) in keys {
        let _ = write!(out, "|{cls}:{expr}");
    }
    for &(cls, width, expr) in pays {
        let _ = write!(out, "|{cls}:{width}:{expr}");
    }
    let _ = write!(out, "|{filters_str}");
    out
}

/// Formats the prefix of a multi-table plan identity key (`multi_try`).
pub fn format_multi_identity_prefix(
    userid: u32,
    sh: &DimShapeId,
    keys: &[(i32, i16)],
    pays: &[(i32, u8, i16)],
) -> String {
    let mut out = String::with_capacity(128);
    let _ = write!(out, "m:{userid}");
    write_shape_common(&mut out, sh);
    for &(cls, col) in keys {
        let _ = write!(out, "|k:{cls}:{col}");
    }
    for &(cls, width, col) in pays {
        let _ = write!(out, "|p:{cls}:{width}:{col}");
    }
    out
}

/// Inspect result returned by the thin PG host for one `PlanState` node.
#[derive(Clone, Debug, Default)]
pub struct PlanNodeSnap {
    pub kind: i32,
    pub node_tag: i32,
    pub has_subplan: bool,
    pub unstable_base: bool,
    pub type_sensitive: bool,
    pub qual_str: String,
    pub tlist_str: String,
    pub extra_unstable: bool,
    pub extra_type_sensitive: bool,
    pub extra_str: String,
    pub relid: u32,
    pub indexid: u32,
    pub join_type: i32,
    pub heap_ptr: usize,
    pub child0: usize,
    pub child1: usize,
    pub children: Vec<usize>,
}

/// Inspect result returned by the thin PG host for one bitmap plan node.
#[derive(Clone, Debug, Default)]
pub struct BitmapNodeSnap {
    pub kind: i32,
    pub has_subplan: bool,
    pub unstable: bool,
    pub type_sensitive: bool,
    pub indexid: u32,
    pub quals_str: String,
    pub children: Vec<usize>,
}

/// Abstract host for walking a multi-node `PlanState` tree and stamping tables.
pub trait DimPlanHost {
    type Err;

    fn inspect_plan(&mut self, ps: usize) -> Result<PlanNodeSnap, Self::Err>;
    fn inspect_bitmap(&mut self, ps: usize) -> Result<BitmapNodeSnap, Self::Err>;
    fn add_stamp(&mut self, heap_ptr: usize) -> Result<DimCacheRefuse, Self::Err>;
}

/// Walks a bitmap index/and/or subtree (`collect_bitmap_plan`).
pub fn collect_bitmap_plan<H: DimPlanHost>(
    h: &mut H,
    ps: usize,
    id: &mut String,
    type_sensitive: &mut bool,
) -> Result<DimCacheRefuse, H::Err> {
    if ps == 0 {
        return Ok(DimCacheRefuse::Ok);
    }
    let snap = h.inspect_bitmap(ps)?;
    if snap.has_subplan {
        return Ok(DimCacheRefuse::HasSubplan);
    }
    match snap.kind {
        BMAP_KIND_INDEX => {
            if snap.unstable {
                return Ok(DimCacheRefuse::UnstableExpr);
            }
            *type_sensitive |= snap.type_sensitive;
            let _ = write!(id, "|bi:{}:{}", snap.indexid, snap.quals_str);
            Ok(DimCacheRefuse::Ok)
        }
        BMAP_KIND_AND | BMAP_KIND_OR => {
            id.push_str(if snap.kind == BMAP_KIND_AND {
                "|band"
            } else {
                "|bor"
            });
            for child in snap.children {
                let r = collect_bitmap_plan(h, child, id, type_sensitive)?;
                if r != DimCacheRefuse::Ok {
                    return Ok(r);
                }
            }
            Ok(DimCacheRefuse::Ok)
        }
        _ => Ok(DimCacheRefuse::UnsupportedPlan),
    }
}

fn check_extra_sensitive(snap: &PlanNodeSnap, type_sensitive: &mut bool) -> bool {
    if snap.extra_unstable {
        return false;
    }
    *type_sensitive |= snap.extra_type_sensitive;
    true
}

/// Walks a general `PlanState` subtree (`collect_plan`).
pub fn collect_plan<H: DimPlanHost>(
    h: &mut H,
    ps: usize,
    id: &mut String,
    type_sensitive: &mut bool,
) -> Result<DimCacheRefuse, H::Err> {
    if ps == 0 {
        return Ok(DimCacheRefuse::Ok);
    }
    let snap = h.inspect_plan(ps)?;
    if snap.has_subplan {
        return Ok(DimCacheRefuse::HasSubplan);
    }
    if snap.unstable_base {
        return Ok(DimCacheRefuse::UnstableExpr);
    }
    *type_sensitive |= snap.type_sensitive;
    let _ = write!(
        id,
        "|n:{}:{}:{}",
        snap.node_tag, snap.qual_str, snap.tlist_str
    );

    match snap.kind {
        PLAN_KIND_SCAN => {
            if !check_extra_sensitive(&snap, type_sensitive) {
                return Ok(DimCacheRefuse::UnstableExpr);
            }
            let _ = write!(id, "|s:{}:{}:{}", snap.relid, snap.indexid, snap.extra_str);
            h.add_stamp(snap.heap_ptr)
        }
        PLAN_KIND_UNARY_OUTER | PLAN_KIND_SUBQUERY_SCAN => {
            collect_plan(h, snap.child0, id, type_sensitive)
        }
        PLAN_KIND_BITMAP_HEAP => {
            if !check_extra_sensitive(&snap, type_sensitive) {
                return Ok(DimCacheRefuse::UnstableExpr);
            }
            let _ = write!(id, "|bh:{}:{}", snap.relid, snap.extra_str);
            let r = collect_bitmap_plan(h, snap.child0, id, type_sensitive)?;
            if r != DimCacheRefuse::Ok {
                return Ok(r);
            }
            h.add_stamp(snap.heap_ptr)
        }
        PLAN_KIND_APPEND | PLAN_KIND_MERGE_APPEND => {
            for child in snap.children {
                let r = collect_plan(h, child, id, type_sensitive)?;
                if r != DimCacheRefuse::Ok {
                    return Ok(r);
                }
            }
            Ok(DimCacheRefuse::Ok)
        }
        PLAN_KIND_JOIN => {
            if !check_extra_sensitive(&snap, type_sensitive) {
                return Ok(DimCacheRefuse::UnstableExpr);
            }
            let _ = write!(id, "|j:{}:{}", snap.join_type, snap.extra_str);
            let r = collect_plan(h, snap.child0, id, type_sensitive)?;
            if r != DimCacheRefuse::Ok {
                return Ok(r);
            }
            collect_plan(h, snap.child1, id, type_sensitive)
        }
        _ => Ok(DimCacheRefuse::UnsupportedPlan),
    }
}
