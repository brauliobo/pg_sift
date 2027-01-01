use crate::store::dir_edit::{DirEdit, DirMutator};
use crate::store::host::{InspectLimits, InspectRuntime, StoreCallback, StoreGate, StoreLock};
use crate::store::ops::prelude::*;
use crate::store::ops::{
    CSiftDirChange, SIFT_BM25_SEGFMT_MAX, SIFT_COL_FORMAT_MAX_READ, SIFT_COL_FORMAT_WBUFKEY, SIFT_COL_FORMAT_WIDE_ROWS,
    SIFT_DIR_CHAINED, SIFT_DIR_CHAINED_USED, SIFT_FORMAT_MINOR_BASE, SIFT_FORMAT_MINOR_DIRCHAIN,
    SIFT_FORMAT_MINOR_VERS, SIFT_FORMAT_MINOR_WBUFKEY, SIFT_META_BASE_SIZE, SIFT_META_SIZE, SIFT_SEG_VERS,
    dir_is_chained, dir_ptr, dir_used, meta_extended, meta_ptr, try_inval_mapping, try_lock_dir, try_lock_meta,
};
use crate::store::types::{CSiftF1DirHeader, CSiftF1MetaPage};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
        let (pin, pin_p) = try_read_buf(index, SIFT_DIRECTORY_BLKNO, 3, 0)?;
        let mut ba = pg_leaf!(InspectRuntime; n0: 2);
        ba.read();
        let peek_chained = dir_is_chained(&(&*pin_p.cast::<sift_abi::bytes::PageBytes>())[SIFT_PAGE_DATA_OFFSET..]);
        sift_pg_sys::pg::ReleaseBuffer(pin);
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
        let db_chained = publish
            && dir_is_chained(
                &(&*buf_page_info(db).page.cast::<sift_abi::bytes::PageBytes>())[SIFT_PAGE_DATA_OFFSET..],
            );
        if (pending || (db_chained && !chg.immediate && !sp_excl)) && safexid == 0 {
            safexid = crate::store::host::ReadNextFullTransactionId();
        }
        let mut plan = CFreePlan::default();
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
        let mut update = PendingUpdate::start(index)?;
        let mp = try_xlog_register(&mut update.wal, mb, 0)?;
        let dp = if publish { try_xlog_register(&mut update.wal, db, 0)? } else { ptr::null_mut() };
        let mut fp = if plan.flbuf != INVALID_BUFFER {
            try_xlog_register(&mut update.wal, plan.flbuf, 0)?
        } else {
            ptr::null_mut()
        };
        let xp = if chg.extra != INVALID_BUFFER {
            try_xlog_register(&mut update.wal, chg.extra, 0)?
        } else {
            ptr::null_mut()
        };
        let mb_used = buf_page_info(mb).used as usize;
        if mb_used < SIFT_META_SIZE {
            sift_pg_base::zero::zero_slice(meta_ptr(mp).add(SIFT_META_BASE_SIZE), SIFT_META_SIZE - SIFT_META_BASE_SIZE);
        }
        if publish {
            let meta = meta_ptr(mp).cast::<CSiftF1MetaPage>();
            let before = *meta;
            let dpage = dir_ptr(dp);
            let data = &(&*dp.cast::<sift_abi::bytes::PageBytes>())[SIFT_PAGE_DATA_OFFSET..];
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
            let entries = CSiftF1DirHeader::segs_mut_ptr::<CSiftSegEntry>(header);
            opt_slice_mut(entries, cap)[..old.len()].copy_from_slice(old);
            if chg.fn_cb.is_some() {
                pg_leaf!(StoreCallback; n0: 11, p0: ptr::from_mut(&mut parts.0), p1: ptr::from_ref(chg).cast_mut(),
                    p2: meta_ptr(mp), p3: header, p4: xp)
                .try_call()?;
            }
            let room = opt_slice_mut(entries, cap);
            let count = if let Some(edit) = edit {
                let mut dir = DirEdit::new(&mut *meta, room, old.len());
                edit(&mut dir);
                dir.len()
            } else {
                usize::from(CSiftF1DirHeader::nsegs(header))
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
            let mut release = opt_slice(chg.release, chg.nrelease.max(0) as usize).to_vec();
            if chain.is_none() && dparts.is_empty() && count <= sift_dir_flat_max() as usize {
                ptr::write_unaligned(dpage.add(4).cast::<u16>(), count as u16);
                sift_pg_base::guard::write_slice(dpage.add(8).cast::<CSiftSegEntry>(), segs);
                page_set_used(page_mut(dp), dir_used(count));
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
                    if !chg.chain_deferred.is_null() {
                        *chg.chain_deferred = true;
                    }
                    drop(update);
                    drop(fl_guard);
                    drop(db_guard);
                    drop(mb_guard);
                    #[cfg(feature = "testing")]
                    let _ = pg_leaf!(StoreGate; n0: 7, b0: false).try_call();
                    return Ok(());
                }
                #[cfg(feature = "testing")]
                pg_leaf!(StoreGate; n0: 6, b0: false).try_call()?;
                ptr::write_unaligned(dpage.add(4).cast::<u16>(), 0u16);
                ptr::write_unaligned(dpage.add(6).cast::<u16>(), SIFT_DIR_CHAINED);
                ptr::write_unaligned(dpage.add(8).cast::<u32>(), root);
                page_set_used(page_mut(dp), SIFT_DIR_CHAINED_USED as usize);
                (*meta).format_minor = (*meta).format_minor.max(SIFT_FORMAT_MINOR_DIRCHAIN);
            }
            ptr::write_unaligned(dpage.cast::<u32>(), ver as u32);
            if !release.is_empty() {
                sift_rs_f1_prepare_free(index, mb, &release, safexid, &mut plan)?;
            }
            fl_guard.buf = plan.flbuf;
            let live = meta_ptr(buf_page_info(mb).page).cast::<CSiftF1MetaPage>();
            (*meta).high_water = (*live).high_water;
            (*meta).freelist_head = (*live).freelist_head;
            if plan.flbuf != INVALID_BUFFER {
                fp = try_xlog_register(&mut update.wal, plan.flbuf, 0)?;
            }
            let m_now = &*(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>());
            if meta_extended(m_now) {
                page_set_used(page_mut(mp), SIFT_META_SIZE);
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
        let fp_page = if fp.is_null() { None } else { Some(page_mut(fp)) };
        apply_free(page_mut(mp), fp_page, &plan);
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
        let _ = pg_leaf!(StoreGate; n0: 5, b0: true).try_call();
        if let Some(target) = published {
            let wt = target.as_ptr().cast::<crate::store::types::CSiftF1WriteTarget>();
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
pub unsafe fn try_dir_update(index: &sift_abi::HostRel, chg: &CSiftDirChange) -> Result<(), SiftError> {
    try_store_update(index, chg, None, true, None)
}
