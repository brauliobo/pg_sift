#![forbid(unsafe_code)]

//! Format 1 `sift_table` sequential/parallel/backward/TID-range scan engine,
//! TID fetch + HOT chain walk, page visibility filter, bitmap/sample scan,
//! ANALYZE block/tuple sampler, and index-delete/build chain state machines
//! (`src/table/f1/{scan_pg,tbl_scan_pg_ext}.c`).

use sift_abi::xid::xid_follows;
pub const SIFT_TBL_MAX_OFF: u16 = 291;
pub const SIFT_SB_PAGES: u32 = 256;
pub use sift_abi::format::SIFT_OFFMASK_WORDS;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub const PAGE_ROWS_MIN: i32 = 16;

pub const SIFT_TBL_DEL_NONE: i32 = 0;
pub const SIFT_TBL_DEL_DELETED: i32 = 3;
pub const SIFT_TBL_DEL_UPDATED: i32 = 4;

pub const SIFT_TBL_VER_ALL: i32 = 0;
pub const SIFT_TBL_VER_NONE: i32 = 1;
pub const SIFT_TBL_VER_ROWS: i32 = 2;

pub const SNAPSHOT_MVCC: i32 = 0;
pub const SNAPSHOT_SELF: i32 = 1;
pub const SNAPSHOT_DIRTY: i32 = 4;

pub const SIFT_TOMB_UPDATE: u16 = 2;

pub const BUILD_CHAIN_NONE: i32 = 0;
pub const BUILD_CHAIN_SKIP: i32 = 1;
pub const BUILD_CHAIN_ENTRY: i32 = 2;

#[must_use]
pub const fn key_from_tid(blk: u32, off: u16) -> u64 {
    ((blk as u64) << 16) | (off as u64)
}

#[must_use]
pub const fn key_to_tid(key: u64) -> (u32, u16) {
    ((key >> 16) as u32, (key & 0xFFFF) as u16)
}

#[inline]
pub fn offmask_set(mask: &mut [u64; SIFT_OFFMASK_WORDS], bit: usize) {
    let w = bit / 64;
    if w < SIFT_OFFMASK_WORDS {
        mask[w] |= 1u64 << (bit % 64);
    }
}

#[inline]
#[must_use]
pub fn offmask_test(mask: &[u64; SIFT_OFFMASK_WORDS], bit: usize) -> bool {
    let w = bit / 64;
    w < SIFT_OFFMASK_WORDS && (mask[w] & (1u64 << (bit % 64))) != 0
}

#[inline]
#[must_use]
pub fn offmask_popcount(mask: &[u64; SIFT_OFFMASK_WORDS]) -> i32 {
    mask.iter().map(|w| w.count_ones() as i32).sum()
}

