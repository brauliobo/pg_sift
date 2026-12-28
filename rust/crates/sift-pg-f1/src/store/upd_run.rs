use crate::store::host::{InspectLimits, InspectRuntime, StoreCallback, StoreGate, StoreLock};
use crate::store::ops::prelude::*;
use crate::store::ops::{
    CSiftDirChange, CSiftDirParts, SIFT_BM25_SEGFMT_MAX, SIFT_COL_FORMAT_MAX_READ,
    SIFT_COL_FORMAT_WBUFKEY, SIFT_COL_FORMAT_WIDE_ROWS, SIFT_DIR_CHAINED, SIFT_DIR_CHAINED_USED,
    SIFT_FORMAT_MINOR_BASE, SIFT_FORMAT_MINOR_DIRCHAIN, SIFT_FORMAT_MINOR_VERS,
    SIFT_FORMAT_MINOR_WBUFKEY, SIFT_META_BASE_SIZE, SIFT_META_OFF_FL_HEAD, SIFT_META_OFF_HWM,
    SIFT_META_OFF_MINOR, SIFT_META_OFF_NEXT_GEN, SIFT_META_SIZE, SIFT_SEG_VERS, dir_is_chained,
    dir_ptr, dir_used, inval_mapping_rs, lock_dir_rs, lock_meta_rs, meta_extended, meta_ptr,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg_leaf;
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
pub fn store_update_rs(
    index: *mut sift_abi::HostRel,
    chg: &CSiftDirChange,
    publish: bool,
    published: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (pin, pin_p) =
            match crate::store::host::read_buf_mode(index, SIFT_DIRECTORY_BLKNO, 3, 0, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
        let mut ba = pg_leaf!(InspectRuntime; n0: 2);
        ba.read();
        let peek_chained = dir_is_chained(dir_ptr(pin_p));
        crate::store::host::ReleaseBuffer(pin);
        let sp_excl = SPACE_EXCLUSIVE.load(Ordering::Relaxed);
        let pending = publish && !chg.immediate && !sp_excl && (chg.nrelease > 0 || peek_chained);
        let mut qa = InspectLimits::default();
        qa.read();
        let in_vac = crate::store::freelist::sift_in_vacuum();
        let top_fxid = crate::store::host::GetTopFullTransactionIdIfAny();
        let in_par = crate::store::host::IsInParallelMode() || qa.b3;
        let xid_ok = !in_vac && (top_fxid != 0 || !in_par);
        let mut safexid = 0u64;
        if pending && xid_ok {
            let mut xa = pg_leaf!(StoreLock; n0: 14);
            crate::try_status!(xa.call(err));
            safexid = xa.u0;
        }
        let mut ga = pg_leaf!(StoreGate; n0: 1, b0: pending);
        crate::try_status!(ga.call(err));
        #[cfg(feature = "testing")]
        {
            let mut da = pg_leaf!(StoreGate; n0: 4);
            crate::try_status!(da.call(err));
        }
        let (mut mb, mut db) = (INVALID_BUFFER, INVALID_BUFFER);
        crate::try_status!(lock_meta_rs(index, PG_BUF_EXCL as i32, &mut mb, err));
        if publish {
            let st = lock_dir_rs(index, PG_BUF_EXCL as i32, &mut db, err);
            if !st.is_ok() {
                UnlockReleaseBuffer(mb);
                return st;
            }
        }
        #[cfg(feature = "testing")]
        {
            {
                let mut da = pg_leaf!(StoreGate; n0: 5, b0: false);
                let st = da.call(err);
                if !st.is_ok() {
                    if publish {
                        UnlockReleaseBuffer(db);
                    }
                    UnlockReleaseBuffer(mb);
                    return st;
                }
            }
        }
        let db_chained = publish && dir_is_chained(dir_ptr(buf_page_info(db).page));
        if (pending || (db_chained && !chg.immediate && !sp_excl)) && safexid == 0 {
            safexid = crate::store::host::ReadNextFullTransactionId();
        }
        let mut plan = CFreePlan {
            ext: ptr::null_mut(),
            n: 0,
            flbuf: INVALID_BUFFER,
            newhead: INVALID_BLOCK_NUMBER,
            _pad: 0,
        };
        if !publish && chg.nrelease > 0 {
            {
                let st = crate::guard::run_ffi(err, || {
                    sift_rs_f1_prepare_free(
                        index,
                        mb,
                        opt_slice(chg.release, chg.nrelease as usize),
                        safexid,
                        &mut plan,
                    )
                });
                if !st.is_ok() {
                    UnlockReleaseBuffer(mb);
                    return st;
                }
            }
        }
        let mut xs = CSiftXlog::default();
        let (mut mp, mut dp, mut fp) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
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
                UnlockReleaseBuffer(plan.flbuf);
            }
            if publish {
                UnlockReleaseBuffer(db);
            }
            UnlockReleaseBuffer(mb);
            return st;
        }
        let mb_used = buf_page_info(mb).used as usize;
        if mb_used < SIFT_META_SIZE {
            ptr::write_bytes(
                meta_ptr(mp).add(SIFT_META_BASE_SIZE),
                0,
                SIFT_META_SIZE - SIFT_META_BASE_SIZE,
            );
        }
        let before = *(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>());
        let (b_magic, b_fl, b_hwm, b_ng) = meta_check_fields(&before);
        let mut parts = CSiftDirParts {
            entries: ptr::null_mut(),
            n: 0,
            _pad: 0,
        };
        let mut edir: *mut u8 = ptr::null_mut();
        let mut eold: *mut CSiftSegEntry = ptr::null_mut();
        let mut echain = CSiftDirChain::default();
        let mut erel: *mut CSiftExtent = ptr::null_mut();
        let cleanup_scratch = |parts: &mut CSiftDirParts,
                               edir: *mut u8,
                               eold: *mut CSiftSegEntry,
                               erel: *mut CSiftExtent,
                               echain: &CSiftDirChain| {
            sift_dirpart_leave(ptr::from_mut(parts).cast());
            sift_pg_base::guard::free_opt(edir);
            sift_pg_base::guard::free_opt(eold);
            sift_pg_base::guard::free_opt(erel);
            if !echain.blocks.is_null() {
                sift_host_free(echain.blocks);
                sift_host_free(echain.leaf);
                sift_host_free(echain.inner);
            }
        };
        if publish {
            {
                let dpage = dir_ptr(dp);
                let echained = dir_is_chained(dpage);
                let d_ver = ptr::read_unaligned(dpage.cast::<u32>());
                let (enold, oldp) = if echained {
                    let root = ptr::read_unaligned(dpage.add(8).cast::<u32>());
                    let (mut op, mut n) = (ptr::null_mut(), 0i32);
                    let st = crate::guard::run_ffi(err, || {
                        sift_rs_f1_dirchain_load(
                            index,
                            root,
                            u64::from(d_ver),
                            &mut op,
                            &mut echain,
                            &mut n,
                        )
                    });
                    if !st.is_ok() {
                        let _ = xlog_abort(&mut xs, err);
                        UnlockReleaseBuffer(db);
                        UnlockReleaseBuffer(mb);
                        return st;
                    }
                    (n, op)
                } else {
                    let n = i32::from(ptr::read_unaligned(dpage.add(4).cast::<u16>()));
                    (n, dpage.add(8).cast::<CSiftSegEntry>())
                };
                let ecap = enold + chg.nadd;
                edir = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    dir_used(ecap.max(0) as usize),
                    8,
                    false,
                    err,
                )
                .cast();
                eold = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    enold.max(1) as usize * size_of::<CSiftSegEntry>(),
                    8,
                    false,
                    err,
                )
                .cast();
                if edir.is_null() || eold.is_null() {
                    let _ = xlog_abort(&mut xs, err);
                    cleanup_scratch(&mut parts, edir, eold, erel, &echain);
                    UnlockReleaseBuffer(db);
                    UnlockReleaseBuffer(mb);
                    return SiftStatus::ErrOom;
                }
                ptr::write_unaligned(edir.cast::<u32>(), d_ver);
                ptr::write_unaligned(edir.add(4).cast::<u16>(), enold as u16);
                ptr::write_unaligned(edir.add(6).cast::<u16>(), 0u16);
                if enold > 0 {
                    ptr::copy_nonoverlapping(
                        oldp,
                        edir.add(8).cast::<CSiftSegEntry>(),
                        enold as usize,
                    );
                    ptr::copy_nonoverlapping(oldp, eold, enold as usize);
                }
                if echained {
                    sift_dirpart_open(
                        ptr::from_mut(&mut parts).cast(),
                        ptr::from_ref(&echain).cast(),
                        eold.cast(),
                    );
                    sift_host_free(oldp);
                }
                if chg.fn_cb.is_some() {
                    let mut ma = pg_leaf!(StoreCallback; n0: 11, p0: ptr::from_mut(&mut parts), p1: ptr::from_ref(chg).cast_mut());
                    ma.p2 = meta_ptr(mp).cast();
                    ma.p3 = edir.cast();
                    ma.p4 = xp.cast();
                    let st = ma.call(err);
                    if !st.is_ok() {
                        let _ = xlog_abort(&mut xs, err);
                        cleanup_scratch(&mut parts, edir, eold, erel, &echain);
                        UnlockReleaseBuffer(db);
                        UnlockReleaseBuffer(mb);
                        return st;
                    }
                }
                let edir_nsegs = i32::from(ptr::read_unaligned(edir.add(4).cast::<u16>()));
                let edir_segs = edir.add(8).cast::<CSiftSegEntry>();
                if edir_nsegs > ecap {
                    let _ = xlog_abort(&mut xs, err);
                    cleanup_scratch(&mut parts, edir, eold, erel, &echain);
                    UnlockReleaseBuffer(db);
                    UnlockReleaseBuffer(mb);
                    let msg = format!(
                        "sift: a directory mutator added {} entries, its bound (SiftDirChange.nadd) is {}",
                        edir_nsegs - enold,
                        chg.nadd
                    );
                    return raise_ereport(PG_ELEVEL_ERROR, 0, &msg, None, None, err);
                }
                let (ver, mut dparts) = (u64::from(d_ver) + 1, ptr::null_mut());
                let ndparts = if parts.n > 0 {
                    let mut nd = 0i32;
                    let st = dirpart_arrange_rs(
                        index,
                        ptr::from_ref(&parts).cast(),
                        edir_segs,
                        edir_nsegs,
                        &mut dparts,
                        &mut nd,
                        &mut *err,
                    );
                    if !st.is_ok() {
                        let _ = xlog_abort(&mut xs, err);
                        cleanup_scratch(&mut parts, edir, eold, erel, &echain);
                        UnlockReleaseBuffer(db);
                        UnlockReleaseBuffer(mb);
                        return st;
                    }
                    nd
                } else {
                    0
                };
                let max_fmt = SIFT_FORMAT_MINOR
                    .max(SIFT_COL_FORMAT_MAX_READ as u16)
                    .max(SIFT_COL_FORMAT_WIDE_ROWS as u16) as u8;
                let a_meta = &*(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>());
                let (a_magic, a_fl, a_hwm, a_ng) = meta_check_fields(a_meta);
                let abort_pub = |dparts: *mut CSiftDirPart,
                                 xs: &mut CSiftXlog,
                                 parts: &mut CSiftDirParts,
                                 edir: *mut u8,
                                 eold: *mut CSiftSegEntry,
                                 erel: *mut CSiftExtent,
                                 echain: &CSiftDirChain,
                                 flbuf: i32| {
                    sift_pg_base::guard::free_opt(dparts);
                    let _ = xlog_abort(xs, err);
                    cleanup_scratch(parts, edir, eold, erel, echain);
                    if flbuf != INVALID_BUFFER {
                        UnlockReleaseBuffer(flbuf);
                    }
                    UnlockReleaseBuffer(db);
                    UnlockReleaseBuffer(mb);
                };
                let cst = crate::guard::run_ffi(err, || {
                    sift_rs_f1_check_dir_result(SiftRsF1CheckDirResultArgs {
                        index,
                        before_magic: b_magic,
                        before_hwm: b_hwm,
                        before_fl_head: b_fl,
                        before_next_gen: b_ng,
                        after_magic: a_magic,
                        after_hwm: a_hwm,
                        after_fl_head: a_fl,
                        after_next_gen: a_ng,
                        segs: edir_segs,
                        nsegs: edir_nsegs,
                        limit: SIFT_DIR_WIDE_MAX as i32,
                        max_fmt,
                    })
                });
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
                erel = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    rel_cap * size_of::<CSiftExtent>(),
                    8,
                    false,
                    err,
                )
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
                    ptr::copy_nonoverlapping(chg.release, erel, chg.nrelease as usize);
                }
                let mut enrel = chg.nrelease;
                let flat_max = sift_dir_flat_max();
                if !echained && ndparts == 0 && edir_nsegs <= flat_max {
                    ptr::write_unaligned(dpage.add(4).cast::<u16>(), edir_nsegs as u16);
                    if edir_nsegs > 0 {
                        ptr::copy_nonoverlapping(
                            edir_segs,
                            dpage.add(8).cast::<CSiftSegEntry>(),
                            edir_nsegs as usize,
                        );
                    }
                    page_set_used(dp, dir_used(edir_nsegs as usize) as u32);
                } else {
                    let mut root = INVALID_BLOCK_NUMBER;
                    let below = if chg.chain_below != 0 {
                        chg.chain_below
                    } else {
                        INVALID_BLOCK_NUMBER
                    };
                    let st = crate::guard::run_ffi(err, || {
                        sift_rs_f1_dirchain_write(SiftRsF1DirchainWriteArgs {
                            index,
                            metabuf: mb,
                            version: ver,
                            old: if echained { &echain } else { ptr::null() },
                            oldsegs: eold,
                            segs: opt_slice(edir_segs, edir_nsegs as usize),
                            parts: opt_slice(dparts, ndparts as usize),
                            below,
                            below_mode: chg.chain_below_mode as i32,
                            release: erel,
                            nrelease: &mut enrel,
                            root_out: &mut root,
                        })
                    });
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
                            *chg.chain_deferred = true;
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
                            let _ = crate::store::host::dir_test_op(7, false, err);
                        }
                        return SiftStatus::Ok;
                    }
                    #[cfg(feature = "testing")]
                    {
                        let st = crate::store::host::dir_test_op(6, false, err);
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
                    {
                        ptr::write_unaligned(dpage.add(4).cast::<u16>(), 0u16);
                        ptr::write_unaligned(dpage.add(6).cast::<u16>(), SIFT_DIR_CHAINED);
                        ptr::write_unaligned(dpage.add(8).cast::<u32>(), root);
                        page_set_used(dp, SIFT_DIR_CHAINED_USED);
                        let mp_minor = meta_ptr(mp).add(SIFT_META_OFF_MINOR).cast::<u16>();
                        let cur_m = ptr::read_unaligned(mp_minor);
                        ptr::write_unaligned(mp_minor, cur_m.max(SIFT_FORMAT_MINOR_DIRCHAIN));
                    }
                }
                ptr::write_unaligned(dpage.cast::<u32>(), ver as u32);
                if enrel > 0 {
                    let st = crate::guard::run_ffi(err, || {
                        sift_rs_f1_prepare_free(
                            index,
                            mb,
                            opt_slice(erel, enrel as usize),
                            safexid,
                            &mut plan,
                        )
                    });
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
                sift_pg_base::guard::free_opt(dparts);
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
                let m_now = &*(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>());
                if meta_extended(m_now) {
                    page_set_used(mp, SIFT_META_SIZE as u32);
                }
                let is_bm25 = rel_info(index).is_bm25_am;
                for &seg in opt_slice(edir_segs, edir_nsegs.max(0) as usize) {
                    let m = sift_rs_f1_seg_minor(SiftRsF1SegMinorArgs {
                        is_bm25_am: is_bm25,
                        kind: seg.kind,
                        format: seg.format,
                        flags: seg.flags,
                        bm25_max: SIFT_BM25_SEGFMT_MAX as u16,
                        col_wbufkey: SIFT_COL_FORMAT_WBUFKEY,
                        minor_wbufkey: SIFT_FORMAT_MINOR_WBUFKEY,
                        seg_vers_flag: SIFT_SEG_VERS,
                        minor_vers: SIFT_FORMAT_MINOR_VERS,
                        minor_base: SIFT_FORMAT_MINOR_BASE,
                    });
                    {
                        let mp_minor = meta_ptr(mp).add(SIFT_META_OFF_MINOR).cast::<u16>();
                        let cur_m = ptr::read_unaligned(mp_minor);
                        ptr::write_unaligned(mp_minor, cur_m.max(m));
                    }
                }
            }
        }
        apply_free(meta_ptr(mp).cast(), fp.cast(), &plan);
        let hold_inval = publish && sp_excl && chg.nrelease > 0;
        if hold_inval {
            let mut ha = pg_leaf!(InspectRuntime; n0: 0);
            ha.read();
        }
        let st = xlog_finish(&mut xs, err);
        if publish {
            cleanup_scratch(&mut parts, edir, eold, erel, &echain);
        }
        if !st.is_ok() {
            if hold_inval {
                let mut ra = pg_leaf!(InspectRuntime; n0: 1);
                ra.read();
            }
            if plan.flbuf != INVALID_BUFFER {
                UnlockReleaseBuffer(plan.flbuf);
            }
            if publish {
                UnlockReleaseBuffer(db);
            }
            UnlockReleaseBuffer(mb);
            return st;
        }
        #[cfg(feature = "testing")]
        {
            let mut da = pg_leaf!(StoreGate; n0: 5, b0: true);
            let _ = da.call(err);
        }
        if !published.is_null() {
            ptr::write_unaligned(published.byte_add(752).cast::<i32>(), 0);
            ptr::write_unaligned(published.byte_add(768).cast::<i32>(), 0);
        }
        if plan.flbuf != INVALID_BUFFER {
            UnlockReleaseBuffer(plan.flbuf);
        }
        if publish {
            UnlockReleaseBuffer(db);
        }
        UnlockReleaseBuffer(mb);
        if hold_inval {
            let _ = inval_mapping_rs(index, &mut *err);
            let mut ra = pg_leaf!(InspectRuntime; n0: 1);
            ra.read();
        }
        #[cfg(feature = "testing")]
        {
            let mut da = pg_leaf!(StoreGate; n0: 7, b0: publish);
            crate::try_status!(da.call(err));
        }
        SiftStatus::Ok
    }
}
pub fn dir_update_rs(
    index: *mut sift_abi::HostRel,
    chg: &CSiftDirChange,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    store_update_rs(index, chg, true, ptr::null_mut(), err)
}
/* ---- Freelist walk, stats, below, profile (`f1_pg.c` section 4) ---- */
