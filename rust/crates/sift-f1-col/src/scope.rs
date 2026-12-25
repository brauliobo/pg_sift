#![forbid(unsafe_code)]

//! Scope floor advancement (`SiftMetaPage.scope_floor[12]`) and read-cost
//! accounting (`SiftMetaPage.scope_paid[4]`) (`src/col/f1/scope/*`).

use sift_col_api::{ConnStamp, SIFT_SCOPE_JOURNALS, SIFT_SCOPE_MAX};
use sift_f1_store::store::{read_meta, write_meta_page};
use sift_f1_store::wire::{
    SIFT_METAPAGE_BLKNO, SiftMetaPage, SiftMetaStamp, SiftSegEntry, SiftSegKind,
};
use sift_host::{BlockNo, Host, RelHandle, SiftError, SiftPageValidator, XlogGuard};
use sift_keystore::member_hash_bytes;

/// Computes the 64-bit journal member word for a coded text/varchar/uuid scope key.
#[inline]
pub fn scope_member_word(bytes: &[u8]) -> i64 {
    member_hash_bytes(bytes) as i64
}

/// Stamps for up to 4 scopes × up to 3 journals each (`SiftScopeStamps`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeStamps {
    pub nscopes: usize,
    pub njournals: [usize; SIFT_SCOPE_MAX],
    pub stamps: [[ConnStamp; SIFT_SCOPE_JOURNALS]; SIFT_SCOPE_MAX],
}

/// Returns the older of two stamps (`sift_scope_stamp_older`).
///
/// An unset stamp (`lineage == 0`) or mismatched lineage yields an unset stamp so
/// maintenance treats the scope as requiring refill.
#[inline]
pub const fn scope_stamp_older(a: ConnStamp, b: ConnStamp) -> ConnStamp {
    if a.lineage == 0 || b.lineage == 0 || a.lineage != b.lineage {
        return ConnStamp {
            lineage: 0,
            xmin: 0,
            reserved: 0,
        };
    }
    if a.xmin <= b.xmin { a } else { b }
}

#[inline]
const fn to_meta_stamp(st: ConnStamp) -> SiftMetaStamp {
    SiftMetaStamp {
        lineage: st.lineage,
        xmin: st.xmin,
        reserved: st.reserved,
    }
}

#[inline]
const fn from_meta_stamp(st: SiftMetaStamp) -> ConnStamp {
    ConnStamp {
        lineage: st.lineage,
        xmin: st.xmin,
        reserved: st.reserved,
    }
}

/// Reads the 3 journal floor stamps of `scope` from `meta.scope_floor[12]` (`sift_scope_floor_get`).
pub fn scope_floor_get(meta: &SiftMetaPage, scope: usize) -> [ConnStamp; SIFT_SCOPE_JOURNALS] {
    let mut out = [ConnStamp::default(); SIFT_SCOPE_JOURNALS];
    if scope < SIFT_SCOPE_MAX {
        let base = scope * SIFT_SCOPE_JOURNALS;
        for (j, slot) in out.iter_mut().enumerate().take(SIFT_SCOPE_JOURNALS) {
            *slot = from_meta_stamp(meta.scope_floor[base + j]);
        }
    }
    out
}

/// Writes `stamps` into `meta.scope_floor[scope*3..]` and resets `meta.scope_paid[scope] = 0`
/// whenever the floor actually changes (`floor_put` in `col/f1/scope/floor.c`).
pub fn scope_floor_put(
    meta: &mut SiftMetaPage,
    scope: usize,
    stamps: &[ConnStamp; SIFT_SCOPE_JOURNALS],
) -> bool {
    if scope >= SIFT_SCOPE_MAX {
        return false;
    }
    let cur = scope_floor_get(meta, scope);
    if cur == *stamps {
        return false;
    }
    let base = scope * SIFT_SCOPE_JOURNALS;
    for (j, &st) in stamps.iter().enumerate().take(SIFT_SCOPE_JOURNALS) {
        meta.scope_floor[base + j] = to_meta_stamp(st);
    }
    meta.scope_paid[scope] = 0;
    true
}

