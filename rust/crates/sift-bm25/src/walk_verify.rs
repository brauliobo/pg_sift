#![forbid(unsafe_code)]

//! Safe segment walk, liveness verification, live-bound candidate heap, and
//! field-length verification.

use crate::dict::{
    SIFT_TERM_ALL_TF1, SIFT_TERM_BMW128, SIFT_TERM_INLINE, SIFT_TERM_POS, SIFT_TERM_POS64,
    SIFT_TERM_SPARSE,
};
use crate::varint::align4;
use core::cmp::Ordering;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::varint::varint_len;

use crate::bitmap::{tid_blk, tid_gid};
use crate::{SIFT_BLK_PAGES, SIFT_BLK_SHIFT, SIFT_BLKS_PER_SB, SIFT_SB_PAGES};

const SIFT_DF_CLASSES: usize = 9;
pub(crate) const SIFT_POS_EVERY: u64 = 32;
const SIFT_BMW128_SIZE: u64 = 128;

const SIFT_DF_CLASS_LO: [u32; SIFT_DF_CLASSES] = [1, 2, 3, 16, 128, 1024, 8192, 65536, 524288];

/// C-ABI mirror of `SiftLive2BoundEntry` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CLive2BoundEntry {
    pub post_off: u64,
    pub sb: u32,
    pub pad: u32,
    pub blk: [u8; SIFT_BLKS_PER_SB],
}

/// C-ABI mirror of `SiftPartStats` in `src/bm25/segment/segment.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CPartStats {
    pub docmap_dl: u64,
    pub docmap_presence: u64,
    pub docmap_attr: u64,
    pub docmap_dir: u64,
    pub list_codec: u64,
    pub grouped_dir: u64,
    pub grouped_payload: u64,
    pub gscore: u64,
    pub blkbound: u64,
    pub tf_l1: u64,
    pub tf_nib: u64,
    pub tf_esc: u64,
    pub align_pad: u64,
    pub pos_ckpt: u64,
    pub pos_records: u64,
    pub dict_terms: u64,
    pub dict_entries: u64,
    pub dict_inline_keys: u64,
    pub dict_inline_pos: u64,
    pub dict_blocks: u64,
    pub dictidx: u64,
    pub inline_terms: u64,
    pub blob_terms: u64,
}

/// C-ABI mirror of `SiftDfClassStats` in `src/bm25/segment/segment.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CDfClassStats {
    pub terms: u64,
    pub postings: u64,
    pub inline_terms: u64,
    pub list_terms: u64,
    pub grouped_terms: u64,
    pub codec_bytes: u64,
    pub sidecar_bytes: u64,
}

#[derive(Copy, Clone, Debug)]
struct BoundCand {
    ent: CLive2BoundEntry,
    score: u64,
}

#[inline]
fn bound_entry_ord(a: &CLive2BoundEntry, b: &CLive2BoundEntry) -> Ordering {
    a.post_off.cmp(&b.post_off).then_with(|| a.sb.cmp(&b.sb))
}

#[inline]
fn cand_score_ord(a: &BoundCand, b: &BoundCand) -> Ordering {
    b.score
        .cmp(&a.score)
        .then_with(|| bound_entry_ord(&a.ent, &b.ent))
}

/// Top-K bound override candidate collector (`sift_seg_refresh_bounds`).
#[derive(Debug)]
pub struct BoundHeap {
    max_cand: usize,
    heap: Vec<BoundCand>,
}

impl BoundHeap {
    #[must_use]
    pub fn new(max_cand: usize) -> Self {
        Self {
            max_cand,
            heap: Vec::new(),
        }
    }

