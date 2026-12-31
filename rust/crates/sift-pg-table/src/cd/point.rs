use crate::cd::decoded::{self, DecodedPage, PageCopy, PageKey};
use crate::cd::dir_cov_pg::{CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPrune, sift_cddir_entry_wanted};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR};
use crate::host::{sift_cache_limit_bytes, sift_cache_scan_bytes};
pub use crate::types::CSiftColDeltaTarget;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::hash::SIFT_FIB64;
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::SIFT_CDDIR_FLAT_PAGES;
use sift_pg_base::guard::opt_slice;
use sift_shm::RelFileLocator;
use sift_table_f2::col_delta::dir_cov::cov_mark_pages;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
#[derive(Copy, Clone, Debug, Default)]
struct PointCursor {
    page_gen: u64,
    blk: u32,
    prev: u32,
    left: u32,
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct RunPage {
    depth: u32,
    blk: u32,
}
#[derive(Clone, Debug)]
struct PointRun {
    next: PointCursor,
    pages: Vec<RunPage>,
    hashes: Vec<u32>,
    page_idx: Vec<u16>,
}
const POSTING_BYTES: usize = size_of::<u32>() + size_of::<u16>();
impl PointRun {
    fn bytes(&self) -> usize {
        self.hashes.len() * POSTING_BYTES + self.pages.len() * size_of::<RunPage>() + 64
    }
}
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct RunKey {
    loc: RelFileLocator,
    page_gen: u64,
    blk: u32,
    left: u32,
}
#[derive(Debug, Default)]
struct RunCache {
    map: HashMap<RunKey, Rc<PointRun>>,
    order: VecDeque<RunKey>,
    bytes: usize,
}
impl RunCache {
    fn get(&self, key: &RunKey) -> Option<&Rc<PointRun>> {
        self.map.get(key)
    }
    fn remove(&mut self, key: &RunKey) -> Option<Rc<PointRun>> {
        let removed = self.map.remove(key)?;
        self.bytes = self.bytes.saturating_sub(removed.bytes());
        Some(removed)
    }
    fn insert(&mut self, key: RunKey, run: Rc<PointRun>, max_bytes: usize) {
        let sz = run.bytes();
        if sz > max_bytes || max_bytes == 0 {
            return;
        }
        if let Some(old) = self.map.insert(key, run) {
            self.bytes = self.bytes.saturating_sub(old.bytes());
        }
        self.bytes += sz;
        self.order.push_back(key);
        while self.bytes > max_bytes {
            let Some(k) = self.order.pop_front() else {
                break;
            };
            let _ = self.remove(&k);
        }
    }
}
sift_pg_base::pg_backend_local! {
    static RUN_CACHE: RefCell<RunCache> = RefCell::new(RunCache::default());
}
#[derive(Copy, Clone, Debug)]
pub struct CPointTailView {
    pub anchor: CSiftColDeltaAnchor,
    pub cd_entries: *const CSiftColDeltaDirEntry,
    pub cd_cov: *const CSiftCdCoverage,
    pub ncd_cov: u32,
    pub cd_cov_complete: bool,
}
use crate::leaf::cd_exec::{
    cdp_chain_dir_try, cdp_check_page_try, cdp_decode_page_try, cdp_inc_v2_neg, cdp_note_build_run, cdp_note_matches,
    cdp_page_link_try, cdp_read_dir_head_try, cdp_read_page_try, cdp_rel_loc, cdp_tv_info, cdp_visible_try,
    cdp_visit_page_try, cdp_work_mem_kb,
};
#[inline]
const fn fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}
#[inline]
const fn tid_hash(tid: u64) -> u32 {
    fmix64(tid >> 16) as u32
}
#[inline]
const fn row_hash(part_gen: u64, granule: u32, row: u16) -> u32 {
    fmix64(part_gen.wrapping_mul(SIFT_FIB64).wrapping_add(((granule as u64) << 16) | row as u64)) as u32
}
struct ChainPages {
    rel: *mut HostRel,
    loc: RelFileLocator,
    part_id: u32,
    ver: u64,
    page: PageCopy,
}
impl ChainPages {
    fn new(rel: *mut HostRel, part_id: u32, ver: u64) -> Self {
        Self { rel, loc: cdp_rel_loc(rel), part_id, ver, page: PageCopy::ZERO }
    }
    fn read(&mut self, blk: u32) -> Result<(), SiftError> {
        cdp_read_page_try(self.rel, self.part_id, self.ver, blk, &mut self.page)
    }
    fn link(&self, blk: u32, depth: u32) -> Result<PointCursor, SiftError> {
        let link = cdp_page_link_try(self.rel, blk, depth, &self.page)?;
        Ok(PointCursor { page_gen: link.gen_id, blk, prev: link.prev_blk, left: u32::from(link.chain_pages) - 1 })
    }
    fn checked(&mut self, blk: u32, depth: u32) -> Result<PointCursor, SiftError> {
        self.read(blk)?;
        cdp_check_page_try(self.rel, blk, &self.page)?;
        self.link(blk, depth)
    }
    fn decoded(&mut self, blk: u32, depth: u32) -> Result<(PointCursor, Rc<DecodedPage>), SiftError> {
        self.read(blk)?;
        let key = PageKey::new(self.loc, blk, &self.page);
        if let Some(page) = decoded::cached(&key) {
            return Ok((self.link(blk, depth)?, page));
        }
        let page = Rc::new(cdp_decode_page_try(self.rel, blk, &self.page)?);
        let cursor = self.link(blk, depth)?;
        decoded::keep(key, &page);
        Ok((cursor, page))
    }
}
struct Lookup<'a> {
    pages: ChainPages,
    reverse: bool,
    target: &'a mut CSiftColDeltaTarget,
    ops: *const c_void,
    collector: *mut c_void,
}
impl Lookup<'_> {
    fn answered(&self) -> bool {
        self.collector.is_null() && if self.reverse { self.target.part_gen != 0 } else { self.target.tid != 0 }
    }
    fn visit(&mut self, blk: u32, depth: u32) -> Result<PointCursor, SiftError> {
        sift_pg_base::pg::check_interrupts()?;
        if !self.collector.is_null() {
            let cursor = self.pages.checked(blk, depth)?;
            let page = self.pages.page.0.as_ptr().cast();
            unsafe { cdp_visit_page_try(page, self.reverse, self.target, self.ops, self.collector) }?;
            return Ok(cursor);
        }
        let (cursor, page) = self.pages.decoded(blk, depth)?;
        let sought = *self.target;
        for rec in page.matches(self.reverse, &sought) {
            if !unsafe { cdp_visible_try(self.ops, &rec) }? {
                continue;
            }
            let found = &mut *self.target;
            if self.reverse {
                (found.part_gen, found.granule_id, found.row_ordinal) = (rec.part_gen, rec.granule_id, rec.row_ordinal);
            } else {
                found.tid = rec.move_tid;
            }
        }
        Ok(cursor)
    }
    fn match_run(&mut self, run: &PointRun, q_hash: u32, wanted: Option<&[usize]>) -> Result<(), SiftError> {
        cdp_note_matches();
        let lo = run.hashes.partition_point(|&h| h < q_hash);
        let mut last_blk = INVALID_BLOCK_NUMBER;
        for i in (lo..run.hashes.len()).take_while(|&i| run.hashes[i] == q_hash) {
            if self.answered() {
                break;
            }
            let p = run.pages[usize::from(run.page_idx[i])];
            if let Some(w) = wanted
                && p.depth > 0
                && w.binary_search(&(p.depth as usize - 1)).is_err()
            {
                continue;
            }
            if p.blk != last_blk {
                self.visit(p.blk, p.depth)?;
                last_blk = p.blk;
            }
        }
        Ok(())
    }
}
fn build_run(pages: &mut ChainPages, mut cur: PointCursor, key: RunKey) -> Result<Rc<PointRun>, SiftError> {
    cdp_note_build_run();
    let stop = cur.left & cur.left.saturating_sub(1);
    let limit = (cdp_work_mem_kb().saturating_mul(1024) / 4).min(1024 * 1024);
    let max_items = limit.saturating_sub(64) / POSTING_BYTES;
    let mut packed: Vec<u64> = Vec::with_capacity(256);
    let mut run_pages: Vec<RunPage> = Vec::with_capacity(16);
    let mut run_next = cur;
    'outer: while cur.left > stop && run_pages.len() < usize::from(u16::MAX) {
        sift_pg_base::pg::check_interrupts()?;
        let start = packed.len();
        let pidx = run_pages.len() as u64;
        let (next, page) = pages.decoded(cur.prev, cur.left)?;
        let (mut last_row, mut last_tid) = (None, None);
        for rec in page.recs() {
            let row = Some(row_hash(rec.part_gen, rec.granule_id, rec.row_ordinal));
            let tid = (rec.move_tid != 0).then(|| tid_hash(rec.move_tid));
            let new_row = row.filter(|_| row != last_row);
            let new_tid = tid.filter(|_| tid != last_tid);
            if packed.len() + 2 > max_items {
                packed.truncate(start);
                break 'outer;
            }
            packed.extend(new_row.into_iter().chain(new_tid).map(|h| (u64::from(h) << 16) | pidx));
            (last_row, last_tid) = (row, tid.or(last_tid));
        }
        run_pages.push(RunPage { depth: cur.left, blk: cur.prev });
        cur = next;
        run_next = cur;
        while cur.left > stop {
            let older_key = RunKey { loc: pages.loc, page_gen: cur.page_gen, blk: cur.blk, left: cur.left };
            let merged = RUN_CACHE.with(|cell| {
                let mut cache = cell.borrow_mut();
                let part = cache.get(&older_key)?;
                if packed.len() + part.hashes.len() > max_items
                    || run_pages.len() + part.pages.len() > usize::from(u16::MAX)
                {
                    return Some(None);
                }
                let taken = cache.remove(&older_key)?;
                Some(Some(taken))
            });
            match merged {
                None => break,
                Some(None) => break 'outer,
                Some(Some(part)) => {
                    let base = run_pages.len() as u64;
                    run_pages.extend_from_slice(&part.pages);
                    packed.extend(
                        part.hashes
                            .iter()
                            .zip(&part.page_idx)
                            .map(|(&h, &p)| (u64::from(h) << 16) | (base + u64::from(p))),
                    );
                    cur = part.next;
                    run_next = cur;
                }
            }
        }
    }
    packed.sort_unstable();
    let hashes: Vec<u32> = packed.iter().map(|&k| (k >> 16) as u32).collect();
    let page_idx: Vec<u16> = packed.iter().map(|&k| k as u16).collect();
    let run = Rc::new(PointRun { next: run_next, pages: run_pages, hashes, page_idx });
    if !run.hashes.is_empty() {
        let max_bytes = sift_cache_scan_bytes() / 8 * 5;
        RUN_CACHE.with(|cell| cell.borrow_mut().insert(key, Rc::clone(&run), max_bytes));
    }
    Ok(run)
}
pub unsafe fn sift_rs_col_delta_index_pages(
    rel: *mut HostRel,
    part_id: u32,
    head: u32,
    added: c_int,
) -> Result<(), SiftError> {
    if sift_cache_limit_bytes() == 0 {
        return Ok(());
    }
    let mut pages = ChainPages::new(rel, part_id, 0);
    let mut cur = pages.checked(head, 0)?;
    let stop = (cur.left as i32 - added).max(0) as u32;
    while cur.left > stop {
        let key = RunKey { loc: pages.loc, page_gen: cur.page_gen, blk: cur.blk, left: cur.left };
        let cached = RUN_CACHE.with(|c| c.borrow().get(&key).map(|r| r.next));
        let next = match cached {
            Some(n) => n,
            None => build_run(&mut pages, cur, key)?.next,
        };
        if next.left == cur.left {
            break;
        }
        cur = next;
    }
    Ok(())
}
pub unsafe fn sift_rs_col_delta_point(
    rel: *mut HostRel,
    part_id: u32,
    tv: *const c_void,
    ver: u64,
    target_ptr: *mut CSiftColDeltaTarget,
    ops: *const c_void,
    collector: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut tvi = CPointTailView {
            anchor: crate::cd::xlog::CSiftColDeltaAnchor::default(),
            cd_entries: ptr::null(),
            cd_cov: ptr::null(),
            ncd_cov: 0,
            cd_cov_complete: false,
        };
        cdp_tv_info(tv.cast(), &mut tvi);
        let target = *target_ptr;
        let reverse = target.part_gen == 0;
        let indexed = tvi.anchor.npages > SIFT_CDDIR_FLAT_PAGES && sift_cache_limit_bytes() > 0;
        let mut head_blk = INVALID_BLOCK_NUMBER;
        let pages = ChainPages::new(rel, part_id, ver);
        let mut lookup = Lookup { pages, reverse, target: &mut *target_ptr, ops, collector };
        let mut owned_dir = None;
        let mut wanted_pages: Option<(&[CSiftColDeltaDirEntry], Vec<usize>)> = None;
        if !reverse
            && tvi.anchor.npages > 0
            && (!tvi.cd_entries.is_null() || (tvi.anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0)
        {
            if tvi.cd_entries.is_null() {
                owned_dir = Some(cdp_chain_dir_try(rel, part_id, ver, &tvi.anchor)?);
            }
            let (entries, cov, cov_complete) = match &owned_dir {
                Some(dir) => (&dir.entries[..], &dir.cov[..], dir.cov_complete),
                None => (
                    opt_slice(tvi.cd_entries, usize::from(tvi.anchor.npages)),
                    opt_slice(tvi.cd_cov, tvi.ncd_cov as usize),
                    tvi.cd_cov_complete,
                ),
            };
            head_blk = entries.last().map_or(INVALID_BLOCK_NUMBER, |e| e.blkno);
            if cov_complete {
                let granule = target.granule_id;
                let prune = CSiftColDeltaPrune {
                    part_gen: target.part_gen,
                    by_granule: true,
                    granule_lo: granule,
                    granule_hi: granule,
                    attnum_bloom: u64::from(collector.is_null()),
                };
                let mut wanted = vec![0u8; entries.len()];
                if tvi.anchor.npages > 0 {
                    cov_mark_pages(cov, target.part_gen, true, granule, granule, &mut wanted);
                }
                let wanted: Vec<usize> = (0..entries.len())
                    .filter(|&i| wanted[i] != 0 && sift_cddir_entry_wanted(&entries[i], &prune))
                    .collect();
                if wanted.is_empty() {
                    cdp_inc_v2_neg();
                    return Ok(());
                }
                if !indexed || wanted.len() <= usize::from(SIFT_CDDIR_FLAT_PAGES) {
                    for &i in wanted.iter().rev() {
                        if lookup.answered() {
                            break;
                        }
                        lookup.visit(entries[i].blkno, i as u32 + 1)?;
                    }
                    return Ok(());
                }
                wanted_pages = Some((entries, wanted));
            }
        }
        let q_hash = if reverse {
            tid_hash(target.tid)
        } else {
            row_hash(target.part_gen, target.granule_id, target.row_ordinal)
        };
        if head_blk == INVALID_BLOCK_NUMBER {
            cdp_read_dir_head_try(rel, part_id, ver, tv.cast(), &mut head_blk)?;
        }
        let mut cur = lookup.visit(head_blk, u32::from(tvi.anchor.npages))?;
        while cur.left != 0 && !lookup.answered() {
            if let Some((entries, ref wanted)) = wanted_pages {
                let rem = wanted.partition_point(|&i| i < cur.left as usize);
                if rem == 0 {
                    break;
                }
                if rem <= usize::from(SIFT_CDDIR_FLAT_PAGES) {
                    for &i in wanted[..rem].iter().rev() {
                        if lookup.answered() {
                            break;
                        }
                        lookup.visit(entries[i].blkno, i as u32 + 1)?;
                    }
                    break;
                }
                let hi_w = wanted[rem - 1];
                let stop = (cur.left & cur.left.saturating_sub(1)) as usize;
                if hi_w < stop {
                    cur = lookup.visit(entries[hi_w].blkno, hi_w as u32 + 1)?;
                    continue;
                }
            }
            let next = if indexed {
                let key = RunKey { loc: lookup.pages.loc, page_gen: cur.page_gen, blk: cur.blk, left: cur.left };
                let cached = RUN_CACHE.with(|c| c.borrow().get(&key).cloned());
                let run = match cached {
                    Some(r) => r,
                    None => build_run(&mut lookup.pages, cur, key)?,
                };
                let w_slice = wanted_pages.as_ref().map(|(_, w)| &w[..]);
                lookup.match_run(&run, q_hash, w_slice)?;
                run.next
            } else {
                cur
            };
            cur = if next.left == cur.left { lookup.visit(cur.prev, cur.left)? } else { next };
        }
        Ok(())
    }
}
