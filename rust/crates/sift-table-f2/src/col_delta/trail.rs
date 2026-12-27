//! Safe `#![forbid(unsafe_code)]` column-delta maintenance `Trail` state machine
//! drained from `src/table/f2/col_delta/maint_pg.c` and `gc.h`.

use core::ffi::CStr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::SiftError;

use crate::col_delta::chain::TrailPageMeta;
use crate::col_delta::chain::decode_cd_page_summary;
use crate::col_delta::chain::trail_prefix_blocks_match;
use crate::col_delta::chain::trail_prefix_head_matches;
use crate::col_delta::watch_exec::WalkAnchor;

/// Safe Rust backing state for a maintenance `Trail` (`maint_pg.c`).
#[derive(Clone, Debug)]
pub struct TrailState {
    pub part_id: u64,
    pub pages: Vec<TrailPageMeta>,
    pub from: usize,
    pub dir_blks: Vec<u32>,
    pub nrecords: u32,
    pub head_gen: u64,
    pub prefix_held: bool,
    pub min_xid: u64,
    pub page_buf: Vec<u8>,
}

impl Default for TrailState {
    fn default() -> Self {
        Self {
            part_id: 0,
            pages: Vec::new(),
            from: 0,
            dir_blks: Vec::new(),
            nrecords: 0,
            head_gen: 0,
            prefix_held: false,
            min_xid: 0,
            page_buf: vec![0u8; SIFT_RS_BLCKSZ],
        }
    }
}

/// Host I/O callbacks for [`TrailState::finish_open`] and [`TrailState::read_page_at`].
pub trait TrailHost {
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn read_and_check_page(
        &mut self,
        blk: u32,
        dst: &mut [u8],
    ) -> Result<Option<&'static CStr>, SiftError>;
    fn check_link(&self, page: &[u8], depth: i32, prev_blk: u32) -> Option<&'static CStr>;
}

impl TrailState {
    pub fn new(part_id: u64) -> Self {
        Self {
            part_id,
            ..Self::default()
        }
    }

    /// Populates `self` from an opened anchor and optional directory entry block list,
    /// reusing a matching prefix from `pre` when present (`trail_finish` in `maint_pg.c`).
    /// Returns `Ok(None)` on success, or `Ok(Some(corrupt_reason))` on structural corruption.
    pub fn finish_open<H: TrailHost>(
        &mut self,
        host: &mut H,
        anchor: WalkAnchor,
        dir_entry_blks: Option<&[u32]>,
        dir_blks: Vec<u32>,
        pre: Option<&TrailState>,
    ) -> Result<Option<&'static CStr>, SiftError> {
        if !anchor.is_sane() || anchor.is_indexed() != dir_entry_blks.is_some() {
            return Ok(Some(
                c"The column delta anchor does not match its directory",
            ));
        }
        let npages = usize::from(anchor.npages);
        self.dir_blks = dir_blks;
        self.pages = vec![TrailPageMeta::default(); npages];
        self.from = 0;
        self.nrecords = 0;
        self.min_xid = 0;
        self.head_gen = 0;
        self.prefix_held = false;

        let blks: Vec<u32> = if let Some(ent_blks) = dir_entry_blks {
            ent_blks[..npages.min(ent_blks.len())].to_vec()
        } else {
            let mut flat = vec![0u32; npages];
            let mut b = anchor.delta_head_blkno;
            for i in (0..npages).rev() {
                host.check_interrupts()?;
                flat[i] = b;
                if let Some(why) = host.read_and_check_page(b, &mut self.page_buf)? {
                    return Ok(Some(why));
                }
                b = decode_cd_page_summary(&self.page_buf)
                    .map_or(INVALID_BLOCK_NUMBER, |s| s.prev_blk);
            }
            flat
        };

        let mut same = pre.is_some_and(|p| trail_prefix_blocks_match(&blks, &p.pages));
        let mut first = 0usize;
        if same && let Some(p) = pre {
            let l = p.pages.len() - 1;
            let read_ok = host
                .read_and_check_page(blks[l], &mut self.page_buf)?
                .is_none();
            same = read_ok
                && decode_cd_page_summary(&self.page_buf).is_some_and(|s| {
                    trail_prefix_head_matches(
                        p.head_gen,
                        p.pages[l].nrecords,
                        s.opaque_gen,
                        s.nentries,
                    )
                });
            if same {
                first = l;
                self.pages[..first].copy_from_slice(&p.pages[..first]);
                self.nrecords = p.pages[first].first_seq;
                self.min_xid = p.min_xid;
            }
        }
        self.prefix_held = same;

        for (i, &blk) in blks.iter().enumerate().skip(first) {
            host.check_interrupts()?;
            if (i != first || !same)
                && let Some(why) = host.read_and_check_page(blk, &mut self.page_buf)?
            {
                return Ok(Some(why));
            }
            let expect_prev = if i == 0 {
                INVALID_BLOCK_NUMBER
            } else {
                blks[i - 1]
            };
            if let Some(why) = host.check_link(&self.page_buf, (i + 1) as i32, expect_prev) {
                return Ok(Some(why));
            }
            if let Some(s) = decode_cd_page_summary(&self.page_buf) {
                if s.min_xid != 0 && (self.min_xid == 0 || s.min_xid < self.min_xid) {
                    self.min_xid = s.min_xid;
                }
                self.pages[i] = TrailPageMeta {
                    blk,
                    first_seq: self.nrecords,
                    nrecords: u32::from(s.nentries),
                };
                self.nrecords = self.nrecords.saturating_add(u32::from(s.nentries));
                self.head_gen = s.opaque_gen;
            }
        }
        Ok(None)
    }

    /// Reads page `self.from + i` into `self.page_buf` and returns its record count (`trail_page`).
    pub fn read_page_at<H: TrailHost>(
        &mut self,
        host: &mut H,
        i: usize,
    ) -> Result<Result<u32, &'static CStr>, SiftError> {
        let meta = self.pages[self.from + i];
        if let Some(why) = host.read_and_check_page(meta.blk, &mut self.page_buf)? {
            return Ok(Err(why));
        }
        Ok(Ok(meta.nrecords))
    }

    /// Returns `(first_seq, nrecords)` for page `self.from + i`.
    #[inline]
    pub fn meta_at(&self, i: usize) -> TrailPageMeta {
        self.pages[self.from + i]
    }
}
