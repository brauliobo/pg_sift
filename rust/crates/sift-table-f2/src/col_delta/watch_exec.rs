//! Safe `#![forbid(unsafe_code)]` incremental watch reader (`sift_col_delta_watch_read`),
//! reverse chain walker (`sift_col_delta_walk_reverse`), and cell-digest / record-cut
//! math drained from `src/table/f2/col_delta/pg_bridge.c`.

use crate::col_delta::dir_cov::COL_DELTA_PAGE_HDR_SIZE;
use core::ffi::CStr;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET, SiftError};

use crate::col_delta::chain::SIFT_CDLA_INDEXED_DIR;
use crate::col_delta::dir_cov::{DIR_ENTRY_SIZE, DIR_HDR_SIZE, DirHdr, PAGE_DATA_OFF};
use crate::col_delta::{
    WatchEntryAction, WatchEntryMeta, WatchFields, WatchHeadSeenRaw, walk_reverse_check_data_blk,
    watch_decide_entry, watch_matches_fields, watch_same_page_bytes,
};

const OPAQUE_GEN_OFF: usize = SIFT_PAGE_SPECIAL_OFFSET as usize + 8;

/// Exact cell digest term matching `sift_col_delta_cell_digest` (`core/f2/col_delta/col_delta.h`).
#[inline]
pub const fn cd_cell_digest(granule: u32, row: u16, attnum: i16, flags: u8, val: i64) -> u64 {
    let key = ((granule as u64) << 32) | ((row as u64) << 16) | ((attnum as u16) as u64);
    let mix = (((flags as u64) << 56) ^ (val as u64)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut x = key ^ mix;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Durable monotonic delta-set identity matching `sift_col_delta_record_cut`.
#[inline]
pub fn cd_record_cut(page: &[u8], rec_end_offset_from_page_start: usize) -> u64 {
    if page.len() < SIFT_RS_BLCKSZ {
        return 0;
    }
    let pgen = u64_at(page, OPAQUE_GEN_OFF);
    if pgen == 0 {
        return 0;
    }
    let first = (SIFT_PAGE_DATA_OFFSET as usize) + COL_DELTA_PAGE_HDR_SIZE;
    let pos = ((rec_end_offset_from_page_start.saturating_sub(first)) >> 3) as u16;
    (pgen << 16) | u64::from(pos)
}

/// Anchor fields needed by watch & reverse-walk state machines.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WalkAnchor {
    pub magic: u32,
    pub version: u16,
    pub npages: u16,
    pub delta_head_blkno: u32,
    pub flags: u16,
    pub pad: u16,
}

impl WalkAnchor {
    #[inline]
    pub const fn has_chain(self) -> bool {
        self.delta_head_blkno != INVALID_BLOCK_NUMBER
    }

    #[inline]
    pub const fn is_indexed(self) -> bool {
        (self.flags & SIFT_CDLA_INDEXED_DIR) != 0
    }

    #[inline]
    pub const fn is_sane(self) -> bool {
        const MAGIC: u32 = 0x4344_4C41;
        const VER: u16 = 1;
        const KNOWN: u16 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4);
        self.magic == MAGIC
            && self.version == VER
            && self.pad == 0
            && (self.flags & !KNOWN) == 0
            && if self.has_chain() {
                self.npages >= 1
            } else {
                self.npages == 0
            }
    }
}

/// Minimal directory entry fields needed during `run_watch_read`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WatchDirEntry {
    pub blkno: u32,
    pub part_gen: u64,
    pub attnum_bloom: u64,
    pub wanted: bool,
}

/// Watch state snapshot passed into [`run_watch_read`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WatchSnapshot {
    pub manifest_blk: u32,
    pub manifest_gen: u64,
    pub tail_blk: u32,
    pub delta_head_blkno: u32,
    pub npages: i32,
    pub blk: u32,
    pub head: WatchHeadSeenRaw,
}

/// Host I/O hooks for [`run_watch_read`].
pub trait WatchReadHost {
    fn read_and_check_page(&mut self, blk: u32) -> Result<bool, SiftError>;
    fn check_link(&self, depth: i32, prev_blk: u32) -> bool;
    fn current_page(&self) -> &[u8];
    fn visit_current(&mut self, blk: u32, from_used: u32) -> Result<bool, SiftError>;
    fn entry_of_current_page(&self, blk: u32) -> WatchDirEntry;
    fn read_indexed_entries(&mut self, start: i32)
    -> Result<Option<Vec<WatchDirEntry>>, SiftError>;
}

/// Outcome of [`run_watch_read`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WatchReadOutcome {
    pub ok: bool,
    pub last_blk: u32,
    pub skipped_bloom: u64,
}