fn has_entity_segments(segs: &[SiftSegEntry]) -> bool {
    segs.iter()
        .any(|s| s.kind == SiftSegKind::Immutable as u8 && !s.is_scope())
}

/// Lowers `meta.scope_floor` to `mine` when a promotion publishes an entity segment
/// (`sift_scope_floor_lower`). Returns true if any floor slot changed.
pub fn scope_floor_lower(
    meta: &mut SiftMetaPage,
    segs: &[SiftSegEntry],
    mine: &ScopeStamps,
) -> bool {
    let entities = has_entity_segments(segs);
    let mut changed = false;
    for s in 0..mine.nscopes.min(SIFT_SCOPE_MAX) {
        let now = scope_floor_get(meta, s);
        let mut next = now;
        let nj = mine.njournals[s].min(SIFT_SCOPE_JOURNALS);
        if !entities {
            next[..nj].copy_from_slice(&mine.stamps[s][..nj]);
        } else if now[0].lineage != 0 {
            for j in 0..nj {
                next[j] = scope_stamp_older(now[j], mine.stamps[s][j]);
            }
        }
        changed |= scope_floor_put(meta, s, &next);
    }
    changed
}

/// Raises `meta.scope_floor` to `mine` after a full scope refill (`sift_scope_floor_raise`),
/// ONLY if every immutable entity segment currently in `segs` is present in `read_entity_gens`.
pub fn scope_floor_raise(
    meta: &mut SiftMetaPage,
    segs: &[SiftSegEntry],
    mine: &ScopeStamps,
    read_entity_gens: &[u64],
) -> bool {
    for seg in segs {
        if seg.kind == SiftSegKind::Immutable as u8
            && !seg.is_scope()
            && !read_entity_gens.contains(&seg.generation)
        {
            return false;
        }
    }
    let mut changed = false;
    for s in 0..mine.nscopes.min(SIFT_SCOPE_MAX) {
        let mut next = [ConnStamp::default(); SIFT_SCOPE_JOURNALS];
        let nj = mine.njournals[s].min(SIFT_SCOPE_JOURNALS);
        next[..nj].copy_from_slice(&mine.stamps[s][..nj]);
        changed |= scope_floor_put(meta, s, &next);
    }
    changed
}

/// Backend read-cost accumulator for changed scope pairs (`col/f1/scope/paid.c`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePaidTracker {
    pending: [u64; SIFT_SCOPE_MAX],
}

impl ScopePaidTracker {
    pub fn record_paid(&mut self, scope: usize, cost: u64) {
        if scope < SIFT_SCOPE_MAX {
            self.pending[scope] = self.pending[scope].saturating_add(cost);
        }
    }

    pub fn is_pending(&self) -> bool {
        self.pending.iter().any(|&v| v > 0)
    }

    /// Returns true when accumulated read cost reached half the rewrite cost (`refresh_priced`).
    pub fn rewrite_due(meta: &SiftMetaPage, scope: usize, rewrite_cost: u64) -> bool {
        scope < SIFT_SCOPE_MAX && meta.scope_paid[scope] >= rewrite_cost / 2
    }

    /// Flushes pending read costs into Block 0 `SiftMetaPage.scope_paid` (capped at `half_rewrite`)
    /// without bumping Block 1 directory version.
    pub fn flush<H: Host>(
        &mut self,
        host: &H,
        rel: RelHandle,
        rewrite_cost: u64,
    ) -> Result<bool, SiftError> {
        if !self.is_pending() {
            return Ok(false);
        }
        let mut meta = read_meta(host, rel)?;
        let cap = (rewrite_cost / 2).max(1);
        let mut dirty = false;
        for s in 0..SIFT_SCOPE_MAX {
            let add = core::mem::take(&mut self.pending[s]);
            if add > 0 && meta.scope_paid[s] < cap {
                meta.scope_paid[s] = meta.scope_paid[s].saturating_add(add).min(cap);
                dirty = true;
            }
        }
        if !dirty {
            return Ok(false);
        }
        let mut tx = XlogGuard::start(host, rel)?;
        let slot = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
        write_meta_page(tx.page_mut(slot), &meta)?;
        let _proof = tx.commit(&SiftPageValidator)?;
        Ok(true)
    }
}