    pub fn push(&mut self, ent: CLive2BoundEntry, score: u64) {
        let c = BoundCand { ent, score };
        if self.max_cand == 0 {
            return;
        }
        if self.heap.len() < self.max_cand {
            self.heap.push(c);
            let mut pos = self.heap.len() - 1;
            while pos > 0 {
                let parent = (pos - 1) >> 1;
                if cand_score_ord(&c, &self.heap[parent]) != Ordering::Greater {
                    break;
                }
                self.heap[pos] = self.heap[parent];
                pos = parent;
            }
            self.heap[pos] = c;
            return;
        }
        if cand_score_ord(&self.heap[0], &c) != Ordering::Greater {
            return;
        }
        let mut pos = 0usize;
        let n = self.heap.len();
        while pos * 2 + 1 < n {
            let left = pos * 2 + 1;
            let mut worst = pos;
            if cand_score_ord(&self.heap[left], &c) == Ordering::Greater {
                worst = left;
            }
            if left + 1 < n {
                let cur_worst = if worst == pos { &c } else { &self.heap[worst] };
                if cand_score_ord(&self.heap[left + 1], cur_worst) == Ordering::Greater {
                    worst = left + 1;
                }
            }
            if worst == pos {
                break;
            }
            self.heap[pos] = self.heap[worst];
            pos = worst;
        }
        self.heap[pos] = c;
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.heap.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    pub fn drain_sorted(&self) -> Vec<CLive2BoundEntry> {
        let mut entries: Vec<CLive2BoundEntry> = self.heap.iter().map(|c| c.ent).collect();
        sift_host::sort::sort_by(&mut entries[..], &mut |a, b| bound_entry_ord(a, b));
        entries
    }
}

/// Extracts the 16-page offset masks for scoring block `b` from a group's `(pages, off, w)`.
pub fn grp_block_mask(
    pages: &[u64; 4],
    off_bytes: &[u8],
    w: usize,
    b: usize,
    tm: &mut [[u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
) -> bool {
    let wd = (b * SIFT_BLK_PAGES) / 64;
    let sh = (b * SIFT_BLK_PAGES) % 64;
    let bmask = (1u64 << SIFT_BLK_PAGES) - 1;
    let mut pm = ((pages[wd] >> sh) & bmask) as u32;
    if pm == 0 {
        return false;
    }
    let mut idx = 0usize;
    for &pw in &pages[..wd] {
        idx += pw.count_ones() as usize;
    }
    idx += (pages[wd] & ((1u64 << sh) - 1)).count_ones() as usize;
    *tm = [[0u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
    while pm != 0 {
        let pg = pm.trailing_zeros() as usize;
        let row = &off_bytes[idx * w..(idx + 1) * w];
        let mut padded = [0u8; SIFT_OFFMASK_WORDS * 8];
        padded[..w].copy_from_slice(row);
        for k in 0..SIFT_OFFMASK_WORDS {
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&padded[k * 8..(k + 1) * 8]);
            tm[pg][k] = u64::from_le_bytes(raw);
        }
        pm &= pm - 1;
        idx += 1;
    }
    true
}

/// Computes cumulative posting rank bases for each of the 16 scoring blocks in a group.
pub(crate) fn grp_block_bases(
    pages: &[u64; 4],
    off_bytes: &[u8],
    w: usize,
    base: &mut [u32; SIFT_BLKS_PER_SB + 1],
) {
    let mut byte_off = 0usize;
    let mut n = 0u32;
    let bmask = (1u64 << SIFT_BLK_PAGES) - 1;
    for (b, slot) in base.iter_mut().enumerate().take(SIFT_BLKS_PER_SB) {
        let wd = (b * SIFT_BLK_PAGES) / 64;
        let sh = (b * SIFT_BLK_PAGES) % 64;
        let len = (((pages[wd] >> sh) & bmask).count_ones() as usize) * w;
        *slot = n;
        let mut pop = 0u32;
        for &byte in &off_bytes[byte_off..byte_off + len] {
            pop += byte.count_ones();
        }
        n += pop;
        byte_off += len;
    }
    base[SIFT_BLKS_PER_SB] = n;
}

/// Computes document rank within a superblock.
#[must_use]
pub fn doc_rank(
    rank_base: u64,
    before_page: u32,
    om: &[u64; SIFT_OFFMASK_WORDS],
    off: usize,
) -> u64 {
    let mut rank = rank_base + u64::from(before_page);
    let w = off / 64;
    for &word in &om[..w] {
        rank += u64::from(word.count_ones());
    }
    rank + u64::from((om[w] & ((1u64 << (off % 64)) - 1)).count_ones())
}

/// Sums `row[bit]` for every set bit in the 512-bit `mask`.
#[must_use]
pub(crate) fn sum_masked_dl(mask: &[u64; SIFT_OFFMASK_WORDS], row: &[u16]) -> u64 {
    let mut sum = 0u64;
    for (wd, &word) in mask.iter().enumerate() {
        let mut m = word;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            sum += u64::from(row[wd * 64 + bit]);
            m &= m - 1;
        }
    }
    sum
}

/// Returns the DF bucket index (`0..9`) for `df`.
#[must_use]
pub fn df_class(df: u32) -> i32 {
    let mut c = SIFT_DF_CLASSES - 1;
    while c > 0 && df < SIFT_DF_CLASS_LO[c] {
        c -= 1;
    }
    c as i32
}

#[inline]
const fn pack_key(k: u64) -> u64 {
    ((k >> 16) << 9) | ((k & 0xffff) - 1)
}

#[derive(Debug)]
pub struct WalkAccountTermArgs<'a0> {
    pub ps: &'a0 mut CPartStats,
    pub packed: bool,
    pub fmt64: bool,
    pub shared: usize,
    pub len: usize,
    pub flags: u8,
    pub df: u32,
    pub nnib: u32,
    pub post_len: u64,
    pub codec_len: u64,
    pub pos_len: u64,
    pub inline_k0: u64,
    pub inline_k1: u64,
    pub ng: u32,
    pub nrows: u32,
    pub fmt11_bytes: u64,
}
/// Accounts one term's storage bytes into `CPartStats` and optionally `CDfClassStats`.
pub fn walk_account_term(
    WalkAccountTermArgs {
        ps,
        packed,
        fmt64,
        shared,
        len,
        flags,
        df,
        nnib,
        post_len,
        codec_len,
        pos_len,
        inline_k0,
        inline_k1,
        ng,
        nrows,
        fmt11_bytes,
    }: WalkAccountTermArgs<'_>,
) {
    let df64 = u64::from(df);
    let pos = (flags & SIFT_TERM_POS) != 0;
    let tf1 = (flags & SIFT_TERM_ALL_TF1) != 0;
    let sh = shared as u64;
    let ln = len as u64;

    if packed {
        ps.dict_terms += 1 + u64::from(sh >= 15) + u64::from(ln - sh >= 15) + (ln - sh);
        ps.dict_entries += 2 + if df64 >= 15 {
            varint_len(df64 - 15) as u64
        } else {
            0
        };
    } else {
        ps.dict_terms += 2 + (ln - sh);
        ps.dict_entries += (varint_len(df64) as u64) + 2;
    }

    if (flags & SIFT_TERM_INLINE) != 0 {
        ps.inline_terms += 1;
        let first_len = if packed {
            varint_len(pack_key(inline_k0))
        } else {
            varint_len(inline_k0)
        } as u64;
        let second_len = if df64 > 1 {
            if packed {
                varint_len(pack_key(inline_k1) - pack_key(inline_k0)) as u64
            } else {
                varint_len(inline_k1 - inline_k0) as u64
            }
        } else {
            0
        };
        ps.dict_inline_keys += first_len + second_len + if tf1 { 0 } else { df64 };
        if pos {
            ps.dict_inline_pos += (varint_len(pos_len) as u64) + pos_len;
        }
        return;
    }

    let mut side = post_len - codec_len - if pos { pos_len } else { 0 };
    ps.blob_terms += 1;
    ps.dict_entries += (varint_len(post_len) as u64)
        + (varint_len(post_len - codec_len) as u64)
        + if tf1 {
            0
        } else {
            varint_len(u64::from(nnib)) as u64
        }
        + if pos { varint_len(pos_len) as u64 } else { 0 };

    if (flags & SIFT_TERM_SPARSE) != 0 {
        ps.list_codec += codec_len;
    } else {
        let gdir = if fmt64 {
            24 + 16 * u64::from(ng)
        } else {
            12 + 4 * (3 * u64::from(ng) + 2)
        };
        ps.grouped_dir += gdir;
        ps.grouped_payload += codec_len - gdir;
    }

    if side > 0 {
        let bmw_bytes = if (flags & SIFT_TERM_BMW128) != 0 {
            df64.div_ceil(SIFT_BMW128_SIZE) * 4
        } else {
            0
        };
        let pad = align4(codec_len) - codec_len;
        ps.align_pad += pad;
        side -= pad;
        let gs_bytes = u64::from(ng) * 12;
        let blk_bytes = u64::from(nrows) * (SIFT_BLKS_PER_SB as u64) + bmw_bytes + fmt11_bytes;
        ps.gscore += gs_bytes;
        ps.blkbound += blk_bytes;
        side -= gs_bytes + blk_bytes;
        if !tf1 {
            let l1 = df64.div_ceil(8);
            let nib = u64::from(nnib).div_ceil(2);
            ps.tf_l1 += l1;
            ps.tf_nib += nib;
            ps.tf_esc += side - l1 - nib;
        }
    }

    if pos {
        let ckpt_sz: u64 = if (flags & SIFT_TERM_POS64) != 0 { 8 } else { 4 };
        let ck = df64.div_ceil(SIFT_POS_EVERY) * ckpt_sz;
        ps.pos_ckpt += ck;
        ps.pos_records += pos_len - ck;
    }
}

/// Updates one `CDfClassStats` bucket after walking a term.
pub fn account_df_class(
    cls: &mut CDfClassStats,
    n: u32,
    flags: u8,
    codec_len: u64,
    post_len: u64,
    pos_len: u64,
) {
    cls.terms += 1;
    cls.postings += u64::from(n);
    if (flags & SIFT_TERM_INLINE) != 0 {
        cls.inline_terms += 1;
    } else {
        cls.list_terms += u64::from((flags & SIFT_TERM_SPARSE) != 0);
        cls.grouped_terms += u64::from((flags & SIFT_TERM_SPARSE) == 0);
        cls.codec_bytes += codec_len;
        cls.sidecar_bytes += post_len
            - codec_len
            - if (flags & SIFT_TERM_POS) != 0 {
                pos_len
            } else {
                0
            };
    }
}

/// Validates sortedness and SB bounds of `entries`; returns `-1` if valid,
/// else `(index, reason)` with `reason`: `1` = sb out of range, `2` = out of order.
#[must_use]
pub fn verify_live2_bounds(entries: &[CLive2BoundEntry], sb_lo: u32, sb_hi: u32) -> (i64, i32) {
    for (i, e) in entries.iter().enumerate() {
        if e.sb < sb_lo || e.sb > sb_hi {
            return (i as i64, 1);
        }
        if i > 0 {
            let prev = &entries[i - 1];
            if e.post_off < prev.post_off || (e.post_off == prev.post_off && e.sb <= prev.sb) {
                return (i as i64, 2);
            }
        }
    }
    (-1, 0)
}

/// Verifies one docmap page's DL row against its offset mask (`walk_docs`).
/// Returns `Ok(())` updating `(ndocs, sum)`, or `Err((bad_off, bad_dl))` if an absent slot has non-zero dl.
pub fn walk_check_dl_row(
    om: &[u64; SIFT_OFFMASK_WORDS],
    row: &[u16],
    verify: bool,
    ndocs: &mut u64,
    sum: &mut u64,
) -> Result<(), (usize, u16)> {
    for (o, &v) in row.iter().enumerate() {
        if ((om[o / 64] >> (o % 64)) & 1) == 0 {
            if verify && v != 0 {
                return Err((o, v));
            }
            continue;
        }
        *ndocs += 1;
        *sum += u64::from(v);
    }
    Ok(())
}

/// Verifies one page of `verify_live2`: checks `live` subset of `om` and sums dead docs/dl.
/// Returns `Ok(())` updating `(sbdead, dead_dl)`, or `Err(bad_wd)`.
pub fn verify_live2_page(
    om: &[u64; SIFT_OFFMASK_WORDS],
    live_bytes: &[u8],
    dl: &[u16],
    sbdead: &mut u64,
    dead_dl: &mut u64,
) -> Result<(), usize> {
    let live_words = live_bytes.len() / 8;
    for (wd, &omw) in om.iter().enumerate() {
        let lv = if wd < live_words {
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&live_bytes[wd * 8..(wd + 1) * 8]);
            u64::from_le_bytes(raw)
        } else {
            0u64
        };
        if (lv & !omw) != 0 || (wd >= live_words && omw != 0) {
            return Err(wd);
        }
        let mut m = omw & !lv;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            *dead_dl += u64::from(dl[wd * 64 + bit]);
            *sbdead += 1;
            m &= m - 1;
        }
    }
    Ok(())
}

