use crate::crt::test::f1_store::prelude::*;
use crate::crt::test::f1_store::{
    SIFT_ALLOC_MAX_LOCKED, SIFT_TOMB_DIR_LANE, SIFT_WRITE_SHARED, find_segment_rs, maint_lock, maint_unlock,
    open_index, read_segment_rs, sleep_ms_rs, write_test_segment_rs, wt_open_ct,
};
use crate::f1::store::host::StoreCallback;
use core::ffi::c_void;
use sift_abi::bytes::{PageBytes, u16_at, u32_at};
use sift_maint::pjdir::Pjdir;
use sift_pg_base::host_result;
use sift_pg_base::pg::{LockMode, OpenRel};
use sift_pg_sys::pg::UnlockReleaseBuffer;
pub(super) unsafe extern "C" fn add_seg_cb(
    _m: *mut sift_abi::handles::SiftMetaPageData,
    dir: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let dp = dir.cast::<u8>();
        let np = dp.add(4).cast::<u16>();
        let n = ptr::read_unaligned(np) as usize;
        *dp.add(8).cast::<CSiftSegEntry>().add(n) = *(arg.cast::<CSiftSegEntry>());
        ptr::write_unaligned(np, (n + 1) as u16);
    }
}
pub(super) unsafe extern "C" fn drop_seg_cb(
    _m: *mut sift_abi::handles::SiftMetaPageData,
    dir: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let target = ptr::read_unaligned(arg.cast::<u64>());
        let dp = dir.cast::<u8>();
        let np = dp.add(4).cast::<u16>();
        let n = ptr::read_unaligned(np) as usize;
        let segs = dp.add(8).cast::<CSiftSegEntry>();
        for i in 0..n {
            if (*segs.add(i)).generation == target {
                ptr::copy(segs.add(i + 1), segs.add(i), n - i - 1);
                ptr::write_unaligned(np, (n - 1) as u16);
                return;
            }
        }
    }
}
pub(crate) fn seg_write_rs(index: &HostRel, nbytes: u64, seed: u64, piece: u32, align: u32) -> CtResult<u64> {
    unsafe {
        maint_lock(index, false)?;
        let res = (|| -> CtResult<u64> {
            let mut generation = 0u64;
            host_result!(sift_rs_f1_store_new_gen(index.as_ptr(), &mut generation))?;
            let wt = wt_open_ct(index, SIFT_WRITE_SHARED as u32)?;
            let mut entry = CSiftSegEntry::default();
            write_test_segment_rs(&wt, generation, nbytes, seed, piece, align, &mut entry)?;
            wt.finish()?;
            let chg = CSiftDirChange {
                fn_cb: Some(add_seg_cb),
                arg: ptr::from_mut(&mut entry).cast(),
                nadd: 1,
                extra: INVALID_BUFFER,
                ..CSiftDirChange::default()
            };
            host_result!(dir_update_rs(index.as_ptr(), &chg))?;
            Ok(generation)
        })();
        maint_unlock(index, false);
        res
    }
}
pub(crate) fn seg_drop_rs(index: &HostRel, mut generation: u64) -> CtResult<i64> {
    maint_lock(index, false)?;
    if let Err(e) = host_result!(lock_page(index.as_ptr(), SIFT_DIRECTORY_BLKNO, true)) {
        maint_unlock(index, false);
        return Err(e);
    }
    let mut blocks = 1i64;
    let r = (|| -> CtResult<()> {
        let Some(seg) = find_segment_rs(index, generation)? else {
            blocks = -1;
            return Ok(());
        };
        let mut rel = Vec::with_capacity(seg.extents.len() + 1);
        rel.push(CSiftExtent { start: seg.header, nblocks: 1 });
        for &e in &seg.extents {
            rel.push(e);
            blocks += i64::from(e.nblocks);
        }
        let chg = CSiftDirChange {
            fn_cb: Some(drop_seg_cb),
            arg: ptr::from_mut(&mut generation).cast(),
            release: rel.as_ptr(),
            nrelease: rel.len() as i32,
            extra: INVALID_BUFFER,
            ..CSiftDirChange::default()
        };
        host_result!(dir_update_rs(index.as_ptr(), &chg))
    })();
    unlock_page(index.as_ptr(), SIFT_DIRECTORY_BLKNO, true);
    maint_unlock(index, false);
    r.map(|()| blocks)
}
pub(crate) fn sweep_rs(index: &HostRel) -> CtResult<i64> {
    unsafe {
        maint_lock(index, true)?;
        let mut orphans = ptr::null_mut();
        if let Err(e) = host_result!(sift_rs_r3_store_orphans(index.as_ptr(), ptr::null_mut(), &mut orphans,)) {
            maint_unlock(index, true);
            return Err(e);
        }
        let (mut n, mut ext) = (0i32, ptr::null_mut());
        let r = host_result!(sift_rs_r3_store_block_extents(orphans, &mut n, &mut ext)).and_then(|()| {
            let mut blocks = 0i64;
            for i in 0..n.max(0) as usize {
                blocks += i64::from((*ext.add(i)).nblocks);
            }
            if n > 0 {
                let chg =
                    CSiftDirChange { release: ext, nrelease: n, extra: INVALID_BUFFER, ..CSiftDirChange::default() };
                host_result!(dir_update_rs(index.as_ptr(), &chg))?;
            }
            Ok(blocks)
        });
        bms_free(orphans.cast());
        sift_pg_base::guard::free_opt(ext);
        maint_unlock(index, true);
        r
    }
}
pub(crate) fn alloc_many_rs(index: &HostRel, nblocks: u32, count: i32, release: i32) -> CtResult<u32> {
    unsafe {
        maint_lock(index, false)?;
        let res = (|| -> CtResult<u32> {
            let mut generation = 0u64;
            host_result!(sift_rs_f1_store_new_gen(index.as_ptr(), &mut generation))?;
            let locked = (nblocks as usize) <= SIFT_ALLOC_MAX_LOCKED;
            let mut bufs = [INVALID_BUFFER; SIFT_ALLOC_MAX_LOCKED];
            let mut ext = Vec::with_capacity(count.max(0) as usize);
            for _ in 0..count.max(0) {
                let mut start = INVALID_BLOCK_NUMBER;
                let bptr = if locked { bufs.as_mut_ptr() } else { ptr::null_mut() };
                sift_rs_f1_alloc_extent(index.as_ptr(), nblocks, SIFT_PT_DATA, generation, bptr, &mut start)?;
                if locked {
                    for &b in &bufs[..nblocks as usize] {
                        UnlockReleaseBuffer(b);
                    }
                }
                ext.push(CSiftExtent { start, nblocks });
            }
            let last = ext.last().map_or(INVALID_BLOCK_NUMBER, |e| e.start);
            let rel: Vec<CSiftExtent> = ext
                .iter()
                .enumerate()
                .filter(|(i, _)| release == 1 || (release == 2 && i % 2 == 0))
                .map(|(_, &e)| e)
                .collect();
            if !rel.is_empty() {
                let chg = CSiftDirChange {
                    release: rel.as_ptr(),
                    nrelease: rel.len() as i32,
                    extra: INVALID_BUFFER,
                    ..CSiftDirChange::default()
                };
                host_result!(dir_update_rs(index.as_ptr(), &chg))?;
            }
            Ok(last)
        })();
        maint_unlock(index, false);
        res
    }
}
pub(super) fn tomb_pjdir_head(rel: &HostRel) -> CtResult<u32> {
    unsafe {
        let mut snap = ptr::null_mut();
        host_result!(dir_read_rs(rel.as_ptr(), true, ptr::null(), &mut snap))?;
        let ep = sift_tomb_find_seg(snap.cast());
        let hdr_blk = if ep.is_null() { None } else { Some((*ep).header_blk) };
        sift_dir_free(snap);
        let Some(hblk) = hdr_blk else {
            return Ok(INVALID_BLOCK_NUMBER);
        };
        let (mut hb, mut hp) = (INVALID_BUFFER, ptr::null_mut());
        host_result!(lane_read_locked_rs(rel.as_ptr(), hblk, PG_BUF_SHARE as i32, &mut hb, &mut hp,))?;
        let dh = (*lane_hdr_ptr(hp)).lanes[SIFT_TOMB_DIR_LANE].head;
        UnlockReleaseBuffer(hb);
        Ok(dh)
    }
}
pub(crate) fn dispatch(id: u32, fc: &HostCallInfo) -> CtResult<Option<u64>> {
    match id {
        14 => {
            let idx = open_index(fc_oid(fc, 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
            let nb = fc_i64(fc, 1)?;
            let seed = fc_i64(fc, 2)?;
            let piece = fc_i32(fc, 3)?;
            let align = fc_i32(fc, 4)?;
            if nb < 0 || piece < 0 || align < 0 {
                return Err(ct_err("negative size"));
            }
            let r = seg_write_rs(&idx, nb as u64, seed as u64, piece as u32, align as u32);
            idx.close()?;
            r.map(Some)
        }
        15 => {
            let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
            let blk = fc_i64(fc, 1)? as u32;
            let g = fc_i64(fc, 2)? as u64;
            let mut buf = INVALID_BUFFER;
            let mut _p = ptr::null_mut();
            let mut cond = false;
            sift_pg_base::guard::call_host(|eb| {
                read_buf_op(ReadBufOpArgs {
                    rel: idx.as_ptr(),
                    blk,
                    read_kind: 0,
                    old_buf: INVALID_BUFFER,
                    lock_mode: PG_BUF_SHARE,
                    buf_out: &mut buf,
                    page_out: &mut _p,
                    cond_ok: &mut cond,
                    err: eb,
                })
            })?;
            let r = host_result!(check_page_rs(idx.as_ptr(), buf, SIFT_PT_SEGHEADER, g));
            unsafe { UnlockReleaseBuffer(buf) };
            idx.close()?;
            r.map(|()| Some(0))
        }
        16 => {
            let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
            let g = fc_i64(fc, 1)? as u64;
            let mode = fc_i32(fc, 2)?;
            let delay = fc_i32(fc, 3)?;
            let mut n = -1i64;
            if let Some(seg) = find_segment_rs(&idx, g)? {
                sleep_ms_rs(delay)?;
                n = read_segment_rs(&idx, &seg, mode)? as i64;
            }
            idx.close()?;
            Ok(Some(n as u64))
        }
        17 => {
            let idx = open_index(fc_oid(fc, 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
            let r = seg_drop_rs(&idx, fc_i64(fc, 1)? as u64);
            idx.close()?;
            r.map(|v| Some(v as u64))
        }
        18 => {
            let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
            srf_init(fc)?;
            let mut snap = ptr::null_mut();
            host_result!(dir_read_rs(idx.as_ptr(), true, ptr::null(), &mut snap))?;
            let gens: Vec<u64> = unsafe { (*snap).segs_slice() }.iter().map(|s| s.generation).collect();
            unsafe { sift_dir_free(snap) };
            for g in gens {
                if let Some(seg) = find_segment_rs(&idx, g)? {
                    srf_put(
                        fc,
                        &[seg.generation, u64::from(seg.header), seg.size, seg.payload, seg.extents.len() as u64],
                        &[false; 5],
                    )?;
                }
            }
            idx.close()?;
            Ok(Some(0))
        }
        19 => {
            let reset = fc_bool(fc, 0)?;
            let dp = unsafe { sift_core_test_guc_var(122).cast::<i64>() };
            let ap = unsafe { sift_core_test_guc_var(123).cast::<i64>() };
            let vals = unsafe { [*dp as u64, *ap as u64] };
            if reset {
                unsafe {
                    *dp = 0;
                    *ap = 0;
                }
            }
            tuple_row(fc, &vals, &[false; 2]).map(Some)
        }
        20 => {
            let vals = [
                J_PAGES_READ.swap(0, Ordering::Relaxed),
                J_RECORDS_READ.swap(0, Ordering::Relaxed),
                J_PAGES_SKIPPED.swap(0, Ordering::Relaxed),
            ];
            res_row(fc, &vals, &[false; 3]).map(Some)
        }
        21 => {
            let rel = OpenRel::<HostRel>::open(fc_oid(fc, 0)?, LockMode::ACCESS_SHARE)?;
            let dh = tomb_pjdir_head(&rel)?;
            let mut nblks = 0u32;
            let _ = host_result!(rel_nblocks(rel.as_ptr(), &mut nblks));
            let mut mn = 0u16;
            if nblks > 0 {
                let mut b = INVALID_BUFFER;
                let mut p = ptr::null_mut();
                if host_result!(lane_read_locked_rs(
                    rel.as_ptr(),
                    SIFT_METAPAGE_BLKNO,
                    PG_BUF_SHARE as i32,
                    &mut b,
                    &mut p,
                ))
                .is_ok()
                {
                    unsafe {
                        let d = p.add(SIFT_PAGE_DATA_OFFSET);
                        if ptr::read_unaligned(d.cast::<u32>()) == SIFT_MAGIC
                            && ptr::read_unaligned(d.add(4).cast::<u16>()) == SIFT_FORMAT_MAJOR
                        {
                            mn = ptr::read_unaligned(d.add(6).cast::<u16>());
                        }
                        UnlockReleaseBuffer(b);
                    }
                }
            }
            let (mut mg, mut vr, mut nr, mut ok) = (0u32, 0u16, 0u16, false);
            if dh != INVALID_BLOCK_NUMBER {
                let mut db = INVALID_BUFFER;
                let mut p = ptr::null_mut();
                if host_result!(lane_read_locked_rs(rel.as_ptr(), dh, PG_BUF_SHARE as i32, &mut db, &mut p,)).is_ok() {
                    let page: &PageBytes = unsafe { &*p.cast() };
                    nr = u16_at(page, SIFT_PAGE_DATA_OFFSET + 4);
                    mg = u32_at(page, SIFT_PAGE_DATA_OFFSET + 8);
                    vr = u16_at(page, SIFT_PAGE_DATA_OFFSET + 12);
                    ok = Pjdir::read(page).is_ok();
                    unsafe { UnlockReleaseBuffer(db) };
                }
            }
            drop(rel);
            res_row(fc, &[u64::from(mn), u64::from(mg), u64::from(vr), u64::from(nr), u64::from(ok)], &[false; 5])
                .map(Some)
        }
        22 => {
            let rel = OpenRel::<HostRel>::open(fc_oid(fc, 0)?, LockMode::ACCESS_EXCLUSIVE)?;
            let dh = tomb_pjdir_head(&rel)?;
            let mut fl = false;
            if dh != INVALID_BLOCK_NUMBER {
                let mut db = INVALID_BUFFER;
                let mut p = ptr::null_mut();
                if host_result!(lane_read_locked_rs(rel.as_ptr(), dh, PG_BUF_EXCL as i32, &mut db, &mut p,)).is_ok() {
                    if Pjdir::read(unsafe { &*p.cast() }).is_ok_and(|dir| dir.v2) {
                        let mut xs = CSiftXlog::default();
                        let mut wp = ptr::null_mut();
                        if host_result!(xlog_start(rel.as_ptr(), &mut xs)).is_ok()
                            && host_result!(xlog_register(&mut xs, db, 0, &mut wp)).is_ok()
                        {
                            unsafe {
                                let cp = wp.add(SIFT_PAGE_DATA_OFFSET + 16).cast::<u32>();
                                ptr::write_unaligned(cp, ptr::read_unaligned(cp) ^ 1);
                            }
                            let _ = host_result!(xlog_finish(&mut xs));
                            fl = true;
                        }
                    }
                    unsafe { UnlockReleaseBuffer(db) };
                }
            }
            Ok(Some(u64::from(fl)))
        }
        _ => Err(ct_err("unknown f1_store test id")),
    }
}
pub unsafe extern "C" fn sift_maint_relocate_test(rel: *mut sift_abi::HostRel, recut: u64) -> bool {
    let mut moved = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            let mut snap = ptr::null_mut();
            let st = dir_read_rs(rel, true, ptr::null(), &mut snap, eb);
            if !st.is_ok() {
                return st;
            }
            let s = &*snap;
            let mut best_entry: *const CSiftSegEntry = ptr::null();
            let mut best_rel: *mut CSiftExtent = ptr::null_mut();
            let (mut best_n, mut top) = (0i32, 0u32);
            for i in 0..s.nsegs.max(0) as usize {
                let ep = s.segs_ptr().add(i);
                if (*ep).kind != SiftSegKind::Immutable as u8 {
                    continue;
                }
                let (mut ext, mut k) = (ptr::null_mut(), 0i32);
                let st = sift_f1s_imm_extents_try(rel, ep, &mut ext, &mut k, eb);
                if !st.is_ok() {
                    sift_dir_free(snap);
                    return st;
                }
                for x in 0..k.max(0) as usize {
                    let e = *ext.add(x);
                    if e.start + e.nblocks > top {
                        top = e.start + e.nblocks;
                        best_entry = ep;
                        best_rel = ext;
                        best_n = k;
                    }
                }
            }
            if best_entry.is_null() {
                sift_dir_free(snap);
                return SiftStatus::Ok;
            }
            let hwm = s.meta_u32(52);
            sift_store_space_exclusive(rel, true);
            let mut r = 0;
            let _ = crate::guard::run_ffi(eb, || sift_rs_f1_recycle(rel, &mut r));
            let (mut done, mut written, mut hdr) = (false, 0u64, 0u32);
            let mut mv = CSpaceMove {
                entry: best_entry,
                release: best_rel,
                nrelease: best_n,
                limit: hwm,
                budget: u64::MAX,
                written: 0,
                header: 0,
                _pad: 0,
                recut,
            };
            let mut a = StoreCallback::default();
            a.n0 = 13;
            a.n1 = 0;
            a.p0 = rel.cast();
            a.p1 = ptr::from_mut(&mut mv).cast();
            let st = a.call(eb);
            let _ = (&mut done, &mut written, &mut hdr, f1s_run_move_step_rs);
            sift_store_space_exclusive(rel, false);
            moved = mv.written > 0;
            sift_dir_free(snap);
            st
        });
    }
    moved
}