/// Executes the full incremental watch read state machine (`sift_col_delta_watch_read`).
pub fn run_watch_read<H: WatchReadHost>(
    host: &mut H,
    manifest_blk: u32,
    manifest_gen: u64,
    tail_blk: u32,
    anchor: WalkAnchor,
    watch: &WatchSnapshot,
    prune_present: bool,
    prune_part_gen: u64,
    cached_entries: Option<&[WatchDirEntry]>,
) -> Result<WatchReadOutcome, SiftError> {
    if !anchor.is_sane()
        || !anchor.has_chain()
        || i32::from(anchor.npages) < watch.npages
        || (watch.npages > 0 && watch.tail_blk != tail_blk)
    {
        return Ok(WatchReadOutcome::default());
    }

    let mut out = WatchReadOutcome {
        ok: true,
        last_blk: 0,
        skipped_bloom: 0,
    };

    if watch_matches_fields(
        WatchFields {
            npages: watch.npages,
            manifest_blk: watch.manifest_blk,
            manifest_gen: watch.manifest_gen,
            tail_blk: watch.tail_blk,
            delta_head_blkno: watch.delta_head_blkno,
        },
        WatchFields {
            npages: i32::from(anchor.npages),
            manifest_blk,
            manifest_gen,
            tail_blk,
            delta_head_blkno: anchor.delta_head_blkno,
        },
    ) {
        out.ok = read_head_step(host, watch, &mut out.last_blk)?;
        return Ok(out);
    }

    let start = (watch.npages - 1).max(0);
    let npages = i32::from(anchor.npages);
    let mut prev = INVALID_BLOCK_NUMBER;

    if anchor.is_indexed() {
        let owned: Vec<WatchDirEntry>;
        let entries: &[WatchDirEntry] = if let Some(ce) = cached_entries {
            &ce[start as usize..npages as usize]
        } else {
            let Some(loaded) = host.read_indexed_entries(start)? else {
                out.ok = false;
                return Ok(out);
            };
            owned = loaded;
            &owned
        };
        walk_entries_slice(
            host,
            start,
            watch,
            npages,
            entries,
            prune_present,
            prune_part_gen,
            &mut prev,
            &mut out,
        )?;
    } else {
        let count = (npages - start) as usize;
        let mut flat = vec![WatchDirEntry::default(); count];
        let mut blk = anchor.delta_head_blkno;
        for rev in (0..count).rev() {
            if !host.read_and_check_page(blk)? {
                out.ok = false;
                break;
            }
            flat[rev] = host.entry_of_current_page(blk);
            let page = host.current_page();
            blk = if page.len() >= PAGE_DATA_OFF + 16 {
                u32_at(page, PAGE_DATA_OFF + 12)
            } else {
                INVALID_BLOCK_NUMBER
            };
        }
        if out.ok {
            walk_entries_slice(
                host,
                start,
                watch,
                npages,
                &flat,
                prune_present,
                prune_part_gen,
                &mut prev,
                &mut out,
            )?;
        }
    }

    Ok(out)
}

fn walk_entries_slice<H: WatchReadHost>(
    host: &mut H,
    start: i32,
    watch: &WatchSnapshot,
    npages: i32,
    entries: &[WatchDirEntry],
    prune_present: bool,
    prune_part_gen: u64,
    prev: &mut u32,
    out: &mut WatchReadOutcome,
) -> Result<(), SiftError> {
    for (offset, e) in entries.iter().enumerate() {
        let i = start + offset as i32;
        if !walk_entry_step(
            host,
            i,
            watch,
            npages,
            e,
            prune_present,
            prune_part_gen,
            prev,
            out,
        )? {
            out.ok = false;
            break;
        }
    }
    Ok(())
}

fn read_head_step<H: WatchReadHost>(
    host: &mut H,
    watch: &WatchSnapshot,
    last_blk: &mut u32,
) -> Result<bool, SiftError> {
    if !host.read_and_check_page(watch.blk)? {
        return Ok(false);
    }
    if !watch_same_page_bytes(&watch.head, host.current_page()) {
        return Ok(false);
    }
    *last_blk = watch.blk;
    host.visit_current(watch.blk, watch.head.used)
}

