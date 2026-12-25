#![forbid(unsafe_code)]

//! Safe row-lock overflow hashing, SWAR 8-byte tag scanning, slot packing, and
//! `COvfRoot` growth/shrink/rehash predicates (`r3_tbl2_ffi::lock_ovf*`).

pub const SIFT_ROWLOCK_BUCKETS: usize = 64;
pub const SIFT_ROWLOCK_CHUNK_ENTRIES: usize = 63;

pub const OVF_ROOT_MAGIC: u32 = 0x524C_4F56;
pub const OVF_HPAGE_SHIFT: u32 = 11;
pub const OVF_HPAGE_CAP: u32 = 1 << OVF_HPAGE_SHIFT;
pub const OVF_HPAGE_MASK: u32 = OVF_HPAGE_CAP - 1;
pub const OVF_DIR_CAP: u32 = 1024;
pub const OVF_ROOT_HASH_PAGES: usize = 512;
pub const OVF_ROOT_INLINE_CHUNKS: usize = 256;
pub const OVF_ROOT_DIR_PAGES: usize = 248;

pub const OVF_SLOT_EMPTY: u32 = 0;
pub const OVF_SLOT_TOMB: u32 = 64;

const TAG_ONES: u64 = 0x0101_0101_0101_0101;
const TAG_HIGHS: u64 = 0x8080_8080_8080_8080;

/// Computes the 1-byte SWAR tag for a row-lock `(rel_number, tid)`.
#[inline]
#[must_use]
pub const fn rowlock_tag(rel_number: u32, tid: u64) -> u8 {
    let mixed = tid ^ ((rel_number as u64) << 40);
    (mixed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as u8
}

/// Computes the 32-bit overflow hash for `(db_oid, rel_number, tid)`.
#[inline]
#[must_use]
pub const fn ovf_hash(db_oid: u32, rel_number: u32, tid: u64) -> u32 {
    let mut h = (tid ^ ((rel_number as u64) << 32) ^ ((db_oid as u64) << 16))
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    h as u32
}

/// Packs `(chunk_id, tag, entry_idx)` into a 32-bit overflow hash slot.
#[inline]
#[must_use]
pub const fn slot_pack(cid: u32, tg: u8, idx: u32) -> u32 {
    (cid << 14) | ((tg as u32) << 6) | (idx + 1)
}

/// Extracts `(chunk_id, tag, entry_idx)` from a non-empty, non-tombstone slot.
#[inline]
#[must_use]
pub const fn slot_unpack(slot: u32) -> (u32, u8, u32) {
    let cid = slot >> 14;
    let tg = ((slot >> 6) & 0xFF) as u8;
    let idx = (slot & 0x3F) - 1;
    (cid, tg, idx)
}

/// Total chunk capacity addressable by an `OvfRoot` with `ndir_pages` directory pages.
#[inline]
#[must_use]
pub const fn root_chunk_cap(ndir_pages: u32) -> u32 {
    (OVF_ROOT_INLINE_CHUNKS as u32) + ndir_pages * OVF_DIR_CAP
}

/// Maximum entries permitted in one `OvfRoot` before escalation/cap.
#[inline]
#[must_use]
pub const fn root_max_entries() -> u32 {
    (((OVF_ROOT_HASH_PAGES as u32) << OVF_HPAGE_SHIFT) * 3) / 4 - 1
}

/// Maps an out-of-line chunk id (`>= OVF_ROOT_INLINE_CHUNKS`) to `(dir_idx, dir_slot)`.
#[inline]
#[must_use]
pub const fn root_dir_coords(cid: u32) -> Option<(usize, usize)> {
    if (cid as usize) < OVF_ROOT_INLINE_CHUNKS {
        None
    } else {
        let off = cid - (OVF_ROOT_INLINE_CHUNKS as u32);
        Some(((off / OVF_DIR_CAP) as usize, (off % OVF_DIR_CAP) as usize))
    }
}

/// Whether `OvfRoot` needs a spare page to extend its chunk directory.
#[inline]
#[must_use]
pub const fn root_needs_dir_spare(nchunks: u32, ndir_pages: u32) -> bool {
    nchunks + 1 >= root_chunk_cap(ndir_pages) && (ndir_pages as usize) < OVF_ROOT_DIR_PAGES
}

/// Whether `OvfRoot` needs a spare page to grow its hash table.
#[inline]
#[must_use]
pub const fn root_needs_hash_spare(nentries: u32, nhash_pages: u32, nalloc_hash: u32) -> bool {
    nhash_pages == 0
        || ((nhash_pages as usize) < OVF_ROOT_HASH_PAGES
            && nentries >= nhash_pages * (OVF_HPAGE_CAP / 2)
            && nalloc_hash < 2 * nhash_pages)
}

/// Whether `OvfRoot` should rebuild its hash table at the same size to clear tombstones.
#[inline]
#[must_use]
pub const fn root_needs_rehash(nhash_pages: u32, nused: u32, ntomb: u32) -> bool {
    nhash_pages > 0 && (nused + ntomb) * 4 >= (nhash_pages << OVF_HPAGE_SHIFT) * 3
}

/// Whether `OvfRoot` should halve its hash table after removals.
#[inline]
#[must_use]
pub const fn root_should_shrink_hash(nhash_pages: u32, nalloc_hash: u32, nentries: u32) -> bool {
    nhash_pages > 1 && nalloc_hash == nhash_pages && nentries * 8 < (nhash_pages << OVF_HPAGE_SHIFT)
}

/// Whether `OvfRoot` can release its trailing chunk-directory page.
#[inline]
#[must_use]
pub const fn root_can_drop_dir(nchunks: u32, ndir_pages: u32) -> bool {
    ndir_pages > 0 && nchunks + 1 < root_chunk_cap(ndir_pages) - OVF_DIR_CAP
}

/// Safe SWAR 8-byte tag scanner over a 64-byte-padded `tags` slice (`n <= tags.len()`).
///
/// Calls `matches(i)` for every candidate index `i < n` whose tag equals `want_tag`,
/// returning the first matching index. Uses `u64::from_ne_bytes` with zero `unsafe`.
pub fn find_tagged_index(
    tags: &[u8],
    n: usize,
    want_tag: u8,
    mut matches: impl FnMut(usize) -> bool,
) -> Option<usize> {
    let want = u64::from(want_tag).wrapping_mul(TAG_ONES);
    let mut w = 0usize;
    while w < n {
        let word = if w + 8 <= tags.len() {
            let mut buf = [0u8; 8];
            buf.copy_from_slice(&tags[w..w + 8]);
            u64::from_ne_bytes(buf)
        } else {
            let mut buf = [0u8; 8];
            let rem = tags.len().saturating_sub(w);
            buf[..rem].copy_from_slice(&tags[w..w + rem]);
            u64::from_ne_bytes(buf)
        };
        let diff = word ^ want;
        let mut hit = diff.wrapping_sub(TAG_ONES) & !diff & TAG_HIGHS;
        while hit != 0 {
            let bit = hit.trailing_zeros() as usize;
            let i = w + (bit / 8);
            if i < n && matches(i) {
                return Some(i);
            }
            hit &= hit - 1;
        }
        w += 8;
    }
    None
}
