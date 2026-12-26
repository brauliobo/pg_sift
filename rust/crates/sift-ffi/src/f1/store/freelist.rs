//! Live C-ABI cutover for `src/core/f1/freelist/alloc.c` (deleted), backed by `sift-f1-store`.

pub(crate) use crate::f1::store::shims::{
    sift_f1c_apply_free_page, sift_f1c_extend_try, sift_f1c_fl_walk_try, sift_f1c_horizon_try,
    sift_f1c_init_new_pages_try, sift_f1c_lock_meta_try, sift_f1c_meta_hwm_head,
    sift_f1c_meta_set_fl_hwm_try, sift_f1c_read_locked_try, sift_f1c_rel_nblocks_try,
    sift_f1c_rel_truncate_inval_try, sift_f1c_take_free_try, sift_f1c_unlock_release_buf,
    sift_f1c_wal_conflict_try, sift_f1c_write_fl_chain_try,
};
use crate::f1::store::store::rel_name;
use crate::guard::host_try;
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::pg::INVALID_BUFFER;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::{SIFT_DIRECTORY_BLKNO, SIFT_FREELIST_CAP, SiftPageType};

use crate::f1::common::corrupt_index_err;
use crate::f1::common::invariant_err;
use crate::f1::common::limit_err;
use crate::f1::common::pg_alloc_u8 as pg_alloc;
use crate::f1::core::freelist_profile::{space_exclusive, space_limit, space_written};
use crate::f1::store::types::CSiftExtent;
use crate::f1::store::types::CSiftFreeExtent;

const FIRST_DATA_BLKNO: u32 = SIFT_DIRECTORY_BLKNO + 1;
pub(crate) use crate::abi::consts::BUFFER_LOCK_EXCLUSIVE;
pub(crate) use crate::abi::consts::BUFFER_LOCK_SHARE;
use crate::abi::consts::MAX_BLOCK_NUMBER;

thread_local! {
    pub(crate) static CUT_ONLINE: Cell<bool> = const { Cell::new(false) };
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFreePlan {
    pub ext: *mut CSiftFreeExtent,
    pub n: i32,
    pub flbuf: i32,
    pub newhead: u32,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CFreePageView {
    pub(crate) blk: u32,
    pub(crate) n: u32,
    pub(crate) ext: *const CSiftFreeExtent,
}

unsafe extern "C" {

    pub(crate) fn sift_in_vacuum() -> bool;
}

#[inline]
pub(crate) fn is_space_exclusive() -> bool {
    space_exclusive.load(core::sync::atomic::Ordering::Relaxed)
}

#[inline]
pub(crate) fn get_space_limit() -> u32 {
    space_limit.load(core::sync::atomic::Ordering::Relaxed)
}

#[allow(dead_code)]
#[inline]
pub(crate) fn set_space_limit(lim: u32) {
    space_limit.store(lim, core::sync::atomic::Ordering::Relaxed);
}

#[allow(dead_code)]
#[inline]
pub(crate) fn add_space_written(delta: u64) {
    space_written.fetch_add(delta, core::sync::atomic::Ordering::Relaxed);
}

#[inline]
fn space_fits(e: &CSiftFreeExtent, min: u32, limit: u32) -> bool {
    e.nblocks >= min && e.start < limit && min <= limit - e.start
}

fn reusable(
    index: *mut c_void,
    safexid: u64,
    horizon: &mut u64,
) -> Result<bool, sift_host::SiftError> {
    if safexid == 0 || is_space_exclusive() {
        return Ok(true);
    }
    if *horizon == 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: queries GlobalVis horizon under SIFT_HOST_TRY.
            unsafe { sift_f1c_horizon_try(index, horizon, eb) }
        })?;
    }
    Ok(safexid < *horizon)
}

fn take_free(index: *mut c_void, blk: u32, idx: i32, n: u32) -> Result<u32, sift_host::SiftError> {
    let mut start = INVALID_BLOCK_NUMBER;
    crate::guard::host_try(|eb| {
        // SAFETY: takes `n` blocks from freelist page under SIFT_HOST_TRY.
        unsafe { sift_f1c_take_free_try(index, blk, idx, n, &mut start, eb) }
    })?;
    Ok(start)
}