/// Computes the 16-bit dirty-block bitmask for one superblock (`sb_dirty_blocks`).
#[must_use]
pub fn sb_dirty_blocks(
    has_row: &[bool; SIFT_SB_PAGES],
    maskidx: &[u8; SIFT_SB_PAGES],
    om_all: &[u64],
    rows_off: &[u8],
    rows_w: usize,
) -> u32 {
    let mut dirty_blks = 0u32;
    let live_words = rows_w / 8;
    let mut k = 0usize;
    for p in 0..SIFT_SB_PAGES {
        if !has_row[p] {
            continue;
        }
        let om = &om_all[usize::from(maskidx[p]) * SIFT_OFFMASK_WORDS..];
        let live_row = &rows_off[k * rows_w..(k + 1) * rows_w];
        for (wd, &omw) in om.iter().take(SIFT_OFFMASK_WORDS).enumerate() {
            let lv = if wd < live_words {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(&live_row[wd * 8..(wd + 1) * 8]);
                u64::from_le_bytes(raw)
            } else {
                0u64
            };
            if (omw & !lv) != 0 {
                dirty_blks |= 1u32 << (p >> SIFT_BLK_SHIFT);
                break;
            }
        }
        k += 1;
    }
    dirty_blks
}

/// Checks dictionary term ordering and computes shared prefix length (`walk_term`).
/// Returns `None` if `term <= prev`, else `Some(shared)`.
#[must_use]
pub fn walk_term_prefix(
    prev: Option<&[u8]>,
    term: &[u8],
    verify: bool,
    block_start: bool,
) -> Option<usize> {
    if let Some(p) = prev {
        if verify && p >= term {
            return None;
        }
        if !block_start {
            let lim = p.len().min(term.len());
            let mut sh = 0usize;
            while sh < lim && p[sh] == term[sh] {
                sh += 1;
            }
            return Some(sh);
        }
    }
    Some(0)
}

