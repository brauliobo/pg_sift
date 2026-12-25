//! Split companion module for `core_f1_lane_ops.rs`.

#[allow(unused_imports)]
use super::core_f1_lane_ops::prelude::*;
#[allow(unused_imports)]
use super::core_f1_lane_ops::{
    CSiftLanePageHead, CSiftWbufSummaryData, LaneSwapArg, SIFT_MAINT_ERRMSG_LEN,
    SIFT_META_FAILURES_MASK, SIFT_META_OFF_ANALYZER_HASH, SIFT_META_OFF_FLAGS,
    SIFT_META_OFF_MAINT_ERRMSG, SIFT_META_OFF_MAINT_FAILED_AT, SIFT_WARN_BUFFER_OPEN,
    f1lt_flag_chains_rs, f1lt_lane_bulkdelete_page_rs, f1lt_lane_iter_copy_rs,
    f1lt_read_next_blk_rs, find_kind, lane_copy_page_rs, lane_hdr_ptr, lane_head_ptr,
    lane_read_header_rs, lane_read_locked_rs, lane_step_rs, last_failure_str, links_to_rs,
    new_wbuf_seg_rs, open_first_cb, segs_have_layout, swap_active_cb,
};

fn lock_active_read_dir(
    index: *mut c_void,
    snap_out: &mut *mut CSiftDirSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::r3_core_ffi::st_try!(lock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true, err));
    let st = dir_read_rs(index, true, ptr::null(), snap_out, err);
    if !st.is_ok() {
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
    }
    st
}