pub(crate) fn extend_rel(
    index: *mut c_void,
    metabuf: i32,
    n: u32,
    ptype: u16,
    generation: u64,
) -> Result<(u32, i32), sift_host::SiftError> {
    let mut hwm = 0u32;
    let mut fl_head = 0u32;
    // SAFETY: reads `high_water` from locked `metabuf`.
    unsafe { sift_f1c_meta_hwm_head(metabuf, &mut hwm, &mut fl_head) };
    if u64::from(hwm) + u64::from(n) > u64::from(MAX_BLOCK_NUMBER) {
        return Err(limit_err(
            format!(
                "sift index \"{}\" cannot grow past {MAX_BLOCK_NUMBER} blocks",
                rel_name(index)
            ),
            "",
            "A relation holds at most 32 TB with 8 kB blocks: partition the table so that each index stays below it.",
        ));
    }
    let mut first = INVALID_BLOCK_NUMBER;
    let mut buf = INVALID_BUFFER;
    crate::guard::host_try(|eb| {
        // SAFETY: extends relation and logs full image of new last block under SIFT_HOST_TRY.
        unsafe {
            sift_f1c_extend_try(
                index, metabuf, n, ptype, generation, &mut first, &mut buf, eb,
            )
        }
    })?;
    Ok((first, buf))
}

fn extend_free(index: *mut c_void, metabuf: i32, n: u32) -> Result<u32, sift_host::SiftError> {
    let (first, buf) = extend_rel(index, metabuf, n, SiftPageType::Free as u16, 0)?;
    // SAFETY: releases extended buffer.
    unsafe { sift_f1c_unlock_release_buf(buf) };
    Ok(first)
}

struct FreePick {
    index: *mut c_void,
    want: u32,
    min: u32,
    limit: u32,
    blk: u32,
    idx: i32,
    nblocks: u32,
    start: u32,
    safexid: u64,
    horizon: u64,
    err: Option<sift_host::SiftError>,
}

fn walk_reusable_extents(
    view: *const CFreePageView,
    index: *mut c_void,
    horizon: &mut u64,
    err_slot: &mut Option<sift_host::SiftError>,
    mut keep: impl FnMut(&CSiftFreeExtent) -> bool,
    mut visit: impl FnMut(u32, usize, &CSiftFreeExtent) -> bool,
) -> bool {
    // SAFETY: valid callback arguments from `sift_f1c_fl_walk_try`.
    let v = unsafe { &*view };
    // SAFETY: caller guarantees `v.ext` holds `v.n as usize` readable elements when non-null.
    let exts = unsafe { crate::guard::opt_slice(v.ext, v.n as usize) };
    for (i, e) in exts.iter().enumerate() {
        if !keep(e) {
            continue;
        }
        match reusable(index, e.safexid, horizon) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(err) => {
                *err_slot = Some(err);
                return false;
            }
        }
        if !visit(v.blk, i, e) {
            return false;
        }
    }
    true
}

extern "C" fn pick_free_cb(view: *const CFreePageView, ctx: *mut c_void) -> bool {
    // SAFETY: valid `FreePick` pointer passed by caller.
    let p = unsafe { &mut *ctx.cast::<FreePick>() };
    let (min, want, limit) = (p.min, p.want, p.limit);
    walk_reusable_extents(
        view,
        p.index,
        &mut p.horizon,
        &mut p.err,
        |e| e.nblocks >= min,
        |blk, i, e| {
            let better = if limit != INVALID_BLOCK_NUMBER {
                space_fits(e, min, limit) && (p.idx < 0 || e.start < p.start)
            } else if e.nblocks >= want {
                p.nblocks < want || e.start < p.start
            } else {
                p.nblocks < want && e.nblocks > p.nblocks
            };
            if better {
                p.blk = blk;
                p.idx = i as i32;
                p.nblocks = e.nblocks;
                p.start = e.start;
                p.safexid = e.safexid;
            }
            true
        },
    )
}

fn fl_walk<T>(
    index: *mut c_void,
    metabuf: i32,
    cb: extern "C" fn(*const CFreePageView, *mut c_void) -> bool,
    ctx: &mut T,
) -> Result<(), sift_host::SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: walks freelist chain under SIFT_HOST_TRY.
        unsafe { sift_f1c_fl_walk_try(index, metabuf, cb, (ctx as *mut T).cast::<c_void>(), eb) }
    })
}