fn walk_entry_step<H: WatchReadHost>(
    host: &mut H,
    i: i32,
    watch: &WatchSnapshot,
    anchor_npages: i32,
    e: &WatchDirEntry,
    prune_present: bool,
    prune_part_gen: u64,
    prev: &mut u32,
    out: &mut WatchReadOutcome,
) -> Result<bool, SiftError> {
    let old_prev = *prev;
    *prev = e.blkno;
    match watch_decide_entry(
        i,
        (watch.npages, watch.blk),
        anchor_npages,
        WatchEntryMeta {
            blkno: e.blkno,
            part_gen: e.part_gen,
            attnum_bloom: e.attnum_bloom,
            wanted: e.wanted,
        },
        prune_present.then_some(prune_part_gen),
        old_prev,
    ) {
        WatchEntryAction::ReadHead => read_head_step(host, watch, &mut out.last_blk),
        WatchEntryAction::Skip { add_skipped_bloom } => {
            out.skipped_bloom |= add_skipped_bloom;
            Ok(true)
        }
        WatchEntryAction::ReadNew {
            expected_depth,
            expected_prev,
        } => {
            if !host.read_and_check_page(e.blkno)? {
                return Ok(false);
            }
            if !host.check_link(expected_depth, expected_prev) {
                return Ok(false);
            }
            out.last_blk = e.blkno;
            host.visit_current(e.blkno, 0)
        }
        WatchEntryAction::Mismatch => Ok(false),
    }
}

/// Host I/O hooks for [`run_walk_reverse`].
pub trait WalkReverseHost {
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn read_dir_page(
        &mut self,
        blk: u32,
        anchor_npages: i32,
        newest: bool,
        dir_buf: &mut [u8],
    ) -> Result<Result<(i32, i32), &'static CStr>, SiftError>;
    fn read_data_page(
        &mut self,
        blk: u32,
        depth: i32,
        data_buf: &mut [u8],
    ) -> Result<Result<u32, &'static CStr>, SiftError>;
    fn visit_reverse(&mut self, data_buf: &[u8], depth: i32) -> Result<(), SiftError>;
}

/// Executes the full reverse chain walk (`sift_col_delta_walk_reverse`).
pub fn run_walk_reverse<H: WalkReverseHost>(
    host: &mut H,
    anchor: WalkAnchor,
) -> Result<Option<&'static CStr>, SiftError> {
    let mut dir_buf = vec![0u8; SIFT_RS_BLCKSZ];
    let mut data_buf = vec![0u8; SIFT_RS_BLCKSZ];
    let mut head = anchor.delta_head_blkno;
    let indexed = anchor.is_indexed();
    let mut prev = if indexed { INVALID_BLOCK_NUMBER } else { head };
    let total = i32::from(anchor.npages);
    let mut depth = total;

    while depth > 0 {
        let mut lo = 0i32;
        let mut dir_entry_blks: Vec<u32> = Vec::new();
        if indexed {
            if head == INVALID_BLOCK_NUMBER {
                return Ok(Some(
                    c"the directory of a chain is shorter than its anchor says",
                ));
            }
            let (span_lo, span_hi) =
                match host.read_dir_page(head, total, depth == total, &mut dir_buf)? {
                    Ok(v) => v,
                    Err(why) => return Ok(Some(why)),
                };
            if span_hi != depth {
                return Ok(Some(
                    c"a page of the directory does not hold the pages its anchor counts",
                ));
            }
            lo = span_lo;
            let count = (span_hi - span_lo).max(0) as usize;
            let ent_base = PAGE_DATA_OFF + DIR_HDR_SIZE;
            dir_entry_blks.reserve(count);
            for k in 0..count {
                dir_entry_blks.push(u32_at(&dir_buf, ent_base + k * DIR_ENTRY_SIZE));
            }
            let hdr = DirHdr::decode_le(&dir_buf[PAGE_DATA_OFF..]);
            head = hdr.next_dir_blk;
            if depth == total && !dir_entry_blks.is_empty() {
                prev = dir_entry_blks[dir_entry_blks.len() - 1];
            }
        }
        while depth > lo {
            host.check_interrupts()?;
            let expected_blk = if indexed {
                dir_entry_blks
                    .get((depth - lo - 1) as usize)
                    .copied()
                    .unwrap_or(INVALID_BLOCK_NUMBER)
            } else {
                INVALID_BLOCK_NUMBER
            };
            if !walk_reverse_check_data_blk(indexed, prev, expected_blk) {
                return Ok(Some(c"a column delta page does not match its chain"));
            }
            prev = match host.read_data_page(prev, depth, &mut data_buf)? {
                Ok(next_prev) => next_prev,
                Err(why) => return Ok(Some(why)),
            };
            host.visit_reverse(&data_buf, depth)?;
            depth -= 1;
        }
    }

    if indexed && head != INVALID_BLOCK_NUMBER {
        Ok(Some(
            c"the directory of a chain is longer than its anchor says",
        ))
    } else {
        Ok(None)
    }
}
