use crate::lane::ops::prelude::*;
use crate::lane::ops::{
    LaneSwapArg, SIFT_META_OFF_ANALYZER_HASH, SIFT_WARN_BUFFER_OPEN, f1lt_flag_chains_rs,
    find_kind, lane_hdr_ptr, lane_head_ptr, lane_read_header_rs, lane_step_rs, last_failure_str,
    links_to_rs, new_wbuf_seg_rs, open_first_cb, segs_have_layout, swap_active_cb,
    try_lane_read_locked,
};
use crate::store::host::{InspectLimits, StoreCallback, StoreWal};
use sift_pg_base::pg_leaf;
fn lock_active_read_dir(index: *mut sift_abi::HostRel) -> Result<*mut CSiftDirSnapshot, SiftError> {
    try_lock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true)?;
    try_dir_read(index, true, ptr::null())
        .inspect_err(|_| unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true))
}
#[allow(clippy::too_many_arguments)]
fn publish_wbuf_swap(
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
    arg: &mut LaneSwapArg,
) -> Result<(), SiftError> {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            arg.fresh = new_wbuf_seg_rs(index, hdrsize, format, flags)?;
            let chg = CSiftDirChange {
                fn_cb: Some(cb),
                arg: ptr::from_mut(arg).cast(),
                nadd: 1,
                extra: INVALID_BUFFER,
                ..CSiftDirChange::default()
            };
            try_dir_update(index, &chg)
        })();
        if res.is_err() {
            unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
            sift_dir_free(snap);
        }
        res
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1lt_seal_open_rs(
    index: *mut sift_abi::HostRel,
    rotate: bool,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: *const c_void,
    sealed_out: *mut CSiftSegEntry,
) -> Result<u64, SiftError> {
    unsafe {
        let snap = lock_active_read_dir(index)?;
        let mut sealed = CSiftSegEntry::default();
        let mut arg = LaneSwapArg {
            sealed: 0,
            fresh: CSiftSegEntry::default(),
            hash: 0,
        };
        if let Some(act) = find_kind(snap, SiftSegKind::WbufOpen as u8) {
            let hdr = match lane_read_header_rs(index, &act) {
                Ok(h) => h,
                Err(e) => {
                    unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
                    sift_dir_free(snap);
                    return Err(e);
                }
            };
            let should_seal = if rotate {
                true
            } else if force || sift_lane_npages(&hdr) >= limit {
                match pg_leaf!(StoreCallback; n0: 5, p0: has_records.cast_mut(), p1: index, p2: ptr::from_ref(&act).cast_mut())
                    .try_run()
                {
                    Ok(a) => a.b0,
                    Err(e) => {
                        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
                        sift_dir_free(snap);
                        return Err(e);
                    }
                }
            } else {
                false
            };
            if should_seal {
                let nsegs = (*snap).nsegs;
                let cap = crate::store::store::sift_dir_cap((*snap).meta.as_ptr().cast());
                if nsegs < cap {
                    sealed = act;
                    arg.sealed = act.generation;
                    publish_wbuf_swap(
                        index,
                        snap,
                        hdrsize,
                        format,
                        flags,
                        swap_active_cb,
                        &mut arg,
                    )?;
                } else if force && sift_warn_due(index, SIFT_WARN_BUFFER_OPEN as i32) {
                    let why = last_failure_str(snap);
                    let rname = rel_name_string(index);
                    let qident = try_quote_ident(index, false).unwrap_or_default();
                    let msg = format!(
                        "sift index \"{rname}\": it has {nsegs} segments and its write buffer stays open"
                    );
                    let det = why.map(|w| format!("The last maintenance step failed: {w}"));
                    let hint = format!(
                        "Run SELECT sift.merge({qident}); and inspect SELECT * FROM sift.health({qident});"
                    );
                    let _ =
                        try_raise_ereport(PG_ELEVEL_WARNING, 0, &msg, det.as_deref(), Some(&hint));
                }
            }
        }
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
        if arg.sealed != 0 {
            if let Err(e) = f1lt_flag_chains_rs(index, &sealed, false) {
                sift_dir_free(snap);
                return Err(e);
            }
            if !sealed_out.is_null() {
                sealed.kind = SiftSegKind::WbufSealed as u8;
                *sealed_out = sealed;
            }
        }
        sift_dir_free(snap);
        Ok(arg.sealed)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1lt_lane_refresh_rs(
    index: *mut sift_abi::HostRel,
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
) -> Result<(), SiftError> {
    unsafe {
        loop {
            try_check_interrupts()?;
            let snap = try_dir_read(index, true, ptr::null())?;
            let (meta_hash, has_layout) = {
                let s = &*snap;
                let mh = u32::from_ne_bytes(
                    s.meta[SIFT_META_OFF_ANALYZER_HASH..SIFT_META_OFF_ANALYZER_HASH + 4]
                        .try_into()
                        .unwrap_or([0; 4]),
                );
                (mh, segs_have_layout(s.segs_slice()))
            };
            if has_layout && meta_hash != hash {
                sift_dir_free(snap);
                let rname = rel_name_string(index);
                let what_s = sift_pg_base::cstr::cstr_lossy(what);
                return try_raise_ereport(
                    PG_ELEVEL_ERROR,
                    PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
                    &format!("index \"{rname}\" was built with other {what_s}"),
                    None,
                    Some("Use REINDEX to apply the new options."),
                );
            }
            if let Some(act) = find_kind(snap, SiftSegKind::WbufOpen as u8) {
                let hdr = lane_read_header_rs(index, &act);
                sift_dir_free(snap);
                let hdr = hdr?;
                *gen_out = act.generation;
                *hdr_blk_out = act.header_blk;
                *seg_format_out = u16::from(act.format);
                for l in 0..SIFT_LANES {
                    *tail_out.add(l) = hdr.lanes[l].tail;
                }
                return Ok(());
            }
            sift_dir_free(snap);
            let s2 = lock_active_read_dir(index)?;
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
                    publish_wbuf_swap(index, s2, hdrsize, format, flags, open_first_cb, &mut a)?;
                }
            }
            unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
            sift_dir_free(s2);
            if !room {
                let made = pg_leaf!(StoreCallback; n0: 6, p0: make_room.cast_mut(), p1: index)
                    .try_run()?
                    .b0;
                if !made {
                    let s3 = try_dir_read(index, true, ptr::null())?;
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
                    return try_raise_ereport(
                        PG_ELEVEL_ERROR,
                        PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                        &msg,
                        Some(&det),
                        Some(hint),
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
            crate::guard::opt_slice(op.add(8), 8)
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
) -> Result<i32, SiftError> {
    unsafe {
        let mut qa = InspectLimits::default();
        qa.read();
        let nl = nlanes.max(1) as usize;
        let start = (qa.n1 as usize) % nl;
        for i in 0..=nl {
            let l = (start + i) % nl;
            let blk = *tail.add(l);
            let (mut buf, _) = try_read_buf(index, blk, 0, 0)?;
            loop {
                if nl == 1 || i == nl {
                    if let Err(e) = try_lock_buf(buf, PG_BUF_EXCL) {
                        crate::store::host::ReleaseBuffer(buf);
                        return Err(e);
                    }
                } else {
                    let cond = match try_lock_buf(buf, PG_BUF_COND) {
                        Ok(c) => c,
                        Err(e) => {
                            crate::store::host::ReleaseBuffer(buf);
                            return Err(e);
                        }
                    };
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
                crate::store::host::LockBuffer(buf, sift_pg_base::pg::BufferLock::UNLOCK.as_raw());
                let mut steps = 0u32;
                loop {
                    if let Err(e) = lane_step_rs(index, generation, &mut steps) {
                        crate::store::host::ReleaseBuffer(buf);
                        return Err(e);
                    }
                    if let Err(e) = try_lock_buf(buf, PG_BUF_SHARE) {
                        crate::store::host::ReleaseBuffer(buf);
                        return Err(e);
                    }
                    let nx = if open_tail_page(buf, generation) {
                        (*lane_head_ptr(buf_page_info(buf).page)).next
                    } else {
                        INVALID_BLOCK_NUMBER
                    };
                    crate::store::host::LockBuffer(
                        buf,
                        sift_pg_base::pg::BufferLock::UNLOCK.as_raw(),
                    );
                    if nx == INVALID_BLOCK_NUMBER {
                        break;
                    }
                    let (nb, _, _) = try_read_buf_full(index, nx, 4, buf, 0)?;
                    buf = nb;
                }
            }
            if buf == INVALID_BUFFER {
                continue;
            }
            if !open_tail_page(buf, generation) {
                UnlockReleaseBuffer(buf);
                return Ok(INVALID_BUFFER);
            }
            *lane_out = l as i32;
            return Ok(buf);
        }
        Ok(INVALID_BUFFER)
    }
}
unsafe fn alloc_lane_page_and_hdr(
    index: *mut sift_abi::HostRel,
    generation: u64,
    hdr_blk: u32,
    cond_lock: bool,
) -> Result<(i32, i32, bool), SiftError> {
    unsafe {
        let nb = try_alloc_page(index, SIFT_PT_WBUFDATA, generation)?;
        let nb_guard = LockedBuf::new(nb, ptr::null_mut());
        let (hb, counted) = if cond_lock {
            let (b, _, c) = try_read_buf_full(index, hdr_blk, 0, INVALID_BUFFER, PG_BUF_COND)?;
            (b, c)
        } else {
            (
                try_lane_read_locked(index, hdr_blk, PG_BUF_EXCL as i32)?.0,
                false,
            )
        };
        Ok((nb_guard.into_raw().0, hb, counted))
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn lane_grow_rs(
    index: *mut sift_abi::HostRel,
    generation: u64,
    hdr_blk: u32,
    lane: i32,
    cur: i32,
    hdrsize: usize,
    limit: u32,
    fill: *const c_void,
    arg: *mut c_void,
    crossed: *mut bool,
) -> Result<i32, SiftError> {
    unsafe {
        let (nb, hb, _) = alloc_lane_page_and_hdr(index, generation, hdr_blk, false)?;
        let nb_guard = LockedBuf::new(nb, ptr::null_mut());
        let hb_guard = LockedBuf::new(hb, ptr::null_mut());
        try_check_page(index, cur, SIFT_PT_WBUFDATA, generation)?;
        try_check_page(index, hb, SIFT_PT_WBUFHEADER, generation)?;
        let res = pg_leaf!(StoreWal; u1: 0, u0: hdrsize as u64, n2: limit, n1: lane as u32, n0: 8, i2: i64::from(hb), i1: i64::from(nb), i0: i64::from(cur), p2: arg, p1: fill.cast_mut(), p0: index)
            .try_run();
        drop(hb_guard);
        UnlockReleaseBuffer(cur);
        *crossed = res?.b0;
        Ok(nb_guard.into_raw().0)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn lane_link_rs(
    index: *mut sift_abi::HostRel,
    generation: u64,
    hdr_blk: u32,
    lane: i32,
    cur: i32,
    hdrsize: usize,
    limit: u32,
    fill: *const c_void,
    arg: *mut c_void,
    crossed: *mut bool,
) -> Result<i32, SiftError> {
    unsafe {
        let (nb, hb, counted) = alloc_lane_page_and_hdr(index, generation, hdr_blk, true)?;
        let nb_guard = LockedBuf::new(nb, ptr::null_mut());
        let release_hb = || {
            if counted {
                UnlockReleaseBuffer(hb);
            } else {
                crate::store::host::ReleaseBuffer(hb);
            }
        };
        let step = (|| -> Result<bool, SiftError> {
            let mut xs = try_xlog_start(index)?;
            let cp = try_xlog_register(&mut xs, cur, 0)?;
            let np = try_xlog_register(&mut xs, nb, 0)?;
            let nb_blk = buf_page_info(nb).blk;
            let cur_blk = buf_page_info(cur).blk;
            (*lane_head_ptr(cp)).next = nb_blk;
            sift_lane_init_page(np, hdrsize);
            if !fill.is_null() {
                pg_leaf!(StoreCallback; n0: 7, p0: fill.cast_mut(), p1: cp, p2: np, p3: arg)
                    .try_call()?;
            }
            let mut cr = false;
            if counted {
                let hwp = try_xlog_register(&mut xs, hb, 0)?;
                let tail_blk = (*lane_hdr_ptr(hwp)).lanes[lane as usize].tail;
                let (_, cnt) = links_to_rs(index, generation, tail_blk, cur_blk)?;
                let hd = &mut *lane_hdr_ptr(hwp);
                hd.lanes[lane as usize].npages += cnt + 1;
                hd.lanes[lane as usize].tail = nb_blk;
                cr = sift_lane_npages(hd) >= limit;
            }
            try_xlog_finish(&mut xs)?;
            Ok(cr)
        })();
        release_hb();
        if step.is_ok() {
            UnlockReleaseBuffer(cur);
        }
        *crossed = step?;
        Ok(nb_guard.into_raw().0)
    }
}
/* ---- Direct C-ABI exports (via `pg_result`) ---- */
pub unsafe extern "C" fn sift_lane_read_locked(
    index: *mut sift_abi::HostRel,
    blk: u32,
    mode: c_int,
) -> i32 {
    unsafe {
        pg_result_out(index, INVALID_BUFFER, |out| {
            *out = try_lane_read_locked(index, blk, mode)?.0;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_lane_read_header(
    index: *mut sift_abi::HostRel,
    e: *const CSiftSegEntry,
    hdr: *mut CSiftWbufHeaderData,
) {
    unsafe {
        let seg = *e;
        *hdr = pg_result_out(index, CSiftWbufHeaderData::default(), |out| {
            *out = lane_read_header_rs(index, &seg)?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_lane_alter_refuse(
    index: *mut sift_abi::HostRel,
    what: *const c_char,
) {
    unsafe {
        pg_result(index, || {
            let rname = rel_name_string(index);
            let ws = sift_pg_base::cstr::cstr_lossy(what);
            let qrel = try_quote_ident(index, true).unwrap_or_default();
            let msg = format!("cannot change the {ws} of index \"{rname}\" while it holds data");
            let det = "Its segments were written with the options it has now: reads and writes on its table would fail until a REINDEX writes them again.";
            let hint = format!(
                "CREATE INDEX CONCURRENTLY a new index with the options, then DROP INDEX {qrel}: no scan is lost while it is built."
            );
            try_raise_ereport(
                PG_ELEVEL_ERROR,
                PG_ERRCODE_FEATURE_NOT_SUPPORTED,
                &msg,
                Some(det),
                Some(&hint),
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
        pg_result_out(index, INVALID_BUFFER, |out| {
            *out = lane_lock_tail_rs(index, generation, tail, nlanes, lane)?;
            Ok(())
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
        pg_result_out(index, INVALID_BUFFER, |out| {
            *out = lane_grow_rs(
                index, generation, hdr_blk, lane, cur, hdrsize, limit, fill, arg, crossed,
            )?;
            Ok(())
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
        pg_result_out(index, INVALID_BUFFER, |out| {
            *out = lane_link_rs(
                index, generation, hdr_blk, lane, cur, hdrsize, limit, fill, arg, crossed,
            )?;
            Ok(())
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
) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(StoreCallback; n0: 1, p0: check.cast_mut(), p1: arg, p2: page, n1: blk).try_call()
    }
}
