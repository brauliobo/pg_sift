use crate::store::host::StoreWal;
use crate::store::ops::prelude::*;
use crate::store::ops::{
    SIFT_FREELIST_CAP, SIFT_META_OFF_FL_HEAD, SIFT_META_OFF_HWM, fl_used, meta_ptr, try_lock_meta,
};
use sift_abi::HostRel;
use sift_abi::bytes::{PageBytes, put_u32_at, put_u64_at, u32_at};
use sift_pg_base::pg_leaf;
pub(crate) fn try_freelist_walk<F>(index: &HostRel, metabuf: i32, mut visit: F) -> Result<(), SiftError>
where
    F: FnMut(u32, &[CSiftFreeExtent]) -> Result<bool, SiftError>,
{
    unsafe {
        let mpage = buf_page_info(metabuf).page;
        let m = meta_ptr(mpage);
        let mut blk = ptr::read_unaligned(m.add(SIFT_META_OFF_FL_HEAD).cast::<u32>());
        let hwm = ptr::read_unaligned(m.add(SIFT_META_OFF_HWM).cast::<u32>());
        let mut hops = 0u32;
        while blk != INVALID_BLOCK_NUMBER {
            if blk < FIRST_DATA_BLKNO || blk >= hwm || hops >= hwm {
                let msg = format!("Free list chain reaches block {blk} after {hops} pages.");
                return try_raise_store_corrupt(index, &msg);
            }
            let (buf, page) = try_read_buf(index, blk, 1, PG_BUF_SHARE)?;
            let guard = LockedBuf::new(buf, page);
            try_check_page(index, buf, SIFT_PT_FREELIST, 0)?;
            let info = buf_page_info(buf);
            let fl = page.add(SIFT_PAGE_DATA_OFFSET);
            let next = ptr::read_unaligned(fl.cast::<u32>());
            let n = (ptr::read_unaligned(fl.add(4).cast::<u32>())) as usize;
            if n > SIFT_FREELIST_CAP || info.used != fl_used(n) {
                let bno = info.blk;
                drop(guard);
                let msg = format!("Free list block {bno} holds {n} records in {} bytes.", info.used);
                return try_raise_store_corrupt(index, &msg);
            }
            let exts = if n == 0 {
                &[]
            } else {
                let ptr: *const CSiftFreeExtent = fl.add(8).cast();
                crate::guard::opt_slice(ptr, n)
            };
            for e in exts {
                if e.nblocks == 0
                    || e.start < FIRST_DATA_BLKNO
                    || u64::from(e.start) + u64::from(e.nblocks) > u64::from(hwm)
                {
                    let bno = info.blk;
                    drop(guard);
                    let msg = format!(
                        "Free list block {bno} has record {}+{} past the high-water mark {hwm}.",
                        e.start, e.nblocks
                    );
                    return try_raise_store_corrupt(index, &msg);
                }
            }
            let cont = visit(blk, exts)?;
            drop(guard);
            if !cont {
                break;
            }
            blk = next;
            hops += 1;
        }
        Ok(())
    }
}
pub unsafe fn freelist_walk_rs<F>(index: &HostRel, metabuf: i32, visit: F) -> Result<(), SiftError>
where
    F: FnMut(u32, &[CSiftFreeExtent]) -> Result<bool, SiftError>,
{
    try_freelist_walk(index, metabuf, visit)
}
#[inline]
pub fn store_removable_rs(index: &HostRel, xid: u64) -> bool {
    SPACE_EXCLUSIVE.load(Ordering::Relaxed) || crate::store::host::sift_horizon_removable(index, xid)
}
pub fn try_store_free_stats(index: &HostRel) -> Result<CFreeStats, SiftError> {
    let mut fs = CFreeStats::default();
    let mb = LockedBuf::new(try_lock_meta(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
    try_freelist_walk(index, mb.buf, |_blk, exts| {
        fs.pages += 1;
        for e in exts {
            fs.records += 1;
            fs.blocks += i64::from(e.nblocks);
            fs.largest = fs.largest.max(i64::from(e.nblocks));
            if e.safexid == 0 || store_removable_rs(index, e.safexid) {
                fs.reusable += i64::from(e.nblocks);
            }
        }
        Ok(true)
    })?;
    Ok(fs)
}
pub(crate) fn store_free_below_rs(index: &HostRel, limit: u32, min_run: u32) -> Result<i64, SiftError> {
    let mut blocks = 0i64;
    let mb = LockedBuf::new(try_lock_meta(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
    try_freelist_walk(index, mb.buf, |_blk, exts| {
        for e in exts {
            if e.start >= limit || e.nblocks < min_run {
                continue;
            }
            if e.safexid != 0 && !store_removable_rs(index, e.safexid) {
                continue;
            }
            let below = e.nblocks.min(limit - e.start);
            if below >= min_run {
                blocks += i64::from(below);
            }
        }
        Ok(true)
    })?;
    Ok(blocks)
}
pub(crate) fn store_free_profile_rs(index: &HostRel, min_run: u32) -> Result<*mut c_void, SiftError> {
    let mut exts = Vec::<CSiftFreeExtent>::new();
    let mb = LockedBuf::new(try_lock_meta(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
    try_freelist_walk(index, mb.buf, |_blk, sl| {
        for &e in sl {
            if e.nblocks < min_run || (e.safexid != 0 && !store_removable_rs(index, e.safexid)) {
                continue;
            }
            exts.push(e);
        }
        Ok(true)
    })?;
    Ok(unsafe { sift_rs_free_profile_build(exts.as_ptr(), exts.len() as i32, min_run) }.cast())
}
/* ---- `sift_f1c_*` compatibility ops ---- */
pub(crate) fn f1c_meta_hwm_head(metabuf: i32) -> (u32, u32) {
    unsafe {
        let m = meta_ptr(buf_page_info(metabuf).page);
        let hwm = ptr::read_unaligned(m.add(SIFT_META_OFF_HWM).cast::<u32>());
        let fl_head = ptr::read_unaligned(m.add(SIFT_META_OFF_FL_HEAD).cast::<u32>());
        (hwm, fl_head)
    }
}
pub(crate) fn f1c_lock_meta_rs(index: &HostRel, mode: i32) -> Result<(i32, u32, u32), SiftError> {
    let b = try_lock_meta(index, mode)?;
    let (hwm, fl_head) = f1c_meta_hwm_head(b);
    Ok((b, hwm, fl_head))
}
pub(crate) fn f1c_apply_free_page(
    meta: &mut PageBytes,
    flpage: Option<&mut PageBytes>,
    ext: &[CSiftFreeExtent],
    newhead: u32,
) {
    if let Some(flpage) = flpage {
        let cur_n = u32_at(flpage, SIFT_PAGE_DATA_OFFSET + 4) as usize;
        for (i, e) in ext.iter().enumerate() {
            let off = SIFT_PAGE_DATA_OFFSET + 8 + (cur_n + i) * size_of::<CSiftFreeExtent>();
            put_u32_at(flpage, off, e.start);
            put_u32_at(flpage, off + 4, e.nblocks);
            put_u64_at(flpage, off + 8, e.safexid);
        }
        let new_n = cur_n + ext.len();
        put_u32_at(flpage, SIFT_PAGE_DATA_OFFSET + 4, new_n as u32);
        page_set_used(flpage, fl_used(new_n) as usize);
    } else if newhead != INVALID_BLOCK_NUMBER {
        put_u32_at(meta, SIFT_PAGE_DATA_OFFSET + SIFT_META_OFF_FL_HEAD, newhead);
    }
}
pub(crate) unsafe fn f1c_take_free_rs(index: &HostRel, blk: u32, idx: i32, n: u32) -> Result<u32, SiftError> {
    unsafe {
        let (buf, p) = try_read_buf(index, blk, 1, PG_BUF_EXCL)?;
        let _guard = LockedBuf::new(buf, p);
        let mut start = 0u32;
        try_xlog_edit_one(index, buf, 0, |wp| {
            let wp = wp.as_mut_ptr();
            let fl = wp.add(SIFT_PAGE_DATA_OFFSET);
            let mut cnt = ptr::read_unaligned(fl.add(4).cast::<u32>()) as usize;
            let arr = fl.add(8).cast::<CSiftFreeExtent>();
            let e = &mut *arr.add(idx as usize);
            start = e.start;
            if n == e.nblocks {
                cnt -= 1;
                *e = *arr.add(cnt);
                ptr::write_unaligned(fl.add(4).cast::<u32>(), cnt as u32);
            } else {
                e.start += n;
                e.nblocks -= n;
            }
            page_set_used(page_mut(wp), fl_used(cnt) as usize);
        })?;
        Ok(start)
    }
}
pub(crate) unsafe fn f1c_extend_rs(
    index: &HostRel,
    metabuf: i32,
    n: u32,
    ptype: u16,
    generation: u64,
) -> Result<(u32, i32), SiftError> {
    unsafe {
        let rel = index.as_ptr();
        let first = ptr::read_unaligned(meta_ptr(buf_page_info(metabuf).page).add(SIFT_META_OFF_HWM).cast::<u32>());
        let ea = pg_leaf!(StoreWal; p0: rel, n0: 6, n1: first + n).try_run()?;
        let guard = LockedBuf::new(ea.i0 as i32, ptr::null_mut());
        let mut xs = try_xlog_start(index)?;
        let mp = try_xlog_register(&mut xs, metabuf, 0)?;
        let bp = try_xlog_register(&mut xs, guard.buf, GENERIC_XLOG_FULL_IMAGE as i64)?;
        ptr::write_unaligned(meta_ptr(mp).add(SIFT_META_OFF_HWM).cast::<u32>(), first + n);
        page_init(page_mut(bp), ptype, generation, 0);
        try_xlog_finish(&mut xs)?;
        Ok((first, guard.into_raw().0))
    }
}