fn pick_and_take_free(
    index: *mut c_void,
    metabuf: i32,
    want: u32,
    min: u32,
    limit: u32,
    check_exclusive: bool,
    got: &mut u32,
) -> Result<u32, sift_host::SiftError> {
    let mut p = FreePick {
        index,
        want,
        min,
        limit,
        blk: INVALID_BLOCK_NUMBER,
        idx: -1,
        nblocks: 0,
        start: 0,
        safexid: 0,
        horizon: 0,
        err: None,
    };
    fl_walk(index, metabuf, pick_free_cb, &mut p)?;
    if let Some(err) = p.err {
        return Err(err);
    }
    if check_exclusive && is_space_exclusive() && limit != INVALID_BLOCK_NUMBER && p.idx < 0 {
        return Err(invariant_err(
            "sift: relocation reservation no longer fits below its planned end",
        ));
    }
    if p.idx < 0 {
        return Ok(INVALID_BLOCK_NUMBER);
    }
    let avail = if check_exclusive {
        p.nblocks
    } else {
        p.nblocks.min(limit - p.start)
    };
    *got = want.min(avail);
    if p.safexid != 0 && !is_space_exclusive() {
        crate::guard::host_try(|eb2| {
            // SAFETY: logs standby snapshot conflict under SIFT_HOST_TRY.
            unsafe { sift_f1c_wal_conflict_try(index, p.blk, p.safexid, eb2) }
        })?;
    }
    take_free(index, p.blk, p.idx, *got)
}

pub(crate) fn reuse_blocks(
    index: *mut c_void,
    metabuf: i32,
    want: u32,
    min: u32,
    got: &mut u32,
) -> Result<u32, sift_host::SiftError> {
    pick_and_take_free(index, metabuf, want, min, get_space_limit(), true, got)
}

pub(crate) fn alloc_blocks_rs(
    index: *mut c_void,
    metabuf: i32,
    want: u32,
    min: u32,
    got: &mut u32,
) -> Result<u32, sift_host::SiftError> {
    let first = reuse_blocks(index, metabuf, want, min, got)?;
    if first != INVALID_BLOCK_NUMBER {
        return Ok(first);
    }
    *got = want;
    extend_free(index, metabuf, want)
}

pub(crate) fn alloc_blocks_below_rs(
    index: *mut c_void,
    metabuf: i32,
    want: u32,
    min: u32,
    limit: u32,
    got: &mut u32,
) -> Result<u32, sift_host::SiftError> {
    pick_and_take_free(index, metabuf, want, min, limit, false, got)
}

struct FreeCountBelow {
    index: *mut c_void,
    limit: u32,
    need: u64,
    found: u64,
    horizon: u64,
    err: Option<sift_host::SiftError>,
}

extern "C" fn count_free_below_cb(view: *const CFreePageView, ctx: *mut c_void) -> bool {
    // SAFETY: valid `FreeCountBelow` pointer.
    let c = unsafe { &mut *ctx.cast::<FreeCountBelow>() };
    let (limit, need) = (c.limit, c.need);
    walk_reusable_extents(
        view,
        c.index,
        &mut c.horizon,
        &mut c.err,
        |e| e.start < limit,
        |_, _, e| {
            c.found += u64::from(e.nblocks.min(limit - e.start));
            c.found < need
        },
    )
}

pub(crate) fn free_blocks_below_rs(
    index: *mut c_void,
    metabuf: i32,
    limit: u32,
    need: u64,
) -> Result<bool, sift_host::SiftError> {
    if need == 0 {
        return Ok(true);
    }
    let mut c = FreeCountBelow {
        index,
        limit,
        need,
        found: 0,
        horizon: 0,
        err: None,
    };
    fl_walk(index, metabuf, count_free_below_cb, &mut c)?;
    if let Some(err) = c.err {
        return Err(err);
    }
    Ok(c.found >= c.need)
}

fn write_free_pages(
    index: *mut c_void,
    metabuf: i32,
    ext: &[CSiftFreeExtent],
) -> Result<u32, sift_host::SiftError> {
    let k = ext.len().div_ceil(SIFT_FREELIST_CAP);
    let mut blks = Vec::with_capacity(k);
    let mut got = 0u32;
    for _ in 0..k {
        blks.push(alloc_blocks_rs(index, metabuf, 1, 1, &mut got)?);
    }
    let mut hwm = 0u32;
    let mut fl_head = INVALID_BLOCK_NUMBER;
    // SAFETY: reads `freelist_head` from locked `metabuf`.
    unsafe { sift_f1c_meta_hwm_head(metabuf, &mut hwm, &mut fl_head) };
    crate::guard::host_try(|eb| {
        // SAFETY: writes and logs freelist pages under SIFT_HOST_TRY.
        unsafe {
            sift_f1c_write_fl_chain_try(
                index,
                blks.as_ptr(),
                k as i32,
                ext.as_ptr(),
                ext.len() as i32,
                fl_head,
                eb,
            )
        }
    })?;
    Ok(blks[0])
}

