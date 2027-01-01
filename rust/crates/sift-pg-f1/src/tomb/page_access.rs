use crate::store::host::InspectRuntime;
use crate::tomb::ops::prelude::*;
use crate::tomb::ops::{
    CSiftTombAppend, SIFT_TBL_SEG_TOMB, SIFT_TOMB_HDR_OFF, SIFT_TOMB_HDR_SIZE, SIFT_TOMB_MAGIC, SIFT_TOMB_PAGE_INIT,
    TOMB_COUNT, TOMB_ENTRIES, TOMB_HEADER, TOMB_TOTAL, f1lt_read_tomb_hdr_rs, tomb_corrupt_rs, tomb_header,
};
use crate::tomb::rewrite::{tomb_append_seg_rs, tomb_lock_seg_rs, tomb_prep_rs};
use sift_abi::handles::SiftDirSnapshot;
use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::UnlockReleaseBuffer;
pub unsafe extern "C" fn sift_tomb_init(
    t: *mut CSiftTombLog,
    cxt: *mut sift_abi::HostMemCtx,
    dir: *mut *mut SiftDirSnapshot,
) {
    unsafe {
        let tl = &mut *t;
        tl.cxt = cxt;
        tl.dir = dir.cast();
        tl.last = INVALID_BLOCK_NUMBER;
        tl.runs = Default::default();
    }
}
pub unsafe extern "C" fn sift_tomb_entries(rel: *mut sift_abi::HostRel, dir: *const CSiftDirSnapshot) -> u64 {
    let Some(seg) = (unsafe { tomb_segment(dir.as_ref()) }) else { return 0 };
    unsafe {
        pg_result_out(rel, 0u64, |n| {
            *n = f1lt_read_tomb_hdr_rs(&*rel, seg)?.nentries;
            Ok(())
        })
    }
}
unsafe fn with_locked_tomb_hdr(
    rel: &sift_abi::HostRel,
    t: &mut CSiftTombLog,
    f: impl FnOnce(&mut CSiftTombLog, &LockedBuf) -> Result<(), SiftError>,
) {
    unsafe {
        pg_result(rel.as_ptr(), || {
            let seg = tomb_lock_seg_rs(rel, t)?;
            let res = try_lane_read_locked(rel, seg.header_blk, PG_BUF_EXCL as i32)
                .and_then(|(hb, hp)| f(t, &LockedBuf::new(hb, hp)));
            unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
            res
        });
    }
}
pub unsafe extern "C" fn sift_tomb_set_chan(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    c: *const CSiftTombChan,
) {
    let chan = unsafe { *c };
    unsafe {
        with_locked_tomb_hdr(&*rel, &mut *t, |t, head| {
            let hb = head.buf;
            let used = buf_page_info(hb).used as usize;
            let cur_hdr = tomb_header(head);
            let trim = used >= SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE
                && cur_hdr.keys.lineage != 0
                && !sift_rs_f1_tomb_chan_same(&cur_hdr.chan, &chan);
            #[repr(C)]
            struct ChanKeys {
                chan: CSiftTombChan,
                keys: CSiftTombKeys,
            }
            let mut ck = ChanKeys { chan, keys: cur_hdr.keys };
            if trim {
                ck.keys.trim = read_next_xid();
            }
            try_edit_page_bytes(
                &*rel,
                hb,
                SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_HDR_OFF + 16,
                sift_pg_base::guard::opt_slice(ptr::from_ref(&ck).cast(), if trim { 32 } else { 16 }),
            )?;
            if trim {
                t.keys.trim = ck.keys.trim;
            }
            t.chan = chan;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_tomb_set_keys(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    k: *const CSiftTombKeys,
) {
    let keys = unsafe { *k };
    unsafe {
        with_locked_tomb_hdr(&*rel, &mut *t, |t, head| {
            let hb = head.buf;
            if (buf_page_info(hb).used as usize) < SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE {
                return tomb_corrupt_rs(&*rel, "The tombstone header does not hold a key journal record.");
            }
            try_edit_page_bytes(
                &*rel,
                hb,
                SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_HDR_OFF + 32,
                sift_pg_base::guard::opt_slice(ptr::from_ref(&keys).cast(), size_of::<CSiftTombKeys>()),
            )?;
            t.keys = keys;
            t.keys_cover = true;
            Ok(())
        });
    }
}
pub(crate) fn tomb_set_format_rs(rel: &sift_abi::HostRel, fmt: u8) -> Result<(), SiftError> {
    let is_tomb = |s: &CSiftSegEntry| s.kind == SiftSegKind::Tomb as u8 || (s.flags & SIFT_TBL_SEG_TOMB) != 0;
    update_dir(rel, 0, |dir| {
        dir.segs_mut().iter_mut().filter(|s| is_tomb(s)).for_each(|s| s.format = s.format.max(fmt));
    })
}
pub unsafe fn sift_tomb_set_format(rel: &sift_abi::HostRel, fmt: u8) {
    unsafe { pg_result(rel.as_ptr(), || tomb_set_format_rs(rel, fmt)) };
}
pub(crate) unsafe fn tomb_peek_keys_rs(
    rel: &sift_abi::HostRel,
    dir: Option<&CSiftDirSnapshot>,
) -> Result<(CSiftTombKeys, u64, bool), SiftError> {
    let Some(seg) = (unsafe { tomb_segment(dir) }) else { return Ok(Default::default()) };
    let info = f1lt_read_tomb_hdr_rs(rel, seg)?;
    Ok((info.keys, info.nentries, info.keys_cover))
}
pub unsafe extern "C" fn sift_tomb_new_segment(rel: *mut sift_abi::HostRel, kind: u32, format: u8) -> CSiftSegEntry {
    unsafe {
        pg_result_out(rel, CSiftSegEntry::default(), |out| {
            let generation = try_store_new_gen(&*rel)?;
            let hb = LockedBuf::new(try_alloc_page(&*rel, SIFT_PT_WBUFHEADER, generation)?, ptr::null_mut());
            let db = LockedBuf::new(try_alloc_page(&*rel, SIFT_PT_WBUFDATA, generation)?, ptr::null_mut());
            let hb_blk = buf_page_info(hb.buf).blk;
            let db_blk = buf_page_info(db.buf).blk;
            try_xlog_edit_two(&*rel, hb.buf, db.buf, |hp, dp| {
                sift_lane_init_header(hp.as_mut_ptr(), generation, db_blk, 1);
                hp[TOMB_HEADER..TOMB_HEADER + 4].copy_from_slice(&SIFT_TOMB_MAGIC.to_ne_bytes());
                page_set_used(hp, SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE);
                if let Some(dp) = dp {
                    sift_lane_init_page(dp.as_mut_ptr(), SIFT_TOMB_PAGE_INIT);
                }
            })?;
            *out = CSiftSegEntry {
                generation,
                kind: kind as u8,
                format,
                flags: SIFT_TBL_SEG_TOMB,
                header_blk: hb_blk,
                ..CSiftSegEntry::default()
            };
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_tomb_edit(
    ap: *const CSiftTombAppend,
    ents: *const CSiftTomb,
    ed: *mut sift_abi::handles::SiftPageEdit,
) {
    unsafe {
        let a = &*ap;
        let stride = size_of_page_edit();
        let ed0 = ed.cast::<u8>();
        let ed1 = ed0.add(stride);
        crate::store::host::sift_page_edit_begin(ed0.cast(), a.head, SIFT_PAGE_DATA_OFFSET);
        crate::store::host::sift_page_edit_extra(ed0.cast(), TOMB_TOTAL, 8);
        crate::store::host::sift_page_edit_begin(ed1.cast(), a.tail, TOMB_ENTRIES);
        let hp = ptr::read_unaligned(ed0.add(8).cast::<*mut u8>());
        let tp = ptr::read_unaligned(ed1.add(8).cast::<*mut u8>());
        let count = AtomicU32::from_ptr(tp.add(TOMB_COUNT).cast());
        let cur_nent = count.load(AOrd::Relaxed);
        let cnt = a.count as u32;
        sift_pg_base::guard::copy_opt(
            ents,
            tp.add(TOMB_ENTRIES).cast::<CSiftTomb>().add(cur_nent as usize),
            cnt as usize,
        );
        let new_nent = cur_nent + cnt;
        count.store(new_nent, AOrd::Relaxed);
        let new_lower = (TOMB_ENTRIES + new_nent as usize * size_of::<CSiftTomb>()) as u16;
        (*tp.add(12).cast::<core::sync::atomic::AtomicU16>()).store(new_lower, AOrd::Relaxed);
        let h_nent = A64::from_ptr(hp.add(TOMB_TOTAL).cast());
        let old_n = h_nent.load(AOrd::Relaxed);
        h_nent.store(old_n + u64::from(cnt), AOrd::Release);
    }
}
#[inline]
pub(crate) fn size_of_page_edit() -> usize {
    let mut a = pg_leaf!(InspectRuntime; n0: 24);
    unsafe { a.read() };
    a.u0 as usize
}
pub unsafe extern "C" fn sift_tomb_prepare_update(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    ent: *const CSiftTomb,
) -> CSiftTombAppend {
    unsafe {
        pg_result_out(rel, CSiftTombAppend { head: INVALID_BUFFER, tail: INVALID_BUFFER, count: 0 }, |ap| {
            let tl = &mut *t;
            let seg = tomb_lock_seg_rs(&*rel, tl)?;
            let hint = if tl.append_gen == seg.generation { tl.append_tail } else { INVALID_BLOCK_NUMBER };
            *ap = tomb_prep_rs(&*rel, Some(tl), &seg, hint, core::slice::from_ref(&*ent))
                .inspect_err(|_| unlock_page(&*rel, SIFT_TOMB_LOCK_BLKNO, false))?;
            tl.append_tail = buf_page_info(ap.tail).blk;
            tl.append_gen = seg.generation;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_tomb_release_update(rel: *mut sift_abi::HostRel, ap: *const CSiftTombAppend) {
    unsafe {
        let a = &*ap;
        UnlockReleaseBuffer(a.head);
        UnlockReleaseBuffer(a.tail);
        unlock_page(&*rel, SIFT_TOMB_LOCK_BLKNO, false);
    }
}
pub unsafe extern "C" fn sift_tomb_append_many(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    ents: *const CSiftTomb,
    n: c_int,
) {
    unsafe {
        pg_result(rel, || {
            let tl = &mut *t;
            let seg = tomb_lock_seg_rs(&*rel, tl)?;
            let hint = if tl.append_gen == seg.generation { tl.append_tail } else { INVALID_BLOCK_NUMBER };
            let entries = crate::guard::opt_slice(ents, n as usize);
            let res = tomb_append_seg_rs(&*rel, Some(tl), &seg, hint, entries);
            unlock_page(&*rel, SIFT_TOMB_LOCK_BLKNO, false);
            tl.append_tail = res?;
            tl.append_gen = seg.generation;
            tl.written += n as u64;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_tomb_append(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    key: u64,
    xid: u32,
    cid: u32,
    kind: u32,
    flags: u16,
    succ: u64,
) {
    let e = CSiftTomb { key, succ, xid, cid, kind: kind as u16, flags, seq: 0 };
    unsafe { sift_tomb_append_many(rel, t, &e, 1) };
}
