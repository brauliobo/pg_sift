use crate::store::host::StoreWal;
use crate::store::ops::prelude::*;
use crate::store::ops::{
    SIFT_FREELIST_CAP, SIFT_META_OFF_FL_HEAD, SIFT_META_OFF_HWM, fl_used, lock_meta_rs, meta_ptr,
};
use sift_pg_base::pg_leaf;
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
        let mpage = buf_page_info(metabuf).page;
        let m = meta_ptr(mpage);
        let mut blk = ptr::read_unaligned(m.add(SIFT_META_OFF_FL_HEAD).cast::<u32>());
        let hwm = ptr::read_unaligned(m.add(SIFT_META_OFF_HWM).cast::<u32>());
        let mut hops = 0u32;
        while blk != INVALID_BLOCK_NUMBER {
            if blk < FIRST_DATA_BLKNO || blk >= hwm || hops >= hwm {
                let msg = format!("Free list chain reaches block {blk} after {hops} pages.");
                return raise_store_corrupt(index, &msg, err);
            }
            let (buf, page) =
                match crate::store::host::read_buf_mode(index, blk, 1, PG_BUF_SHARE, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            let st = check_page_rs(index, buf, SIFT_PT_FREELIST, 0, err);
            if !st.is_ok() {
                UnlockReleaseBuffer(buf);
                return st;
            }
            let info = buf_page_info(buf);
            let fl = page.add(SIFT_PAGE_DATA_OFFSET);
            let next = ptr::read_unaligned(fl.cast::<u32>());
            let n = (ptr::read_unaligned(fl.add(4).cast::<u32>())) as usize;
            if n > SIFT_FREELIST_CAP || info.used != fl_used(n) {
                let bno = info.blk;
                UnlockReleaseBuffer(buf);
                let msg = format!(
                    "Free list block {bno} holds {n} records in {} bytes.",
                    info.used
                );
                return raise_store_corrupt(index, &msg, err);
            }
            let exts = if n == 0 {
                &[]
            } else {
                core::slice::from_raw_parts(fl.add(8).cast::<CSiftFreeExtent>(), n)
            };
            for e in exts {
                if e.nblocks == 0
                    || e.start < FIRST_DATA_BLKNO
                    || u64::from(e.start) + u64::from(e.nblocks) > u64::from(hwm)
                {
                    let bno = info.blk;
                    UnlockReleaseBuffer(buf);
                    let msg = format!(
                        "Free list block {bno} has record {}+{} past the high-water mark {hwm}.",
                        e.start, e.nblocks
                    );
                    return raise_store_corrupt(index, &msg, err);
                }
            }
            let res = visit(blk, exts, &mut *err);
            UnlockReleaseBuffer(buf);
            match res {
                Ok(true) => {}
                Ok(false) => break,
                Err(st) => return st,
            }
            blk = next;
            hops += 1;
        }
        SiftStatus::Ok
    }
}
#[inline]
pub fn store_removable_rs(index: *mut sift_abi::HostRel, xid: u64) -> bool {
    SPACE_EXCLUSIVE.load(Ordering::Relaxed)
        || unsafe { crate::store::host::sift_horizon_removable(index, xid) }
}
pub fn store_free_stats_rs(
    index: *mut sift_abi::HostRel,
    out: &mut CFreeStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut fs, mut mb) = (CFreeStats::default(), INVALID_BUFFER);
    crate::try_status!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
    let st = freelist_walk_rs(
        index,
        mb,
        |_blk, exts, _eb| {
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
        },
        err,
    );
    unsafe { UnlockReleaseBuffer(mb) };
    if st.is_ok() {
        *out = fs;
    }
    st
}
pub fn store_free_below_rs(
    index: *mut sift_abi::HostRel,
    limit: u32,
    min_run: u32,
    out: &mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (mut blocks, mut mb) = (0i64, INVALID_BUFFER);
    crate::try_status!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
    let st = freelist_walk_rs(
        index,
        mb,
        |_blk, exts, _eb| {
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
        },
        err,
    );
    unsafe { UnlockReleaseBuffer(mb) };
    if st.is_ok() {
        *out = blocks;
    }
    st
}
pub fn store_free_profile_rs(
    index: *mut sift_abi::HostRel,
    min_run: u32,
    fp_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut exts = Vec::<CSiftFreeExtent>::new();
        let mut mb = INVALID_BUFFER;
        crate::try_status!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
        let st = freelist_walk_rs(
            index,
            mb,
            |_blk, sl, _eb| {
                for &e in sl {
                    if e.nblocks < min_run
                        || (e.safexid != 0 && !store_removable_rs(index, e.safexid))
                    {
                        continue;
                    }
                    exts.push(e);
                }
                Ok(true)
            },
            err,
        );
        UnlockReleaseBuffer(mb);
        sift_pg_base::try_status!(st);
        *fp_out = sift_rs_free_profile_build(exts.as_ptr(), exts.len() as i32, min_run).cast();
        SiftStatus::Ok
    }
}
/* ---- `sift_f1c_*` compatibility ops called by `core_{freelist,dirchain*,live_repair,store}.rs` ---- */
pub unsafe fn f1c_meta_hwm_head(metabuf: i32, hwm_out: &mut u32, fl_head_out: *mut u32) {
    unsafe {
        let m = meta_ptr(buf_page_info(metabuf).page);
        *hwm_out = ptr::read_unaligned(m.add(SIFT_META_OFF_HWM).cast::<u32>());
        *fl_head_out = ptr::read_unaligned(m.add(SIFT_META_OFF_FL_HEAD).cast::<u32>());
    }
}
pub unsafe fn f1c_lock_meta_rs(
    index: *mut sift_abi::HostRel,
    mode: i32,
    buf_out: &mut i32,
    hwm_out: &mut u32,
    fl_head_out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut b = INVALID_BUFFER;
    let st = lock_meta_rs(index, mode, &mut b, err);
    if st.is_ok() {
        unsafe {
            *buf_out = b;
            f1c_meta_hwm_head(b, hwm_out, fl_head_out);
        }
    }
    st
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
                ptr::copy_nonoverlapping(ext, dst, n as usize);
            }
            let new_n = cur_n + n as usize;
            ptr::write_unaligned(fl.add(4).cast::<u32>(), new_n as u32);
            page_set_used(flpage.cast(), fl_used(new_n));
        } else if newhead != INVALID_BLOCK_NUMBER {
            ptr::write_unaligned(meta.byte_add(SIFT_META_OFF_FL_HEAD).cast::<u32>(), newhead);
        }
    }
}
pub unsafe fn f1c_take_free_rs(
    index: *mut sift_abi::HostRel,
    blk: u32,
    idx: i32,
    n: u32,
    start_out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (buf, _p) = sift_pg_base::try_status!(
            value,
            crate::store::host::read_buf_mode(index, blk, 1, PG_BUF_EXCL, err)
        );
        let st = crate::store::host::xlog_edit_one(index, buf, 0, err, |wp| {
            let fl = wp.add(SIFT_PAGE_DATA_OFFSET);
            let mut cnt = ptr::read_unaligned(fl.add(4).cast::<u32>()) as usize;
            let arr = fl.add(8).cast::<CSiftFreeExtent>();
            let e = &mut *arr.add(idx as usize);
            *start_out = e.start;
            if n == e.nblocks {
                cnt -= 1;
                *e = *arr.add(cnt);
                ptr::write_unaligned(fl.add(4).cast::<u32>(), cnt as u32);
            } else {
                e.start += n;
                e.nblocks -= n;
            }
            page_set_used(wp, fl_used(cnt));
        });
        UnlockReleaseBuffer(buf);
        st
    }
}
#[derive(Debug)]
pub struct F1cExtendRsArgs<'a0, 'a1> {
    pub index: *mut sift_abi::HostRel,
    pub metabuf: i32,
    pub n: u32,
    pub ptype: u16,
    pub generation: u64,
    pub first_out: &'a0 mut u32,
    pub buf_out: *mut i32,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn f1c_extend_rs(
    F1cExtendRsArgs {
        index,
        metabuf,
        n,
        ptype,
        generation,
        first_out,
        buf_out,
        err,
    }: F1cExtendRsArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let first = ptr::read_unaligned(
            meta_ptr(buf_page_info(metabuf).page)
                .add(SIFT_META_OFF_HWM)
                .cast::<u32>(),
        );
        *first_out = first;
        let mut ea = pg_leaf!(StoreWal; p0: index, n0: 6, n1: first + n);
        crate::try_status!(ea.call(err));
        let (buf, mut xs) = (ea.i0 as i32, CSiftXlog::default());
        let (mut mp, mut bp) = (ptr::null_mut(), ptr::null_mut());
        let mut st = xlog_start(index, &mut xs, err);
        if st.is_ok() {
            st = xlog_register(&mut xs, metabuf, 0, &mut mp, err);
        }
        if st.is_ok() {
            st = xlog_register(&mut xs, buf, GENERIC_XLOG_FULL_IMAGE as i64, &mut bp, err);
        }
        if st.is_ok() {
            ptr::write_unaligned(meta_ptr(mp).add(SIFT_META_OFF_HWM).cast::<u32>(), first + n);
            page_init_img(bp, ptype, generation);
            st = xlog_finish(&mut xs, err);
        }
        if st.is_ok() {
            *buf_out = buf;
        } else {
            UnlockReleaseBuffer(buf);
        }
        st
    }
}
