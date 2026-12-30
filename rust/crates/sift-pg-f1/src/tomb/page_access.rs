use crate::store::host::{InspectRuntime, StoreTomb};
use crate::tomb::ops::prelude::*;
use crate::tomb::ops::{
    CSiftTombAppend, SIFT_TBL_SEG_TOMB, SIFT_TOMB_HDR_OFF, SIFT_TOMB_HDR_SIZE, SIFT_TOMB_MAGIC,
    SIFT_TOMB_PAGE_INIT, read_tomb_head, tomb_corrupt_rs, tomb_ents_ptr, tomb_hdr_ptr,
    tomb_page_ptr,
};
use crate::tomb::rewrite::{tomb_append_seg_rs, tomb_lock_seg_rs, tomb_prep_rs};
use sift_abi::handles::SiftDirSnapshot;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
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
        sift_srun_init(
            ptr::addr_of_mut!(tl.spilled).cast(),
            cxt,
            size_of::<CSiftTomb>() as u32,
        );
        sift_srun_init(
            ptr::addr_of_mut!(tl.hotspilled).cast(),
            cxt,
            size_of::<CHotLink>() as u32,
        );
        pg_global::result(|| pg_leaf!(StoreTomb; n0: 3, p0: t).try_call());
    }
}
pub unsafe extern "C" fn sift_tomb_entries(
    rel: *mut sift_abi::HostRel,
    dir: *const CSiftDirSnapshot,
) -> u64 {
    let ep = unsafe { sift_tomb_find_seg(dir.cast()) };
    if ep.is_null() {
        return 0;
    }
    let seg = unsafe { *ep };
    unsafe {
        pg_result_out(rel, 0u64, |n| {
            let (b, p) = read_tomb_head(rel, seg.header_blk, PG_BUF_SHARE, seg.generation)?;
            *n = (*tomb_hdr_ptr(p)).nentries;
            UnlockReleaseBuffer(b);
            Ok(())
        })
    }
}
unsafe fn with_locked_tomb_hdr(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    f: impl FnOnce(i32, *mut u8) -> Result<(), SiftError>,
) {
    unsafe {
        pg_result(rel, || {
            let seg = tomb_lock_seg_rs(rel, t)?;
            let res = try_lane_read_locked(rel, seg.header_blk, PG_BUF_EXCL as i32).and_then(
                |(hb, hp)| {
                    let _guard = LockedBuf::new(hb, hp);
                    f(hb, hp)
                },
            );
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
        with_locked_tomb_hdr(rel, t, |hb, hp| {
            let used = buf_page_info(hb).used as usize;
            let cur_hdr = *tomb_hdr_ptr(hp);
            let trim = used >= SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE
                && cur_hdr.keys.lineage != 0
                && !sift_rs_f1_tomb_chan_same(&cur_hdr.chan, &chan);
            #[repr(C)]
            struct ChanKeys {
                chan: CSiftTombChan,
                keys: CSiftTombKeys,
            }
            let mut ck = ChanKeys {
                chan,
                keys: cur_hdr.keys,
            };
            if trim {
                ck.keys.trim = read_next_xid();
            }
            try_edit_page_bytes(
                rel,
                hb,
                SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_HDR_OFF + 16,
                ptr::from_ref(&ck).cast(),
                if trim { 32 } else { 16 },
            )?;
            if trim {
                (*t).keys.trim = ck.keys.trim;
            }
            (*t).chan = chan;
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
        with_locked_tomb_hdr(rel, t, |hb, _hp| {
            if (buf_page_info(hb).used as usize) < SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE {
                return tomb_corrupt_rs(
                    rel,
                    "The tombstone header does not hold a key journal record.",
                );
            }
            try_edit_page_bytes(
                rel,
                hb,
                SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_HDR_OFF + 32,
                ptr::from_ref(&keys).cast(),
                16,
            )?;
            (*t).keys = keys;
            (*t).keys_cover = true;
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn set_tomb_fmt_cb(
    _m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    a: *mut c_void,
) {
    unsafe {
        let fmt = *(a.cast::<u8>());
        let dir = d.cast::<crate::store::types::CSiftF1DirHeader>();
        let nsegs = crate::store::types::CSiftF1DirHeader::nsegs(dir) as usize;
        let segs = crate::store::types::CSiftF1DirHeader::segs_mut_ptr::<CSiftSegEntry>(dir);
        for i in 0..nsegs {
            let e = &mut *segs.add(i);
            if e.kind == sift_f1_store::dir_substrate::wire::SiftSegKind::Tomb as u8
                || (e.flags & SIFT_TBL_SEG_TOMB) != 0
            {
                e.format = e.format.max(fmt);
            }
        }
    }
}
pub(crate) fn tomb_set_format_rs(
    rel: *mut sift_abi::HostRel,
    mut fmt: u8,
) -> Result<(), SiftError> {
    let chg = CSiftDirChange {
        fn_cb: Some(set_tomb_fmt_cb),
        arg: ptr::from_mut(&mut fmt).cast(),
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    try_dir_update(rel, &chg)
}
pub unsafe extern "C" fn sift_tomb_set_format(rel: *mut sift_abi::HostRel, fmt: u8) {
    unsafe { pg_result(rel, || tomb_set_format_rs(rel, fmt)) };
}
pub(crate) unsafe fn tomb_peek_keys_rs(
    rel: *mut sift_abi::HostRel,
    dir: *const CSiftDirSnapshot,
    k: *mut CSiftTombKeys,
) -> Result<(u64, bool), SiftError> {
    unsafe { *k = CSiftTombKeys::default() };
    let ep = unsafe { sift_tomb_find_seg(dir.cast()) };
    if ep.is_null() {
        return Ok((0, false));
    }
    let seg = unsafe { *ep };
    unsafe {
        let (b, p) = read_tomb_head(rel, seg.header_blk, PG_BUF_SHARE, seg.generation)?;
        let _guard = LockedBuf::new(b, p);
        let used = buf_page_info(b).used as usize;
        let cov = used >= SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE;
        let th = &*tomb_hdr_ptr(p);
        if cov {
            *k = th.keys;
        }
        Ok((th.nentries, cov))
    }
}
pub unsafe extern "C" fn sift_tomb_new_segment(
    rel: *mut sift_abi::HostRel,
    kind: u32,
    format: u8,
) -> CSiftSegEntry {
    unsafe {
        pg_result_out(rel, CSiftSegEntry::default(), |out| {
            let generation = try_store_new_gen(rel)?;
            let hb = LockedBuf::new(
                try_alloc_page(rel, SIFT_PT_WBUFHEADER, generation)?,
                ptr::null_mut(),
            );
            let db = LockedBuf::new(
                try_alloc_page(rel, SIFT_PT_WBUFDATA, generation)?,
                ptr::null_mut(),
            );
            let hb_blk = buf_page_info(hb.buf).blk;
            let db_blk = buf_page_info(db.buf).blk;
            try_xlog_edit_two(rel, hb.buf, db.buf, |hp, dp| {
                sift_lane_init_header(hp, generation, db_blk, 1);
                (*tomb_hdr_ptr(hp)).magic = SIFT_TOMB_MAGIC;
                page_set_used(hp, (SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE) as u32);
                sift_lane_init_page(dp, SIFT_TOMB_PAGE_INIT);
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
        crate::store::host::sift_page_edit_extra(
            ed0.cast(),
            SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_HDR_OFF + 8,
            8,
        );
        crate::store::host::sift_page_edit_begin(
            ed1.cast(),
            a.tail,
            SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_PAGE_INIT,
        );
        let hp = ptr::read_unaligned(ed0.add(8).cast::<*mut u8>());
        let tp = ptr::read_unaligned(ed1.add(8).cast::<*mut u8>());
        let cur_nent = (*tomb_page_ptr(tp)).nent;
        let cnt = a.count as u32;
        sift_pg_base::guard::copy_opt(ents, tomb_ents_ptr(tp).add(cur_nent as usize), cnt as usize);
        let new_nent = cur_nent + cnt;
        (*ptr::addr_of_mut!((*tomb_page_ptr(tp)).nent).cast::<AtomicU32>())
            .store(new_nent, AOrd::Relaxed);
        let new_lower = (SIFT_PAGE_DATA_OFFSET
            + SIFT_TOMB_PAGE_INIT
            + new_nent as usize * size_of::<CSiftTomb>()) as u16;
        (*tp.add(12).cast::<core::sync::atomic::AtomicU16>()).store(new_lower, AOrd::Relaxed);
        let h_nent = ptr::addr_of_mut!((*tomb_hdr_ptr(hp)).nentries).cast::<A64>();
        let old_n = (*h_nent).load(AOrd::Relaxed);
        (*h_nent).store(old_n + u64::from(cnt), AOrd::Release);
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
        pg_result_out(
            rel,
            CSiftTombAppend {
                head: INVALID_BUFFER,
                tail: INVALID_BUFFER,
                count: 0,
            },
            |ap| {
                let seg = tomb_lock_seg_rs(rel, t)?;
                let tl = &mut *t;
                let hint = if tl.append_gen == seg.generation {
                    tl.append_tail
                } else {
                    INVALID_BLOCK_NUMBER
                };
                *ap = tomb_prep_rs(rel, t, &seg, hint, ent, 1)
                    .inspect_err(|_| unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false))?;
                tl.append_tail = buf_page_info(ap.tail).blk;
                tl.append_gen = seg.generation;
                Ok(())
            },
        )
    }
}
pub unsafe extern "C" fn sift_tomb_release_update(
    rel: *mut sift_abi::HostRel,
    ap: *const CSiftTombAppend,
) {
    unsafe {
        let a = &*ap;
        UnlockReleaseBuffer(a.head);
        UnlockReleaseBuffer(a.tail);
        unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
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
            let seg = tomb_lock_seg_rs(rel, t)?;
            let tl = &mut *t;
            let hint = if tl.append_gen == seg.generation {
                tl.append_tail
            } else {
                INVALID_BLOCK_NUMBER
            };
            let res = tomb_append_seg_rs(rel, t, &seg, hint, ents, n);
            unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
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
    let e = CSiftTomb {
        key,
        succ,
        xid,
        cid,
        kind: kind as u16,
        flags,
        seq: 0,
    };
    unsafe { sift_tomb_append_many(rel, t, &e, 1) };
}