/// Validates a group's decoded `tids[..k]` lie in `gid` and are strictly ascending after `prev`
/// (`n_before > 0`). Returns `Ok(())` or `Err((index, reason))` (`1` = wrong SB, `2` = out of order).
pub fn walk_check_tids(
    tids: &[u64],
    gid: u32,
    n_before: u32,
    prev: u64,
) -> Result<(), (usize, i32)> {
    for (j, &key) in tids.iter().enumerate() {
        if tid_gid(key) != gid {
            return Err((j, 1));
        }
        let before = if j > 0 { tids[j - 1] } else { prev };
        if (n_before > 0 || j > 0) && key <= before {
            return Err((j, 2));
        }
    }
    Ok(())
}

/// Returns the block index (`0..15`) within a superblock for `key`.
#[inline]
#[must_use]
pub(crate) const fn key_sb_blk(key: u64) -> usize {
    ((tid_blk(key) & ((SIFT_SB_PAGES as u32) - 1)) >> SIFT_BLK_SHIFT) as usize
}

#[derive(Debug)]
pub struct VerifyLiveLegacyArgs<'a0, 'a1> {
    pub nsb: u32,
    pub live_npages: u32,
    pub ndocs: u64,
    pub lh_nsb: u32,
    pub lh_ndead: u32,
    pub dirty_bytes: &'a0 [u8],
    pub live_bytes: &'a1 [u8],
    pub dirty_flag: bool,
}
/// Validates legacy liveness bytes (`verify_live` in `src/bm25/bridge/walk.c`).
/// Returns `Ok(())`, or `Err((code, live_count))`:
/// `1` = header nsb/npages mismatch, `2` = trailing live bits set past `ndocs`,
/// `3` = live + ndead != ndocs or dirty flag inconsistency.
pub fn verify_live_legacy(
    VerifyLiveLegacyArgs {
        nsb,
        live_npages,
        ndocs,
        lh_nsb,
        lh_ndead,
        dirty_bytes,
        live_bytes,
        dirty_flag,
    }: VerifyLiveLegacyArgs<'_, '_>,
) -> Result<(), (i32, u64)> {
    let start = ((8 + u64::from(nsb.div_ceil(8))) + 7) & !7;
    let payload = sift_abi::format::SIFT_PAGE_PAYLOAD as u64;
    let need_pages = (start + ndocs.div_ceil(8)).div_ceil(payload);
    if lh_nsb != nsb || need_pages != u64::from(live_npages) {
        return Err((1, 0));
    }
    let dirty = dirty_bytes.iter().any(|&b| b != 0);
    let mut live = 0u64;
    for (idx, &v) in live_bytes.iter().enumerate() {
        let r = (idx as u64) * 8;
        if ndocs - r < 8 && (v >> (ndocs - r)) != 0 {
            return Err((2, live));
        }
        live += u64::from(v.count_ones());
    }
    if live + u64::from(lh_ndead) != ndocs || (!dirty_flag && (dirty || lh_ndead != 0)) {
        return Err((3, live));
    }
    Ok(())
}

