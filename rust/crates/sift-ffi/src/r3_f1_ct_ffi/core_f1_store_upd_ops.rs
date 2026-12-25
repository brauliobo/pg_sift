//! Split companion module for `core_f1_store_ops.rs`.

#[allow(unused_imports)]
use super::core_f1_store_abi::{
    F21Arg, dir_read_segs_rs, f1c_bound_of, f1c_dir_has_page_rs, f1c_err_format_newer_rs,
    f1c_err_live_corrupt_rs, f1c_err_no_free_below_rs, f1c_fl_walk_rs, f1c_init_new_pages_rs,
    f1c_live_rewrite_page_rs, f1c_meta_peek_rs, f1c_meta_set_fl_hwm_rs,
    f1c_meta_upgrade_bm25_f21_rs, f1c_new_gen_rs, f1c_ref_span_rs, f1c_rekey_layout_rs,
    f1c_write_fl_chain_rs, f1c_write_new_pages_rs, lock_meta, rekey_cb, sift_dir_read,
    sift_dir_read_range, sift_dir_read_segs, sift_dir_update, sift_dir_version, stamp_f21_cb,
    store_update,
};
#[allow(unused_imports)]
use super::core_f1_store_abi2::{
    invalidate_mapping, sift_dir_alloc, sift_dir_copy, sift_dir_free, sift_dir_pin,
    sift_dir_version_peek, sift_freelist_walk, sift_meta_update, sift_store_free_below,
    sift_store_free_profile, sift_store_free_stats, sift_store_meta_flags,
    sift_store_meta_has_flag, sift_store_removable, sift_store_space_exclusive,
    sift_wal_flush_inserted,
};
#[allow(unused_imports)]
use super::core_f1_store_ops::prelude::*;
#[allow(unused_imports)]
use super::core_f1_store_ops::{
    CSiftDirChange, CSiftDirParts, CSiftDirSnapshot, SIFT_ALLOC_MAX_LOCKED, SIFT_BM25_SEGFMT_MAX,
    SIFT_COL_FORMAT_MAX_READ, SIFT_COL_FORMAT_WBUFKEY, SIFT_COL_FORMAT_WIDE_ROWS, SIFT_DIR_CHAINED,
    SIFT_DIR_CHAINED_USED, SIFT_FORMAT_MINOR_BASE, SIFT_FORMAT_MINOR_DIRCHAIN,
    SIFT_FORMAT_MINOR_VERS, SIFT_FORMAT_MINOR_WBUFKEY, SIFT_FREELIST_CAP, SIFT_META_BASE_SIZE,
    SIFT_META_FORMAT_SIZE, SIFT_META_OFF_ANALYZER_HASH, SIFT_META_OFF_FL_HEAD, SIFT_META_OFF_FLAGS,
    SIFT_META_OFF_HWM, SIFT_META_OFF_MAGIC, SIFT_META_OFF_MINOR, SIFT_META_OFF_NDOCS,
    SIFT_META_OFF_NEXT_GEN, SIFT_META_OFF_SUM_DL, SIFT_META_SIZE, SIFT_SEG_VERS, copy_meta_into,
    dir_is_chained, dir_ptr, dir_read_rs, dir_reload_rs, dir_used, fl_used, inval_mapping_rs,
    lock_dir_alone_rs, lock_dir_rs, lock_meta_rs, meta_extended, meta_ptr, meta_update_rs,
};

