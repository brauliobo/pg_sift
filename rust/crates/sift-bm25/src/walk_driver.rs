//! Safe live-bounds refresh, field-dl dead-sum/verification, and segment walk
//! verification drivers drained from `src/bm25/bridge/livebounds_fielddl.c` and
//! `src/bm25/bridge/walk.c` into `#![forbid(unsafe_code)]` Rust.

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;

use crate::walk_verify::{BoundHeap, CLive2BoundEntry, grp_block_bases, grp_block_mask, sum_masked_dl};
use crate::{SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_MAX_FIELDS, SIFT_PAGEMASK_WORDS};

#[inline]
fn row_any_words(row: &[u64; SIFT_OFFMASK_WORDS]) -> u64 {
    let mut has = 0u64;
    for &w in row {
        has |= w;
    }
    has
}

/// One dirty superblock and its 16-bit mask of dirty scoring blocks.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DirtySb {
    pub sb: u32,
    pub dirty_blks: u32,
}

/// Host callbacks for `refresh_bounds` (`src/bm25/bridge/livebounds_fielddl.c`).
pub trait LiveBoundsHost {
    fn docref_sb(&mut self, i: i64) -> Result<u32, SiftError>;
    fn read_dirty_chunk(&mut self, base: u64, dst: &mut [u8]) -> Result<(), SiftError>;
    fn sb_dirty_blocks(&mut self, i: i64) -> Result<u32, SiftError>;
    fn release_sr(&mut self);
    fn check_interrupts(&mut self) -> Result<(), SiftError>;

