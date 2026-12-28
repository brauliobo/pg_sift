use crate::crt::test::TestRelation;
use crate::crt::test::f1_store::prelude::*;
use crate::crt::test::f1_store::{
    SIFT_ALLOC_MAX_LOCKED, SIFT_TOMB_DIR_LANE, SIFT_WRITE_SHARED, WriteTestSegmentRsArgs,
    close_rel, find_segment_rs, maint_lock, maint_unlock, open_index, read_segment_rs, sleep_ms_rs,
    write_test_segment_rs,
};
use crate::f1::store::host::{InspectRuntime, StoreCallback, StoreLock};
use core::ffi::c_void;
use sift_pg_base::pg_leaf;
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
        let target = *(arg.cast::<u64>());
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
pub(crate) fn seg_write_rs(
    index: *mut sift_abi::HostRel,
    nbytes: u64,
    seed: u64,
    piece: u32,
    align: u32,
    err: *mut SiftErrBuf,
) -> CtResult<u64> {
    unsafe {
        maint_lock(index, false, err)?;
        let mut generation = 0u64;
        let st = sift_rs_f1_store_new_gen(index, &mut generation, &mut *err);
        if !st.is_ok() {
            maint_unlock(index, false);
            return Err(st);
        }
        let wt = match crate::f1::store::host::wt_open_op(index, SIFT_WRITE_SHARED as u32, err) {
            Ok(v) => v,
            Err(st) => {
                maint_unlock(index, false);
                return Err(st);
            }
        };
        let mut entry = CSiftSegEntry::default();
        if let Err(st) = write_test_segment_rs(WriteTestSegmentRsArgs {
            wt,
            generation,
            payload: nbytes,
            seed,
            piece,
            align,
            entry: &mut entry,
            err: &mut *err,
        }) {
            maint_unlock(index, false);
            return Err(st);
        }
        let mut fa = StoreLock::default();
        fa.n0 = 9;
        fa.p0 = wt;
        let st = fa.call(err);
        if !st.is_ok() {
            maint_unlock(index, false);
            return Err(st);
        }
        let chg = CSiftDirChange {
            fn_cb: Some(add_seg_cb),
            arg: ptr::from_mut(&mut entry).cast(),
            nadd: 1,
            extra: INVALID_BUFFER,
            ..CSiftDirChange::default()
        };
        let st = dir_update_rs(index, &chg, err);
        maint_unlock(index, false);
        st.into_result()?;
        Ok(generation)
    }
}
pub(crate) fn seg_drop_rs(
    index: *mut sift_abi::HostRel,
    mut generation: u64,
    err: *mut SiftErrBuf,
) -> CtResult<i64> {
    maint_lock(index, false, err)?;
    let st = lock_page(index, SIFT_DIRECTORY_BLKNO, true, err);
    if !st.is_ok() {
        maint_unlock(index, false);
        return Err(st);
    }
    let mut blocks = 1i64;
    let r = (|| -> CtResult<()> {
        let Some(seg) = find_segment_rs(index, generation, err)? else {
            blocks = -1;
            return Ok(());
        };
        let mut rel = Vec::with_capacity(seg.extents.len() + 1);
        rel.push(CSiftExtent {
            start: seg.header,
            nblocks: 1,
        });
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
        let st = dir_update_rs(index, &chg, err);
        if st.is_ok() { Ok(()) } else { Err(st) }
    })();
    unlock_page(index, SIFT_DIRECTORY_BLKNO, true);
    maint_unlock(index, false);
    r.map(|()| blocks)
}
pub(crate) fn sweep_rs(index: *mut sift_abi::HostRel, err: *mut SiftErrBuf) -> CtResult<i64> {
    unsafe {
        maint_lock(index, true, err)?;
        let mut orphans = ptr::null_mut();
        let st = sift_rs_r3_store_orphans(index, ptr::null_mut(), &mut orphans, err);
        if !st.is_ok() {
            maint_unlock(index, true);
            return Err(st);
        }
        let (mut n, mut ext) = (0i32, ptr::null_mut());
        let st = sift_rs_r3_store_block_extents(orphans, &mut n, &mut ext, err);
        let blocks = if st.is_ok() {
            let mut s = 0i64;
            for i in 0..n.max(0) as usize {
                s += i64::from((*ext.add(i)).nblocks);
            }
            s
        } else {
            0
        };
        let st = if st.is_ok() && n > 0 {
            let chg = CSiftDirChange {
                release: ext,
                nrelease: n,
                extra: INVALID_BUFFER,
                ..CSiftDirChange::default()
            };
            dir_update_rs(index, &chg, err)
        } else {
            st
        };
        bms_free(orphans.cast());
        sift_pg_base::guard::free_opt(ext);
        maint_unlock(index, true);
        if st.is_ok() { Ok(blocks) } else { Err(st) }
    }
}
pub(crate) fn alloc_many_rs(
    index: *mut sift_abi::HostRel,
    nblocks: u32,
    count: i32,
    release: i32,
    err: *mut SiftErrBuf,
) -> CtResult<u32> {
    unsafe {
        maint_lock(index, false, err)?;
        let mut generation = 0u64;
        let st = sift_rs_f1_store_new_gen(index, &mut generation, &mut *err);
        if !st.is_ok() {
            maint_unlock(index, false);
            return Err(st);
        }
        let locked = (nblocks as usize) <= SIFT_ALLOC_MAX_LOCKED;
        let mut bufs = [INVALID_BUFFER; SIFT_ALLOC_MAX_LOCKED];
        let mut ext = Vec::with_capacity(count.max(0) as usize);
        for _ in 0..count.max(0) {
            let mut start = INVALID_BLOCK_NUMBER;
            let bptr = if locked {
                bufs.as_mut_ptr()
            } else {
                ptr::null_mut()
            };
            let st = crate::guard::run_ffi(err, || {
                sift_rs_f1_alloc_extent(index, nblocks, SIFT_PT_DATA, generation, bptr, &mut start)
            });
            if !st.is_ok() {
                maint_unlock(index, false);
                return Err(st);
            }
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
        let st = if !rel.is_empty() {
            let chg = CSiftDirChange {
                release: rel.as_ptr(),
                nrelease: rel.len() as i32,
                extra: INVALID_BUFFER,
                ..CSiftDirChange::default()
            };
            dir_update_rs(index, &chg, err)
        } else {
            SiftStatus::Ok
        };
        maint_unlock(index, false);
        if st.is_ok() { Ok(last) } else { Err(st) }
    }
}
pub(super) fn tomb_pjdir_head(rel: *mut sift_abi::HostRel, err: *mut SiftErrBuf) -> CtResult<u32> {
    unsafe {
        let mut snap = ptr::null_mut();
        let st = dir_read_rs(rel, true, ptr::null(), &mut snap, err);
        st.into_result()?;
        let ep = sift_tomb_find_seg(snap.cast());
        let hdr_blk = if ep.is_null() {
            None
        } else {
            Some((*ep).header_blk)
        };
        sift_dir_free(snap);
        let Some(hblk) = hdr_blk else {
            return Ok(INVALID_BLOCK_NUMBER);
        };
        let (mut hb, mut hp) = (INVALID_BUFFER, ptr::null_mut());
        let st = lane_read_locked_rs(rel, hblk, PG_BUF_SHARE as i32, &mut hb, &mut hp, err);
        st.into_result()?;
        let dh = (*lane_hdr_ptr(hp)).lanes[SIFT_TOMB_DIR_LANE].head;
        UnlockReleaseBuffer(hb);
        Ok(dh)
    }
}
pub(crate) fn dispatch(id: u32, fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<Option<u64>> {
    match id {
        14 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, None, err)?;
            let nb = fc_i64(fc.cast(), 1, err)?;
            let seed = fc_i64(fc.cast(), 2, err)?;
            let piece = fc_i32(fc.cast(), 3, err)?;
            let align = fc_i32(fc.cast(), 4, err)?;
            if nb < 0 || piece < 0 || align < 0 {
                let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
                return Err(ct_err("negative size", err));
            }
            let r = seg_write_rs(
                idx.cast(),
                nb as u64,
                seed as u64,
                piece as u32,
                align as u32,
                err,
            );
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
            r.map(Some)
        }
        15 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
            let blk = fc_i64(fc.cast(), 1, err)? as u32;
            let g = fc_i64(fc.cast(), 2, err)? as u64;
            let mut buf = INVALID_BUFFER;
            let mut _p = ptr::null_mut();
            let mut cond = false;
            let st = read_buf_op(ReadBufOpArgs {
                rel: idx.cast(),
                blk,
                read_kind: 0,
                old_buf: INVALID_BUFFER,
                lock_mode: PG_BUF_SHARE,
                buf_out: &mut buf,
                page_out: &mut _p,
                cond_ok: &mut cond,
                err,
            });
            if !st.is_ok() {
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
                return Err(st);
            }
            let st = check_page_rs(idx.cast(), buf, SIFT_PT_SEGHEADER, g, err);
            unsafe { UnlockReleaseBuffer(buf) };
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            if st.is_ok() { Ok(Some(0)) } else { Err(st) }
        }
        16 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
            let g = fc_i64(fc.cast(), 1, err)? as u64;
            let mode = fc_i32(fc.cast(), 2, err)?;
            let delay = fc_i32(fc.cast(), 3, err)?;
            let mut n = -1i64;
            if let Some(seg) = find_segment_rs(idx.cast(), g, err)? {
                sleep_ms_rs(delay, err)?;
                n = read_segment_rs(idx.cast(), &seg, mode, err)? as i64;
            }
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            Ok(Some(n as u64))
        }
        17 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, None, err)?;
            let r = seg_drop_rs(idx.cast(), fc_i64(fc.cast(), 1, err)? as u64, err);
            close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
            r.map(|v| Some(v as u64))
        }
        18 => {
            let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
            srf_init(fc.cast(), err)?;
            let mut snap = ptr::null_mut();
            let st = dir_read_rs(idx.cast(), true, ptr::null(), &mut snap, err);
            if !st.is_ok() {
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
                return Err(st);
            }
            let gens: Vec<u64> = unsafe { (*snap).segs_slice() }
                .iter()
                .map(|s| s.generation)
                .collect();
            unsafe { sift_dir_free(snap) };
            for g in gens {
                if let Some(seg) = find_segment_rs(idx.cast(), g, err)? {
                    srf_put(
                        fc.cast(),
                        &[
                            seg.generation,
                            u64::from(seg.header),
                            seg.size,
                            seg.payload,
                            seg.extents.len() as u64,
                        ],
                        &[false; 5],
                        err,
                    )?;
                }
            }
            close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            Ok(Some(0))
        }
        19 => {
            let reset = fc_bool(fc.cast(), 0, err)?;
            let dp = unsafe { sift_core_test_guc_var(122).cast::<i64>() };
            let ap = unsafe { sift_core_test_guc_var(123).cast::<i64>() };
            let vals = unsafe { [*dp as u64, *ap as u64] };
            if reset {
                unsafe {
                    *dp = 0;
                    *ap = 0;
                }
            }
            tuple_row(fc.cast(), &vals, &[false; 2], err).map(Some)
        }
        20 => {
            let vals = [
                J_PAGES_READ.swap(0, Ordering::Relaxed),
                J_RECORDS_READ.swap(0, Ordering::Relaxed),
                J_PAGES_SKIPPED.swap(0, Ordering::Relaxed),
            ];
            res_row(fc.cast(), &vals, &[false; 3], err).map(Some)
        }
        21 => {
            let mut oa = pg_leaf!(TestRelation; n1: fc_oid(fc.cast(), 0, err)?, n0: 0, i0: PG_ACCESS_SHARE_LOCK);
            crate::crt::test::checked(unsafe { oa.call(err) })?;
            let rel = oa.p0;
            let dh = tomb_pjdir_head(rel.cast(), err)?;
            let mut nblks = 0u32;
            let _ = rel_nblocks(rel.cast(), &mut nblks, err);
            let mut mn = 0u16;
            if nblks > 0 {
                let mut b = INVALID_BUFFER;
                let mut p = ptr::null_mut();
                if lane_read_locked_rs(
                    rel.cast(),
                    SIFT_METAPAGE_BLKNO,
                    PG_BUF_SHARE as i32,
                    &mut b,
                    &mut p,
                    err,
                )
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
                if lane_read_locked_rs(rel.cast(), dh, PG_BUF_SHARE as i32, &mut db, &mut p, err)
                    .is_ok()
                {
                    unsafe {
                        let d = p.add(SIFT_PAGE_DATA_OFFSET);
                        nr = ptr::read_unaligned(d.add(4).cast::<u16>());
                        mg = ptr::read_unaligned(d.add(8).cast::<u32>());
                        vr = ptr::read_unaligned(d.add(12).cast::<u16>());
                    }
                    let mut qa = InspectRuntime::default();
                    qa.n0 = 21;
                    qa.p0 = p.cast();
                    unsafe { qa.read() };
                    ok = qa.b1;
                    unsafe { UnlockReleaseBuffer(db) };
                }
            }
            close_rel(rel.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            res_row(
                fc.cast(),
                &[
                    u64::from(mn),
                    u64::from(mg),
                    u64::from(vr),
                    u64::from(nr),
                    u64::from(ok),
                ],
                &[false; 5],
                err,
            )
            .map(Some)
        }
        22 => {
            let mut oa = pg_leaf!(TestRelation; n1: fc_oid(fc.cast(), 0, err)?, n0: 0, i0: PG_ACCESS_EXCLUSIVE_LOCK);
            crate::crt::test::checked(unsafe { oa.call(err) })?;
            let rel = oa.p0;
            let dh = tomb_pjdir_head(rel.cast(), err)?;
            let mut fl = false;
            if dh != INVALID_BLOCK_NUMBER {
                let mut db = INVALID_BUFFER;
                let mut p = ptr::null_mut();
                if lane_read_locked_rs(rel.cast(), dh, PG_BUF_EXCL as i32, &mut db, &mut p, err)
                    .is_ok()
                {
                    let mut qa = InspectRuntime::default();
                    qa.n0 = 21;
                    qa.p0 = p.cast();
                    unsafe { qa.read() };
                    if qa.b0 {
                        let mut xs = CSiftXlog::default();
                        let mut wp = ptr::null_mut();
                        if xlog_start(rel.cast(), &mut xs, err).is_ok()
                            && xlog_register(&mut xs, db, 0, &mut wp, err).is_ok()
                        {
                            unsafe {
                                let cp = wp.add(SIFT_PAGE_DATA_OFFSET + 16).cast::<u32>();
                                ptr::write_unaligned(cp, ptr::read_unaligned(cp) ^ 1);
                            }
                            let _ = xlog_finish(&mut xs, err);
                            fl = true;
                        }
                    }
                    unsafe { UnlockReleaseBuffer(db) };
                }
            }
            close_rel(rel.cast(), PG_ACCESS_EXCLUSIVE_LOCK, err)?;
            Ok(Some(u64::from(fl)))
        }
        _ => Err(ct_err("unknown f1_store test id", err)),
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
                relocate_page: ptr::null(),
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
