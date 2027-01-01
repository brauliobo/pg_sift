use crate::lane::ops::prelude::*;
use crate::lane::ops::{
    SIFT_META_OFF_ANALYZER_HASH, SIFT_WARN_BUFFER_OPEN, f1lt_flag_chains_rs, find_kind, lane_hdr, lane_head,
    lane_read_header_rs, lane_read_locked, lane_step_rs, last_failure_str, links_to_rs, new_wbuf_seg_rs, put_lane_hdr,
    put_lane_head, segs_have_layout,
};
use crate::store::dir_edit::{DirEdit, update_dir};
use crate::store::host::{InspectLimits, StoreCallback, StoreWal};
use sift_abi::bytes::{PageBytes, u32_at};
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::UnlockReleaseBuffer;
fn lock_active_read_dir(index: &sift_abi::HostRel) -> Result<Directory, SiftError> {
    try_lock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true)?;
    try_dir_read(index, true, None).inspect_err(|_| unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true))
}
fn publish_wbuf_swap(
    index: &sift_abi::HostRel,
    hdrsize: usize,
    format: u16,
    flags: u16,
    edit: impl Fn(&mut DirEdit<'_>, CSiftSegEntry),
) -> Result<(), SiftError> {
    let fresh = new_wbuf_seg_rs(index, hdrsize, format, flags)?;
    update_dir(index, 1, |dir| edit(dir, fresh))
}
fn has_room(dir: &Directory) -> bool {
    dir.header().nsegs < crate::store::store::sift_dir_cap(&dir.header().meta)
}
/// When to seal the open write buffer.
#[derive(Copy, Clone)]
pub(crate) enum SealRule<'a> {
    Now,
    /// When it is full or `force` is set, and it has records.
    When {
        force: bool,
        limit: u32,
        has_records: &'a dyn Fn(&CSiftSegEntry) -> Result<bool, SiftError>,
    },
}
/// Seals the open write buffer and returns it. Its generation is 0 when the buffer stays open.
pub(crate) fn f1lt_seal_open_rs(
    index: &sift_abi::HostRel,
    hdrsize: usize,
    format: u16,
    flags: u16,
    rule: SealRule<'_>,
) -> Result<CSiftSegEntry, SiftError> {
    let dir = lock_active_read_dir(index)?;
    let swapped = swap_open_wbuf(index, &dir, hdrsize, format, flags, rule);
    unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
    let mut sealed = swapped?;
    if sealed.generation != 0 {
        f1lt_flag_chains_rs(index, &sealed, false)?;
        sealed.kind = SiftSegKind::WbufSealed as u8;
    }
    Ok(sealed)
}
fn swap_open_wbuf(
    index: &sift_abi::HostRel,
    dir: &Directory,
    hdrsize: usize,
    format: u16,
    flags: u16,
    rule: SealRule<'_>,
) -> Result<CSiftSegEntry, SiftError> {
    let open = CSiftSegEntry::default();
    let Some(act) = find_kind(dir, SiftSegKind::WbufOpen as u8) else {
        return Ok(open);
    };
    let hdr = lane_read_header_rs(index, &act)?;
    let (force, due) = match rule {
        SealRule::Now => (true, true),
        SealRule::When { force, limit, has_records } => (force, (force || hdr.npages() >= limit) && has_records(&act)?),
    };
    if !due {
        return Ok(open);
    }
    if has_room(dir) {
        publish_wbuf_swap(index, hdrsize, format, flags, |dir, fresh| {
            dir.swap_active(act.generation, fresh);
        })?;
        return Ok(act);
    }
    // SAFETY: `index` is open.
    if force && unsafe { sift_warn_due(index, SIFT_WARN_BUFFER_OPEN as i32) } {
        let why = last_failure_str(dir);
        let rname = rel_name_string(index);
        let qident = try_quote_ident(index, false).unwrap_or_default();
        let msg =
            format!("sift index \"{rname}\": it has {} segments and its write buffer stays open", dir.header().nsegs);
        let det = why.map(|w| format!("The last maintenance step failed: {w}"));
        let hint = format!("Run SELECT sift.merge({qident}); and inspect SELECT * FROM sift.health({qident});");
        let _ = try_raise_ereport(PG_ELEVEL_WARNING, 0, &msg, det.as_deref(), Some(&hint));
    }
    Ok(open)
}
/// The open write buffer of an index, as a writer keeps it.
#[derive(Default)]
pub(crate) struct OpenLanes {
    pub(crate) generation: u64,
    pub(crate) header_blk: u32,
    pub(crate) format: u16,
    pub(crate) tails: [u32; SIFT_LANES],
}
/// Finds the open write buffer, or makes one with room for it, and writes it to `open`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn f1lt_lane_refresh_rs(
    index: &sift_abi::HostRel,
    hash: u32,
    what: &str,
    hdrsize: usize,
    format: u16,
    flags: u16,
    make_room: &dyn Fn() -> Result<bool, SiftError>,
    open: &mut OpenLanes,
) -> Result<(), SiftError> {
    loop {
        try_check_interrupts()?;
        let dir = try_dir_read(index, true, None)?;
        let meta_hash = u32_at(&dir.header().meta, SIFT_META_OFF_ANALYZER_HASH);
        if segs_have_layout(dir.segments()) && meta_hash != hash {
            let rname = rel_name_string(index);
            return try_raise_ereport(
                PG_ELEVEL_ERROR,
                PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
                &format!("index \"{rname}\" was built with other {what}"),
                None,
                Some("Use REINDEX to apply the new options."),
            );
        }
        if let Some(act) = find_kind(&dir, SiftSegKind::WbufOpen as u8) {
            let hdr = lane_read_header_rs(index, &act)?;
            *open = OpenLanes {
                generation: act.generation,
                header_blk: act.header_blk,
                format: u16::from(act.format),
                tails: hdr.lanes.map(|lane| lane.tail),
            };
            return Ok(());
        }
        drop(dir);
        let locked = lock_active_read_dir(index)?;
        let none_open = find_kind(&locked, SiftSegKind::WbufOpen as u8).is_none();
        let room = !none_open || has_room(&locked);
        let made = if none_open && room {
            publish_wbuf_swap(index, hdrsize, format, flags, |dir, fresh| {
                if !segs_have_layout(dir.segs()) {
                    dir.meta.analyzer_hash = hash;
                }
                dir.swap_active(0, fresh);
            })
        } else {
            Ok(())
        };
        unlock_page(index, SIFT_ACTIVE_LOCK_BLKNO as u32, true);
        made?;
        drop(locked);
        if !room && !make_room()? {
            let dir = try_dir_read(index, true, None)?;
            let why = last_failure_str(&dir);
            let nsegs = dir.header().nsegs;
            let rname = rel_name_string(index);
            let msg = format!("sift index \"{rname}\" has {nsegs} segments that cannot be merged");
            let det = match why {
                Some(w) => format!("The last maintenance step failed: {w}"),
                None => "A merge only takes segments whose rows every running transaction can see.".to_owned(),
            };
            let hint = "End the long-running transactions, run VACUUM, then run sift.merge() on the index; sift.workers shows what the background did.";
            return try_raise_ereport(PG_ELEVEL_ERROR, PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED, &msg, Some(&det), Some(hint));
        }
    }
}
pub(crate) fn open_tail_page(buf: i32, generation: u64) -> bool {
    let info = buf_page_info(buf);
    if info.is_new || info.page.is_null() {
        return false;
    }
    // SAFETY: a buffer that is not new holds a page.
    let page: &PageBytes = unsafe { &*info.page.cast() };
    let opaque = &page[SIFT_BLCKSZ - 16..];
    let ptype = u16::from_ne_bytes([opaque[0], opaque[1]]);
    let pgen = u64::from_ne_bytes(opaque[8..16].try_into().unwrap_or([0; 8]));
    let flags = lane_head(page).flags;
    u32::from(ptype) == SIFT_PT_WBUFDATA as u32 && pgen == generation && (flags & SIFT_WBUFPAGE_SEALED) == 0
}
/// The next block of the lane page in `buf`.
fn next_of(buf: i32) -> u32 {
    // SAFETY: the caller holds the pin and the lock of the page.
    lane_head(unsafe { &*buf_page_info(buf).page.cast() }).next
}
/// Pins and locks the open tail page of one of the lanes `tails`, and returns its buffer and lane.
pub(crate) fn lane_lock_tail_rs(
    index: &sift_abi::HostRel,
    generation: u64,
    tails: &[u32],
) -> Result<Option<(i32, usize)>, SiftError> {
    unsafe {
        let mut qa = InspectLimits::default();
        qa.read();
        let nl = tails.len();
        let start = (qa.n1 as usize) % nl;
        for i in 0..=nl {
            let l = (start + i) % nl;
            let (mut buf, _) = try_read_buf(index, tails[l], 0, 0)?.into_raw();
            loop {
                if nl == 1 || i == nl {
                    if let Err(e) = try_lock_buf(buf, PG_BUF_EXCL) {
                        sift_pg_sys::pg::ReleaseBuffer(buf);
                        return Err(e);
                    }
                } else {
                    let cond = match try_lock_buf(buf, PG_BUF_COND) {
                        Ok(c) => c,
                        Err(e) => {
                            sift_pg_sys::pg::ReleaseBuffer(buf);
                            return Err(e);
                        }
                    };
                    if !cond {
                        sift_pg_sys::pg::ReleaseBuffer(buf);
                        buf = INVALID_BUFFER;
                        break;
                    }
                }
                let nx_cur = next_of(buf);
                if !open_tail_page(buf, generation) || nx_cur == INVALID_BLOCK_NUMBER {
                    break;
                }
                crate::store::host::LockBuffer(buf, sift_pg_base::pg::BufferLock::UNLOCK.as_raw());
                let mut steps = 0u32;
                loop {
                    if let Err(e) = lane_step_rs(index, generation, &mut steps) {
                        sift_pg_sys::pg::ReleaseBuffer(buf);
                        return Err(e);
                    }
                    if let Err(e) = try_lock_buf(buf, PG_BUF_SHARE) {
                        sift_pg_sys::pg::ReleaseBuffer(buf);
                        return Err(e);
                    }
                    let nx = if open_tail_page(buf, generation) { next_of(buf) } else { INVALID_BLOCK_NUMBER };
                    crate::store::host::LockBuffer(buf, sift_pg_base::pg::BufferLock::UNLOCK.as_raw());
                    if nx == INVALID_BLOCK_NUMBER {
                        break;
                    }
                    let nb = try_read_buf_full(Some(index), nx, 4, buf, 0)?.i0 as i32;
                    buf = nb;
                }
            }
            if buf == INVALID_BUFFER {
                continue;
            }
            if !open_tail_page(buf, generation) {
                UnlockReleaseBuffer(buf);
                return Ok(None);
            }
            return Ok(Some((buf, l)));
        }
        Ok(None)
    }
}
fn alloc_lane_page_and_hdr(
    index: &sift_abi::HostRel,
    generation: u64,
    hdr_blk: u32,
    cond_lock: bool,
) -> Result<(i32, i32, bool), SiftError> {
    let nb_guard = LockedBuf::new(try_alloc_page(index, SIFT_PT_WBUFDATA, generation)?, ptr::null_mut());
    let (hb, counted) = if cond_lock {
        let read = try_read_buf_full(Some(index), hdr_blk, 0, INVALID_BUFFER, PG_BUF_COND)?;
        (read.i0 as i32, read.b0)
    } else {
        (lane_read_locked(index, hdr_blk, PG_BUF_EXCL as i32)?.into_raw().0, false)
    };
    Ok((nb_guard.into_raw().0, hb, counted))
}
/// The function of C that moves a record to the page that a lane gets, and what it takes.
#[derive(Copy, Clone)]
pub(crate) struct LaneFill {
    call: *const c_void,
    arg: *mut c_void,
}
impl LaneFill {
    pub(crate) const NONE: Self = Self { call: ptr::null(), arg: ptr::null_mut() };
}
/// Where a lane grows: after its page in `cur`, under the write buffer header `hdr_blk`.
#[derive(Copy, Clone)]
pub(crate) struct LaneGrow {
    pub(crate) generation: u64,
    pub(crate) hdr_blk: u32,
    pub(crate) lane: i32,
    pub(crate) cur: i32,
    pub(crate) hdrsize: usize,
    pub(crate) limit: u32,
}
/// Returns the buffer of the new page and whether the buffer passed `limit` pages.
pub(crate) fn lane_grow_rs(index: &sift_abi::HostRel, at: LaneGrow, fill: LaneFill) -> Result<(i32, bool), SiftError> {
    let LaneGrow { generation, hdr_blk, lane, cur, hdrsize, limit } = at;
    let (nb, hb, _) = alloc_lane_page_and_hdr(index, generation, hdr_blk, false)?;
    let nb_guard = LockedBuf::new(nb, ptr::null_mut());
    let hb_guard = LockedBuf::new(hb, ptr::null_mut());
    try_check_page(index, cur, SIFT_PT_WBUFDATA, generation)?;
    try_check_page(index, hb, SIFT_PT_WBUFHEADER, generation)?;
    // SAFETY: the buffers are pinned and locked, and `fill` came with this call of C.
    let res = unsafe {
        pg_leaf!(StoreWal; u1: 0, u0: hdrsize as u64, n2: limit, n1: lane as u32, n0: 8, i2: i64::from(hb), i1: i64::from(nb), i0: i64::from(cur), p2: fill.arg, p1: fill.call.cast_mut(), p0: index.as_ptr())
            .try_run()
    };
    drop(hb_guard);
    // SAFETY: `cur` is the pinned and locked page that the caller gave up.
    unsafe { UnlockReleaseBuffer(cur) };
    let crossed = res?.b0;
    Ok((nb_guard.into_raw().0, crossed))
}
pub(crate) fn lane_link_rs(index: &sift_abi::HostRel, at: LaneGrow, fill: LaneFill) -> Result<(i32, bool), SiftError> {
    let LaneGrow { generation, hdr_blk, lane, cur, hdrsize, limit } = at;
    unsafe {
        let (nb, hb, counted) = alloc_lane_page_and_hdr(index, generation, hdr_blk, true)?;
        let nb_guard = LockedBuf::new(nb, ptr::null_mut());
        let release_hb = || {
            if counted {
                UnlockReleaseBuffer(hb);
            } else {
                sift_pg_sys::pg::ReleaseBuffer(hb);
            }
        };
        let step = (|| -> Result<bool, SiftError> {
            let mut xs = try_xlog_start(index)?;
            let cp = try_xlog_register(&mut xs, cur, 0)?.as_mut_ptr().cast::<PageBytes>();
            let np = try_xlog_register(&mut xs, nb, 0)?.as_mut_ptr().cast::<PageBytes>();
            let nb_blk = buf_page_info(nb).blk;
            let cur_blk = buf_page_info(cur).blk;
            let mut head = lane_head(&*cp);
            head.next = nb_blk;
            put_lane_head(&mut *cp, &head);
            init_page(&mut *np, hdrsize);
            if !fill.call.is_null() {
                pg_leaf!(StoreCallback; n0: 7, p0: fill.call.cast_mut(), p1: cp, p2: np, p3: fill.arg).try_call()?;
            }
            let mut cr = false;
            if counted {
                let hwp = try_xlog_register(&mut xs, hb, 0)?;
                let mut hd = lane_hdr(hwp);
                let (_, cnt) = links_to_rs(index, generation, hd.lanes[lane as usize].tail, cur_blk)?;
                hd.lanes[lane as usize].npages += cnt + 1;
                hd.lanes[lane as usize].tail = nb_blk;
                put_lane_hdr(hwp, &hd);
                cr = hd.npages() >= limit;
            }
            try_xlog_finish(&mut xs)?;
            Ok(cr)
        })();
        release_hb();
        if step.is_ok() {
            UnlockReleaseBuffer(cur);
        }
        let crossed = step?;
        Ok((nb_guard.into_raw().0, crossed))
    }
}
/* ---- Direct C-ABI exports (via `pg_result`) ---- */
pub unsafe extern "C" fn sift_lane_read_locked(index: *mut sift_abi::HostRel, blk: u32, mode: c_int) -> i32 {
    unsafe {
        pg_result_out(index, INVALID_BUFFER, |out| {
            *out = lane_read_locked(&*index, blk, mode)?.into_raw().0;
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
            *out = lane_read_header_rs(&*index, &seg)?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_lane_alter_refuse(index: *mut sift_abi::HostRel, what: *const c_char) {
    unsafe {
        pg_result(index, || {
            let rname = rel_name_string(&*index);
            let ws = sift_pg_base::cstr::cstr_lossy(what);
            let qrel = try_quote_ident(&*index, true).unwrap_or_default();
            let msg = format!("cannot change the {ws} of index \"{rname}\" while it holds data");
            let det = "Its segments were written with the options it has now: reads and writes on its table would fail until a REINDEX writes them again.";
            let hint = format!(
                "CREATE INDEX CONCURRENTLY a new index with the options, then DROP INDEX {qrel}: no scan is lost while it is built."
            );
            try_raise_ereport(PG_ELEVEL_ERROR, PG_ERRCODE_FEATURE_NOT_SUPPORTED, &msg, Some(det), Some(&hint))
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
            let tails = crate::guard::opt_slice(tail, nlanes.max(1) as usize);
            if let Some((buf, l)) = lane_lock_tail_rs(&*index, generation, tails)? {
                (*lane, *out) = (l as c_int, buf);
            }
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
            let at = LaneGrow { generation, hdr_blk, lane, cur, hdrsize, limit };
            (*out, *crossed) = lane_grow_rs(&*index, at, LaneFill { call: fill, arg })?;
            Ok(())
        })
    }
}
#[derive(Debug)]
pub struct SiftLaneLinkArgs<'a> {
    pub index: &'a sift_abi::HostRel,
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
    SiftLaneLinkArgs { index, generation, hdr_blk, lane, cur, hdrsize, limit, fill, arg, crossed }: SiftLaneLinkArgs<
        '_,
    >,
) -> i32 {
    unsafe {
        pg_result_out(index.as_ptr(), INVALID_BUFFER, |out| {
            let at = LaneGrow { generation, hdr_blk, lane, cur, hdrsize, limit };
            (*out, *crossed) = lane_link_rs(index, at, LaneFill { call: fill, arg })?;
            Ok(())
        })
    }
}
