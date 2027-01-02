use crate::store::dir_edit::{DirEdit, DirMutator};
use crate::store::host::{InspectLimits, InspectRuntime, StoreCallback, StoreGate, StoreLock};
use crate::store::ops::prelude::*;
use crate::store::ops::{
    CSiftDirChange, SIFT_BM25_SEGFMT_MAX, SIFT_COL_FORMAT_MAX_READ, SIFT_COL_FORMAT_WBUFKEY, SIFT_COL_FORMAT_WIDE_ROWS,
    SIFT_DIR_CHAINED, SIFT_DIR_CHAINED_USED, SIFT_FORMAT_MINOR_BASE, SIFT_FORMAT_MINOR_DIRCHAIN,
    SIFT_FORMAT_MINOR_VERS, SIFT_FORMAT_MINOR_WBUFKEY, SIFT_META_BASE_SIZE, SIFT_META_SIZE, SIFT_SEG_VERS,
    dir_is_chained, dir_used, meta_extended, try_inval_mapping, try_lock_dir, try_lock_meta,
};
use crate::store::types::{CSiftF1DirHeader, CSiftF1MetaPage};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::pg_leaf;
pub(crate) fn try_store_update(
    index: &sift_abi::HostRel,
    chg: &CSiftDirChange,
    edit: Option<DirMutator<'_>>,
    publish: bool,
    published: Option<&sift_abi::HostWriteTarget>,
) -> Result<(), SiftError> {
    unsafe {
        let page = crate::store::host::try_read_page(index, SIFT_DIRECTORY_BLKNO, 3, 0)?;
        let mut ba = pg_leaf!(InspectRuntime; n0: 2);
        ba.read();
        let peek_chained =
            ptr::read_volatile(page.page().get().cast::<u8>().add(SIFT_PAGE_DATA_OFFSET + 6).cast::<u16>())
                & crate::store::ops::SIFT_DIR_CHAINED
                != 0;
        drop(page);
        let sp_excl = SPACE_EXCLUSIVE.load(Ordering::Relaxed);
        let pending = publish && !chg.immediate && !sp_excl && (chg.nrelease > 0 || peek_chained);
        let mut qa = InspectLimits::default();
        qa.read();
        let in_vac = crate::store::freelist::sift_in_vacuum();
        let top_fxid = sift_pg_sys::pg::GetTopFullTransactionIdIfAny().value;
        let in_par = sift_pg_sys::pg::IsInParallelMode() || qa.b3;
        let xid_ok = !in_vac && (top_fxid != 0 || !in_par);
        let mut safexid = 0u64;
        if pending && xid_ok {
            safexid = pg_leaf!(StoreLock; n0: 14).try_run()?.u0;
        }
        pg_leaf!(StoreGate; n0: 1, b0: pending).try_call()?;
        #[cfg(feature = "testing")]
        pg_leaf!(StoreGate; n0: 4).try_call()?;
        let mb_guard = try_lock_meta(index, PG_BUF_EXCL as i32)?;
        let mb = mb_guard.buf;
        let db_guard = if publish { try_lock_dir(index, PG_BUF_EXCL as i32)? } else { LockedBuf::invalid() };
        let db = db_guard.buf;
        #[cfg(feature = "testing")]
        pg_leaf!(StoreGate; n0: 5, b0: false).try_call()?;
        let db_chained = publish && dir_is_chained(&db_guard.bytes()[SIFT_PAGE_DATA_OFFSET..]);
        if (pending || (db_chained && !chg.immediate && !sp_excl)) && safexid == 0 {
            safexid = crate::store::host::ReadNextFullTransactionId();
        }
        let mut plan = CFreePlan::default();
        if !publish && chg.nrelease > 0 {
            sift_rs_f1_prepare_free(index, mb, chg.released(), safexid, &mut plan)?;
        }
        let mut fl_guard = LockedBuf::new(plan.flbuf);
        let mut update = PendingUpdate::start(index)?;
        let mut mp_nn = core::ptr::NonNull::from(try_xlog_register(&mut update.wal, mb, 0)?);
        let directory =
            publish.then(|| try_xlog_register(&mut update.wal, db, 0).map(core::ptr::NonNull::from)).transpose()?;
        let mut fp = if plan.flbuf != INVALID_BUFFER {
            try_xlog_register(&mut update.wal, plan.flbuf, 0)?.as_mut_ptr()
        } else {
            ptr::null_mut()
        };
        let xp = if chg.extra != INVALID_BUFFER {
            try_xlog_register(&mut update.wal, chg.extra, 0)?.as_mut_ptr()
        } else {
            ptr::null_mut()
        };
        let mb_used = buf_page_info(mb).used as usize;
        let mp = mp_nn.as_mut();
        if mb_used < SIFT_META_SIZE {
            mp[SIFT_PAGE_DATA_OFFSET + SIFT_META_BASE_SIZE..SIFT_PAGE_DATA_OFFSET + SIFT_META_SIZE].fill(0);
        }
        if let Some(mut directory) = directory {
            let dp = directory.as_mut();
            let meta = mp[SIFT_PAGE_DATA_OFFSET..].as_mut_ptr().cast::<CSiftF1MetaPage>();
            let before = *meta;
            let data = &dp[SIFT_PAGE_DATA_OFFSET..];
            let d_ver = sift_abi::bytes::u32_at(data, 0);
            let chain = if dir_is_chained(data) {
                let root = sift_abi::bytes::u32_at(data, 8);
                Some(load_directory_chain(index, root, u64::from(d_ver))?)
            } else {
                None
            };
            let old = if let Some(chain) = &chain {
                &chain.segs[..]
            } else {
                crate::store::ops::Directory::flat_entries(data)?
            };
            let mut parts = EditParts::open(chain.as_deref());
            let cap = old.len() + chg.nadd.max(0) as usize;
            let memory = McxtRef::from_raw(ptr::null_mut());
            let mut scratch = memory.zeroed_slice::<u64>(dir_used(cap).div_ceil(size_of::<u64>()))?;
            let header = scratch.as_mut_ptr().cast::<CSiftF1DirHeader>();
            header.write(CSiftF1DirHeader { version: d_ver, nsegs: old.len() as u16, reserved: 0 });
            let entries = scratch[1..].as_mut_ptr().cast::<CSiftSegEntry>();
            opt_slice_mut(entries, cap)[..old.len()].copy_from_slice(old);
            if chg.fn_cb.is_some() {
                pg_leaf!(StoreCallback; n0: 11, p0: ptr::from_mut(&mut parts.0), p1: ptr::from_ref(chg).cast_mut(),
                    p2: mp[SIFT_PAGE_DATA_OFFSET..].as_mut_ptr(), p3: header, p4: xp)
                .try_call()?;
            }
            let room = opt_slice_mut(entries, cap);
            let count = if let Some(edit) = edit {
                let mut dir = DirEdit::new(&mut *meta, room, old.len());
                edit(&mut dir);
                dir.len()
            } else {
                usize::from((*header).nsegs)
            };
            if count > cap {
                let msg = format!(
                    "sift: a directory mutator added {} entries, its bound (SiftDirChange.nadd) is {}",
                    count - old.len(),
                    chg.nadd
                );
                return try_raise_ereport(PG_ELEVEL_ERROR, 0, &msg, None, None);
            }
            let segs = &mut room[..count];
            let ver = u64::from(d_ver) + 1;
            let arranged = parts.arrange(index, segs)?;
            let dparts = arranged.as_deref().unwrap_or_default();
            let max_fmt =
                SIFT_FORMAT_MINOR.max(SIFT_COL_FORMAT_MAX_READ as u16).max(SIFT_COL_FORMAT_WIDE_ROWS as u16) as u8;
            check_dir_result(index, &before, &*meta, segs, SIFT_DIR_WIDE_MAX as usize, max_fmt)?;
            let mut release = chg.released().to_vec();
            if chain.is_none() && dparts.is_empty() && count <= sift_dir_flat_max() as usize {
                let dpage = &mut dp[SIFT_PAGE_DATA_OFFSET..];
                dpage[4..6].copy_from_slice(&(count as u16).to_ne_bytes());
                sift_pg_base::guard::write_slice(dpage[8..].as_mut_ptr().cast::<CSiftSegEntry>(), segs);
                page_set_used(dp, dir_used(count));
            } else {
                let below = if chg.chain_below != 0 { chg.chain_below } else { INVALID_BLOCK_NUMBER };
                let root = write_directory_chain(
                    index,
                    mb,
                    ver,
                    chain.as_deref(),
                    segs,
                    dparts,
                    below,
                    chg.chain_below_mode as i32,
                    &mut release,
                )?;
                if root == INVALID_BLOCK_NUMBER {
                    if let Some(mut deferred) = chg.chain_deferred {
                        *deferred.as_mut() = true;
                    }
                    drop(update);
                    drop(fl_guard);
                    drop(db_guard);
                    drop(mb_guard);
                    #[cfg(feature = "testing")]
                    pg_leaf!(StoreGate; n0: 7, b0: false).try_call()?;
                    return Ok(());
                }
                #[cfg(feature = "testing")]
                pg_leaf!(StoreGate; n0: 6, b0: false).try_call()?;
                let dpage = &mut dp[SIFT_PAGE_DATA_OFFSET..];
                dpage[4..6].copy_from_slice(&0u16.to_ne_bytes());
                dpage[6..8].copy_from_slice(&SIFT_DIR_CHAINED.to_ne_bytes());
                dpage[8..12].copy_from_slice(&root.to_ne_bytes());
                page_set_used(dp, SIFT_DIR_CHAINED_USED as usize);
                (*meta).format_minor = (*meta).format_minor.max(SIFT_FORMAT_MINOR_DIRCHAIN);
            }
            dp[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + 4].copy_from_slice(&(ver as u32).to_ne_bytes());
            if !release.is_empty() {
                sift_rs_f1_prepare_free(index, mb, &release, safexid, &mut plan)?;
            }
            fl_guard.buf = plan.flbuf;
            ((*meta).high_water, (*meta).freelist_head) = crate::store::fl::f1c_meta_hwm_head(mb);
            if plan.flbuf != INVALID_BUFFER {
                fp = try_xlog_register(&mut update.wal, plan.flbuf, 0)?.as_mut_ptr();
            }
            let mp = mp_nn.as_mut();
            if let Ok(m_now) = mp[SIFT_PAGE_DATA_OFFSET..][..SIFT_META_SIZE].try_into()
                && meta_extended(m_now)
            {
                page_set_used(mp, SIFT_META_SIZE);
            }
            let is_bm25 = rel_info(index).is_bm25_am;
            for seg in segs {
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
                (*meta).format_minor = (*meta).format_minor.max(m);
            }
        }
        let fp_page = if fp.is_null() { None } else { Some(&mut *fp.cast()) };
        apply_free(mp_nn.as_mut(), fp_page, &plan);
        let hold_inval = publish && sp_excl && chg.nrelease > 0;
        if hold_inval {
            let mut ha = pg_leaf!(InspectRuntime; n0: 0);
            ha.read();
        }
        if let Err(e) = update.finish() {
            if hold_inval {
                let mut ra = pg_leaf!(InspectRuntime; n0: 1);
                ra.read();
            }
            return Err(e);
        }
        #[cfg(feature = "testing")]
        pg_leaf!(StoreGate; n0: 5, b0: true).try_call()?;
        if let Some(target) = published {
            let wt = target.as_ptr().cast::<crate::store::types::CSiftF1WriteTarget>();
            ptr::write_unaligned(&raw mut (*wt).nspare, 0);
            ptr::write_unaligned(&raw mut (*wt).ntaken, 0);
        }
        drop(fl_guard);
        drop(db_guard);
        drop(mb_guard);
        if hold_inval {
            try_inval_mapping(index)?;
            let mut ra = pg_leaf!(InspectRuntime; n0: 1);
            ra.read();
        }
        #[cfg(feature = "testing")]
        pg_leaf!(StoreGate; n0: 7, b0: publish).try_call()?;
        Ok(())
    }
}
pub fn try_dir_update(index: &sift_abi::HostRel, chg: &CSiftDirChange) -> Result<(), SiftError> {
    try_store_update(index, chg, None, true, None)
}