struct FreeScan {
    have: Vec<CSiftFreeExtent>,
    room: u32,
    need: usize,
}

extern "C" fn scan_free_cb(view: *const CFreePageView, ctx: *mut c_void) -> bool {
    // SAFETY: valid callback arguments.
    let v = unsafe { &*view };
    // SAFETY: valid `FreeScan` pointer.
    let s = unsafe { &mut *ctx.cast::<FreeScan>() };
    if s.room == INVALID_BLOCK_NUMBER && SIFT_FREELIST_CAP.saturating_sub(v.n as usize) >= s.need {
        s.room = v.blk;
    }
    if v.n > 0 && !v.ext.is_null() {
        // SAFETY: `v.ext` holds `v.n` freelist extents.
        let slice = unsafe { slice::from_raw_parts(v.ext, v.n as usize) };
        s.have.extend_from_slice(slice);
    }
    s.have.push(CSiftFreeExtent {
        start: v.blk,
        nblocks: 1,
        safexid: 0,
    });
    true
}

pub(crate) fn prepare_free_rs(
    index: *mut c_void,
    metabuf: i32,
    release: &[CSiftExtent],
    safexid: u64,
    plan: &mut CFreePlan,
) -> Result<(), sift_host::SiftError> {
    let mut hwm = 0u32;
    let mut fl_head = 0u32;
    // SAFETY: reads `high_water` from locked `metabuf`.
    unsafe { sift_f1c_meta_hwm_head(metabuf, &mut hwm, &mut fl_head) };
    let mut rel = release.to_vec();
    rel.sort_unstable_by_key(|e| e.start);

    let mut coalesced: Vec<CSiftFreeExtent> = Vec::with_capacity(rel.len());
    for e in &rel {
        if e.nblocks == 0
            || e.start < FIRST_DATA_BLKNO
            || u64::from(e.start) + u64::from(e.nblocks) > u64::from(hwm)
        {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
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
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!("Block {} is released twice.", e.start),
                ));
            }
            if last.start + last.nblocks == e.start {
                last.nblocks += e.nblocks;
                continue;
            }
        }
        coalesced.push(CSiftFreeExtent {
            start: e.start,
            nblocks: e.nblocks,
            safexid,
        });
    }

    let mut scan = FreeScan {
        have: Vec::new(),
        room: INVALID_BLOCK_NUMBER,
        need: coalesced.len(),
    };
    crate::guard::host_try(|eb| {
        // SAFETY: walks freelist chain under SIFT_HOST_TRY.
        unsafe {
            sift_f1c_fl_walk_try(
                index,
                metabuf,
                scan_free_cb,
                (&mut scan as *mut FreeScan).cast::<c_void>(),
                eb,
            )
        }
    })?;

    let n = coalesced.len();
    for h in &scan.have {
        let mut lo = 0usize;
        let mut hi = n;
        let hend = h.start + h.nblocks;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if coalesced[mid].start < hend {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo > 0 && coalesced[lo - 1].start + coalesced[lo - 1].nblocks > h.start {
            let blk = coalesced[lo - 1].start.max(h.start);
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!("Block {blk} is released twice."),
            ));
        }
    }

    // SAFETY: allocates `plan.ext` in CurrentMemoryContext (matches C callers).
    let dst = unsafe {
        pg_alloc(
            ptr::null_mut(),
            n.max(1) * size_of::<CSiftFreeExtent>(),
            false,
        )
    }?
    .cast::<CSiftFreeExtent>();
    if n > 0 {
        // SAFETY: `dst` holds `n` elements.
        unsafe { ptr::copy_nonoverlapping(coalesced.as_ptr(), dst, n) };
    }
    plan.ext = dst;
    plan.n = n as i32;

    if scan.room != INVALID_BLOCK_NUMBER {
        let mut flbuf = INVALID_BUFFER;
        crate::guard::host_try(|eb2| {
            // SAFETY: locks target freelist page exclusively under SIFT_HOST_TRY.
            unsafe {
                sift_f1c_read_locked_try(index, scan.room, BUFFER_LOCK_EXCLUSIVE, &mut flbuf, eb2)
            }
        })?;
        plan.flbuf = flbuf;
    } else {
        plan.newhead = write_free_pages(index, metabuf, &coalesced)?;
    }
    Ok(())
}

