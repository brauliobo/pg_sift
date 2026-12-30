use crate::store::host::StoreWal;
use crate::store::ops::prelude::*;
use crate::store::ops::{
    SIFT_FREELIST_CAP, SIFT_META_OFF_FL_HEAD, SIFT_META_OFF_HWM, fl_used, meta_ptr, try_lock_meta,
};
use sift_pg_base::pg_leaf;
pub(crate) fn try_freelist_walk<F>(
    index: *mut sift_abi::HostRel,
    metabuf: i32,
    mut visit: F,
) -> Result<(), SiftError>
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
                let msg = format!(
                    "Free list block {bno} holds {n} records in {} bytes.",
                    info.used
                );
                return try_raise_store_corrupt(index, &msg);
            }
            let exts = if n == 0 {
                &[]
            } else {
                {
                    let ptr: *const CSiftFreeExtent = fl.add(8).cast();
                    crate::guard::opt_slice(ptr, n)
                }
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
pub fn freelist_walk_rs<F>(
    index: *mut sift_abi::HostRel,
    metabuf: i32,
    mut visit: F,
    err: *mut SiftErrBuf,
) -> SiftStatus
where
    F: FnMut(u32, &[CSiftFreeExtent], &mut SiftErrBuf) -> Result<bool, SiftStatus>,
{
    unsafe {
        crate::guard::run_ffi(err, || {
            try_freelist_walk(index, metabuf, |blk, exts| {
                let mut eb = SiftErrBuf::default();
                visit(blk, exts, &mut eb).map_err(|st| crate::common::err_from_buf(st, &eb))
            })
        })
    }
}
#[inline]
pub fn store_removable_rs(index: *mut sift_abi::HostRel, xid: u64) -> bool {
    SPACE_EXCLUSIVE.load(Ordering::Relaxed)
        || unsafe { crate::store::host::sift_horizon_removable(index, xid) }
}
pub(crate) fn try_store_free_stats(index: *mut sift_abi::HostRel) -> Result<CFreeStats, SiftError> {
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
pub fn store_free_stats_rs(
    index: *mut sift_abi::HostRel,
    out: &mut CFreeStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = try_store_free_stats(index)?;
            Ok(())
        })
    }
}
pub(crate) fn store_free_below_rs(
    index: *mut sift_abi::HostRel,
    limit: u32,
    min_run: u32,
) -> Result<i64, SiftError> {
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
pub(crate) fn store_free_profile_rs(
    index: *mut sift_abi::HostRel,
    min_run: u32,
) -> Result<*mut c_void, SiftError> {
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
/* ---- `sift_f1c_*` compatibility ops called by `core_{freelist,dirchain*,live_repair,store}.rs` ---- */
pub unsafe fn f1c_meta_hwm_head(metabuf: i32, hwm_out: &mut u32, fl_head_out: *mut u32) {
    unsafe {
        let m = meta_ptr(buf_page_info(metabuf).page);
        *hwm_out = ptr::read_unaligned(m.add(SIFT_META_OFF_HWM).cast::<u32>());
        *fl_head_out = ptr::read_unaligned(m.add(SIFT_META_OFF_FL_HEAD).cast::<u32>());
    }
}
pub(crate) unsafe fn f1c_lock_meta_rs(
    index: *mut sift_abi::HostRel,
    mode: i32,
) -> Result<(i32, u32, u32), SiftError> {
    let b = try_lock_meta(index, mode)?;
    let (mut hwm, mut fl_head) = (0u32, 0u32);
    unsafe { f1c_meta_hwm_head(b, &mut hwm, &mut fl_head) };
    Ok((b, hwm, fl_head))
}
pub unsafe fn f1c_apply_free_page(
    meta: *mut c_void,
    flpage: *mut c_void,
    ext: *const CSiftFreeExtent,
    n: i32,
    newhead: u32,
) {
    unsafe {
        if !flpage.is_null() {
            let fl = flpage.cast::<u8>().add(SIFT_PAGE_DATA_OFFSET);
            let cur_n = ptr::read_unaligned(fl.add(4).cast::<u32>()) as usize;
            let dst = fl.add(8).cast::<CSiftFreeExtent>().add(cur_n);
            if n > 0 {
                sift_pg_base::guard::copy_opt(ext, dst, n.max(0) as usize);
            }
            let new_n = cur_n + n as usize;
            ptr::write_unaligned(fl.add(4).cast::<u32>(), new_n as u32);
            page_set_used(flpage.cast(), fl_used(new_n));
        } else if newhead != INVALID_BLOCK_NUMBER {
            ptr::write_unaligned(meta.byte_add(SIFT_META_OFF_FL_HEAD).cast::<u32>(), newhead);
        }
    }
}
pub(crate) unsafe fn f1c_take_free_rs(
    index: *mut sift_abi::HostRel,
    blk: u32,
    idx: i32,
    n: u32,
) -> Result<u32, SiftError> {
    unsafe {
        let (buf, p) = try_read_buf(index, blk, 1, PG_BUF_EXCL)?;
        let _guard = LockedBuf::new(buf, p);
        let mut start = 0u32;
        try_xlog_edit_one(index, buf, 0, |wp| {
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
            page_set_used(wp, fl_used(cnt));
        })?;
        Ok(start)
    }
}
pub(crate) unsafe fn f1c_extend_rs(
    index: *mut sift_abi::HostRel,
    metabuf: i32,
    n: u32,
    ptype: u16,
    generation: u64,
) -> Result<(u32, i32), SiftError> {
    unsafe {
        let first = ptr::read_unaligned(
            meta_ptr(buf_page_info(metabuf).page)
                .add(SIFT_META_OFF_HWM)
                .cast::<u32>(),
        );
        let ea = pg_leaf!(StoreWal; p0: index, n0: 6, n1: first + n).try_run()?;
        let guard = LockedBuf::new(ea.i0 as i32, ptr::null_mut());
        let mut xs = try_xlog_start(index)?;
        let mp = try_xlog_register(&mut xs, metabuf, 0)?;
        let bp = try_xlog_register(&mut xs, guard.buf, GENERIC_XLOG_FULL_IMAGE as i64)?;
        ptr::write_unaligned(meta_ptr(mp).add(SIFT_META_OFF_HWM).cast::<u32>(), first + n);
        page_init_img(bp, ptype, generation);
        try_xlog_finish(&mut xs)?;
        Ok((first, guard.into_raw().0))
    }
}
