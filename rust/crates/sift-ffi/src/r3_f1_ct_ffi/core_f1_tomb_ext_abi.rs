//! Split companion module for `core_f1_tomb_ops.rs`.

#[allow(unused_imports)]
use super::core_f1_tomb_ops::prelude::*;
#[allow(unused_imports)]
use super::core_f1_tomb_ops::{
    CSiftPairJrnlDirPage, CSiftTombAppend, CSiftTombHdr, CSiftTombPage, JournalPageSlot, MinorArg,
    SIFT_F2_FMT_2_4, SIFT_FORMAT_MINOR_PJDIR_CRC, SIFT_PJDIR_MAGIC, SIFT_PJDIR_V2_MAGIC,
    SIFT_PJDIR_V2_VERSION, SIFT_PJDIR_VERSION, SIFT_TBL_SEG_TOMB, SIFT_TOMB_DIR_LANE,
    SIFT_TOMB_HDR_NOKEYS, SIFT_TOMB_HDR_OFF, SIFT_TOMB_HDR_SIZE, SIFT_TOMB_JOURNAL_FIRST,
    SIFT_TOMB_MAGIC, SIFT_TOMB_PAGE_INIT, SiftJournalPages, TombSwap, f1lt_hotm_enter_rs,
    f1lt_hotm_spill_rs, f1lt_jdir_read_page_rs, f1lt_journal_test_note, f1lt_read_tomb_hdr_rs,
    f1lt_read_tomb_page_rs, f1lt_srun_add_rs, f1lt_srun_cur_chunk_rs, f1lt_srun_cur_init_rs,
    f1lt_srun_cur_next_rs, f1lt_srun_cur_peek_rs, f1lt_srun_cur_seek_rs, f1lt_srun_range_rs,
    f1lt_tomb_corrupt_cstr, f1lt_tomb_table_count_rs, jdir_put_summary_rs, jdir_validate_buf_rs,
    jpages_store_rs, pjdir_ents_ptr, pjdir_geom, pjdir_page_ptr, pjdir_query, pjdir_seal,
    stamp_minor_cb, store_meta_minor_rs, store_meta_upgrade_minor_rs, tomb_corrupt_rs,
    tomb_ents_ptr, tomb_hdr_ptr, tomb_jdir_init_page_rs, tomb_page_ptr,
};
#[cfg(feature = "testing")]
#[allow(unused_imports)]
use super::core_f1_tomb_ops::{J_PAGES_READ, J_PAGES_SKIPPED, J_RECORDS_READ};
#[allow(unused_imports)]
use super::core_f1_tomb_rewrite::{
    f1tw_prepare_dv2_rs, f1tw_rewrite_alloc_hdr_rs, f1tw_rewrite_drain_and_publish_rs,
    f1tw_rewrite_finish_hdr_rs, f1tw_rewrite_flush_page_rs, f1tw_rewrite_keep_rs, swap_tomb_cb,
    tomb_append_seg_rs, tomb_jdir_append_rs, tomb_lock_seg_rs, tomb_prep_rs,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tomb_table_count(
    rel: *mut c_void,
    e: *const CSiftSegEntry,
    t: *const CSiftTombLog,
    n: *mut u64,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            f1lt_tomb_table_count_rs(rel, e, t, n, &mut ok, eb)
        })
    };
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tomb_read_page(
    rel: *mut c_void,
    generation: u64,
    blk: u32,
    from: u32,
    published: bool,
    remaining: u64,
    read: *mut CSiftTombPageRead,
) {
    unsafe {
        pg_rs_call(rel, |eb| {
            f1lt_read_tomb_page_rs(rel, generation, blk, from, published, remaining, read, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tomb_journal_dir_init_page(p: *mut u8, v2: bool) {
    tomb_jdir_init_page_rs(p, v2);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tomb_journal_dir_append(
    rel: *mut c_void,
    log: *mut CSiftTombLog,
    generation: u64,
    header_blk: u32,
    sum: *const CPairJournalPageSummaryV1,
) {
    unsafe {
        let s = *sum;
        pg_rs_call(rel, |eb| {
            tomb_jdir_append_rs(rel, log, generation, header_blk, &s, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_init(
    t: *mut CSiftTombLog,
    cxt: *mut c_void,
    dir: *mut *mut c_void,
) {
    unsafe {
        let tl = &mut *t;
        tl.cxt = cxt;
        tl.dir = dir;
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
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 3;
            a.p[0] = t.cast();
            pg_op(10, &mut a, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_entries(rel: *mut c_void, dir: *const CSiftDirSnapshot) -> u64 {
    let ep = unsafe { sift_tomb_find_seg(dir.cast()) };
    if ep.is_null() {
        return 0;
    }
    let seg = unsafe { *ep };
    let mut n = 0u64;
    unsafe {
        pg_rs_call(rel, |eb| {
            let (b, p) = match crate::r3_f1_ct_ffi::f1_host::read_checked_buf(
                rel,
                seg.header_blk,
                PG_BUF_SHARE,
                SIFT_PT_WBUFHEADER,
                seg.generation,
                eb,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            n = (*tomb_hdr_ptr(p)).nentries;
            UnlockReleaseBuffer(b);
            SiftStatus::Ok
        });
    }
    n
}

unsafe fn with_locked_tomb_hdr<F>(rel: *mut c_void, t: *mut CSiftTombLog, f: F)
where
    F: FnOnce(i32, *mut u8, *mut SiftErrBuf) -> SiftStatus,
{
    unsafe {
        pg_rs_call(rel, |eb| {
            let mut seg = CSiftSegEntry::default();
            crate::r3_core_ffi::st_try!(tomb_lock_seg_rs(rel, t, &mut seg, eb));
            let mut hb = INVALID_BUFFER;
            let mut hp = ptr::null_mut();
            let st = lane_read_locked_rs(
                rel,
                seg.header_blk,
                PG_BUF_EXCL as i32,
                &mut hb,
                &mut hp,
                eb,
            );
            if !st.is_ok() {
                unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
                return st;
            }
            let st = f(hb, hp, eb);
            UnlockReleaseBuffer(hb);
            unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
            st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_set_chan(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    c: *const CSiftTombChan,
) {
    let chan = unsafe { *c };
    unsafe {
        with_locked_tomb_hdr(rel, t, |hb, hp, eb| {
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
            let st = crate::r3_f1_ct_ffi::f1_host::edit_page_bytes_op(
                rel,
                hb,
                SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_HDR_OFF + 16,
                ptr::from_ref(&ck).cast(),
                if trim { 32 } else { 16 },
                eb,
            );
            if st.is_ok() {
                if trim {
                    (*t).keys.trim = ck.keys.trim;
                }
                (*t).chan = chan;
            }
            st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_set_keys(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    k: *const CSiftTombKeys,
) {
    let keys = unsafe { *k };
    unsafe {
        with_locked_tomb_hdr(rel, t, |hb, _hp, eb| {
            if (buf_page_info(hb).used as usize) < SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE {
                return tomb_corrupt_rs(
                    rel,
                    "The tombstone header does not hold a key journal record.",
                    eb,
                );
            }
            let st = crate::r3_f1_ct_ffi::f1_host::edit_page_bytes_op(
                rel,
                hb,
                SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_HDR_OFF + 32,
                ptr::from_ref(&keys).cast(),
                16,
                eb,
            );
            if st.is_ok() {
                (*t).keys = keys;
                (*t).keys_cover = true;
            }
            st
        });
    }
}

pub(super) unsafe extern "C" fn set_tomb_fmt_cb(
    _m: *mut c_void,
    d: *mut c_void,
    _x: *mut c_void,
    a: *mut c_void,
) {
    unsafe {
        let fmt = *(a.cast::<u8>());
        let nsegs = ptr::read_unaligned(d.cast::<u8>().add(4).cast::<u16>()) as usize;
        let segs = d.cast::<u8>().add(8).cast::<CSiftSegEntry>();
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

pub(crate) unsafe fn tomb_set_format_rs(
    rel: *mut c_void,
    mut fmt: u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let chg = CSiftDirChange {
        fn_cb: Some(set_tomb_fmt_cb),
        arg: ptr::from_mut(&mut fmt).cast(),
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    unsafe { dir_update_rs(rel, &chg, eb) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_set_format(rel: *mut c_void, fmt: u8) {
    unsafe { pg_rs_call(rel, |eb| tomb_set_format_rs(rel, fmt, eb)) };
}

pub(crate) unsafe fn tomb_peek_keys_rs(
    rel: *mut c_void,
    dir: *const CSiftDirSnapshot,
    k: *mut CSiftTombKeys,
    nentries: *mut u64,
    cov_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *k = CSiftTombKeys::default();
        *nentries = 0;
        *cov_out = false;
    }
    let ep = unsafe { sift_tomb_find_seg(dir.cast()) };
    if ep.is_null() {
        return SiftStatus::Ok;
    }
    let seg = unsafe { *ep };
    unsafe {
        let mut b = INVALID_BUFFER;
        let mut p = ptr::null_mut();
        let st = lane_read_locked_rs(rel, seg.header_blk, PG_BUF_SHARE as i32, &mut b, &mut p, eb);
        if !st.is_ok() {
            return st;
        }
        let st = check_page_rs(rel, b, SIFT_PT_WBUFHEADER, seg.generation, eb);
        if st.is_ok() {
            let used = buf_page_info(b).used as usize;
            let cov = used >= SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE;
            let th = &*tomb_hdr_ptr(p);
            *nentries = th.nentries;
            if cov {
                *k = th.keys;
            }
            *cov_out = cov;
        }
        UnlockReleaseBuffer(b);
        st
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_peek_keys(
    rel: *mut c_void,
    dir: *const CSiftDirSnapshot,
    k: *mut CSiftTombKeys,
    nentries: *mut u64,
) -> bool {
    let mut cov = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            tomb_peek_keys_rs(rel, dir, k, nentries, &mut cov, eb)
        })
    };
    cov
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_new_segment(
    rel: *mut c_void,
    kind: u32,
    format: u8,
) -> CSiftSegEntry {
    let mut out = CSiftSegEntry::default();
    unsafe {
        pg_rs_call(rel, |eb| {
            let mut generation = 0u64;
            crate::r3_core_ffi::st_try!(sift_rs_f1_store_new_gen(rel, &mut generation, eb));
            let mut hb = INVALID_BUFFER;
            let mut db = INVALID_BUFFER;
            crate::r3_core_ffi::st_try!(sift_rs_f1_alloc_page(
                rel,
                SIFT_PT_WBUFHEADER as u16,
                generation,
                &mut hb,
                eb
            ));
            let st = sift_rs_f1_alloc_page(rel, SIFT_PT_WBUFDATA as u16, generation, &mut db, eb);
            if !st.is_ok() {
                UnlockReleaseBuffer(hb);
                return st;
            }
            let hb_blk = buf_page_info(hb).blk;
            let db_blk = buf_page_info(db).blk;
            let st = crate::r3_f1_ct_ffi::f1_host::xlog_edit_two(rel, hb, db, eb, |hp, dp| {
                sift_lane_init_header(hp, generation, db_blk, 1);
                (*tomb_hdr_ptr(hp)).magic = SIFT_TOMB_MAGIC;
                page_set_used(hp, (SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE) as u32);
                sift_lane_init_page(dp, SIFT_TOMB_PAGE_INIT);
            });
            UnlockReleaseBuffer(hb);
            UnlockReleaseBuffer(db);
            if st.is_ok() {
                out = CSiftSegEntry {
                    generation,
                    kind: kind as u8,
                    format,
                    flags: SIFT_TBL_SEG_TOMB,
                    header_blk: hb_blk,
                    ..CSiftSegEntry::default()
                };
            }
            st
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_edit(
    ap: *const CSiftTombAppend,
    ents: *const CSiftTomb,
    ed: *mut c_void,
) {
    // SAFETY: `ed` points to `SiftPageEdit ed[2]`; `sift_page_edit_begin/extra` are C leaf ops.
    // Note: stride of `SiftPageEdit` differs under `USE_ASSERTION_CHECKING` — handled cleanly via
    // `ed[0]` and `ed[1]` offsets? No: `sift_tomb_edit` has only 1 external caller (`table_f1_core_pg.c`),
    // so let's read `ed[0].page` at offset 8 and `ed[1]` using a single C leaf or exact stride.
    // Wait: we have `SiftPageEdit` stride! Let's compute `ed[0]` and `ed[1]` via `sift_page_edit_begin`!
    // Actually: `ed[0]` is at offset 0; `ed[1]` is at offset `sizeof(SiftPageEdit)`.
    // Since PG production builds don't define `USE_ASSERTION_CHECKING` (size 216), and cassert defines it (size 8408),
    // wait: let's query `sizeof(SiftPageEdit)` or use `sift_page_edit_begin` cleanly!
    unsafe {
        let a = &*ap;
        // `SiftPageEdit` has `page` at offset 8 regardless of `USE_ASSERTION_CHECKING`.
        let stride = size_of_page_edit();
        let ed0 = ed.cast::<u8>();
        let ed1 = ed0.add(stride);
        crate::r3_f1_ct_ffi::f1_host::sift_page_edit_begin(
            ed0.cast(),
            a.head,
            SIFT_PAGE_DATA_OFFSET,
        );
        crate::r3_f1_ct_ffi::f1_host::sift_page_edit_extra(
            ed0.cast(),
            SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_HDR_OFF + 8,
            8,
        );
        crate::r3_f1_ct_ffi::f1_host::sift_page_edit_begin(
            ed1.cast(),
            a.tail,
            SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_PAGE_INIT,
        );
        let hp = ptr::read_unaligned(ed0.add(8).cast::<*mut u8>());
        let tp = ptr::read_unaligned(ed1.add(8).cast::<*mut u8>());
        let cur_nent = (*tomb_page_ptr(tp)).nent;
        let cnt = a.count as u32;
        ptr::copy_nonoverlapping(ents, tomb_ents_ptr(tp).add(cur_nent as usize), cnt as usize);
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
pub(super) fn size_of_page_edit() -> usize {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 24;
    pg_query(7, &mut a);
    a.u[0] as usize
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_prepare_update(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    ent: *const CSiftTomb,
) -> CSiftTombAppend {
    let mut ap = CSiftTombAppend {
        head: INVALID_BUFFER,
        tail: INVALID_BUFFER,
        count: 0,
    };
    unsafe {
        pg_rs_call(rel, |eb| {
            let mut seg = CSiftSegEntry::default();
            crate::r3_core_ffi::st_try!(tomb_lock_seg_rs(rel, t, &mut seg, eb));
            let tl = &mut *t;
            let hint = if tl.append_gen == seg.generation {
                tl.append_tail
            } else {
                INVALID_BLOCK_NUMBER
            };
            let st = tomb_prep_rs(rel, t, &seg, hint, ent, 1, &mut ap, eb);
            if !st.is_ok() {
                unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
                return st;
            }
            tl.append_tail = buf_page_info(ap.tail).blk;
            tl.append_gen = seg.generation;
            SiftStatus::Ok
        });
    }
    ap
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_release_update(rel: *mut c_void, ap: *const CSiftTombAppend) {
    unsafe {
        let a = &*ap;
        UnlockReleaseBuffer(a.head);
        UnlockReleaseBuffer(a.tail);
        unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_append_many(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    ents: *const CSiftTomb,
    n: c_int,
) {
    unsafe {
        pg_rs_call(rel, |eb| {
            let mut seg = CSiftSegEntry::default();
            crate::r3_core_ffi::st_try!(tomb_lock_seg_rs(rel, t, &mut seg, eb));
            let tl = &mut *t;
            let hint = if tl.append_gen == seg.generation {
                tl.append_tail
            } else {
                INVALID_BLOCK_NUMBER
            };
            let mut new_tail = INVALID_BLOCK_NUMBER;
            let st = tomb_append_seg_rs(rel, t, &seg, hint, ents, n, &mut new_tail, eb);
            unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
            if st.is_ok() {
                tl.append_tail = new_tail;
                tl.append_gen = seg.generation;
                tl.written += n as u64;
            }
            st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_append(
    rel: *mut c_void,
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