pub(crate) struct RsFreeChain {
    pub ext: Vec<CSiftFreeExtent>,
    pub pages: Vec<u32>,
    pub cleared: i32,
    pub newest: u64,
    pub index: *mut c_void,
    pub horizon: u64,
    pub err: Option<sift_host::SiftError>,
}

extern "C" fn collect_chain_cb(view: *const CFreePageView, ctx: *mut c_void) -> bool {
    // SAFETY: valid callback arguments.
    let v = unsafe { &*view };
    // SAFETY: valid `RsFreeChain` pointer.
    let c = unsafe { &mut *ctx.cast::<RsFreeChain>() };
    // SAFETY: caller guarantees `v.ext` holds `v.n as usize` readable elements when non-null.
    let exts = unsafe { crate::guard::opt_slice(v.ext, v.n as usize) };
    for &raw in exts {
        let mut e = raw;
        if e.safexid != 0 {
            match reusable(c.index, e.safexid, &mut c.horizon) {
                Ok(true) => {
                    if c.newest == 0 || c.newest < e.safexid {
                        c.newest = e.safexid;
                    }
                    e.safexid = 0;
                    c.cleared += 1;
                }
                Ok(false) => {}
                Err(err) => {
                    c.err = Some(err);
                    return false;
                }
            }
        }
        c.ext.push(e);
    }
    c.pages.push(v.blk);
    true
}

pub(crate) fn read_chain_rs(
    index: *mut c_void,
    metabuf: i32,
    horizon: u64,
) -> Result<RsFreeChain, sift_host::SiftError> {
    let mut c = RsFreeChain {
        ext: Vec::new(),
        pages: Vec::new(),
        cleared: 0,
        newest: 0,
        index,
        horizon,
        err: None,
    };
    fl_walk(index, metabuf, collect_chain_cb, &mut c)?;
    if let Some(err) = c.err {
        return Err(err);
    }
    Ok(c)
}

pub(crate) fn coalesce_exts(ext: &mut Vec<CSiftFreeExtent>) {
    if ext.len() > 1 {
        ext.sort_unstable_by_key(|e| e.start);
    }
    let mut m = 0usize;
    for i in 0..ext.len() {
        let cur = ext[i];
        if m > 0
            && ext[m - 1].safexid == 0
            && cur.safexid == 0
            && ext[m - 1].start + ext[m - 1].nblocks == cur.start
        {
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
        c.ext.push(CSiftFreeExtent {
            start: p,
            nblocks: 1,
            safexid: 0,
        });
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

pub(crate) fn rewrite_chain(
    index: *mut c_void,
    metabuf: i32,
    c: &mut RsFreeChain,
    trim: bool,
) -> Result<u32, sift_host::SiftError> {
    let mut hwm = 0u32;
    let mut fl_head = 0u32;
    // SAFETY: reads `high_water` from locked `metabuf`.
    unsafe { sift_f1c_meta_hwm_head(metabuf, &mut hwm, &mut fl_head) };
    coalesce_exts(&mut c.ext);
    let k = (c.ext.len() + c.pages.len()).div_ceil(SIFT_FREELIST_CAP);
    let mut blks = Vec::with_capacity(k);
    let mut j = 0usize;
    for _ in 0..k {
        while j < c.ext.len() && (c.ext[j].safexid != 0 || c.ext[j].nblocks == 0) {
            j += 1;
        }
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
        // SAFETY: logs standby snapshot conflict under SIFT_HOST_TRY.
        host_try(|eb| unsafe {
            sift_f1c_wal_conflict_try(index, INVALID_BLOCK_NUMBER, c.newest, eb)
        })?;
    }
    crate::guard::host_try(|eb2| {
        // SAFETY: writes rewritten freelist chain under SIFT_HOST_TRY.
        unsafe {
            sift_f1c_write_fl_chain_try(
                index,
                blks.as_ptr(),
                k as i32,
                c.ext.as_ptr(),
                c.ext.len() as i32,
                INVALID_BLOCK_NUMBER,
                eb2,
            )
        }
    })?;
    // SAFETY: switches `freelist_head` (and `high_water` if `trim`) atomically under SIFT_HOST_TRY.
    host_try(|eb| unsafe {
        sift_f1c_meta_set_fl_hwm_try(index, metabuf, blks[0], trim, newhwm, eb)
    })?;
    Ok(newhwm)
}
