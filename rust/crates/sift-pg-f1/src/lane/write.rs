use crate::lane::ops::prelude::*;
use crate::lane::ops::{
    LaneSwapArg, SIFT_META_OFF_ANALYZER_HASH, SIFT_WARN_BUFFER_OPEN, f1lt_flag_chains_rs,
    find_kind, lane_hdr_ptr, lane_head_ptr, lane_read_header_rs, lane_read_locked_rs, lane_step_rs,
    last_failure_str, links_to_rs, new_wbuf_seg_rs, open_first_cb, segs_have_layout,
    swap_active_cb,
};
use crate::store::host::{InspectLimits, StoreCallback, StoreWal};
use sift_pg_base::pg::frame::pg_rs_call_out;
use sift_pg_base::pg_leaf;
fn lock_active_read_dir(
    index: *mut sift_abi::HostRel,
    snap_out: &mut *mut CSiftDirSnapshot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(lock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true, err));
    let st = dir_read_rs(index, true, ptr::null(), snap_out, err);
    if !st.is_ok() {
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
    }
    st
}
struct PublishWbufSwapArgs<'a0, 'a1> {
    index: *mut sift_abi::HostRel,
    snap: *mut CSiftDirSnapshot,
    hdrsize: usize,
    format: u16,
    flags: u16,
    cb: unsafe extern "C" fn(
        *mut sift_abi::handles::SiftMetaPageData,
        *mut sift_abi::handles::SiftDirectoryData,
        *mut c_void,
        *mut c_void,
    ),
    arg: &'a0 mut LaneSwapArg,
    err: &'a1 mut SiftErrBuf,
}
fn publish_wbuf_swap(
    PublishWbufSwapArgs {
        index,
        snap,
        hdrsize,
        format,
        flags,
        cb,
        arg,
        err,
    }: PublishWbufSwapArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let st = new_wbuf_seg_rs(index, hdrsize, format, flags, &mut arg.fresh, err);
        if !st.is_ok() {
            unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
            sift_dir_free(snap);
            return st;
        }
        let chg = CSiftDirChange {
            fn_cb: Some(cb),
            arg: ptr::from_mut(arg).cast(),
            nadd: 1,
            extra: INVALID_BUFFER,
            ..CSiftDirChange::default()
        };
        let st = dir_update_rs(index, &chg, err);
        if !st.is_ok() {
            unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
            sift_dir_free(snap);
        }
        st
    }
}
pub(crate) struct F1ltSealOpenRsArgs<'a0> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) rotate: bool,
    pub(crate) force: bool,
    pub(crate) hdrsize: usize,
    pub(crate) format: u16,
    pub(crate) flags: u16,
    pub(crate) limit: u32,
    pub(crate) has_records: *const c_void,
    pub(crate) sealed_out: *mut CSiftSegEntry,
    pub(crate) gen_out: *mut u64,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn f1lt_seal_open_rs(
    F1ltSealOpenRsArgs {
        index,
        rotate,
        force,
        hdrsize,
        format,
        flags,
        limit,
        has_records,
        sealed_out,
        gen_out,
        err,
    }: F1ltSealOpenRsArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut snap = ptr::null_mut();
        crate::try_status!(lock_active_read_dir(index, &mut snap, err));
        let mut sealed = CSiftSegEntry::default();
        let mut arg = LaneSwapArg {
            sealed: 0,
            fresh: CSiftSegEntry::default(),
            hash: 0,
        };
        if let Some(act) = find_kind(snap, SiftSegKind::WbufOpen as u8) {
            let mut hdr = CSiftWbufHeaderData::default();
            let st = lane_read_header_rs(index, &act, &mut hdr, err);
            if !st.is_ok() {
                unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
                sift_dir_free(snap);
                return st;
            }
            let should_seal = if rotate {
                true
            } else if force || { sift_lane_npages(&hdr) } >= limit {
                let mut a = pg_leaf!(StoreCallback; n0: 5, p0: has_records.cast_mut(), p1: index, p2: ptr::from_ref(&act).cast_mut());
                let st = a.call(err);
                if !st.is_ok() {
                    unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
                    sift_dir_free(snap);
                    return st;
                }
                a.b0
            } else {
                false
            };
            if should_seal {
                let nsegs = (*snap).nsegs;
                let cap = crate::store::store::sift_dir_cap((*snap).meta.as_ptr().cast());
                if nsegs < cap {
                    sealed = act;
                    arg.sealed = act.generation;
                    crate::try_status!(publish_wbuf_swap(PublishWbufSwapArgs {
                        index,
                        snap,
                        hdrsize,
                        format,
                        flags,
                        cb: swap_active_cb,
                        arg: &mut arg,
                        err
                    }));
                } else if force {
                    let warn_due = sift_warn_due(index, SIFT_WARN_BUFFER_OPEN as i32);
                    if warn_due {
                        let why = last_failure_str(snap);
                        let rname = rel_name_string(index);
                        let qident = quote_ident_str(index, false, err).unwrap_or_default();
                        let msg = format!(
                            "sift index \"{rname}\": it has {nsegs} segments and its write buffer stays open"
                        );
                        let det = why.map(|w| format!("The last maintenance step failed: {w}"));
                        let hint = format!(
                            "Run SELECT sift.merge({qident}); and inspect SELECT * FROM sift.health({qident});"
                        );
                        let _ = raise_ereport(
                            PG_ELEVEL_WARNING,
                            0,
                            &msg,
                            det.as_deref(),
                            Some(&hint),
                            err,
                        );
                    }
                }
            }
        }
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
        if arg.sealed != 0 {
            let st = f1lt_flag_chains_rs(index, &sealed, false, err);
            if !st.is_ok() {
                sift_dir_free(snap);
                return st;
            }
            if !sealed_out.is_null() {
                sealed.kind = SiftSegKind::WbufSealed as u8;
                *sealed_out = sealed;
            }
        }
        sift_dir_free(snap);
        *gen_out = arg.sealed;
        SiftStatus::Ok
    }
}
pub(crate) struct F1ltLaneRefreshRsArgs<'a0> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) hash: u32,
    pub(crate) what: *const c_char,
    pub(crate) hdrsize: usize,
    pub(crate) format: u16,
    pub(crate) flags: u16,
    pub(crate) make_room: *const c_void,
    pub(crate) gen_out: *mut u64,
    pub(crate) hdr_blk_out: *mut u32,
    pub(crate) seg_format_out: *mut u16,
    pub(crate) tail_out: *mut u32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn f1lt_lane_refresh_rs(
    F1ltLaneRefreshRsArgs {
        index,
        hash,
        what,
        hdrsize,
        format,
        flags,
        make_room,
        gen_out,
        hdr_blk_out,
        seg_format_out,
        tail_out,
        err,
    }: F1ltLaneRefreshRsArgs<'_>,
) -> SiftStatus {
    unsafe {
        loop {
            crate::try_status!(check_interrupts(err));
            let mut snap = ptr::null_mut();
            crate::try_status!(dir_read_rs(index, true, ptr::null(), &mut snap, err));
            let (nsegs, meta_hash, has_layout) = {
                let s = &*snap;
                let mh = u32::from_ne_bytes(
                    s.meta[SIFT_META_OFF_ANALYZER_HASH..SIFT_META_OFF_ANALYZER_HASH + 4]
                        .try_into()
                        .unwrap_or([0; 4]),
                );
                (s.nsegs, mh, segs_have_layout(s.segs_slice()))
            };
            if has_layout && meta_hash != hash {
                sift_dir_free(snap);
                let rname = rel_name_string(index);
                let what_s = CStr::from_ptr(what).to_string_lossy();
                return raise_ereport(
                    PG_ELEVEL_ERROR,
                    PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
                    &format!("index \"{rname}\" was built with other {what_s}"),
                    None,
                    Some("Use REINDEX to apply the new options."),
                    err,
                );
            }
            if let Some(act) = find_kind(snap, SiftSegKind::WbufOpen as u8) {
                let mut hdr = CSiftWbufHeaderData::default();
                let st = lane_read_header_rs(index, &act, &mut hdr, err);
                sift_dir_free(snap);
                sift_pg_base::try_status!(st);
                *gen_out = act.generation;
                *hdr_blk_out = act.header_blk;
                *seg_format_out = u16::from(act.format);
                for l in 0..SIFT_LANES {
                    *tail_out.add(l) = hdr.lanes[l].tail;
                }
                return SiftStatus::Ok;
            }
            sift_dir_free(snap);
            let mut s2 = ptr::null_mut();
            crate::try_status!(lock_active_read_dir(index, &mut s2, err));
            let mut room = true;
            if find_kind(s2, SiftSegKind::WbufOpen as u8).is_none() {
                let n2 = (*s2).nsegs;
                let cap2 = crate::store::store::sift_dir_cap((*s2).meta.as_ptr().cast());
                room = n2 < cap2;
                if room {
                    let mut a = LaneSwapArg {
                        sealed: 0,
                        fresh: CSiftSegEntry::default(),
                        hash,
                    };
                    crate::try_status!(publish_wbuf_swap(PublishWbufSwapArgs {
                        index,
                        snap: s2,
                        hdrsize,
                        format,
                        flags,
                        cb: open_first_cb,
                        arg: &mut a,
                        err
                    }));
                }
            }
            unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
            sift_dir_free(s2);
            if !room {
                let mut ma = pg_leaf!(StoreCallback; n0: 6, p0: make_room.cast_mut(), p1: index);
                crate::try_status!(ma.call(err));
                if !ma.b0 {
                    let mut s3 = ptr::null_mut();
                    crate::try_status!(dir_read_rs(index, true, ptr::null(), &mut s3, err));
                    let why = last_failure_str(s3);
                    let n3 = (*s3).nsegs;
                    sift_dir_free(s3);
                    let rname = rel_name_string(index);
                    let msg =
                        format!("sift index \"{rname}\" has {n3} segments that cannot be merged");
                    let det = match why {
                    Some(w) => format!("The last maintenance step failed: {w}"),
                    None => {
                        "A merge only takes segments whose rows every running transaction can see."
                            .to_owned()
                    }
                };
                    let hint = "End the long-running transactions, run VACUUM, then run sift.merge() on the index; sift.workers shows what the background did.";
                    let _ = nsegs;
                    return raise_ereport(
                        PG_ELEVEL_ERROR,
                        PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                        &msg,
                        Some(&det),
                        Some(hint),
                        err,
                    );
                }
            }
        }
    }
}
pub(crate) fn open_tail_page(buf: i32, generation: u64) -> bool {
    let info = buf_page_info(buf);
    if info.is_new || info.page.is_null() {
        return false;
    }
    unsafe {
        let op = info.page.add(SIFT_BLCKSZ - 16);
        let ptype = u16::from_ne_bytes([*op, *op.add(1)]);
        let pgen = u64::from_ne_bytes(
            core::slice::from_raw_parts(op.add(8), 8)
                .try_into()
                .unwrap_or([0; 8]),
        );
        let flags = (*lane_head_ptr(info.page)).flags;
        u32::from(ptype) == SIFT_PT_WBUFDATA as u32
            && pgen == generation
            && (flags & SIFT_WBUFPAGE_SEALED) == 0
    }
}
pub(crate) unsafe fn lane_lock_tail_rs(
    index: *mut sift_abi::HostRel,
    generation: u64,
    tail: *const u32,
    nlanes: i32,
    lane_out: *mut i32,
    buf_out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut qa = InspectLimits::default();
        qa.read();
        let nl = nlanes.max(1) as usize;
        let start = (qa.n1 as usize) % nl;
        for i in 0..=nl {
            let l = (start + i) % nl;
            let blk = *tail.add(l);
            let (mut buf, mut page) = match crate::store::host::read_buf_mode(index, blk, 0, 0, err)
            {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut cond = false;
            loop {
                if nl == 1 || i == nl {
                    let st = lock_buf_op(buf, PG_BUF_EXCL, &mut cond, err);
                    if !st.is_ok() {
                        crate::store::host::ReleaseBuffer(buf);
                        return st;
                    }
                } else {
                    let st = lock_buf_op(buf, PG_BUF_COND, &mut cond, err);
                    if !st.is_ok() {
                        crate::store::host::ReleaseBuffer(buf);
                        return st;
                    }
                    if !cond {
                        crate::store::host::ReleaseBuffer(buf);
                        buf = INVALID_BUFFER;
                        break;
                    }
                }
                let p = buf_page_info(buf).page;
                let nx_cur = (*lane_head_ptr(p)).next;
                if !open_tail_page(buf, generation) || nx_cur == INVALID_BLOCK_NUMBER {
                    break;
                }
                crate::store::host::LockBuffer(buf, 0);
                let mut steps = 0u32;
                loop {
                    let st = lane_step_rs(index, generation, &mut steps, err);
                    if !st.is_ok() {
                        crate::store::host::ReleaseBuffer(buf);
                        return st;
                    }
                    let st = lock_buf_op(buf, PG_BUF_SHARE, &mut cond, err);
                    if !st.is_ok() {
                        crate::store::host::ReleaseBuffer(buf);
                        return st;
                    }
                    let nx = if open_tail_page(buf, generation) {
                        (*lane_head_ptr(buf_page_info(buf).page)).next
                    } else {
                        INVALID_BLOCK_NUMBER
                    };
                    crate::store::host::LockBuffer(buf, 0);
                    if nx == INVALID_BLOCK_NUMBER {
                        break;
                    }
                    crate::try_status!(read_buf_op(ReadBufOpArgs {
                        rel: index,
                        blk: nx,
                        read_kind: 4,
                        old_buf: buf,
                        lock_mode: 0,
                        buf_out: &mut buf,
                        page_out: &mut page,
                        cond_ok: &mut cond,
                        err
                    }));
                }
            }
            if buf == INVALID_BUFFER {
                continue;
            }
            if !open_tail_page(buf, generation) {
                UnlockReleaseBuffer(buf);
                *buf_out = INVALID_BUFFER;
                return SiftStatus::Ok;
            }
            *lane_out = l as i32;
            *buf_out = buf;
            return SiftStatus::Ok;
        }
        *buf_out = INVALID_BUFFER;
        SiftStatus::Ok
    }
}
unsafe fn alloc_lane_page_and_hdr(
    index: *mut sift_abi::HostRel,
    generation: u64,
    hdr_blk: u32,
    cond_lock: bool,
    err: &mut SiftErrBuf,
) -> Result<(i32, i32, bool), SiftStatus> {
    unsafe {
        let mut nb = INVALID_BUFFER;
        let st = sift_rs_f1_alloc_page(index, SIFT_PT_WBUFDATA, generation, &mut nb, err);
        st.into_result()?;
        let mut hb = INVALID_BUFFER;
        let (mut _hp, mut counted) = (ptr::null_mut(), false);
        let st = if cond_lock {
            read_buf_op(ReadBufOpArgs {
                rel: index,
                blk: hdr_blk,
                read_kind: 0,
                old_buf: INVALID_BUFFER,
                lock_mode: PG_BUF_COND,
                buf_out: &mut hb,
                page_out: &mut _hp,
                cond_ok: &mut counted,
                err,
            })
        } else {
            lane_read_locked_rs(index, hdr_blk, PG_BUF_EXCL as i32, &mut hb, &mut _hp, err)
        };
        if !st.is_ok() {
            UnlockReleaseBuffer(nb);
            return Err(st);
        }
        Ok((nb, hb, counted))
    }
}
pub(crate) struct LaneGrowRsArgs<'a0, 'a1> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) generation: u64,
    pub(crate) hdr_blk: u32,
    pub(crate) lane: i32,
    pub(crate) cur: i32,
    pub(crate) hdrsize: usize,
    pub(crate) limit: u32,
    pub(crate) fill: *const c_void,
    pub(crate) arg: *mut c_void,
    pub(crate) crossed: *mut bool,
    pub(crate) nb_out: &'a0 mut i32,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn lane_grow_rs(
    LaneGrowRsArgs {
        index,
        generation,
        hdr_blk,
        lane,
        cur,
        hdrsize,
        limit,
        fill,
        arg,
        crossed,
        nb_out,
        err,
    }: LaneGrowRsArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let (nb, hb, _) = sift_pg_base::try_status!(
            value,
            alloc_lane_page_and_hdr(index, generation, hdr_blk, false, err)
        );
        let st = check_page_rs(index, cur, SIFT_PT_WBUFDATA, generation, err);
        let st = if st.is_ok() {
            check_page_rs(index, hb, SIFT_PT_WBUFHEADER, generation, err)
        } else {
            st
        };
        if !st.is_ok() {
            UnlockReleaseBuffer(hb);
            UnlockReleaseBuffer(nb);
            return st;
        }
        let mut a = pg_leaf!(StoreWal; u1: 0, u0: hdrsize as u64, n2: limit, n1: lane as u32, n0: 8, i2: i64::from(hb), i1: i64::from(nb), i0: i64::from(cur), p2: arg, p1: fill.cast_mut(), p0: index);
        let st = a.call(err);
        UnlockReleaseBuffer(hb);
        UnlockReleaseBuffer(cur);
        if !st.is_ok() {
            UnlockReleaseBuffer(nb);
            return st;
        }
        *crossed = a.b0;
        *nb_out = nb;
        SiftStatus::Ok
    }
}
pub(crate) struct LaneLinkRsArgs<'a0, 'a1> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) generation: u64,
    pub(crate) hdr_blk: u32,
    pub(crate) lane: i32,
    pub(crate) cur: i32,
    pub(crate) hdrsize: usize,
    pub(crate) limit: u32,
    pub(crate) fill: *const c_void,
    pub(crate) arg: *mut c_void,
    pub(crate) crossed: *mut bool,
    pub(crate) nb_out: &'a0 mut i32,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn lane_link_rs(
    LaneLinkRsArgs {
        index,
        generation,
        hdr_blk,
        lane,
        cur,
        hdrsize,
        limit,
        fill,
        arg,
        crossed,
        nb_out,
        err,
    }: LaneLinkRsArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let (nb, hb, counted) = match alloc_lane_page_and_hdr(index, generation, hdr_blk, true, err)
        {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut xs = CSiftXlog::default();
        let st = xlog_start(index, &mut xs, err);
        if !st.is_ok() {
            if counted {
                UnlockReleaseBuffer(hb);
            } else {
                crate::store::host::ReleaseBuffer(hb);
            }
            UnlockReleaseBuffer(nb);
            return st;
        }
        let (mut cp, mut np) = (ptr::null_mut(), ptr::null_mut());
        let st = xlog_register(&mut xs, cur, 0, &mut cp, err);
        let st = if st.is_ok() {
            xlog_register(&mut xs, nb, 0, &mut np, err)
        } else {
            st
        };
        if !st.is_ok() {
            if counted {
                UnlockReleaseBuffer(hb);
            } else {
                crate::store::host::ReleaseBuffer(hb);
            }
            UnlockReleaseBuffer(nb);
            return st;
        }
        let nb_blk = buf_page_info(nb).blk;
        let cur_blk = buf_page_info(cur).blk;
        (*lane_head_ptr(cp)).next = nb_blk;
        sift_lane_init_page(np, hdrsize);
        if !fill.is_null() {
            let mut fa =
                pg_leaf!(StoreCallback; n0: 7, p0: fill.cast_mut(), p1: cp, p2: np, p3: arg);
            let st = fa.call(err);
            if !st.is_ok() {
                if counted {
                    UnlockReleaseBuffer(hb);
                } else {
                    crate::store::host::ReleaseBuffer(hb);
                }
                UnlockReleaseBuffer(nb);
                return st;
            }
        }
        let mut cr = false;
        if counted {
            let mut hwp = ptr::null_mut();
            let st = xlog_register(&mut xs, hb, 0, &mut hwp, err);
            if !st.is_ok() {
                UnlockReleaseBuffer(hb);
                UnlockReleaseBuffer(nb);
                return st;
            }
            let tail_blk = (*lane_hdr_ptr(hwp)).lanes[lane as usize].tail;
            let (mut last, mut cnt) = (INVALID_BLOCK_NUMBER, 0u32);
            let st = links_to_rs(
                index, generation, tail_blk, cur_blk, &mut last, &mut cnt, err,
            );
            if !st.is_ok() {
                UnlockReleaseBuffer(hb);
                UnlockReleaseBuffer(nb);
                return st;
            }
            let hd = &mut *lane_hdr_ptr(hwp);
            hd.lanes[lane as usize].npages += cnt + 1;
            hd.lanes[lane as usize].tail = nb_blk;
            cr = sift_lane_npages(hd) >= limit;
        }
        let st = xlog_finish(&mut xs, err);
        if counted {
            UnlockReleaseBuffer(hb);
        } else {
            crate::store::host::ReleaseBuffer(hb);
        }
        UnlockReleaseBuffer(cur);
        if !st.is_ok() {
            UnlockReleaseBuffer(nb);
            return st;
        }
        *crossed = cr;
        *nb_out = nb;
        SiftStatus::Ok
    }
}
/* ---- Direct C-ABI exports (via `pg_rs_call`) ---- */
pub unsafe extern "C" fn sift_lane_read_locked(
    index: *mut sift_abi::HostRel,
    blk: u32,
    mode: c_int,
) -> i32 {
    let (mut buf, mut page) = (INVALID_BUFFER, ptr::null_mut());
    unsafe {
        pg_rs_call(index, |eb| {
            lane_read_locked_rs(index, blk, mode, &mut buf, &mut page, eb)
        })
    };
    buf
}
pub unsafe extern "C" fn sift_lane_read_header(
    index: *mut sift_abi::HostRel,
    e: *const CSiftSegEntry,
    hdr: *mut CSiftWbufHeaderData,
) {
    unsafe {
        let (seg, mut out) = (*e, CSiftWbufHeaderData::default());
        pg_rs_call(index, |eb| lane_read_header_rs(index, &seg, &mut out, eb));
        *hdr = out;
    }
}
pub unsafe extern "C" fn sift_lane_alter_refuse(
    index: *mut sift_abi::HostRel,
    what: *const c_char,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            let rname = rel_name_string(index);
            let ws = CStr::from_ptr(what).to_string_lossy();
            let qrel = quote_ident_str(index, true, eb).unwrap_or_default();
            let msg = format!("cannot change the {ws} of index \"{rname}\" while it holds data");
            let det = "Its segments were written with the options it has now: reads and writes on its table would fail until a REINDEX writes them again.";
            let hint = format!(
                "CREATE INDEX CONCURRENTLY a new index with the options, then DROP INDEX {qrel}: no scan is lost while it is built."
            );
            raise_ereport(
                PG_ELEVEL_ERROR,
                PG_ERRCODE_FEATURE_NOT_SUPPORTED,
                &msg,
                Some(det),
                Some(&hint),
                eb,
            )
        });
    }
}
pub unsafe extern "C" fn sift_lane_lock_tail(
    index: *mut sift_abi::HostRel,
    generation: u64,
    tail: *const u32,
    nlanes: c_int,
    lane: *mut c_int,
) -> i32 {
    unsafe {
        pg_rs_call_out(index, INVALID_BUFFER, |out, eb| {
            lane_lock_tail_rs(index, generation, tail, nlanes, lane, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_lane_grow(
    index: *mut sift_abi::HostRel,
    generation: u64,
    hdr_blk: u32,
    lane: c_int,
    cur: i32,
    hdrsize: usize,
    limit: u32,
    fill: *const c_void,
    arg: *mut c_void,
    crossed: *mut bool,
) -> i32 {
    unsafe {
        pg_rs_call_out(index, INVALID_BUFFER, |out, eb| {
            lane_grow_rs(LaneGrowRsArgs {
                index,
                generation,
                hdr_blk,
                lane,
                cur,
                hdrsize,
                limit,
                fill,
                arg,
                crossed,
                nb_out: out,
                err: eb,
            })
        })
    }
}
#[derive(Debug)]
pub struct SiftLaneLinkArgs {
    pub index: *mut sift_abi::HostRel,
    pub generation: u64,
    pub hdr_blk: u32,
    pub lane: c_int,
    pub cur: i32,
    pub hdrsize: usize,
    pub limit: u32,
    pub fill: *const c_void,
    pub arg: *mut c_void,
    pub crossed: *mut bool,
}
pub unsafe fn sift_lane_link(
    SiftLaneLinkArgs {
        index,
        generation,
        hdr_blk,
        lane,
        cur,
        hdrsize,
        limit,
        fill,
        arg,
        crossed,
    }: SiftLaneLinkArgs,
) -> i32 {
    unsafe {
        pg_rs_call_out(index, INVALID_BUFFER, |out, eb| {
            lane_link_rs(LaneLinkRsArgs {
                index,
                generation,
                hdr_blk,
                lane,
                cur,
                hdrsize,
                limit,
                fill,
                arg,
                crossed,
                nb_out: out,
                err: eb,
            })
        })
    }
}
pub(crate) unsafe fn f1lt_lane_blocks_rs(
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    n_out: &mut c_int,
    blks_out: *mut *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f1_lane_blocks(index, entry, n_out, blks_out, err) }
}
pub(crate) unsafe fn f1lt_lane_verify_cb_rs(
    check: *const c_void,
    arg: *mut c_void,
    page: *mut u8,
    blk: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(StoreCallback; n0: 1, p0: check.cast_mut(), p1: arg, p2: page, n1: blk);
    unsafe { a.call(err) }
}
