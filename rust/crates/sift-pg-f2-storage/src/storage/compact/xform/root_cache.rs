use crate::f2::storage::abi::base::{CExtent, CRelFileLocator, INVALID_BLOCK_NUMBER};
use crate::f2::storage::common::compact_visit;
pub use crate::f2::storage::compact::xform::{CSiftTransformDirHdr, CSiftTransformRoot};
use core::cell::Cell;
pub use sift_abi::ffi::CSiftManifestScopeRef;
use sift_f2_compact::root_cache::{CacheExtent, PinnedRootRef, RelLocator, RootCache, RootPinId, ScopeRefKey};
use sift_f2_compact::visit::CompactVisit;
use sift_f2_compact::xform_wire::RootParseErr;
/// C-ABI mirror of `SiftTransformDirEntry` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformDirEntry {
    pub seq: u64,
    pub event_gen: u64,
    pub header_blk: u32,
    pub flags: u32,
    pub manifest_after: u64,
}
pub use crate::f2::storage::compact::xform::CSiftTransformOutEntry;
/// C-ABI mirror of `SiftTransformRootView` (96 bytes).
pub use crate::f2::storage::compact::xform::CSiftTransformRootView;
const _: () = assert!(core::mem::size_of::<CSiftManifestScopeRef>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftTransformRoot>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftTransformDirHdr>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftTransformDirEntry>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftTransformOutEntry>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftTransformRootView>() == 96);
sift_pg_base::pg_backend_local! {
    static ROOT_CACHE: Cell<RootCache> = Cell::new(RootCache::new());
}
#[inline]
fn to_locator(loc: &CRelFileLocator) -> RelLocator {
    RelLocator { spc_oid: loc.spc_oid, db_oid: loc.db_oid, rel_number: loc.rel_number }
}
#[inline]
fn to_scope_key(r: &CSiftManifestScopeRef) -> ScopeRefKey {
    ScopeRefKey { scope_ord: r.scope_ord, flags: r.flags, pad: r.pad, header_blk: r.header_blk, meta_gen: r.meta_gen }
}
#[inline]
fn from_scope_key(r: &ScopeRefKey) -> CSiftManifestScopeRef {
    CSiftManifestScopeRef {
        scope_ord: r.scope_ord,
        flags: r.flags,
        pad: r.pad,
        header_blk: r.header_blk,
        meta_gen: r.meta_gen,
    }
}
pub(crate) struct RootHit {
    pub scope: CSiftManifestScopeRef,
    pub view: CSiftTransformRootView,
    pub extents: Vec<CExtent>,
    pub pin: RootPinId,
}

fn with_cache<T>(f: impl FnOnce(&mut RootCache) -> T) -> T {
    ROOT_CACHE.with(|slot| {
        let mut cache = slot.take();
        let result = f(&mut cache);
        slot.set(cache);
        result
    })
}

fn note_hit(copy_extents: bool) {
    compact_visit(CompactVisit::PinRootEntry);
    if copy_extents {
        compact_visit(CompactVisit::CopyExtIfWanted);
    }
}
fn root_hit(pinned: PinnedRootRef<'_>, copy_extents: bool) -> RootHit {
    let extents = if copy_extents {
        pinned.extents.iter().map(|e| CExtent { start: e.start, nblocks: e.nblocks }).collect()
    } else {
        Vec::new()
    };
    RootHit {
        scope: from_scope_key(pinned.scope_ref),
        view: super::root_view(pinned.raw, pinned.layout),
        extents,
        pin: pinned.pin_id,
    }
}

pub(crate) fn oldest() -> u64 {
    with_cache(|c| c.oldest_evictable_tick())
}
pub(crate) fn evict_one() -> bool {
    with_cache(|c| c.evict_one())
}
pub(crate) fn bytes() -> usize {
    with_cache(|c| c.total_bytes())
}
pub(crate) fn release(pin: RootPinId, tick: u64) {
    with_cache(|c| c.release_pin(pin, tick));
}
pub fn sift_transform_root_cache_invalidate(locator: &CRelFileLocator) {
    with_cache(|c| c.invalidate(to_locator(locator)));
}
pub(crate) fn repoint(locator: &CRelFileLocator, old: &CSiftManifestScopeRef, new: &CSiftManifestScopeRef) {
    with_cache(|c| {
        c.repoint(to_locator(locator), old.header_blk, old.meta_gen, to_scope_key(new), INVALID_BLOCK_NUMBER);
    });
}

pub(crate) fn lookup_fast(
    locator: &CRelFileLocator,
    dir_gen: u64,
    dir_blk: u32,
    tick: u64,
    copy_extents: bool,
) -> Option<RootHit> {
    with_cache(|c| c.lookup_fast(to_locator(locator), dir_gen, dir_blk, tick).map(|p| root_hit(p, copy_extents)))
        .inspect(|_| note_hit(copy_extents))
}

pub(crate) fn lookup_ref(
    locator: &CRelFileLocator,
    header_blk: u32,
    meta_gen: u64,
    directory: Option<(u64, u32)>,
    tick: u64,
    copy_extents: bool,
) -> Option<RootHit> {
    with_cache(|c| {
        c.lookup_by_ref(to_locator(locator), header_blk, meta_gen, directory, tick).map(|p| root_hit(p, copy_extents))
    })
    .inspect(|_| note_hit(copy_extents))
}

pub(crate) fn install(
    locator: &CRelFileLocator,
    scope_dir_gen: u64,
    scope_dir_blk: u32,
    sref: &CSiftManifestScopeRef,
    raw: &[u8],
    extents: &[CExtent],
    limit_bytes: usize,
    tick: u64,
    want_pin: bool,
) -> Result<Option<RootHit>, RootParseErr> {
    let exts: Vec<_> = extents.iter().map(|e| CacheExtent { start: e.start, nblocks: e.nblocks }).collect();
    with_cache(|c| {
        let pinned = c.install(
            to_locator(locator),
            scope_dir_gen,
            scope_dir_blk,
            to_scope_key(sref),
            raw,
            &exts,
            limit_bytes,
            tick,
            want_pin,
        )?;
        Ok(pinned.map(|p| root_hit(p, false)))
    })
    .inspect(|hit| {
        if hit.is_some() {
            note_hit(false)
        }
    })
}
