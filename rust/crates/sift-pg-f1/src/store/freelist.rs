pub(crate) use crate::abi::consts::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE};
use crate::abi::consts::{FIRST_DATA_BLKNO, MAX_BLOCK_NUMBER};
use crate::common::{invariant_err, limit_err};
use crate::core::freelist_profile::{SPACE_EXCLUSIVE, SPACE_LIMIT, SPACE_WRITTEN};
use crate::store::fl::try_freelist_walk;
pub(crate) use crate::store::shims::{
    sift_f1c_apply_free_page, sift_f1c_extend_try, sift_f1c_horizon_try, sift_f1c_init_new_pages_try,
    sift_f1c_lock_meta_try, sift_f1c_meta_hwm_head, sift_f1c_meta_set_fl_hwm_try, sift_f1c_read_locked_try,
    sift_f1c_rel_nblocks_try, sift_f1c_rel_truncate_inval_try, sift_f1c_take_free_try, sift_f1c_unlock_release_buf,
    sift_f1c_wal_conflict_try, sift_f1c_write_fl_chain_try,
};
use crate::store::store::{rel_name, store_corrupt};
use crate::store::types::{CSiftExtent, CSiftFreeExtent};
use core::cell::Cell;
use sift_abi::HostRel;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f1_store::dir_substrate::wire::{SIFT_FREELIST_CAP, SiftPageType};
use sift_host::SiftError;
sift_pg_base::pg_backend_local! {
    pub(crate) static CUT_ONLINE: Cell<bool> = const { Cell::new(false) };
}
#[derive(Clone, Debug)]
pub struct CFreePlan {
    pub ext: Vec<CSiftFreeExtent>,
    pub flbuf: i32,
    pub newhead: u32,
}
impl Default for CFreePlan {
    fn default() -> Self {
        Self { ext: Vec::new(), flbuf: INVALID_BUFFER, newhead: INVALID_BLOCK_NUMBER }
    }
}
pub(crate) use sift_pg_base::pg::externs::sift_in_vacuum;
#[inline]
pub(crate) fn is_space_exclusive() -> bool {
    SPACE_EXCLUSIVE.load(core::sync::atomic::Ordering::Relaxed)
}
#[inline]
pub(crate) fn get_space_limit() -> u32 {
    SPACE_LIMIT.load(core::sync::atomic::Ordering::Relaxed)
}
#[inline]
pub(crate) fn set_space_limit(lim: u32) {
    SPACE_LIMIT.store(lim, core::sync::atomic::Ordering::Relaxed);
}
#[inline]
pub(crate) fn add_space_written(delta: u64) {
    SPACE_WRITTEN.fetch_add(delta, core::sync::atomic::Ordering::Relaxed);
}
#[inline]
fn space_fits(e: &CSiftFreeExtent, min: u32, limit: u32) -> bool {
    e.nblocks >= min && e.start < limit && min <= limit - e.start
}
fn reusable(index: &HostRel, safexid: u64, horizon: &mut u64) -> Result<bool, SiftError> {
    if safexid == 0 || is_space_exclusive() {
        return Ok(true);
    }
    if *horizon == 0 {
        *horizon = sift_f1c_horizon_try(index)?;
    }
    Ok(safexid < *horizon)
}
fn take_free(index: &HostRel, blk: u32, idx: i32, n: u32) -> Result<u32, SiftError> {
    unsafe { sift_f1c_take_free_try(index, blk, idx, n) }
}
pub(crate) fn extend_rel(
    index: &HostRel,
    metabuf: i32,
    n: u32,
    ptype: u16,
    generation: u64,
) -> Result<(u32, i32), SiftError> {
    let (hwm, _) = sift_f1c_meta_hwm_head(metabuf);
    if u64::from(hwm) + u64::from(n) > u64::from(MAX_BLOCK_NUMBER) {
        return Err(limit_err(
            format!("sift index \"{}\" cannot grow past {MAX_BLOCK_NUMBER} blocks", rel_name(index)),
            "",
            "A relation holds at most 32 TB with 8 kB blocks: partition the table so that each index stays below it.",
        ));
    }
    unsafe { sift_f1c_extend_try(index, metabuf, n, ptype, generation) }
}
fn extend_free(index: &HostRel, metabuf: i32, n: u32) -> Result<u32, SiftError> {
    let (first, buf) = extend_rel(index, metabuf, n, SiftPageType::Free as u16, 0)?;
    sift_f1c_unlock_release_buf(buf);
    Ok(first)
}
fn walk_reusable_extents(
    blk: u32,
    exts: &[CSiftFreeExtent],
    index: &HostRel,
    horizon: &mut u64,
    mut keep: impl FnMut(&CSiftFreeExtent) -> bool,
    mut visit: impl FnMut(u32, usize, &CSiftFreeExtent) -> bool,
) -> Result<bool, SiftError> {
    for (i, e) in exts.iter().enumerate() {
        if !keep(e) || !reusable(index, e.safexid, horizon)? {
            continue;
        }
        if !visit(blk, i, e) {
            return Ok(false);
        }
    }
    Ok(true)
}
fn pick_and_take_free(
    index: &HostRel,
    metabuf: i32,
    want: u32,
    min: u32,
    limit: u32,
    check_exclusive: bool,
    got: &mut u32,
) -> Result<u32, SiftError> {
    let (mut best_blk, mut best_idx, mut best_nblocks, mut best_start, mut best_safexid) =
        (INVALID_BLOCK_NUMBER, -1i32, 0u32, 0u32, 0u64);
    let mut horizon = 0u64;
    try_freelist_walk(index, metabuf, |blk, exts| {
        walk_reusable_extents(
            blk,
            exts,
            index,
            &mut horizon,
            |e| e.nblocks >= min,
            |blk, i, e| {
                let better = if limit != INVALID_BLOCK_NUMBER {
                    space_fits(e, min, limit) && (best_idx < 0 || e.start < best_start)
                } else if e.nblocks >= want {
                    best_nblocks < want || e.start < best_start
                } else {
                    best_nblocks < want && e.nblocks > best_nblocks
                };
                if better {
                    best_blk = blk;
                    best_idx = i as i32;
                    best_nblocks = e.nblocks;
                    best_start = e.start;
                    best_safexid = e.safexid;
                }
                true
            },
        )
    })?;
    if check_exclusive && is_space_exclusive() && limit != INVALID_BLOCK_NUMBER && best_idx < 0 {
        return Err(invariant_err("sift: relocation reservation no longer fits below its planned end"));
    }
    if best_idx < 0 {
        return Ok(INVALID_BLOCK_NUMBER);
    }
    let avail = if check_exclusive { best_nblocks } else { best_nblocks.min(limit - best_start) };
    *got = want.min(avail);
    if best_safexid != 0 && !is_space_exclusive() {
        sift_f1c_wal_conflict_try(index, best_blk, best_safexid)?;
    }
    take_free(index, best_blk, best_idx, *got)
}
pub(crate) fn reuse_blocks(
    index: &HostRel,
    metabuf: i32,
    want: u32,
    min: u32,
    got: &mut u32,
) -> Result<u32, SiftError> {
    pick_and_take_free(index, metabuf, want, min, get_space_limit(), true, got)
}
pub(crate) fn alloc_blocks_rs(
    index: &HostRel,
    metabuf: i32,
    want: u32,
    min: u32,
    got: &mut u32,
) -> Result<u32, SiftError> {
    let first = reuse_blocks(index, metabuf, want, min, got)?;
    if first != INVALID_BLOCK_NUMBER {
        return Ok(first);
    }
    *got = want;
    extend_free(index, metabuf, want)
}
pub(crate) fn alloc_blocks_below_rs(
    index: &HostRel,
    metabuf: i32,
    want: u32,
    min: u32,
    limit: u32,
    got: &mut u32,
) -> Result<u32, SiftError> {
    pick_and_take_free(index, metabuf, want, min, limit, false, got)
}
pub(crate) fn free_blocks_below_rs(index: &HostRel, metabuf: i32, limit: u32, need: u64) -> Result<bool, SiftError> {
    if need == 0 {
        return Ok(true);
    }
    let (mut found, mut horizon) = (0u64, 0u64);
    try_freelist_walk(index, metabuf, |blk, exts| {
        walk_reusable_extents(
            blk,
            exts,
            index,
            &mut horizon,
            |e| e.start < limit,
            |_, _, e| {
                found += u64::from(e.nblocks.min(limit - e.start));
                found < need
            },
        )
    })?;
    Ok(found >= need)
}
fn write_free_pages(index: &HostRel, metabuf: i32, ext: &[CSiftFreeExtent]) -> Result<u32, SiftError> {
    let k = ext.len().div_ceil(SIFT_FREELIST_CAP);
    let mut blks = Vec::with_capacity(k);
    let mut got = 0u32;
    for _ in 0..k {
        blks.push(alloc_blocks_rs(index, metabuf, 1, 1, &mut got)?);
    }
    let (_, fl_head) = sift_f1c_meta_hwm_head(metabuf);
    sift_f1c_write_fl_chain_try(index, &blks, ext, fl_head)?;
    Ok(blks[0])
}
pub(crate) fn prepare_free_rs(
    index: &HostRel,
    metabuf: i32,
    release: &[CSiftExtent],
    safexid: u64,
    plan: &mut CFreePlan,
) -> Result<(), SiftError> {
    let (hwm, _) = sift_f1c_meta_hwm_head(metabuf);
    let mut rel = release.to_vec();
    sift_host::sort::sort_unstable_by_key(&mut rel[..], |e| e.start);
    let mut coalesced: Vec<CSiftFreeExtent> = Vec::with_capacity(rel.len());
    for e in &rel {
        if e.nblocks == 0 || e.start < FIRST_DATA_BLKNO || u64::from(e.start) + u64::from(e.nblocks) > u64::from(hwm) {
            return Err(store_corrupt(
                index,
                format!(
                    "Released extent {}+{} lies outside blocks {FIRST_DATA_BLKNO}..{}.",
                    e.start,
                    e.nblocks,
                    hwm.saturating_sub(1)
                ),
            ));
        }
        if let Some(last) = coalesced.last_mut() {
            if last.start + last.nblocks > e.start {
                return Err(store_corrupt(index, format!("Block {} is released twice.", e.start)));
            }
            if last.start + last.nblocks == e.start {
                last.nblocks += e.nblocks;
                continue;
            }
        }
        coalesced.push(CSiftFreeExtent { start: e.start, nblocks: e.nblocks, safexid });
    }
    let mut have = Vec::new();
    let mut room = INVALID_BLOCK_NUMBER;
    let need = coalesced.len();
    try_freelist_walk(index, metabuf, |blk, exts| {
        if room == INVALID_BLOCK_NUMBER && SIFT_FREELIST_CAP.saturating_sub(exts.len()) >= need {
            room = blk;
        }
        have.extend_from_slice(exts);
        have.push(CSiftFreeExtent { start: blk, nblocks: 1, safexid: 0 });
        Ok(true)
    })?;
    for h in &have {
        let hend = h.start + h.nblocks;
        let lo = coalesced.partition_point(|e| e.start < hend);
        if lo > 0 && coalesced[lo - 1].start + coalesced[lo - 1].nblocks > h.start {
            let blk = coalesced[lo - 1].start.max(h.start);
            return Err(store_corrupt(index, format!("Block {blk} is released twice.")));
        }
    }
    if room != INVALID_BLOCK_NUMBER {
        plan.flbuf = sift_f1c_read_locked_try(index, room, BUFFER_LOCK_EXCLUSIVE)?;
    } else {
        plan.newhead = write_free_pages(index, metabuf, &coalesced)?;
    }
    plan.ext = coalesced;
    Ok(())
}
pub(crate) struct RsFreeChain {
    pub ext: Vec<CSiftFreeExtent>,
    pub pages: Vec<u32>,
    pub cleared: i32,
    pub newest: u64,
}
pub(crate) fn read_chain_rs(index: &HostRel, metabuf: i32, mut horizon: u64) -> Result<RsFreeChain, SiftError> {
    let mut c = RsFreeChain { ext: Vec::new(), pages: Vec::new(), cleared: 0, newest: 0 };
    try_freelist_walk(index, metabuf, |blk, exts| {
        for &raw in exts {
            let mut e = raw;
            if e.safexid != 0 && reusable(index, e.safexid, &mut horizon)? {
                if c.newest == 0 || c.newest < e.safexid {
                    c.newest = e.safexid;
                }
                e.safexid = 0;
                c.cleared += 1;
            }
            c.ext.push(e);
        }
        c.pages.push(blk);
        Ok(true)
    })?;
    Ok(c)
}
pub(crate) fn coalesce_exts(ext: &mut Vec<CSiftFreeExtent>) {
    if ext.len() > 1 {
        sift_host::sort::sort_unstable_by_key(&mut ext[..], |e| e.start);
    }
    let mut m = 0usize;
    for i in 0..ext.len() {
        let cur = ext[i];
        if m > 0 && ext[m - 1].safexid == 0 && cur.safexid == 0 && ext[m - 1].start + ext[m - 1].nblocks == cur.start {
            ext[m - 1].nblocks += cur.nblocks;
        } else {
            ext[m] = cur;
            m += 1;
        }
    }
    ext.truncate(m);
}
pub(crate) fn free_own_pages(c: &mut RsFreeChain) {
    for &p in &c.pages {
        c.ext.push(CSiftFreeExtent { start: p, nblocks: 1, safexid: 0 });
    }
    coalesce_exts(&mut c.ext);
}
pub(crate) fn free_tail(c: &RsFreeChain, hwm: u32) -> u32 {
    if let Some(last) = c.ext.last()
        && last.safexid == 0
        && last.start + last.nblocks == hwm
    {
        return last.start;
    }
    hwm
}
pub(crate) fn rewrite_chain(index: &HostRel, metabuf: i32, c: &mut RsFreeChain, trim: bool) -> Result<u32, SiftError> {
    let (hwm, _) = sift_f1c_meta_hwm_head(metabuf);
    coalesce_exts(&mut c.ext);
    let k = (c.ext.len() + c.pages.len()).div_ceil(SIFT_FREELIST_CAP);
    let mut blks = Vec::with_capacity(k);
    let mut j = 0usize;
    for _ in 0..k {
        j += c.ext[j..].iter().take_while(|e| e.safexid != 0 || e.nblocks == 0).count();
        if j == c.ext.len() && trim {
            c.ext.retain(|e| e.nblocks > 0);
            return Ok(INVALID_BLOCK_NUMBER);
        }
        if j == c.ext.len() {
            blks.push(extend_free(index, metabuf, 1)?);
        } else {
            let blk = c.ext[j].start;
            c.ext[j].start += 1;
            c.ext[j].nblocks -= 1;
            blks.push(blk);
        }
    }
    c.ext.retain(|e| e.nblocks > 0);
    free_own_pages(c);
    let mut newhwm = hwm;
    if trim {
        newhwm = free_tail(c, hwm);
        if newhwm == hwm {
            return Ok(INVALID_BLOCK_NUMBER);
        }
        c.ext.pop();
    }
    if c.cleared > 0 && !is_space_exclusive() {
        sift_f1c_wal_conflict_try(index, INVALID_BLOCK_NUMBER, c.newest)?;
    }
    sift_f1c_write_fl_chain_try(index, &blks, &c.ext, INVALID_BLOCK_NUMBER)?;
    unsafe { sift_f1c_meta_set_fl_hwm_try(index, metabuf, blks[0], trim, newhwm)? };
    Ok(newhwm)
}