fn publish_wbuf_swap(
    index: *mut c_void,
    snap: *mut CSiftDirSnapshot,
    hdrsize: usize,
    format: u16,
    flags: u16,
    cb: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void),
    arg: &mut LaneSwapArg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = new_wbuf_seg_rs(index, hdrsize, format, flags, &mut arg.fresh, err);
    if !st.is_ok() {
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
        unsafe { sift_dir_free(snap) };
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
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
        unsafe { sift_dir_free(snap) };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1lt_seal_open_rs(
    index: *mut c_void,
    rotate: bool,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: *const c_void,
    sealed_out: *mut CSiftSegEntry,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap = ptr::null_mut();
    crate::r3_core_ffi::st_try!(lock_active_read_dir(index, &mut snap, err));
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
            unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
            // SAFETY: `snap` was allocated by `dir_read_rs`.
            unsafe { sift_dir_free(snap) };
            return st;
        }
        // SAFETY: `hdr` is a valid `CSiftWbufHeaderData`.
        let should_seal = if rotate {
            true
        } else if force || unsafe { sift_lane_npages(&hdr) } >= limit {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 5;
            a.p[0] = has_records.cast_mut();
            a.p[1] = index;
            a.p[2] = ptr::from_ref(&act).cast_mut().cast();
            let st = pg_op(12, &mut a, err);
            if !st.is_ok() {
                unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
                // SAFETY: `snap` was allocated by `dir_read_rs`.
                unsafe { sift_dir_free(snap) };
                return st;
            }
            a.b[0]
        } else {
            false
        };
        if should_seal {
            // SAFETY: `snap` is valid.
            let nsegs = unsafe { (*snap).nsegs };
            // SAFETY: `snap.meta` is valid `SiftMetaPageData`.
            let cap = unsafe {
                crate::r3_f1_ct_ffi::core_store::sift_dir_cap((*snap).meta.as_ptr().cast())
            } as i32;
            if nsegs < cap {
                sealed = act;
                arg.sealed = act.generation;
                crate::r3_core_ffi::st_try!(publish_wbuf_swap(
                    index,
                    snap,
                    hdrsize,
                    format,
                    flags,
                    swap_active_cb,
                    &mut arg,
                    err,
                ));
            } else if force {
                let warn_due = unsafe { sift_warn_due(index, SIFT_WARN_BUFFER_OPEN as i32) };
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
                    let _ =
                        raise_ereport(PG_ELEVEL_WARNING, 0, &msg, det.as_deref(), Some(&hint), err);
                }
            }
        }
    }
    unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
    if arg.sealed != 0 {
        let st = f1lt_flag_chains_rs(index, &sealed, false, err);
        if !st.is_ok() {
            // SAFETY: `snap` is valid.
            unsafe { sift_dir_free(snap) };
            return st;
        }
        if !sealed_out.is_null() {
            sealed.kind = SiftSegKind::WbufSealed as u8;
            // SAFETY: caller provides writable `sealed_out`.
            unsafe { *sealed_out = sealed };
        }
    }
    // SAFETY: `snap` is valid; `gen_out` is writable.
    unsafe {
        sift_dir_free(snap);
        *gen_out = arg.sealed;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1lt_lane_refresh_rs(
    index: *mut c_void,
    hash: u32,
    what: *const c_char,
    hdrsize: usize,
    format: u16,
    flags: u16,
    make_room: *const c_void,
    gen_out: *mut u64,
    hdr_blk_out: *mut u32,
    seg_format_out: *mut u16,
    tail_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    loop {
        crate::r3_core_ffi::st_try!(check_interrupts(err));
        let mut snap = ptr::null_mut();
        crate::r3_core_ffi::st_try!(dir_read_rs(index, true, ptr::null(), &mut snap, err));
        // SAFETY: `snap` is valid.
        let (nsegs, meta_hash, has_layout) = unsafe {
            let s = &*snap;
            let mh = u32::from_ne_bytes(
                s.meta[SIFT_META_OFF_ANALYZER_HASH..SIFT_META_OFF_ANALYZER_HASH + 4]
                    .try_into()
                    .unwrap_or([0; 4]),
            );
            (s.nsegs, mh, segs_have_layout(s.segs_slice()))
        };
        if has_layout && meta_hash != hash {
            // SAFETY: `snap` is valid.
            unsafe { sift_dir_free(snap) };
            let rname = rel_name_string(index);
            // SAFETY: `what` is a valid C string.
            let what_s = unsafe { CStr::from_ptr(what) }.to_string_lossy();
            let qrel = quote_ident_str(index, true, err).unwrap_or_default();
            let msg = format!("index \"{rname}\" holds segments written under another {what_s}");
            let det = "The options of the index were changed after its segments were written.";
            let hint = format!("Run REINDEX INDEX {qrel}; to rebuild it.");
            return raise_ereport(
                PG_ELEVEL_ERROR,
                PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
                &msg,
                Some(det),
                Some(&hint),
                err,
            );
        }
        if let Some(act) = find_kind(snap, SiftSegKind::WbufOpen as u8) {
            let mut hdr = CSiftWbufHeaderData::default();
            let st = lane_read_header_rs(index, &act, &mut hdr, err);
            // SAFETY: `snap` is valid.
            unsafe { sift_dir_free(snap) };
            if !st.is_ok() {
                return st;
            }
            // SAFETY: caller provides valid output pointers and `SIFT_LANES`-element `tail_out`.
            unsafe {
                *gen_out = act.generation;
                *hdr_blk_out = act.header_blk;
                *seg_format_out = u16::from(act.format);
                for l in 0..SIFT_LANES {
                    *tail_out.add(l) = hdr.lanes[l].tail;
                }
            }
            return SiftStatus::Ok;
        }
        // SAFETY: `snap` is valid.
        unsafe { sift_dir_free(snap) };

        let mut s2 = ptr::null_mut();
        crate::r3_core_ffi::st_try!(lock_active_read_dir(index, &mut s2, err));
        let mut room = true;
        if find_kind(s2, SiftSegKind::WbufOpen as u8).is_none() {
            // SAFETY: `s2` is valid.
            let n2 = unsafe { (*s2).nsegs };
            let cap2 = unsafe {
                crate::r3_f1_ct_ffi::core_store::sift_dir_cap((*s2).meta.as_ptr().cast())
            } as i32;
            room = n2 < cap2;
            if room {
                let mut a = LaneSwapArg {
                    sealed: 0,
                    fresh: CSiftSegEntry::default(),
                    hash,
                };
                crate::r3_core_ffi::st_try!(publish_wbuf_swap(
                    index,
                    s2,
                    hdrsize,
                    format,
                    flags,
                    open_first_cb,
                    &mut a,
                    err,
                ));
            }
        }
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO, true);
        // SAFETY: `s2` is valid.
        unsafe { sift_dir_free(s2) };
        if !room {
            let mut ma = SiftF1PgArgs::default();
            ma.n[0] = 6;
            ma.p[0] = make_room.cast_mut();
            ma.p[1] = index;
            crate::r3_core_ffi::st_try!(pg_op(12, &mut ma, err));
            if !ma.b[0] {
                let mut s3 = ptr::null_mut();
                crate::r3_core_ffi::st_try!(dir_read_rs(index, true, ptr::null(), &mut s3, err));
                let why = last_failure_str(s3);
                // SAFETY: `s3` is valid.
                let n3 = unsafe { (*s3).nsegs };
                unsafe { sift_dir_free(s3) };
                let rname = rel_name_string(index);
                let msg = format!("sift index \"{rname}\" has {n3} segments that cannot be merged");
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

pub(super) fn open_tail_page(buf: i32, generation: u64) -> bool {
    let info = buf_page_info(buf);
    if info.is_new || info.page.is_null() {
        return false;
    }
    // SAFETY: `info.page` is a valid BLCKSZ page; opaque is at offset 8176.
    unsafe {
        let op = info.page.add(SIFT_BLCKSZ - 16);
        let ptype = u16::from_ne_bytes([*op, *op.add(1)]);
        let pgen = u64::from_ne_bytes(
            core::slice::from_raw_parts(op.add(8), 8)
                .try_into()
                .unwrap_or([0; 8]),
        );
        let flags = (*lane_head_ptr(info.page)).flags;
        u32::from(ptype) == SIFT_PT_WBUFDATA
            && pgen == generation
            && (flags & SIFT_WBUFPAGE_SEALED) == 0
    }
}

pub(crate) unsafe fn lane_lock_tail_rs(
    index: *mut c_void,
    generation: u64,
    tail: *const u32,
    nlanes: i32,
    lane_out: *mut i32,
    buf_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut qa = SiftF1PgArgs::default();
    pg_query(3, &mut qa);
    let nl = nlanes.max(1) as usize;
    let start = (qa.n[1] as usize) % nl;
    for i in 0..=nl {
        let l = (start + i) % nl;
        // SAFETY: `l < nl`, within caller's `tail` array.
        let blk = unsafe { *tail.add(l) };
        let (mut buf, mut page) =
            match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(index, blk, 0, 0, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
        let mut cond = false;
        loop {
            if nl == 1 || i == nl {
                let st = lock_buf_op(buf, PG_BUF_EXCL, &mut cond, err);
                if !st.is_ok() {
                    // SAFETY: `buf` is pinned.
                    unsafe { crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(buf) };
                    return st;
                }
            } else {
                let st = lock_buf_op(buf, PG_BUF_COND, &mut cond, err);
                if !st.is_ok() {
                    // SAFETY: `buf` is pinned.
                    unsafe { crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(buf) };
                    return st;
                }
                if !cond {
                    // SAFETY: `buf` is pinned.
                    unsafe { crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(buf) };
                    buf = INVALID_BUFFER;
                    break;
                }
            }
            let p = buf_page_info(buf).page;
            // SAFETY: `buf` is locked and pinned.
            let nx_cur = unsafe { (*lane_head_ptr(p)).next };
            if !open_tail_page(buf, generation) || nx_cur == INVALID_BLOCK_NUMBER {
                break;
            }
            // SAFETY: `buf` is exclusively locked.
            unsafe { crate::r3_f1_ct_ffi::f1_host::LockBuffer(buf, 0) };
            let mut steps = 0u32;
            loop {
                let st = lane_step_rs(index, generation, &mut steps, err);
                if !st.is_ok() {
                    // SAFETY: `buf` is pinned.
                    unsafe { crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(buf) };
                    return st;
                }
                let st = lock_buf_op(buf, PG_BUF_SHARE, &mut cond, err);
                if !st.is_ok() {
                    // SAFETY: `buf` is pinned.
                    unsafe { crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(buf) };
                    return st;
                }
                let nx = if open_tail_page(buf, generation) {
                    // SAFETY: `buf` is share-locked.
                    unsafe { (*lane_head_ptr(buf_page_info(buf).page)).next }
                } else {
                    INVALID_BLOCK_NUMBER
                };
                // SAFETY: `buf` is share-locked.
                unsafe { crate::r3_f1_ct_ffi::f1_host::LockBuffer(buf, 0) };
                if nx == INVALID_BLOCK_NUMBER {
                    break;
                }
                crate::r3_core_ffi::st_try!(read_buf_op(
                    index, nx, 4, buf, 0, &mut buf, &mut page, &mut cond, err
                ));
            }
        }
        if buf == INVALID_BUFFER {
            continue;
        }
        if !open_tail_page(buf, generation) {
            // SAFETY: `buf` is locked and pinned.
            unsafe { UnlockReleaseBuffer(buf) };
            *buf_out = INVALID_BUFFER;
            return SiftStatus::Ok;
        }
        // SAFETY: `lane_out` is writable.
        unsafe { *lane_out = l as i32 };
        *buf_out = buf;
        return SiftStatus::Ok;
    }
    *buf_out = INVALID_BUFFER;
    SiftStatus::Ok
}

unsafe fn alloc_lane_page_and_hdr(
    index: *mut c_void,
    generation: u64,
    hdr_blk: u32,
    cond_lock: bool,
    err: *mut SiftErrBuf,
) -> Result<(i32, i32, bool), SiftStatus> {
    let mut nb = INVALID_BUFFER;
    let st =
        unsafe { sift_rs_f1_alloc_page(index, SIFT_PT_WBUFDATA as u16, generation, &mut nb, err) };
    if !st.is_ok() {
        return Err(st);
    }
    let mut hb = INVALID_BUFFER;
    let mut _hp = ptr::null_mut();
    let mut counted = false;
    let st = if cond_lock {
        read_buf_op(
            index,
            hdr_blk,
            0,
            INVALID_BUFFER,
            PG_BUF_COND,
            &mut hb,
            &mut _hp,
            &mut counted,
            err,
        )
    } else {
        lane_read_locked_rs(index, hdr_blk, PG_BUF_EXCL as i32, &mut hb, &mut _hp, err)
    };
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(nb) };
        return Err(st);
    }
    Ok((nb, hb, counted))
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn lane_grow_rs(
    index: *mut c_void,
    generation: u64,
    hdr_blk: u32,
    lane: i32,
    cur: i32,
    hdrsize: usize,
    limit: u32,
    fill: *const c_void,
    arg: *mut c_void,
    crossed: *mut bool,
    nb_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (nb, hb, _) =
        match unsafe { alloc_lane_page_and_hdr(index, generation, hdr_blk, false, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let st = check_page_rs(index, cur, SIFT_PT_WBUFDATA, generation, err);
    let st = if st.is_ok() {
        check_page_rs(index, hb, SIFT_PT_WBUFHEADER, generation, err)
    } else {
        st
    };
    if !st.is_ok() {
        unsafe {
            UnlockReleaseBuffer(hb);
            UnlockReleaseBuffer(nb);
        }
        return st;
    }
    let mut a = SiftF1PgArgs {
        p: [
            index,
            fill.cast_mut(),
            arg,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ],
        i: [i64::from(cur), i64::from(nb), i64::from(hb), 0],
        n: [8, lane as u32, limit, 0],
        u: [hdrsize as u64, 0, 0, 0, 0, 0],
        ..Default::default()
    };
    let st = pg_op(4, &mut a, err);
    unsafe {
        UnlockReleaseBuffer(hb);
        UnlockReleaseBuffer(cur);
    }
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(nb) };
        return st;
    }
    unsafe { *crossed = a.b[0] };
    *nb_out = nb;
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn lane_link_rs(
    index: *mut c_void,
    generation: u64,
    hdr_blk: u32,
    lane: i32,
    cur: i32,
    hdrsize: usize,
    limit: u32,
    fill: *const c_void,
    arg: *mut c_void,
    crossed: *mut bool,
    nb_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (nb, hb, counted) =
        match unsafe { alloc_lane_page_and_hdr(index, generation, hdr_blk, true, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let mut xs = CSiftXlog::default();
    let st = xlog_start(index, &mut xs, err);
    if !st.is_ok() {
        unsafe {
            if counted {
                UnlockReleaseBuffer(hb);
            } else {
                crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(hb);
            }
            UnlockReleaseBuffer(nb);
        }
        return st;
    }
    let mut cp = ptr::null_mut();
    let mut np = ptr::null_mut();
    let st = xlog_register(&mut xs, cur, 0, &mut cp, err);
    let st = if st.is_ok() {
        xlog_register(&mut xs, nb, 0, &mut np, err)
    } else {
        st
    };
    if !st.is_ok() {
        unsafe {
            if counted {
                UnlockReleaseBuffer(hb);
            } else {
                crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(hb);
            }
            UnlockReleaseBuffer(nb);
        }
        return st;
    }
    let nb_blk = buf_page_info(nb).blk;
    let cur_blk = buf_page_info(cur).blk;
    // SAFETY: `cp` and `np` are valid registered page copies.
    unsafe {
        (*lane_head_ptr(cp)).next = nb_blk;
        sift_lane_init_page(np, hdrsize);
    }
    if !fill.is_null() {
        let mut fa = SiftF1PgArgs::default();
        fa.n[0] = 7;
        fa.p[0] = fill.cast_mut();
        fa.p[1] = cp.cast();
        fa.p[2] = np.cast();
        fa.p[3] = arg;
        let st = pg_op(12, &mut fa, err);
        if !st.is_ok() {
            unsafe {
                if counted {
                    UnlockReleaseBuffer(hb);
                } else {
                    crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(hb);
                }
                UnlockReleaseBuffer(nb);
            }
            return st;
        }
    }
    let mut cr = false;
    if counted {
        let mut hwp = ptr::null_mut();
        let st = xlog_register(&mut xs, hb, 0, &mut hwp, err);
        if !st.is_ok() {
            unsafe {
                UnlockReleaseBuffer(hb);
                UnlockReleaseBuffer(nb);
            }
            return st;
        }
        // SAFETY: `hwp` is a registered WBUFHEADER working copy.
        let tail_blk = unsafe { (*lane_hdr_ptr(hwp)).lanes[lane as usize].tail };
        let mut last = INVALID_BLOCK_NUMBER;
        let mut cnt = 0u32;
        let st = links_to_rs(
            index, generation, tail_blk, cur_blk, &mut last, &mut cnt, err,
        );
        if !st.is_ok() {
            unsafe {
                UnlockReleaseBuffer(hb);
                UnlockReleaseBuffer(nb);
            }
            return st;
        }
        // SAFETY: `hwp` is a registered WBUFHEADER working copy.
        unsafe {
            let hd = &mut *lane_hdr_ptr(hwp);
            hd.lanes[lane as usize].npages += cnt + 1;
            hd.lanes[lane as usize].tail = nb_blk;
            cr = sift_lane_npages(hd) >= limit;
        }
    }
    let st = xlog_finish(&mut xs, err);
    unsafe {
        if counted {
            UnlockReleaseBuffer(hb);
        } else {
            crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(hb);
        }
        UnlockReleaseBuffer(cur);
    }
    if !st.is_ok() {
        // SAFETY: `nb` is released on error.
        unsafe { UnlockReleaseBuffer(nb) };
        return st;
    }
    // SAFETY: `crossed` is writable.
    unsafe { *crossed = cr };
    *nb_out = nb;
    SiftStatus::Ok
}

/* ---- Direct C-ABI exports (via `pg_rs_call`) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_read_locked(index: *mut c_void, blk: u32, mode: c_int) -> i32 {
    let mut buf = INVALID_BUFFER;
    let mut page = ptr::null_mut();
    // SAFETY: `pg_rs_call` raises on error after Rust drops locals.
    unsafe {
        pg_rs_call(index, |eb| {
            lane_read_locked_rs(index, blk, mode, &mut buf, &mut page, eb)
        })
    };
    buf
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_read_header(
    index: *mut c_void,
    e: *const CSiftSegEntry,
    hdr: *mut CSiftWbufHeaderData,
) {
    // SAFETY: caller provides valid `e` and writable `hdr`.
    unsafe {
        let seg = *e;
        let mut out = CSiftWbufHeaderData::default();
        pg_rs_call(index, |eb| lane_read_header_rs(index, &seg, &mut out, eb));
        *hdr = out;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_alter_refuse(index: *mut c_void, what: *const c_char) {
    // SAFETY: `pg_rs_call` raises unconditionally.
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_lock_tail(
    index: *mut c_void,
    generation: u64,
    tail: *const u32,
    nlanes: c_int,
    lane: *mut c_int,
) -> i32 {
    let mut out = INVALID_BUFFER;
    // SAFETY: `pg_rs_call` raises on error after Rust locals drop.
    unsafe {
        pg_rs_call(index, |eb| {
            lane_lock_tail_rs(index, generation, tail, nlanes, lane, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_lane_grow(
    index: *mut c_void,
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
    let mut out = INVALID_BUFFER;
    // SAFETY: `pg_rs_call` raises on error after Rust locals drop.
    unsafe {
        pg_rs_call(index, |eb| {
            lane_grow_rs(
                index, generation, hdr_blk, lane, cur, hdrsize, limit, fill, arg, crossed,
                &mut out, eb,
            )
        });
    }
    out
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_lane_link(
    index: *mut c_void,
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
    let mut out = INVALID_BUFFER;
    // SAFETY: `pg_rs_call` raises on error after Rust locals drop.
    unsafe {
        pg_rs_call(index, |eb| {
            lane_link_rs(
                index, generation, hdr_blk, lane, cur, hdrsize, limit, fill, arg, crossed,
                &mut out, eb,
            )
        });
    }
    out
}

pub(crate) unsafe fn f1lt_lane_blocks_rs(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    n_out: *mut c_int,
    blks_out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls Rust `sift_rs_f1_lane_blocks` directly.
    unsafe { sift_rs_f1_lane_blocks(index, entry, n_out, blks_out, err) }
}

pub(crate) unsafe fn f1lt_lane_verify_cb_rs(
    check: *const c_void,
    arg: *mut c_void,
    page: *mut u8,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 1;
    a.p[0] = check.cast_mut();
    a.p[1] = arg;
    a.p[2] = page.cast();
    a.n[1] = blk;
    pg_op(12, &mut a, err)
}

#[allow(dead_code)]
pub(crate) fn lane_flag_sealed_rs(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls Rust `sift_rs_f1_lane_flag_chains` directly.
    unsafe { sift_rs_f1_lane_flag_chains(index, entry, false, err) }
}