    fn peek_gid(&mut self, target_sb: u32) -> Result<u32, SiftError>;
    fn lookup_disk_bounds(
        &mut self,
        gid: u32,
        wpos: &mut u32,
        out: &mut [u8; SIFT_BLKS_PER_SB],
    ) -> Result<bool, SiftError>;
    fn seek_and_load_docs(&mut self, gid: u32) -> Result<bool, SiftError>;
    fn grp_data(&self) -> ([u64; SIFT_PAGEMASK_WORDS], usize, &[u8]);
    fn page_mask_live(&mut self, page: i32, mask: &mut [u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError>;
    fn group_all_tf1(&mut self) -> Result<bool, SiftError>;
    fn read_block_tf(&mut self, base: u32, cnt: u32) -> Result<(), SiftError>;
    fn load_block_dl(&mut self, b: i32, live_pages: u32, field: i32) -> Result<(), SiftError>;
    fn row_max_bound(
        &self,
        pg: usize,
        tm: &[u64; SIFT_OFFMASK_WORDS],
        tmc: &[u64; SIFT_OFFMASK_WORDS],
        all_tf1: bool,
        max_q: u8,
        cur_bound: u8,
        rank: &mut u32,
    ) -> u8;
}

/// Collects all dirty superblocks and their 16-bit dirty block masks (`sift_seg_refresh_bounds`).
pub fn collect_dirty_sbs<H: LiveBoundsHost>(
    host: &mut H,
    nsb_dm: i64,
    sb_lo: u32,
    total_dirty_bytes: u64,
) -> Result<Vec<DirtySb>, SiftError> {
    let mut dirty = Vec::new();
    let mut dirty_buf = [0u8; BLCKSZ];
    let mut dirty_page = u32::MAX;
    for i in 0..nsb_dm {
        let sb = host.docref_sb(i)?;
        let bit_idx = sb - sb_lo;
        let byte = bit_idx / 8;
        let base = (byte / (BLCKSZ as u32)) * (BLCKSZ as u32);
        if base != dirty_page {
            let len = (BLCKSZ as u64).min(total_dirty_bytes - u64::from(base)) as usize;
            host.read_dirty_chunk(u64::from(base), &mut dirty_buf[..len])?;
            dirty_page = base;
        }
        if (dirty_buf[(byte - base) as usize] & (1u8 << (bit_idx % 8))) == 0 {
            continue;
        }
        let dblks = host.sb_dirty_blocks(i)?;
        if dblks == 0 {
            continue;
        }
        dirty.push(DirtySb { sb, dirty_blks: dblks });
        host.release_sr();
        host.check_interrupts()?;
    }
    Ok(dirty)
}

fn tighten_block<H: LiveBoundsHost>(
    host: &mut H,
    field: i32,
    b: usize,
    cur_bound: u8,
    based: &mut bool,
    all_tf1: &mut bool,
    base: &mut [u32; SIFT_BLKS_PER_SB + 1],
) -> Result<u8, SiftError> {
    let mut tm = [[0u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
    {
        let (pages, w, off) = host.grp_data();
        if !grp_block_mask(&pages, off, w, b, &mut tm) {
            return Ok(0);
        }
    }
    let mut tmc = tm;
    let mut live_pages = 0u32;
    for (pg, row) in tmc.iter_mut().enumerate() {
        if row_any_words(row) != 0 && host.page_mask_live((b * SIFT_BLK_PAGES + pg) as i32, row)? {
            live_pages |= 1u32 << pg;
        }
    }
    if tm == tmc {
        return Ok(cur_bound);
    }
    if live_pages == 0 {
        return Ok(0);
    }
    if !*based {
        *all_tf1 = host.group_all_tf1()?;
        if !*all_tf1 {
            let (pages, w, off) = host.grp_data();
            grp_block_bases(&pages, off, w, base);
        }
        *based = true;
    }
    if !*all_tf1 {
        let cnt = base[b + 1] - base[b];
        host.read_block_tf(base[b], cnt)?;
    }
    host.load_block_dl(b as i32, live_pages, field)?;
    let mut max_q = 0u8;
    let mut rank = 0u32;
    for pg in 0..SIFT_BLK_PAGES {
        max_q = host.row_max_bound(pg, &tm[pg], &tmc[pg], *all_tf1, max_q, cur_bound, &mut rank);
        if max_q >= cur_bound {
            return Ok(cur_bound);
        }
    }
    Ok(max_q)
}

/// Processes one dictionary term across all `dirty` superblocks, pushing tightened
/// bound overrides onto `heap` (`bound_term_cb`).
pub fn tighten_term_bounds<H: LiveBoundsHost>(
    host: &mut H,
    dirty: &[DirtySb],
    post_off: u64,
    df: u32,
    field: i32,
    heap: &mut BoundHeap,
) -> Result<(), SiftError> {
    let mut i = 0usize;
    let mut wpos = 0u32;
    loop {
        if i >= dirty.len() {
            break;
        }
        let d = dirty[i];
        let pg = host.peek_gid(d.sb)?;
        if pg == u32::MAX {
            break;
        }
        if pg == d.sb {
            let mut disk = [0u8; SIFT_BLKS_PER_SB];
            if !host.lookup_disk_bounds(pg, &mut wpos, &mut disk)? {
                i += 1;
                continue;
            }
            let mut eff = disk;
            let mut based = false;
            let mut all_tf1 = false;
            let mut changed = false;
            let mut base = [0u32; SIFT_BLKS_PER_SB + 1];
            let mut drop = 0u32;
            if host.seek_and_load_docs(pg)? {
                for (b, slot) in eff.iter_mut().enumerate() {
                    if (d.dirty_blks & (1u32 << b)) == 0 || *slot == 0 {
                        continue;
                    }
                    let nb = tighten_block(host, field, b, *slot, &mut based, &mut all_tf1, &mut base)?;
                    if nb < *slot {
                        drop += u32::from(*slot - nb);
                        *slot = nb;
                        changed = true;
                    }
                }
            }
            if changed {
                let ent = CLive2BoundEntry { post_off, sb: pg, pad: 0, blk: eff };
                heap.push(ent, u64::from(df) * u64::from(drop));
            }
            i += 1;
        } else {
            i += 1;
            let rel = dirty[i..].partition_point(|e| e.sb < pg);
            i += rel;
        }
    }
    Ok(())
}

/// Borrows only the indexed slots of each requested page, excluding alignment padding.
pub fn field_dl_block<'a, const PAGES: usize>(
    values: &'a [u16],
    offsets: &[u32],
    lengths: &[u16],
    present: &[u64],
    block: usize,
    want: u32,
) -> [Option<&'a [u16]>; PAGES] {
    core::array::from_fn(|pg| {
        let page = block * PAGES + pg;
        if want & (1 << pg) == 0 || present[page / 64] & (1 << (page % 64)) == 0 {
            return None;
        }
        let start = offsets[page] as usize;
        Some(&values[start..start + usize::from(lengths[page])])
    })
}

/// Host callbacks for `dead_field_sums` and `sift_seg_verify_fields`.
pub trait FieldDlHost<const PAGES: usize> {
    const SUPERBLOCK_PAGES: usize;
    fn docs_next(&mut self, sb: u32) -> Result<Option<(u32, bool)>, SiftError>;
    fn page_present(&mut self, p: i32, out: &mut [u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError>;
    fn page_live(&mut self, p: i32, out: &mut [u64; SIFT_OFFMASK_WORDS]) -> Result<(), SiftError>;
    fn field_block(&mut self, block: usize, want: u32, field: usize) -> Result<[Option<&[u16]>; PAGES], SiftError>;
    fn doc_rank(&mut self, p: i32, off: i32) -> Result<u64, SiftError>;
    fn doc_fields(&mut self, p: i32, off: i32, out: &mut [u16]) -> Result<(), SiftError>;
}

/// Computes dead field length sums across dirty chunks (`dead_field_sums`).
pub fn compute_dead_field_sums<const PAGES: usize, H: FieldDlHost<PAGES>>(
    host: &mut H,
    nf: usize,
    sb_lo: u32,
    sb_hi: u32,
    dead: &mut [u64],
) -> Result<(), SiftError> {
    dead[..nf].fill(0);
    let mut sb = sb_lo;
    while sb <= sb_hi {
        let Some((cur_sb, is_dirty)) = host.docs_next(sb)? else {
            break;
        };
        sb = cur_sb.saturating_add(1);
        if !is_dirty {
            continue;
        }
        for b in 0..H::SUPERBLOCK_PAGES / PAGES {
            let mut masks = [[0u64; SIFT_OFFMASK_WORDS]; PAGES];
            let mut want = 0u32;
            for (pg, mrow) in masks.iter_mut().enumerate() {
                let p = (b * PAGES + pg) as i32;
                if !host.page_present(p, mrow)? {
                    continue;
                }
                let mut live = [0u64; SIFT_OFFMASK_WORDS];
                host.page_live(p, &mut live)?;
                for wd in 0..SIFT_OFFMASK_WORDS {
                    mrow[wd] &= !live[wd];
                    if mrow[wd] != 0 {
                        want |= 1u32 << pg;
                    }
                }
            }
            if want == 0 {
                continue;
            }
            for (f, dead_slot) in dead.iter_mut().enumerate().take(nf) {
                let rows = host.field_block(b, want, f)?;
                for (mrow, row) in masks.iter().zip(rows) {
                    if let Some(drow) = row {
                        *dead_slot += sum_masked_dl(mrow, drow);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Verifies stored field lengths against legacy-recomputed `want` table (`sift_seg_verify_fields`).
pub fn verify_segment_fields<const PAGES: usize, H: FieldDlHost<PAGES>>(
    host: &mut H,
    nf: usize,
    sb_lo: u32,
    sb_hi: u32,
    want: &[u16],
    stored: &[u64],
    stored_nz: &[u64],
) -> Result<(), SiftError> {
    let mut sum = [0u64; SIFT_MAX_FIELDS];
    let mut nz = [0u64; SIFT_MAX_FIELDS];
    let mut got = [0u16; SIFT_MAX_FIELDS];
    let mut sb = sb_lo;
    while sb <= sb_hi {
        let Some((cur_sb, _)) = host.docs_next(sb)? else {
            break;
        };
        for p in 0..H::SUPERBLOCK_PAGES as i32 {
            let mut present = [0u64; SIFT_OFFMASK_WORDS];
            if !host.page_present(p, &mut present)? {
                continue;
            }
            for (wd, &pw) in present.iter().enumerate() {
                let mut m = pw;
                while m != 0 {
                    let o = (wd * 64 + m.trailing_zeros() as usize) as i32;
                    let rank = host.doc_rank(p, o)? as usize;
                    host.doc_fields(p, o, &mut got[..nf])?;
                    for f in 0..nf {
                        let exp = want[rank * nf + f];
                        if got[f] != exp {
                            let blk = cur_sb * (H::SUPERBLOCK_PAGES as u32) + (p as u32);
                            return Err(SiftError::corrupt_index(format!(
                                "Doc ({blk},{}) has length {} in field {}, the tf of its words there add up to {exp}.",
                                o + 1,
                                got[f],
                                f + 1
                            )));
                        }
                        sum[f] += u64::from(got[f]);
                        if got[f] > 0 {
                            nz[f] += 1;
                        }
                    }
                    m &= m - 1;
                }
            }
        }
        sb = cur_sb.saturating_add(1);
    }
    for f in 0..nf {
        if sum[f] != stored[f] || nz[f] != stored_nz[f] {
            return Err(SiftError::corrupt_index(format!(
                "Field {} has length {} over {} docs, its trailer {} over {}.",
                f + 1,
                sum[f],
                nz[f],
                stored[f],
                stored_nz[f]
            )));
        }
    }
    Ok(())
}