/// Validates a posting position record's decoded `(cnt, last)` against `(tf, dl, ckpt, stops)`
/// (`check_record` in `src/bm25/bridge/walk.c`).
#[inline]
#[must_use]
pub const fn verify_pos_record_meta(
    ckpt: bool,
    tf: u8,
    dl: u16,
    cnt: u32,
    last: u32,
    stops: bool,
) -> bool {
    let tf_ok = if tf < crate::SIFT_MAX_TF {
        cnt == tf as u32
    } else {
        cnt >= crate::SIFT_MAX_TF as u32
    };
    let dl_ok = dl == crate::SIFT_MAX_DL || last < dl as u32 || stops;
    ckpt && tf_ok && dl_ok
}

#[derive(Debug)]
pub struct VerifyGroupBoundsArgs<'a0, 'a1, 'a2, 'a3> {
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub tids: &'a0 [u64],
    pub tfs: &'a1 [u8],
    pub dls: &'a2 [u16],
    pub max_bound: u8,
    pub grp_bound: u8,
    pub blk_bound: &'a3 [u8; SIFT_BLKS_PER_SB],
}
/// Verifies every posting in a non-field group satisfies `tf > 0` and `ub <= {max, grp, blk}`
/// (`walk_term` inner loop in `src/bm25/bridge/walk.c`).
/// Returns `Ok(())` or `Err((bad_idx, bad_ub))`.
pub fn verify_group_bounds(
    VerifyGroupBoundsArgs {
        k1,
        b,
        avgdl,
        tids,
        tfs,
        dls,
        max_bound,
        grp_bound,
        blk_bound,
    }: VerifyGroupBoundsArgs<'_, '_, '_, '_>,
) -> Result<(), (usize, u8)> {
    for j in 0..tids.len() {
        let tf = tfs[j];
        let ub = crate::posting::bound_u8(k1, b, avgdl, u32::from(tf), u32::from(dls[j]));
        let blk = key_sb_blk(tids[j]);
        if tf == 0 || ub > max_bound || ub > grp_bound || ub > blk_bound[blk] {
            return Err((j, ub));
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct WalkFinalizePartsArgs<'a0> {
    pub ps: &'a0 mut CPartStats,
    pub docmap_off: u64,
    pub docmap_len: u64,
    pub dm_dir_off: u64,
    pub dm_recs_end: u64,
    pub dict_len: u64,
    pub dictidx_len: u64,
    pub dictroot_n: u64,
    pub fst_bytes: u64,
}
/// Finalizes docmap/dict breakdown fields on `CPartStats` (`sift_seg_walk`).
pub fn walk_finalize_parts(
    WalkFinalizePartsArgs {
        ps,
        docmap_off,
        docmap_len,
        dm_dir_off,
        dm_recs_end,
        dict_len,
        dictidx_len,
        dictroot_n,
        fst_bytes,
    }: WalkFinalizePartsArgs<'_>,
) {
    ps.docmap_attr = dm_dir_off.saturating_sub(dm_recs_end);
    ps.docmap_dir = (docmap_off + docmap_len).saturating_sub(dm_dir_off);
    ps.dictidx = dictidx_len + dictroot_n * 8 + fst_bytes;
    ps.dict_blocks = dict_len
        .saturating_sub(ps.dict_terms)
        .saturating_sub(ps.dict_entries)
        .saturating_sub(ps.dict_inline_keys)
        .saturating_sub(ps.dict_inline_pos);
}