#[inline]
pub fn offmask_andnot_count(
    mask: &mut [u64; SIFT_OFFMASK_WORDS],
    del: &[u64; SIFT_OFFMASK_WORDS],
) -> i32 {
    let mut left = 0i32;
    for w in 0..SIFT_OFFMASK_WORDS {
        mask[w] &= !del[w];
        left += mask[w].count_ones() as i32;
    }
    left
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1BlockRowEntry {
    pub key: u64,
    pub token: u32,
    pub pos: u32,
    pub xmin: u32,
    pub cmin: u32,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1AnalyzeRow {
    pub tup_ptr: usize,
    pub key: u64,
    pub xmin: u32,
    pub cmin: u32,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1BitmapRow {
    pub off: u16,
    pub tup_ptr: usize,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1RowVerMeta {
    pub key: u64,
    pub wbuf: bool,
    pub xmin: u32,
    pub cmin: u32,
    pub flags: u16,
    pub token: u32,
    pub tup_ptr: usize,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1IndexDelItem {
    pub key: u64,
    pub id: i32,
    pub freespace: i32,
    pub knowndeletable: bool,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum ScanUnit {
    None,
    WbufPage,
    Groups,
}

/// Complete per-scan state owned by safe Rust (`SiftTblScan::rs`).
#[derive(Clone, Debug)]
pub struct F1ScanEngine {
    pub nseg: usize,
    pub ndpages: u32,
    pub dpos: u32,
    pub fresh: bool,
    pub forward: bool,
    pub reversals: u64,
    pub in_groups: bool,
    pub groups_done: bool,
    pub has_cur: bool,
    pub curv: u32,
    pub nrows: u32,
    pub ri: u32,
    pub has_range: bool,
    pub min_key: u64,
    pub max_key: u64,
    pub is_parallel: bool,
    pub par_nunits: u64,
    pub par_nwbuf: u64,
    // Bitmap & TABLESAMPLE buffers
    pub brows: Vec<F1BitmapRow>,
    pub bri: usize,
    pub lrows: Vec<F1BlockRowEntry>,
    pub lri: usize,
    pub ltids: Vec<u64>,
    pub lti: usize,
    pub lsb: u32,
    pub lsb_rows: u32,
    pub sample_blk: u32,
    pub sample_max: u16,
    // ANALYZE state
    pub an_started: bool,
    pub an_next: u64,
    pub an_p: u64,
    pub an_m: u64,
    pub an_v: u64,
    pub an_keep: u32,
    pub an_cur: u64,
    pub an_end: u64,
    pub aweight: f64,
    pub arows: Vec<F1AnalyzeRow>,
    pub ari: usize,
}

impl Default for F1ScanEngine {
    fn default() -> Self {
        Self {
            nseg: 0,
            ndpages: 0,
            dpos: 0,
            fresh: true,
            forward: false,
            reversals: 0,
            in_groups: false,
            groups_done: false,
            has_cur: false,
            curv: 0,
            nrows: 0,
            ri: 0,
            has_range: false,
            min_key: 0,
            max_key: u64::MAX,
            is_parallel: false,
            par_nunits: 0,
            par_nwbuf: 0,
            brows: Vec::new(),
            bri: 0,
            lrows: Vec::new(),
            lri: 0,
            ltids: Vec::new(),
            lti: 0,
            lsb: u32::MAX,
            lsb_rows: 0,
            sample_blk: INVALID_BLOCK_NUMBER,
            sample_max: 0,
            an_started: false,
            an_next: 0,
            an_p: 0,
            an_m: 0,
            an_v: 0,
            an_keep: 1,
            an_cur: 0,
            an_end: 0,
            aweight: 1.0,
            arows: Vec::new(),
            ari: 0,
        }
    }
}

/// Host abstraction for Format 1 scan / fetch / bitmap / analyze PG I/O.
pub trait F1ScanHost {
    type Err;

    fn visit_next_unit(&mut self) -> Result<(), Self::Err>;
    fn par_claim_unit(&mut self) -> Result<u64, Self::Err>;
    fn load_ordinal(&mut self, ordinal: u32) -> Result<Option<(u32, u32)>, Self::Err>;
    fn open_groups(&mut self, lo: u32, hi: u32) -> Result<bool, Self::Err>;
    fn gscan_seek_end(&mut self) -> Result<(), Self::Err>;
    fn gscan_step(&mut self, forward: bool) -> Result<Option<F1RowVerMeta>, Self::Err>;
    fn gscan_plain(&mut self) -> Result<bool, Self::Err>;
    fn page_try_rec(&mut self, curv: u32, off: u16) -> Result<Option<F1RowVerMeta>, Self::Err>;
    fn row_visible(&mut self, rv: &F1RowVerMeta) -> Result<bool, Self::Err>;
    fn store_current(&mut self, in_groups: bool, rv: &F1RowVerMeta) -> Result<(), Self::Err>;
    fn clear_slot(&mut self) -> Result<(), Self::Err>;
    fn reset_cursor_pos(&mut self, idx: usize, first: u32);
    fn load_vblock(&mut self, vblock: u32) -> Result<Option<u64>, Self::Err>;
    fn page_rec_visible_tuple(
        &mut self,
        vblock: u32,
        gen_id: u64,
        off: u16,
        chain: bool,
    ) -> Result<Option<usize>, Self::Err>;
    fn next_vblock_limit(&mut self) -> Result<u64, Self::Err>;
    fn hot_offsets(&mut self, vblock: u32) -> Result<[u64; SIFT_OFFMASK_WORDS], Self::Err>;
    fn is_hot_member(&mut self, key: u64) -> Result<bool, Self::Err>;
    fn hot_next(&mut self, key: u64) -> Result<Option<u64>, Self::Err>;
    fn chain_skip(&mut self, key: u64) -> Result<u64, Self::Err>;
    fn fetch_row_visible(&mut self, key: u64) -> Result<Option<usize>, Self::Err>;
    fn gscan_block_lazy(
        &mut self,
        vblock: u32,
        mask: Option<&[u64; SIFT_OFFMASK_WORDS]>,
    ) -> Result<Vec<F1BlockRowEntry>, Self::Err>;
    fn gscan_block_eager(
        &mut self,
        vblock: u32,
        mask: Option<&[u64; SIFT_OFFMASK_WORDS]>,
    ) -> Result<Vec<(F1RowVerMeta, usize)>, Self::Err>;
    fn free_tuple(&mut self, tup_ptr: usize);
    fn store_tuple(&mut self, tup_ptr: usize) -> Result<(), Self::Err>;
    fn store_lazy_block_row(&mut self, row: &F1BlockRowEntry) -> Result<bool, Self::Err>;
    fn fetch_visible_tid(&mut self, key: u64, no_visible: bool) -> Result<bool, Self::Err>;
    fn sample_next_blk(&mut self, cur_blk: u32) -> Result<Option<u32>, Self::Err>;
    fn sample_reset_rowcxt(&mut self) -> Result<(), Self::Err>;
    fn sample_next_off(&mut self, blk: u32, max_off: u16) -> Result<Option<u16>, Self::Err>;
    fn store_sample_tuple(&mut self, tup_ptr: usize) -> Result<(), Self::Err>;
    fn check_interrupts(&mut self) -> Result<(), Self::Err>;
    fn analyze_start(&mut self) -> Result<(u64, u64, u64, u32), Self::Err>;
    fn analyze_group_block(&mut self, c: u64) -> Result<(u64, u64, f64), Self::Err>;
    fn analyze_load_vblock(&mut self, cur: u64) -> Result<Vec<F1AnalyzeRow>, Self::Err>;
    fn page_rec_analyze_tuple(
        &mut self,
        curv: u32,
        off: u16,
    ) -> Result<Option<Option<usize>>, Self::Err>;
    fn analyze_row_visible(&mut self, row: &F1AnalyzeRow) -> Result<bool, Self::Err>;
}

fn offsets_to_mask(offsets: Option<&[u16]>) -> Option<[u64; SIFT_OFFMASK_WORDS]> {
    let offs = offsets?;
    let mut mask = [0u64; SIFT_OFFMASK_WORDS];
    for &off in offs {
        offmask_set(&mut mask, usize::from(off - 1));
    }
    Some(mask)
}

impl F1ScanEngine {
    pub fn open_state(
        &mut self,
        nseg: usize,
        ndpages: u32,
        is_parallel: bool,
        par_nunits: u64,
        par_nwbuf: u64,
    ) {
        self.nseg = nseg;
        self.ndpages = ndpages;
        self.is_parallel = is_parallel;
        self.par_nunits = par_nunits;
        self.par_nwbuf = par_nwbuf;
        self.rewind();
    }

    pub fn close_state(&mut self) {
        self.lrows.clear();
        self.lri = 0;
        self.ltids.clear();
        self.lti = 0;
        self.lsb = u32::MAX;
        self.lsb_rows = 0;
    }

    pub fn rescan_reset(&mut self) {
        self.close_state();
        self.brows.clear();
        self.bri = 0;
        self.sample_blk = INVALID_BLOCK_NUMBER;
    }

    pub fn rewind(&mut self) {
        self.dpos = 0;
        self.nrows = 0;
        self.ri = 0;
        self.has_cur = false;
        self.in_groups = false;
        self.groups_done = false;
        self.fresh = true;
    }

    pub fn set_tidrange(&mut self, min_key: u64, max_key: u64) {
        self.has_range = true;
        self.min_key = min_key;
        self.max_key = max_key;
    }

    #[inline]
    #[must_use]
    pub fn key_in_range(&self, key: u64) -> bool {
        !self.has_range || (key >= self.min_key && key <= self.max_key)
    }

    fn scan_groups<H: F1ScanHost>(
        &mut self,
        host: &mut H,
        mut lo: u32,
        mut hi: u32,
    ) -> Result<bool, H::Err> {
        if self.has_range {
            let min_sb = (self.min_key >> 16) as u32 / SIFT_SB_PAGES;
            let max_sb = ((self.max_key >> 16) as u32 / SIFT_SB_PAGES).saturating_add(1);
            lo = lo.max(min_sb);
            hi = hi.min(max_sb);
        }
        if lo >= hi {
            return Ok(false);
        }
        if host.open_groups(lo, hi)? {
            self.in_groups = true;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn next_unit<H: F1ScanHost>(&mut self, host: &mut H) -> Result<ScanUnit, H::Err> {
        host.visit_next_unit()?;
        loop {
            let ordinal = if self.is_parallel {
                let u = host.par_claim_unit()?;
                if u >= self.par_nunits {
                    return Ok(ScanUnit::None);
                }
                if u >= self.par_nwbuf {
                    let sb = (u - self.par_nwbuf) as u32;
                    if self.scan_groups(host, sb, sb.saturating_add(1))? {
                        return Ok(ScanUnit::Groups);
                    }
                    continue;
                }
                u as u32
            } else {
                if self.dpos >= self.ndpages {
                    if self.groups_done {
                        return Ok(ScanUnit::None);
                    }
                    self.groups_done = true;
                    return Ok(if self.scan_groups(host, 0, u32::MAX)? {
                        ScanUnit::Groups
                    } else {
                        ScanUnit::None
                    });
                }
                let o = self.dpos;
                self.dpos += 1;
                o
            };
            if let Some((curv, nrows)) = host.load_ordinal(ordinal)? {
                self.has_cur = true;
                self.curv = curv;
                self.nrows = nrows;
                self.ri = 0;
                return Ok(ScanUnit::WbufPage);
            }
        }
    }

    fn prev_unit<H: F1ScanHost>(&mut self, host: &mut H) -> Result<ScanUnit, H::Err> {
        while self.dpos > 1 {
            self.dpos -= 1;
            if let Some((curv, nrows)) = host.load_ordinal(self.dpos - 1)? {
                self.has_cur = true;
                self.curv = curv;
                self.nrows = nrows;
                self.ri = nrows + 1;
                return Ok(ScanUnit::WbufPage);
            }
        }
        Ok(ScanUnit::None)
    }

    fn groups_step<H: F1ScanHost>(
        &self,
        host: &mut H,
        forward: bool,
    ) -> Result<Option<F1RowVerMeta>, H::Err> {
        while let Some(rv) = host.gscan_step(forward)? {
            if self.key_in_range(rv.key) {
                return Ok(Some(rv));
            }
        }
        Ok(None)
    }

    pub fn next_version<H: F1ScanHost>(
        &mut self,
        host: &mut H,
    ) -> Result<Option<F1RowVerMeta>, H::Err> {
        loop {
            if self.in_groups {
                if let Some(rv) = self.groups_step(host, true)? {
                    return Ok(Some(rv));
                }
                self.in_groups = false;
            } else if self.ri < self.nrows {
                self.ri += 1;
                let key = key_from_tid(self.curv, self.ri as u16);
                if self.key_in_range(key)
                    && let Some(rv) = host.page_try_rec(self.curv, self.ri as u16)?
                {
                    return Ok(Some(rv));
                }
            } else if self.next_unit(host)? == ScanUnit::None {
                return Ok(None);
            }
        }
    }

    fn prev_version<H: F1ScanHost>(
        &mut self,
        host: &mut H,
    ) -> Result<Option<F1RowVerMeta>, H::Err> {
        loop {
            if self.in_groups {
                if let Some(rv) = self.groups_step(host, false)? {
                    return Ok(Some(rv));
                }
                self.in_groups = false;
                self.groups_done = false;
                self.has_cur = false;
                self.ri = 0;
                self.dpos = self.ndpages + 1;
            } else if self.has_cur && self.ri > 1 {
                self.ri -= 1;
                let key = key_from_tid(self.curv, self.ri as u16);
                if self.key_in_range(key)
                    && let Some(rv) = host.page_try_rec(self.curv, self.ri as u16)?
                {
                    return Ok(Some(rv));
                }
            } else if self.prev_unit(host)? == ScanUnit::None {
                return Ok(None);
            }
        }
    }

    fn seek_end<H: F1ScanHost>(&mut self, host: &mut H) -> Result<(), H::Err> {
        host.reset_cursor_pos(self.nseg, self.ndpages);
        self.dpos = self.ndpages + 1;
        self.groups_done = true;
        if self.scan_groups(host, 0, u32::MAX)? {
            host.gscan_seek_end()?;
        }
        Ok(())
    }

    pub fn getnextslot<H: F1ScanHost>(&mut self, host: &mut H, fwd: bool) -> Result<bool, H::Err> {
        if !self.fresh && self.forward != fwd {
            self.reversals += 1;
        }
        self.forward = fwd;
        if !fwd && self.fresh {
            self.seek_end(host)?;
        }
        self.fresh = false;
        loop {
            let rv_opt = if fwd {
                self.next_version(host)?
            } else {
                self.prev_version(host)?
            };
            let Some(rv) = rv_opt else {
                host.clear_slot()?;
                self.rewind();
                host.reset_cursor_pos(0, 0);
                return Ok(false);
            };
            let vis = (self.in_groups && host.gscan_plain()?) || host.row_visible(&rv)?;
            if vis {
                host.store_current(self.in_groups, &rv)?;
                return Ok(true);
            }
        }
    }

    fn bitmap_chains<H: F1ScanHost>(
        &mut self,
        host: &mut H,
        vblock: u32,
        offsets: Option<&[u16]>,
        emitted: &[u64; SIFT_OFFMASK_WORDS],
    ) -> Result<(), H::Err> {
        let roots = if offsets.is_none() {
            host.hot_offsets(vblock)?
        } else {
            [0u64; SIFT_OFFMASK_WORDS]
        };
        let cnt = offsets.map_or(usize::from(SIFT_TBL_MAX_OFF), <[u16]>::len);
        for i in 0..cnt {
            let off = offsets.map_or((i + 1) as u16, |o| o[i]);
            let mut key = key_from_tid(vblock, off);
            if (offsets.is_none() && !offmask_test(&roots, usize::from(off - 1)))
                || offmask_test(emitted, usize::from(off - 1))
                || host.is_hot_member(key)?
            {
                continue;
            }
            while let Some(succ) = host.hot_next(key)? {
                key = host.chain_skip(succ)?;
                if let Some(tup) = host.fetch_row_visible(key)? {
                    self.brows.push(F1BitmapRow {
                        off: (key & 0xFFFF) as u16,
                        tup_ptr: tup,
                    });
                    break;
                }
            }
        }
        Ok(())
    }

    fn bitmap_lazy_page<H: F1ScanHost>(
        &mut self,
        host: &mut H,
        vblock: u32,
        offsets: Option<&[u16]>,
        bulk_rows: u32,
        no_visible: bool,
    ) -> Result<(), H::Err> {
        let sb = vblock / SIFT_SB_PAGES;
        if sb != self.lsb {
            self.lsb = sb;
            self.lsb_rows = 0;
        }
        if let Some(offs) = offsets {
            self.lsb_rows += offs.len() as u32;
            if self.lsb_rows < bulk_rows {
                for &off in offs {
                    self.ltids.push(key_from_tid(vblock, off));
                }
                return Ok(());
            }
        }
        let mask = offsets_to_mask(offsets);
        let mut emitted = [0u64; SIFT_OFFMASK_WORDS];
        let rows = host.gscan_block_lazy(vblock, mask.as_ref())?;
        for r in rows {
            let rv = F1RowVerMeta {
                key: r.key,
                wbuf: false,
                xmin: r.xmin,
                cmin: r.cmin,
                flags: 0,
                token: 0,
                tup_ptr: 0,
            };
            if !host.is_hot_member(rv.key)? && (no_visible || host.row_visible(&rv)?) {
                let off = (r.key & 0xFFFF) as u16;
                self.lrows.push(r);
                offmask_set(&mut emitted, usize::from(off - 1));
            }
        }
        self.bitmap_chains(host, vblock, offsets, &emitted)
    }

    pub fn bitmap_page<H: F1ScanHost>(
        &mut self,
        host: &mut H,
        vblock: u32,
        offsets: Option<&[u16]>,
        chain: bool,
        bulk_rows: u32,
        no_visible: bool,
    ) -> Result<(), H::Err> {
        self.brows.clear();
        self.bri = 0;
        self.lrows.clear();
        self.lri = 0;
        self.ltids.clear();
        self.lti = 0;
        if let Some(gen_id) = host.load_vblock(vblock)? {
            let mut emitted = [0u64; SIFT_OFFMASK_WORDS];
            let cnt = offsets.map_or(usize::from(SIFT_TBL_MAX_OFF), <[u16]>::len);
            for i in 0..cnt {
                let off = offsets.map_or((i + 1) as u16, |o| o[i]);
                if let Some(tup) = host.page_rec_visible_tuple(vblock, gen_id, off, chain)? {
                    self.brows.push(F1BitmapRow { off, tup_ptr: tup });
                    offmask_set(&mut emitted, usize::from(off - 1));
                }
            }
            if chain {
                self.bitmap_chains(host, vblock, offsets, &emitted)?;
            }
            return Ok(());
        }
        if u64::from(vblock) >= host.next_vblock_limit()? {
            return Ok(());
        }
        if chain {
            return self.bitmap_lazy_page(host, vblock, offsets, bulk_rows, no_visible);
        }
        let mask = offsets_to_mask(offsets);
        let rows = host.gscan_block_eager(vblock, mask.as_ref())?;
        for (rv, tup) in rows {
            if host.row_visible(&rv)? {
                self.brows.push(F1BitmapRow {
                    off: (rv.key & 0xFFFF) as u16,
                    tup_ptr: tup,
                });
            } else {
                host.free_tuple(tup);
            }
        }
        Ok(())
    }

    pub fn bitmap_emit<H: F1ScanHost>(
        &mut self,
        host: &mut H,
        no_visible: bool,
    ) -> Result<bool, H::Err> {
        if self.bri < self.brows.len() {
            let tup = self.brows[self.bri].tup_ptr;
            self.bri += 1;
            host.store_tuple(tup)?;
            return Ok(true);
        }
        while self.lri < self.lrows.len() {
            let r = self.lrows[self.lri];
            self.lri += 1;
            if host.store_lazy_block_row(&r)? {
                return Ok(true);
            }
        }
        while self.lti < self.ltids.len() {
            let key = self.ltids[self.lti];
            self.lti += 1;
            if host.fetch_visible_tid(key, no_visible)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn sample_next_block<H: F1ScanHost>(&mut self, host: &mut H) -> Result<bool, H::Err> {
        let Some(blk) = host.sample_next_blk(self.sample_blk)? else {
            self.sample_blk = INVALID_BLOCK_NUMBER;
            return Ok(false);
        };
        self.sample_blk = blk;
        host.sample_reset_rowcxt()?;
        self.bitmap_page(host, blk, None, false, 50, false)?;
        self.brows.sort_unstable_by_key(|r| r.off);
        self.sample_max = self.brows.last().map_or(0, |r| r.off);
        Ok(true)
    }

    pub fn sample_next_tuple<H: F1ScanHost>(&mut self, host: &mut H) -> Result<bool, H::Err> {
        while let Some(off) = host.sample_next_off(self.sample_blk, self.sample_max)? {
            host.check_interrupts()?;
            while self.bri < self.brows.len() && self.brows[self.bri].off < off {
                self.bri += 1;
            }
            if self.bri < self.brows.len() && self.brows[self.bri].off == off {
                let tup = self.brows[self.bri].tup_ptr;
                self.bri += 1;
                host.store_sample_tuple(tup)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn analyze_next_block<H: F1ScanHost>(&mut self, host: &mut H) -> Result<(), H::Err> {
        if !self.an_started {
            let (p, m, v, keep) = host.analyze_start()?;
            self.an_started = true;
            self.an_p = p;
            self.an_m = m;
            self.an_v = v;
            self.an_keep = keep;
        }
        self.nrows = 0;
        self.ri = 0;
        self.arows.clear();
        self.ari = 0;
        self.an_cur = 0;
        self.an_end = 0;
        self.aweight = 1.0;
        let b = self.an_next.saturating_mul(self.an_p) / self.an_m.max(1);
        self.an_next += 1;
        if b < u64::from(self.ndpages) {
            if let Some((curv, nrows)) = host.load_ordinal(b as u32)? {
                self.has_cur = true;
                self.curv = curv;
                self.nrows = nrows;
                self.ri = 0;
            }
        } else {
            let (cur, end, w) = host.analyze_group_block(b - u64::from(self.ndpages))?;
            self.an_cur = cur;
            self.an_end = end;
            self.aweight = w;
        }
        Ok(())
    }

    pub fn analyze_next_tuple<H: F1ScanHost>(
        &mut self,
        host: &mut H,
        liverows: &mut f64,
        deadrows: &mut f64,
    ) -> Result<bool, H::Err> {
        while self.ri < self.nrows {
            self.ri += 1;
            match host.page_rec_analyze_tuple(self.curv, self.ri as u16)? {
                None => continue,
                Some(None) => {
                    *deadrows += 1.0;
                    continue;
                }
                Some(Some(tup)) => {
                    host.store_tuple(tup)?;
                    *liverows += 1.0;
                    return Ok(true);
                }
            }
        }
        while self.ari < self.arows.len() || self.an_cur < self.an_end {
            if self.ari >= self.arows.len() {
                let cur = self.an_cur;
                self.an_cur += 1;
                self.arows = host.analyze_load_vblock(cur)?;
                self.ari = 0;
                continue;
            }
            let row = self.arows[self.ari];
            self.ari += 1;
            let step = self.aweight * f64::from(self.an_keep);
            if !host.analyze_row_visible(&row)? {
                *deadrows += step;
                host.free_tuple(row.tup_ptr);
                continue;
            }
            host.store_tuple(row.tup_ptr)?;
            *liverows += step;
            return Ok(true);
        }
        Ok(false)
    }
}

/// Pure `sift_tbl_index_delete_tuples` loop in safe Rust.
pub fn run_index_delete_tuples<E>(
    bottomup: bool,
    bottomup_freespace: i32,
    items: &mut [F1IndexDelItem],
    mut check_item: impl FnMut(u64, bool) -> Result<(bool, u32), E>,
) -> Result<(usize, u32), E> {
    if !bottomup {
        items.sort_unstable_by_key(|d| d.key);
    }
    let mut horizon = 0u32;
    let mut final_n = 0usize;
    let mut freed = 0i32;
    for (i, d) in items.iter_mut().enumerate() {
        if bottomup && freed >= bottomup_freespace {
            break;
        }
        let (deletable, xid) = check_item(d.key, bottomup)?;
        if deletable {
            d.knowndeletable = true;
            if xid != 0 && (horizon == 0 || xid_follows(xid, horizon)) {
                horizon = xid;
            }
            final_n = i + 1;
            freed += d.freespace;
        }
    }
    Ok((final_n, horizon))
}

/// Pure `sift_tbl_tuple_get_latest_tid` loop in safe Rust.
pub fn run_get_latest_tid<E>(
    mut key: u64,
    mut step: impl FnMut(u64) -> Result<Option<u64>, E>,
) -> Result<u64, E> {
    while let Some(succ) = step(key)? {
        if succ == 0 {
            break;
        }
        key = succ;
    }
    Ok(key)
}

/// Pure `fetch_visible` HOT-chain loop in safe Rust.
pub fn run_fetch_visible<E>(
    start_key: u64,
    chain: bool,
    mut step: impl FnMut(u64, bool) -> Result<(bool, bool, Option<u64>), E>,
) -> Result<(bool, bool), E> {
    let mut cur = start_key;
    let mut dead = true;
    loop {
        let (found, this_dead, next_opt) = step(cur, chain)?;
        if found {
            return Ok((true, false));
        }
        dead &= this_dead;
        match next_opt {
            Some(succ) if chain => cur = succ,
            _ => return Ok((false, dead)),
        }
    }
}

/// Pure `build_chain` HOT-chain evaluation for `sift_tbl_index_build_range_scan`.
pub fn run_build_chain<E>(
    start_key: u64,
    mut find_root_or_skip: impl FnMut(u64) -> Result<Result<Option<u64>, ()>, E>,
    mut eval_member: impl FnMut(u64, bool) -> Result<(i32, Option<u64>), E>,
) -> Result<(i32, u64, u64, i32, bool), E> {
    let root = match find_root_or_skip(start_key)? {
        Err(()) => return Ok((BUILD_CHAIN_SKIP, start_key, 0, 0, false)),
        Ok(None) => return Ok((BUILD_CHAIN_NONE, start_key, 0, 0, false)),
        Ok(Some(r)) => r,
    };
    let mut key = start_key;
    let mut found = false;
    let mut broken_hot = false;
    let mut last = 0u64;
    let mut verdict = 0i32;
    loop {
        let (v, next_opt) = eval_member(key, key == start_key)?;
        if v != 0 {
            if found {
                broken_hot = true;
            }
            found = true;
            last = key;
            verdict = v;
        }
        match next_opt {
            Some(n) => key = n,
            None => break,
        }
    }
    Ok((
        if found {
            BUILD_CHAIN_ENTRY
        } else {
            BUILD_CHAIN_SKIP
        },
        root,
        last,
        verdict,
        broken_hot,
    ))
}