fn meta_check_fields(m: &[u8; SIFT_META_SIZE]) -> (u32, u32, u32, u64) {
    let u32_at = |o: usize| u32::from_ne_bytes(m[o..o + 4].try_into().unwrap_or([0; 4]));
    let u64_at = |o: usize| u64::from_ne_bytes(m[o..o + 8].try_into().unwrap_or([0; 8]));
    (
        u32_at(0),
        u32_at(SIFT_META_OFF_FL_HEAD),
        u32_at(SIFT_META_OFF_HWM),
        u64_at(SIFT_META_OFF_NEXT_GEN),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn store_update_rs(
    index: *mut c_void,
    chg: &CSiftDirChange,
    publish: bool,
    published: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (pin, pin_p) =
        match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(index, SIFT_DIRECTORY_BLKNO, 3, 0, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
    let mut ba = SiftF1PgArgs::default();
    ba.n[0] = 2;
    pg_query(7, &mut ba);
    let peek_chained = unsafe { dir_is_chained(dir_ptr(pin_p)) };
    unsafe { crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(pin) };

    let sp_excl = space_exclusive.load(Ordering::Relaxed);
    let pending = publish && !chg.immediate && !sp_excl && (chg.nrelease > 0 || peek_chained);
    let mut qa = SiftF1PgArgs::default();
    pg_query(3, &mut qa);
    let in_vac = unsafe { crate::r3_f1_ct_ffi::core_freelist::sift_in_vacuum() };
    let top_fxid = unsafe { crate::r3_f1_ct_ffi::f1_host::GetTopFullTransactionIdIfAny() };
    let in_par = unsafe { crate::r3_f1_ct_ffi::f1_host::IsInParallelMode() } || qa.b[3];
    let xid_ok = !in_vac && (top_fxid != 0 || !in_par);
    let mut safexid = 0u64;
    if pending && xid_ok {
        let mut xa = SiftF1PgArgs::default();
        xa.n[0] = 14;
        crate::r3_core_ffi::st_try!(pg_op(5, &mut xa, err));
        safexid = xa.u[0];
    }
    let mut ga = SiftF1PgArgs::default();
    ga.n[0] = 1;
    ga.b[0] = pending;
    crate::r3_core_ffi::st_try!(pg_op(16, &mut ga, err));
    #[cfg(feature = "testing")]
    {
        let mut da = SiftF1PgArgs::default();
        da.n[0] = 4;
        crate::r3_core_ffi::st_try!(pg_op(16, &mut da, err));
    }
    let mut mb = INVALID_BUFFER;
    let mut db = INVALID_BUFFER;
    crate::r3_core_ffi::st_try!(lock_meta_rs(index, PG_BUF_EXCL as i32, &mut mb, err));
    if publish {
        let st = lock_dir_rs(index, PG_BUF_EXCL as i32, &mut db, err);
        if !st.is_ok() {
            unsafe { UnlockReleaseBuffer(mb) };
            return st;
        }
    }
    #[cfg(feature = "testing")]
    {
        let mut da = SiftF1PgArgs::default();
        da.n[0] = 5;
        da.b[0] = false;
        let st = pg_op(16, &mut da, err);
        if !st.is_ok() {
            if publish {
                unsafe { UnlockReleaseBuffer(db) };
            }
            unsafe { UnlockReleaseBuffer(mb) };
            return st;
        }
    }
    let db_chained = publish && unsafe { dir_is_chained(dir_ptr(buf_page_info(db).page)) };
    if (pending || (db_chained && !chg.immediate && !sp_excl)) && safexid == 0 {
        safexid = unsafe { crate::r3_f1_ct_ffi::f1_host::ReadNextFullTransactionId() };
    }
    let mut plan = CFreePlan {
        ext: ptr::null_mut(),
        n: 0,
        flbuf: INVALID_BUFFER,
        newhead: INVALID_BLOCK_NUMBER,
        _pad: 0,
    };
    if !publish && chg.nrelease > 0 {
        let st = unsafe {
            sift_rs_f1_prepare_free(
                index,
                mb,
                chg.release,
                chg.nrelease,
                safexid,
                &mut plan,
                err,
            )
        };
        if !st.is_ok() {
            unsafe { UnlockReleaseBuffer(mb) };
            return st;
        }
    }
    let mut xs = CSiftXlog::default();
    let mut mp = ptr::null_mut();
    let mut dp = ptr::null_mut();
    let mut fp = ptr::null_mut();
    let mut xp = ptr::null_mut();
    let mut st = xlog_start(index, &mut xs, err);
    if st.is_ok() {
        st = xlog_register(&mut xs, mb, 0, &mut mp, err);
    }
    if st.is_ok() && publish {
        st = xlog_register(&mut xs, db, 0, &mut dp, err);
    }
    if st.is_ok() && plan.flbuf != INVALID_BUFFER {
        st = xlog_register(&mut xs, plan.flbuf, 0, &mut fp, err);
    }
    if st.is_ok() && chg.extra != INVALID_BUFFER {
        st = xlog_register(&mut xs, chg.extra, 0, &mut xp, err);
    }
    if !st.is_ok() {
        if plan.flbuf != INVALID_BUFFER {
            unsafe { UnlockReleaseBuffer(plan.flbuf) };
        }
        if publish {
            unsafe { UnlockReleaseBuffer(db) };
        }
        unsafe { UnlockReleaseBuffer(mb) };
        return st;
    }
    let mb_used = buf_page_info(mb).used as usize;
    unsafe {
        if mb_used < SIFT_META_SIZE {
            ptr::write_bytes(
                meta_ptr(mp).add(SIFT_META_BASE_SIZE),
                0,
                SIFT_META_SIZE - SIFT_META_BASE_SIZE,
            );
        }
    }
    let before = unsafe { *(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>()) };
    let (b_magic, b_fl, b_hwm, b_ng) = meta_check_fields(&before);

    let mut parts = CSiftDirParts {
        entries: ptr::null_mut(),
        n: 0,
        _pad: 0,
    };
    let mut edir: *mut u8 = ptr::null_mut();
    let mut eold: *mut CSiftSegEntry = ptr::null_mut();
    let mut echain: CSiftDirChain = unsafe { core::mem::zeroed() };
    let mut erel: *mut CSiftExtent = ptr::null_mut();

    let cleanup_scratch = |parts: &mut CSiftDirParts,
                           edir: *mut u8,
                           eold: *mut CSiftSegEntry,
                           erel: *mut CSiftExtent,
                           echain: &CSiftDirChain| unsafe {
        sift_dirpart_leave(ptr::from_mut(parts).cast());
        if !edir.is_null() {
            sift_host_free(edir.cast());
        }
        if !eold.is_null() {
            sift_host_free(eold.cast());
        }
        if !erel.is_null() {
            sift_host_free(erel.cast());
        }
        if !echain.blocks.is_null() {
            sift_host_free(echain.blocks.cast());
            sift_host_free(echain.leaf.cast());
            sift_host_free(echain.inner.cast());
        }
    };

    if publish {
        let dpage = unsafe { dir_ptr(dp) };
        let echained = unsafe { dir_is_chained(dpage) };
        let d_ver = unsafe { ptr::read_unaligned(dpage.cast::<u32>()) };
        let (enold, oldp) = if echained {
            let root = unsafe { ptr::read_unaligned(dpage.add(8).cast::<u32>()) };
            let mut op = ptr::null_mut();
            let mut n = 0i32;
            let st = unsafe {
                sift_rs_f1_dirchain_load(
                    index,
                    root,
                    u64::from(d_ver),
                    &mut op,
                    &mut echain,
                    &mut n,
                    err,
                )
            };
            if !st.is_ok() {
                let _ = xlog_abort(&mut xs, err);
                unsafe {
                    UnlockReleaseBuffer(db);
                    UnlockReleaseBuffer(mb);
                }
                return st;
            }
            (n, op)
        } else {
            let n = unsafe { ptr::read_unaligned(dpage.add(4).cast::<u16>()) } as c_int;
            (n, unsafe { dpage.add(8).cast::<CSiftSegEntry>() })
        };
        let ecap = enold + chg.nadd;
        edir = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                dir_used(ecap.max(0) as usize),
                8,
                false,
                err,
            )
        }
        .cast();
        eold = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                enold.max(1) as usize * size_of::<CSiftSegEntry>(),
                8,
                false,
                err,
            )
        }
        .cast();
        if edir.is_null() || eold.is_null() {
            let _ = xlog_abort(&mut xs, err);
            cleanup_scratch(&mut parts, edir, eold, erel, &echain);
            unsafe {
                UnlockReleaseBuffer(db);
                UnlockReleaseBuffer(mb);
            }
            return SiftStatus::ErrOom;
        }
        unsafe {
            ptr::write_unaligned(edir.cast::<u32>(), d_ver);
            ptr::write_unaligned(edir.add(4).cast::<u16>(), enold as u16);
            ptr::write_unaligned(edir.add(6).cast::<u16>(), 0u16);
            if enold > 0 {
                ptr::copy_nonoverlapping(oldp, edir.add(8).cast::<CSiftSegEntry>(), enold as usize);
                ptr::copy_nonoverlapping(oldp, eold, enold as usize);
            }
            if echained {
                sift_dirpart_open(
                    ptr::from_mut(&mut parts).cast(),
                    ptr::from_ref(&echain).cast(),
                    eold.cast(),
                );
                sift_host_free(oldp.cast());
            }
        }
        if chg.fn_cb.is_some() {
            let mut ma = SiftF1PgArgs::default();
            ma.n[0] = 11;
            ma.p[0] = ptr::from_mut(&mut parts).cast();
            ma.p[1] = ptr::from_ref(chg).cast_mut().cast();
            ma.p[2] = unsafe { meta_ptr(mp) }.cast();
            ma.p[3] = edir.cast();
            ma.p[4] = xp.cast();
            let st = pg_op(12, &mut ma, err);
            if !st.is_ok() {
                let _ = xlog_abort(&mut xs, err);
                cleanup_scratch(&mut parts, edir, eold, erel, &echain);
                unsafe {
                    UnlockReleaseBuffer(db);
                    UnlockReleaseBuffer(mb);
                }
                return st;
            }
        }
        let edir_nsegs = unsafe { ptr::read_unaligned(edir.add(4).cast::<u16>()) } as c_int;
        let edir_segs = unsafe { edir.add(8).cast::<CSiftSegEntry>() };
        if edir_nsegs > ecap {
            let _ = xlog_abort(&mut xs, err);
            cleanup_scratch(&mut parts, edir, eold, erel, &echain);
            unsafe {
                UnlockReleaseBuffer(db);
                UnlockReleaseBuffer(mb);
            }
            let msg = format!(
                "sift: a directory mutator added {} entries, its bound (SiftDirChange.nadd) is {}",
                edir_nsegs - enold,
                chg.nadd
            );
            return raise_ereport(PG_ELEVEL_ERROR, 0, &msg, None, None, err);
        }
        let ver = u64::from(d_ver) + 1;
        let mut dparts: *mut CSiftDirPart = ptr::null_mut();
        let ndparts = if parts.n > 0 {
            let mut nd = 0i32;
            let st = unsafe {
                dirpart_arrange_rs(
                    index,
                    ptr::from_ref(&parts).cast(),
                    edir_segs,
                    edir_nsegs,
                    &mut dparts,
                    &mut nd,
                    err,
                )
            };
            if !st.is_ok() {
                let _ = xlog_abort(&mut xs, err);
                cleanup_scratch(&mut parts, edir, eold, erel, &echain);
                unsafe {
                    UnlockReleaseBuffer(db);
                    UnlockReleaseBuffer(mb);
                }
                return st;
            }
            nd
        } else {
            0
        };
        let max_fmt = SIFT_FORMAT_MINOR
            .max(SIFT_COL_FORMAT_MAX_READ)
            .max(SIFT_COL_FORMAT_WIDE_ROWS) as u8;
        let a_meta = unsafe { &*(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>()) };
        let (a_magic, a_fl, a_hwm, a_ng) = meta_check_fields(a_meta);
        let abort_pub = |dparts: *mut CSiftDirPart,
                         xs: &mut CSiftXlog,
                         parts: &mut CSiftDirParts,
                         edir: *mut u8,
                         eold: *mut CSiftSegEntry,
                         erel: *mut CSiftExtent,
                         echain: &CSiftDirChain,
                         flbuf: i32| {
            if !dparts.is_null() {
                unsafe { sift_host_free(dparts.cast()) };
            }
            let _ = xlog_abort(xs, err);
            cleanup_scratch(parts, edir, eold, erel, echain);
            unsafe {
                if flbuf != INVALID_BUFFER {
                    UnlockReleaseBuffer(flbuf);
                }
                UnlockReleaseBuffer(db);
                UnlockReleaseBuffer(mb);
            }
        };
        let cst = unsafe {
            sift_rs_f1_check_dir_result(
                index,
                b_magic,
                b_hwm,
                b_fl,
                b_ng,
                a_magic,
                a_hwm,
                a_fl,
                a_ng,
                edir_segs,
                edir_nsegs,
                SIFT_DIR_WIDE_MAX as c_int,
                max_fmt,
                err,
            )
        };
        if !cst.is_ok() {
            abort_pub(
                dparts,
                &mut xs,
                &mut parts,
                edir,
                eold,
                erel,
                &echain,
                INVALID_BUFFER,
            );
            return cst;
        }
        let rel_cap = chg.nrelease.max(0) as usize
            + echain.nleaves as usize
            + echain.ninner as usize
            + 2
            + edir_nsegs.max(0) as usize;
        erel = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                rel_cap * size_of::<CSiftExtent>(),
                8,
                false,
                err,
            )
        }
        .cast();
        if erel.is_null() {
            abort_pub(
                dparts,
                &mut xs,
                &mut parts,
                edir,
                eold,
                erel,
                &echain,
                INVALID_BUFFER,
            );
            return SiftStatus::ErrOom;
        }
        if chg.nrelease > 0 {
            unsafe { ptr::copy_nonoverlapping(chg.release, erel, chg.nrelease as usize) };
        }
        let mut enrel = chg.nrelease;
        let flat_max = sift_dir_flat_max();
        if !echained && ndparts == 0 && edir_nsegs <= flat_max {
            unsafe {
                ptr::write_unaligned(dpage.add(4).cast::<u16>(), edir_nsegs as u16);
                if edir_nsegs > 0 {
                    ptr::copy_nonoverlapping(
                        edir_segs,
                        dpage.add(8).cast::<CSiftSegEntry>(),
                        edir_nsegs as usize,
                    );
                }
                page_set_used(dp, dir_used(edir_nsegs as usize) as u32);
            }
        } else {
            let mut root = INVALID_BLOCK_NUMBER;
            let below = if chg.chain_below != 0 {
                chg.chain_below
            } else {
                INVALID_BLOCK_NUMBER
            };
            let st = unsafe {
                sift_rs_f1_dirchain_write(
                    index,
                    mb,
                    ver,
                    if echained { &echain } else { ptr::null() },
                    eold,
                    edir_segs,
                    edir_nsegs,
                    dparts,
                    ndparts,
                    below,
                    chg.chain_below_mode as c_int,
                    erel,
                    &mut enrel,
                    &mut root,
                    err,
                )
            };
            if !st.is_ok() {
                abort_pub(
                    dparts,
                    &mut xs,
                    &mut parts,
                    edir,
                    eold,
                    erel,
                    &echain,
                    INVALID_BUFFER,
                );
                return st;
            }
            if root == INVALID_BLOCK_NUMBER {
                if !chg.chain_deferred.is_null() {
                    unsafe { *chg.chain_deferred = true };
                }
                abort_pub(
                    dparts,
                    &mut xs,
                    &mut parts,
                    edir,
                    eold,
                    erel,
                    &echain,
                    INVALID_BUFFER,
                );
                #[cfg(feature = "testing")]
                {
                    let _ = crate::r3_f1_ct_ffi::f1_host::dir_test_op(7, false, err);
                }
                return SiftStatus::Ok;
            }
            #[cfg(feature = "testing")]
            {
                let st = crate::r3_f1_ct_ffi::f1_host::dir_test_op(6, false, err);
                if !st.is_ok() {
                    abort_pub(
                        dparts,
                        &mut xs,
                        &mut parts,
                        edir,
                        eold,
                        erel,
                        &echain,
                        INVALID_BUFFER,
                    );
                    return st;
                }
            }
            unsafe {
                ptr::write_unaligned(dpage.add(4).cast::<u16>(), 0u16);
                ptr::write_unaligned(dpage.add(6).cast::<u16>(), SIFT_DIR_CHAINED);
                ptr::write_unaligned(dpage.add(8).cast::<u32>(), root);
                page_set_used(dp, SIFT_DIR_CHAINED_USED);
                let mp_minor = meta_ptr(mp).add(SIFT_META_OFF_MINOR).cast::<u16>();
                let cur_m = ptr::read_unaligned(mp_minor);
                ptr::write_unaligned(mp_minor, cur_m.max(SIFT_FORMAT_MINOR_DIRCHAIN));
            }
        }
        unsafe { ptr::write_unaligned(dpage.cast::<u32>(), ver as u32) };
        if enrel > 0 {
            let st =
                unsafe { sift_rs_f1_prepare_free(index, mb, erel, enrel, safexid, &mut plan, err) };
            if !st.is_ok() {
                abort_pub(
                    dparts,
                    &mut xs,
                    &mut parts,
                    edir,
                    eold,
                    erel,
                    &echain,
                    INVALID_BUFFER,
                );
                return st;
            }
        }
        unsafe {
            let live_m = meta_ptr(buf_page_info(mb).page);
            ptr::copy_nonoverlapping(
                live_m.add(SIFT_META_OFF_HWM),
                meta_ptr(mp).add(SIFT_META_OFF_HWM),
                4,
            );
            ptr::copy_nonoverlapping(
                live_m.add(SIFT_META_OFF_FL_HEAD),
                meta_ptr(mp).add(SIFT_META_OFF_FL_HEAD),
                4,
            );
            if !dparts.is_null() {
                sift_host_free(dparts.cast());
            }
        }
        if plan.flbuf != INVALID_BUFFER {
            let st = xlog_register(&mut xs, plan.flbuf, 0, &mut fp, err);
            if !st.is_ok() {
                abort_pub(
                    ptr::null_mut(),
                    &mut xs,
                    &mut parts,
                    edir,
                    eold,
                    erel,
                    &echain,
                    plan.flbuf,
                );
                return st;
            }
        }
        let m_now = unsafe { &*(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>()) };
        if meta_extended(m_now) {
            page_set_used(mp, SIFT_META_SIZE as u32);
        }
        let is_bm25 = rel_info(index).is_bm25_am;
        for i in 0..edir_nsegs.max(0) as usize {
            let seg = unsafe { *edir_segs.add(i) };
            let m = sift_rs_f1_seg_minor(
                is_bm25,
                seg.kind,
                seg.format,
                seg.flags,
                SIFT_BM25_SEGFMT_MAX,
                SIFT_COL_FORMAT_WBUFKEY,
                SIFT_FORMAT_MINOR_WBUFKEY,
                SIFT_SEG_VERS,
                SIFT_FORMAT_MINOR_VERS,
                SIFT_FORMAT_MINOR_BASE,
            );
            unsafe {
                let mp_minor = meta_ptr(mp).add(SIFT_META_OFF_MINOR).cast::<u16>();
                let cur_m = ptr::read_unaligned(mp_minor);
                ptr::write_unaligned(mp_minor, cur_m.max(m));
            }
        }
    }
    unsafe { apply_free(meta_ptr(mp).cast(), fp.cast(), &plan) };
    let hold_inval = publish && sp_excl && chg.nrelease > 0;
    if hold_inval {
        let mut ha = SiftF1PgArgs::default();
        ha.n[0] = 0;
        pg_query(7, &mut ha);
    }
    let st = xlog_finish(&mut xs, err);
    if publish {
        cleanup_scratch(&mut parts, edir, eold, erel, &echain);
    }
    if !st.is_ok() {
        if hold_inval {
            let mut ra = SiftF1PgArgs::default();
            ra.n[0] = 1;
            pg_query(7, &mut ra);
        }
        if plan.flbuf != INVALID_BUFFER {
            unsafe { UnlockReleaseBuffer(plan.flbuf) };
        }
        if publish {
            unsafe { UnlockReleaseBuffer(db) };
        }
        unsafe { UnlockReleaseBuffer(mb) };
        return st;
    }
    #[cfg(feature = "testing")]
    {
        let mut da = SiftF1PgArgs::default();
        da.n[0] = 5;
        da.b[0] = true;
        let _ = pg_op(16, &mut da, err);
    }
    if !published.is_null() {
        // `SiftWriteTarget.nspare` at 752, `ntaken` at 768.
        unsafe {
            ptr::write_unaligned(published.cast::<u8>().add(752).cast::<i32>(), 0);
            ptr::write_unaligned(published.cast::<u8>().add(768).cast::<i32>(), 0);
        }
    }
    if plan.flbuf != INVALID_BUFFER {
        unsafe { UnlockReleaseBuffer(plan.flbuf) };
    }
    if publish {
        unsafe { UnlockReleaseBuffer(db) };
    }
    unsafe { UnlockReleaseBuffer(mb) };
    if hold_inval {
        let _ = inval_mapping_rs(index, err);
        let mut ra = SiftF1PgArgs::default();
        ra.n[0] = 1;
        pg_query(7, &mut ra);
    }
    #[cfg(feature = "testing")]
    {
        let mut da = SiftF1PgArgs::default();
        da.n[0] = 7;
        da.b[0] = publish;
        crate::r3_core_ffi::st_try!(pg_op(16, &mut da, err));
    }
    SiftStatus::Ok
}

pub(crate) fn dir_update_rs(
    index: *mut c_void,
    chg: &CSiftDirChange,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    store_update_rs(index, chg, true, ptr::null_mut(), err)
}

/* ---- Freelist walk, stats, below, profile (`f1_pg.c` section 4) ---- */
