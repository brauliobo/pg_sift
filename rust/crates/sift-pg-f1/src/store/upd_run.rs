use crate::store::host::{InspectLimits, InspectRuntime, StoreCallback, StoreGate, StoreLock};
use crate::store::ops::prelude::*;
use crate::store::ops::{
    CSiftDirChange, CSiftDirParts, SIFT_BM25_SEGFMT_MAX, SIFT_COL_FORMAT_MAX_READ,
    SIFT_COL_FORMAT_WBUFKEY, SIFT_COL_FORMAT_WIDE_ROWS, SIFT_DIR_CHAINED, SIFT_DIR_CHAINED_USED,
    SIFT_FORMAT_MINOR_BASE, SIFT_FORMAT_MINOR_DIRCHAIN, SIFT_FORMAT_MINOR_VERS,
    SIFT_FORMAT_MINOR_WBUFKEY, SIFT_META_BASE_SIZE, SIFT_META_OFF_FL_HEAD, SIFT_META_OFF_HWM,
    SIFT_META_OFF_MINOR, SIFT_META_OFF_NEXT_GEN, SIFT_META_SIZE, SIFT_SEG_VERS, dir_is_chained,
    dir_ptr, dir_used, meta_extended, meta_ptr, try_inval_mapping, try_lock_dir, try_lock_meta,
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
pub(crate) fn try_store_update(
    index: *mut sift_abi::HostRel,
    chg: &CSiftDirChange,
    publish: bool,
    published: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let (pin, pin_p) = try_read_buf(index, SIFT_DIRECTORY_BLKNO, 3, 0)?;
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
            safexid = pg_leaf!(StoreLock; n0: 14).try_run()?.u0;
        }
        pg_leaf!(StoreGate; n0: 1, b0: pending).try_call()?;
        #[cfg(feature = "testing")]
        pg_leaf!(StoreGate; n0: 4).try_call()?;
        let mb_guard = LockedBuf::new(try_lock_meta(index, PG_BUF_EXCL as i32)?, ptr::null_mut());
        let mb = mb_guard.buf;
        let db_guard = if publish {
            LockedBuf::new(try_lock_dir(index, PG_BUF_EXCL as i32)?, ptr::null_mut())
        } else {
            LockedBuf::invalid()
        };
        let db = db_guard.buf;
        #[cfg(feature = "testing")]
        pg_leaf!(StoreGate; n0: 5, b0: false).try_call()?;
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
            sift_rs_f1_prepare_free(
                index,
                mb,
                opt_slice(chg.release, chg.nrelease.max(0) as usize),
                safexid,
                &mut plan,
            )?;
        }
        let mut fl_guard = LockedBuf::new(plan.flbuf, ptr::null_mut());
        let mut xs = try_xlog_start(index)?;
        let mp = try_xlog_register(&mut xs, mb, 0)?;
        let dp = if publish {
            try_xlog_register(&mut xs, db, 0)?
        } else {
            ptr::null_mut()
        };
        let mut fp = if plan.flbuf != INVALID_BUFFER {
            try_xlog_register(&mut xs, plan.flbuf, 0)?
        } else {
            ptr::null_mut()
        };
        let xp = if chg.extra != INVALID_BUFFER {
            try_xlog_register(&mut xs, chg.extra, 0)?
        } else {
            ptr::null_mut()
        };
        let mb_used = buf_page_info(mb).used as usize;
        if mb_used < SIFT_META_SIZE {
            sift_pg_base::zero::zero_slice(
                meta_ptr(mp).add(SIFT_META_BASE_SIZE),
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
            let dpage = dir_ptr(dp);
            let echained = dir_is_chained(dpage);
            let d_ver = ptr::read_unaligned(dpage.cast::<u32>());
            let (enold, oldp) = if echained {
                let root = ptr::read_unaligned(dpage.add(8).cast::<u32>());
                let (mut op, mut n) = (ptr::null_mut(), 0i32);
                if let Err(e) = sift_rs_f1_dirchain_load(
                    index,
                    root,
                    u64::from(d_ver),
                    &mut op,
                    &mut echain,
                    &mut n,
                ) {
                    let _ = try_xlog_abort(&mut xs);
                    return Err(e);
                }
                (n, op)
            } else {
                let n = i32::from(ptr::read_unaligned(dpage.add(4).cast::<u16>()));
                (n, dpage.add(8).cast::<CSiftSegEntry>())
            };
            let ecap = enold + chg.nadd;
            let alloc_res = (|| -> Result<(*mut u8, *mut CSiftSegEntry), SiftError> {
                let p1 = crate::common::pg_alloc_aligned(
                    ptr::null_mut(),
                    dir_used(ecap.max(0) as usize),
                    8,
                    false,
                )?;
                let p2 = crate::common::pg_alloc_aligned(
                    ptr::null_mut(),
                    enold.max(1) as usize * size_of::<CSiftSegEntry>(),
                    8,
                    false,
                )
                .inspect_err(|_| sift_host_free(p1))?;
                Ok((p1, p2.cast()))
            })();
            match alloc_res {
                Ok((p1, p2)) => {
                    edir = p1;
                    eold = p2;
                }
                Err(e) => {
                    let _ = try_xlog_abort(&mut xs);
                    cleanup_scratch(&mut parts, edir, eold, erel, &echain);
                    return Err(e);
                }
            }
            ptr::write_unaligned(edir.cast::<u32>(), d_ver);
            ptr::write_unaligned(edir.add(4).cast::<u16>(), enold as u16);
            ptr::write_unaligned(edir.add(6).cast::<u16>(), 0u16);
            if enold > 0 {
                sift_pg_base::guard::copy_opt(
                    oldp,
                    edir.add(8).cast::<CSiftSegEntry>(),
                    enold.max(0) as usize,
                );
                sift_pg_base::guard::copy_opt(oldp, eold, enold.max(0) as usize);
            }
            if echained {
                sift_dirpart_open(
                    ptr::from_mut(&mut parts).cast(),
                    ptr::from_ref(&echain).cast(),
                    eold.cast(),
                );
                sift_host_free(oldp);
            }
            if chg.fn_cb.is_some()
                && let Err(e) = pg_leaf!(
                    StoreCallback;
                    n0: 11,
                    p0: ptr::from_mut(&mut parts),
                    p1: ptr::from_ref(chg).cast_mut(),
                    p2: meta_ptr(mp),
                    p3: edir,
                    p4: xp
                )
                .try_call()
            {
                let _ = try_xlog_abort(&mut xs);
                cleanup_scratch(&mut parts, edir, eold, erel, &echain);
                return Err(e);
            }
            let edir_nsegs = i32::from(ptr::read_unaligned(edir.add(4).cast::<u16>()));
            let edir_segs = edir.add(8).cast::<CSiftSegEntry>();
            if edir_nsegs > ecap {
                let _ = try_xlog_abort(&mut xs);
                cleanup_scratch(&mut parts, edir, eold, erel, &echain);
                let msg = format!(
                    "sift: a directory mutator added {} entries, its bound (SiftDirChange.nadd) is {}",
                    edir_nsegs - enold,
                    chg.nadd
                );
                return try_raise_ereport(PG_ELEVEL_ERROR, 0, &msg, None, None);
            }
            let (ver, mut dparts) = (u64::from(d_ver) + 1, ptr::null_mut());
            let ndparts = if parts.n > 0 {
                let mut nd = 0i32;
                if let Err(e) = crate::guard::call_host(|eb| {
                    dirpart_arrange_rs(
                        index,
                        ptr::from_ref(&parts).cast(),
                        edir_segs,
                        edir_nsegs,
                        &mut dparts,
                        &mut nd,
                        eb,
                    )
                }) {
                    let _ = try_xlog_abort(&mut xs);
                    cleanup_scratch(&mut parts, edir, eold, erel, &echain);
                    return Err(e);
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
                             echain: &CSiftDirChain| {
                sift_pg_base::guard::free_opt(dparts);
                let _ = try_xlog_abort(xs);
                cleanup_scratch(parts, edir, eold, erel, echain);
            };
            if let Err(e) = sift_rs_f1_check_dir_result(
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
                SIFT_DIR_WIDE_MAX as i32,
                max_fmt,
            ) {
                abort_pub(dparts, &mut xs, &mut parts, edir, eold, erel, &echain);
                return Err(e);
            }
            let rel_cap = chg.nrelease.max(0) as usize
                + echain.nleaves as usize
                + echain.ninner as usize
                + 2
                + edir_nsegs.max(0) as usize;
            erel = match crate::common::pg_alloc_aligned(
                ptr::null_mut(),
                rel_cap * size_of::<CSiftExtent>(),
                8,
                false,
            ) {
                Ok(p) => p.cast(),
                Err(e) => {
                    abort_pub(dparts, &mut xs, &mut parts, edir, eold, erel, &echain);
                    return Err(e);
                }
            };
            if chg.nrelease > 0 {
                sift_pg_base::guard::copy_opt(chg.release, erel, chg.nrelease.max(0) as usize);
            }
            let mut enrel = chg.nrelease;
            let flat_max = sift_dir_flat_max();
            if !echained && ndparts == 0 && edir_nsegs <= flat_max {
                ptr::write_unaligned(dpage.add(4).cast::<u16>(), edir_nsegs as u16);
                if edir_nsegs > 0 {
                    sift_pg_base::guard::copy_opt(
                        edir_segs,
                        dpage.add(8).cast::<CSiftSegEntry>(),
                        edir_nsegs.max(0) as usize,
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
                if let Err(e) = sift_rs_f1_dirchain_write(
                    index,
                    mb,
                    ver,
                    if echained { &echain } else { ptr::null() },
                    eold,
                    opt_slice(edir_segs, edir_nsegs.max(0) as usize),
                    opt_slice(dparts, ndparts.max(0) as usize),
                    below,
                    chg.chain_below_mode as i32,
                    erel,
                    &mut enrel,
                    &mut root,
                ) {
                    abort_pub(dparts, &mut xs, &mut parts, edir, eold, erel, &echain);
                    return Err(e);
                }
                if root == INVALID_BLOCK_NUMBER {
                    if !chg.chain_deferred.is_null() {
                        *chg.chain_deferred = true;
                    }
                    abort_pub(dparts, &mut xs, &mut parts, edir, eold, erel, &echain);
                    drop(fl_guard);
                    drop(db_guard);
                    drop(mb_guard);
                    #[cfg(feature = "testing")]
                    let _ = pg_leaf!(StoreGate; n0: 7, b0: false).try_call();
                    return Ok(());
                }
                #[cfg(feature = "testing")]
                if let Err(e) = pg_leaf!(StoreGate; n0: 6, b0: false).try_call() {
                    abort_pub(dparts, &mut xs, &mut parts, edir, eold, erel, &echain);
                    return Err(e);
                }
                ptr::write_unaligned(dpage.add(4).cast::<u16>(), 0u16);
                ptr::write_unaligned(dpage.add(6).cast::<u16>(), SIFT_DIR_CHAINED);
                ptr::write_unaligned(dpage.add(8).cast::<u32>(), root);
                page_set_used(dp, SIFT_DIR_CHAINED_USED);
                let mp_minor = meta_ptr(mp).add(SIFT_META_OFF_MINOR).cast::<u16>();
                let cur_m = ptr::read_unaligned(mp_minor);
                ptr::write_unaligned(mp_minor, cur_m.max(SIFT_FORMAT_MINOR_DIRCHAIN));
            }
            ptr::write_unaligned(dpage.cast::<u32>(), ver as u32);
            if enrel > 0
                && let Err(e) = sift_rs_f1_prepare_free(
                    index,
                    mb,
                    opt_slice(erel, enrel.max(0) as usize),
                    safexid,
                    &mut plan,
                )
            {
                abort_pub(dparts, &mut xs, &mut parts, edir, eold, erel, &echain);
                return Err(e);
            }
            fl_guard.buf = plan.flbuf;
            let live_m = meta_ptr(buf_page_info(mb).page);
            sift_pg_base::guard::copy_opt(
                live_m.add(SIFT_META_OFF_HWM),
                meta_ptr(mp).add(SIFT_META_OFF_HWM),
                4,
            );
            sift_pg_base::guard::copy_opt(
                live_m.add(SIFT_META_OFF_FL_HEAD),
                meta_ptr(mp).add(SIFT_META_OFF_FL_HEAD),
                4,
            );
            sift_pg_base::guard::free_opt(dparts);
            if plan.flbuf != INVALID_BUFFER {
                fp = match try_xlog_register(&mut xs, plan.flbuf, 0) {
                    Ok(p) => p,
                    Err(e) => {
                        abort_pub(
                            ptr::null_mut(),
                            &mut xs,
                            &mut parts,
                            edir,
                            eold,
                            erel,
                            &echain,
                        );
                        return Err(e);
                    }
                };
            }
            let m_now = &*(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>());
            if meta_extended(m_now) {
                page_set_used(mp, SIFT_META_SIZE as u32);
            }
            let is_bm25 = rel_info(index).is_bm25_am;
            for &seg in opt_slice(edir_segs, edir_nsegs.max(0) as usize) {
                let m = sift_rs_f1_seg_minor(
                    is_bm25,
                    seg.kind,
                    seg.format,
                    seg.flags,
                    SIFT_BM25_SEGFMT_MAX as u16,
                    SIFT_COL_FORMAT_WBUFKEY,
                    SIFT_FORMAT_MINOR_WBUFKEY,
                    SIFT_SEG_VERS,
                    SIFT_FORMAT_MINOR_VERS,
                    SIFT_FORMAT_MINOR_BASE,
                );
                let mp_minor = meta_ptr(mp).add(SIFT_META_OFF_MINOR).cast::<u16>();
                let cur_m = ptr::read_unaligned(mp_minor);
                ptr::write_unaligned(mp_minor, cur_m.max(m));
            }
        }
        apply_free(meta_ptr(mp).cast(), fp.cast(), &plan);
        let hold_inval = publish && sp_excl && chg.nrelease > 0;
        if hold_inval {
            let mut ha = pg_leaf!(InspectRuntime; n0: 0);
            ha.read();
        }
        let finish_res = try_xlog_finish(&mut xs);
        if publish {
            cleanup_scratch(&mut parts, edir, eold, erel, &echain);
        }
        if let Err(e) = finish_res {
            if hold_inval {
                let mut ra = pg_leaf!(InspectRuntime; n0: 1);
                ra.read();
            }
            return Err(e);
        }
        #[cfg(feature = "testing")]
        let _ = pg_leaf!(StoreGate; n0: 5, b0: true).try_call();
        if !published.is_null() {
            let wt = published.cast::<crate::store::types::CSiftF1WriteTarget>();
            ptr::write_unaligned(&raw mut (*wt).nspare, 0);
            ptr::write_unaligned(&raw mut (*wt).ntaken, 0);
        }
        drop(fl_guard);
        drop(db_guard);
        drop(mb_guard);
        if hold_inval {
            let _ = try_inval_mapping(index);
            let mut ra = pg_leaf!(InspectRuntime; n0: 1);
            ra.read();
        }
        #[cfg(feature = "testing")]
        pg_leaf!(StoreGate; n0: 7, b0: publish).try_call()?;
        Ok(())
    }
}
pub(crate) fn try_dir_update(
    index: *mut sift_abi::HostRel,
    chg: &CSiftDirChange,
) -> Result<(), SiftError> {
    try_store_update(index, chg, true, ptr::null_mut())
}
pub fn dir_update_rs(
    index: *mut sift_abi::HostRel,
    chg: &CSiftDirChange,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || try_dir_update(index, chg)) }
}
/* ---- Freelist walk, stats, below, profile (`f1_pg.c` section 4) ---- */
