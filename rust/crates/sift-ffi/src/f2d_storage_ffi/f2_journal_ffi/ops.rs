//! Format 2 key journal public C-ABI operations, make, trim, and check.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::journal::{SIFT_KJ_MAGIC, SiftKeyJrnlHeader};
use sift_f2_wire::key_journal::Edit;
use sift_f2_wire::key_journal::read::{self, NoKeys, Totals};
use sift_f2_wire::key_journal::write;
use sift_host::SiftError;

use crate::f2d_storage_ffi::{err_from_buf, unsupported_err};
use crate::guard::run_ffi;
use crate::r3_f2_pc_ffi::{pg_alloc_cur, pg_rs_call, pg_rs_call_out};

use super::identity::bind_lock_identity;
use super::prims::*;
use super::*;

pub(super) unsafe fn journal_on_impl(index: *mut c_void) -> Result<bool, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut meta = CJrnlRelMeta::default();
    let st =
        unsafe { sift_f2s3_jrnl_rel_meta_try(ptr::null_mut(), index, false, &mut meta, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !meta.track_on {
        return Ok(false);
    }
    let mut has = false;
    let mut rc = CJrnlColRelCache::default();
    let st = unsafe { sift_f2s3_jrnl_col_rel_get_try(index, false, &mut has, &mut rc, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !rc.known {
        let hdr = unsafe { read_header(index)? };
        let (lin, att) = match hdr {
            Some(h) => (h.lineage, kj_hdr_key_att(h.flags)),
            None => (0, 0),
        };
        let st = unsafe { sift_f2s3_jrnl_col_rel_set_try(index, 0, lin, att, 0, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        return Ok(lin != 0);
    }
    Ok(rc.lineage != 0)
}

unsafe fn journal_for(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    latest: bool,
) -> Result<(c_int, Option<SiftKeyJrnlHeader>, u32, u32), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut xinfo = CJrnlXactInfo::default();
    let st = unsafe { sift_f2s3_jrnl_xid_info_try(false, false, false, &mut xinfo, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut sinfo = CJrnlSnapInfo::default();
    let st = unsafe { sift_f2s3_jrnl_snap_info_try(snap, 0, &mut sinfo, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !sinfo.is_mvcc
        || xinfo.is_serializable
        || !xid_is_normal(sinfo.xmin)
        || (xinfo.is_par_worker && xinfo.top_xid != 0)
    {
        return Ok((SIFT_CONN_SNAPSHOT, None, sinfo.xmin, xinfo.next_xid));
    }
    unsafe { flush_held_impl()? };
    let mut rmeta = CJrnlRelMeta::default();
    let st = unsafe { sift_f2s3_jrnl_rel_meta_try(heap, index, false, &mut rmeta, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !rmeta.track_on {
        return Ok((SIFT_CONN_NO_JOURNAL, None, sinfo.xmin, xinfo.next_xid));
    }
    let Some(h) = (unsafe { read_header(index)? }) else {
        return Ok((SIFT_CONN_NO_JOURNAL, None, sinfo.xmin, xinfo.next_xid));
    };
    let horizon = age_horizon_from(xinfo.next_xid);
    if xid_is_normal(h.baseline_xid) && !xid_precedes(h.baseline_xid, horizon) {
        let mut sinfo2 = CJrnlSnapInfo::default();
        let st =
            unsafe { sift_f2s3_jrnl_snap_info_try(snap, h.baseline_xid, &mut sinfo2, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // Check if baseline_xid is current xid vs in MVCC snapshot:
        // Note `snap_info_try` sets `baseline_in_snap = true` when current xid OR in MVCC snapshot.
        // If `latest` is true AND baseline_xid == top_xid, it is visible (`!latest` was false).
        let is_cur = xinfo.top_xid != 0 && h.baseline_xid == xinfo.top_xid;
        if if is_cur {
            !latest
        } else {
            sinfo2.baseline_in_snap
        } {
            return Ok((SIFT_CONN_TRIMMED, Some(h), sinfo.xmin, xinfo.next_xid));
        }
    }
    let complete = unsafe { triggers_match(heap, index, &h)? }
        && !(xinfo.top_xid != 0 && rmeta.after_trig_pending);
    Ok((
        if complete {
            SIFT_CONN_OK
        } else {
            SIFT_CONN_NOT_COMPLETE
        },
        Some(h),
        sinfo.xmin,
        xinfo.next_xid,
    ))
}

unsafe fn vouch(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: &CConnStamp,
    snap: *mut c_void,
) -> Result<(c_int, Option<SiftKeyJrnlHeader>, u32), SiftError> {
    let (why, hdr_opt, snap_xmin, next_xid) = unsafe { journal_for(heap, index, snap, false)? };
    if why != SIFT_CONN_OK {
        return Ok((why, None, 0));
    }
    let Some(h) = hdr_opt else {
        return Ok((SIFT_CONN_NO_JOURNAL, None, 0));
    };
    if h.lineage != stamp.lineage {
        return Ok((SIFT_CONN_LINEAGE, None, 0));
    }
    let from = if xid_precedes(snap_xmin, stamp.xmin) {
        snap_xmin
    } else {
        stamp.xmin
    };
    let horizon = age_horizon_from(next_xid);
    if !xid_is_normal(from) || xid_precedes(from, horizon) {
        return Ok((SIFT_CONN_AGED, None, from));
    }
    if is_trimmed(h.trim, from) {
        return Ok((SIFT_CONN_TRIMMED, None, from));
    }
    Ok((SIFT_CONN_OK, Some(h), from))
}

pub(super) unsafe fn unaffected_impl(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: &CConnStamp,
    snap: *mut c_void,
    attrs: u64,
) -> Result<bool, SiftError> {
    // SAFETY: testing phase counter (`f2_journal_unaffected_visits`).
    unsafe { sift_f2s3_jrnl_visit(3, 1) };
    let (why, hdr_opt, from) = unsafe { vouch(heap, index, stamp, snap)? };
    if why != SIFT_CONN_OK {
        return Ok(false);
    }
    let Some(h) = hdr_opt else {
        return Ok(false);
    };
    if (h.flags & SIFT_KJ_HDR_EMPTY) != 0 {
        return Ok(true);
    }
    let mut cached = JrnlShmCache::default();
    let mut seq0 = 0u64;
    let mut can_publish = false;
    if unsafe {
        sift_f2s3_jrnl_shm_lookup(index, h.lineage, &mut cached, &mut seq0, &mut can_publish)
    } && !is_trimmed(cached.max_trim, from)
        && ((cached.attrs & attrs) == 0
            || !xid_is_normal(cached.max_xid)
            || xid_precedes(cached.max_xid, from))
    {
        return Ok(true);
    }
    let mut j = PgJournal::new(index, &h);
    let mut totals = Totals::default();
    let ok = read::unaffected(&mut j, h.lineage, from, attrs, &mut totals)?;
    if ok && can_publish && totals.exact {
        unsafe { sift_f2s3_jrnl_shm_publish(index, h.lineage, seq0, &totals.cache) };
    }
    Ok(ok)
}

pub(super) unsafe fn walk_edits_rust<F: FnMut(&Edit) -> Result<(), SiftError>>(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: &CConnStamp,
    snap: *mut c_void,
    mut f: F,
) -> Result<c_int, SiftError> {
    let (why, hdr_opt, from) = unsafe { vouch(heap, index, stamp, snap)? };
    if why != SIFT_CONN_OK {
        return Ok(why);
    }
    let Some(h) = hdr_opt else {
        return Ok(SIFT_CONN_OK);
    };
    if (h.flags & SIFT_KJ_HDR_EMPTY) != 0 {
        return Ok(SIFT_CONN_OK);
    }
    let mut j = PgJournal::new(index, &h);
    let mut err_res = Ok(());
    let done = read::walk(&mut j, h.lineage, from, true, &mut Totals::default(), |e| {
        err_res = f(e);
        err_res.is_ok()
    })?;
    err_res?;
    Ok(if done.is_none() {
        SIFT_CONN_TRIMMED
    } else {
        SIFT_CONN_OK
    })
}

/* ---- Direct C-ABI entrypoints ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_flush() {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| run_ffi(eb, || flush_held_impl())) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_on(index: *mut c_void) -> bool {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                *out = journal_on_impl(index)?;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_take(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    latest: bool,
    stamp: *mut CConnStamp,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, SIFT_CONN_NO_JOURNAL, |out, eb| {
            run_ffi(eb, || {
                let (why, hdr_opt, snap_xmin, _) = journal_for(heap, index, snap, latest)?;
                if why != SIFT_CONN_OK {
                    *out = why;
                    return Ok(());
                }
                let Some(h) = hdr_opt else {
                    *out = SIFT_CONN_NO_JOURNAL;
                    return Ok(());
                };
                if is_trimmed(journal_trim_xid(index, &h)?, snap_xmin) {
                    *out = SIFT_CONN_TRIMMED;
                    return Ok(());
                }
                *stamp = CConnStamp {
                    lineage: h.lineage,
                    xmin: snap_xmin,
                    reserved: 0,
                };
                *out = SIFT_CONN_OK;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_unaffected(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const CConnStamp,
    snap: *mut c_void,
    attrs: u64,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                *out = unaffected_impl(heap, index, &*stamp, snap, attrs)?;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_take(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    stamp: *mut CConnStamp,
) -> c_int {
    // SAFETY: forwards to `sift_f2_journal_take` with `latest = false`.
    unsafe { sift_f2_journal_take(heap, index, snap, false, stamp) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_vouches(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const CConnStamp,
    snap: *mut c_void,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, SIFT_CONN_NO_JOURNAL, |out, eb| {
            run_ffi(eb, || {
                let (why, hdr_opt, from) = vouch(heap, index, &*stamp, snap)?;
                if why != SIFT_CONN_OK {
                    *out = why;
                    return Ok(());
                }
                let Some(h) = hdr_opt else {
                    *out = SIFT_CONN_NO_JOURNAL;
                    return Ok(());
                };
                *out = if is_trimmed(journal_trim_xid(index, &h)?, from) {
                    SIFT_CONN_TRIMMED
                } else {
                    SIFT_CONN_OK
                };
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_inserted_rows(
    _heap: *mut c_void,
    index: *mut c_void,
    stamp: *const CConnStamp,
) -> u64 {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, 0u64, |out, eb| {
            run_ffi(eb, || {
                flush_held_impl()?;
                if let Some(h) = read_header(index)?
                    && (h.flags & SIFT_KJ_HDR_EMPTY) == 0
                {
                    let mut j = PgJournal::new(index, &h);
                    *out = read::inserted_rows(&mut j, h.lineage, (*stamp).xmin)?;
                }
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_changed(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const CConnStamp,
    snap: *mut c_void,
    cap: u32,
    heap_rows: bool,
    out: *mut CConnKeys,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        *out = CConnKeys::default();
        pg_rs_call_out(index, SIFT_CONN_NO_JOURNAL, |why_out, eb| {
            run_ffi(eb, || {
                let (why, hdr_opt, from) = vouch(heap, index, &*stamp, snap)?;
                if why != SIFT_CONN_OK {
                    *why_out = why;
                    return Ok(());
                }
                let Some(h) = hdr_opt else {
                    *why_out = SIFT_CONN_OK;
                    return Ok(());
                };
                if (h.flags & SIFT_KJ_HDR_EMPTY) != 0 {
                    *why_out = SIFT_CONN_OK;
                    return Ok(());
                }
                let mut j = PgJournal::new(index, &h);
                match read::changed_keys(&mut j, h.lineage, from, cap, heap_rows)? {
                    Ok(found) => {
                        let n = found.len();
                        if n > 0 {
                            let kp = pg_alloc_cur(n * size_of::<i64>(), false)?.cast::<i64>();
                            ptr::copy_nonoverlapping(found.as_ptr(), kp, n);
                            let kept = pg_alloc_cur(n, true)?.cast::<bool>();
                            let added = pg_alloc_cur(n, true)?.cast::<bool>();
                            *out = CConnKeys {
                                keys: kp,
                                kept,
                                added,
                                n: n as u32,
                                cap: n as u32,
                                nkept: 0,
                            };
                        }
                        *why_out = SIFT_CONN_OK;
                    }
                    Err(NoKeys::Trimmed) => *why_out = SIFT_CONN_TRIMMED,
                    Err(NoKeys::Overflow) => *why_out = SIFT_CONN_OVERFLOW,
                }
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_unchanged(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const CConnStamp,
    snap: *mut c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                sift_f2s3_jrnl_visit(4, 1);
                let (why, hdr_opt, from) = vouch(heap, index, &*stamp, snap)?;
                if why != SIFT_CONN_OK {
                    *out = false;
                    return Ok(());
                }
                let Some(h) = hdr_opt else {
                    *out = false;
                    return Ok(());
                };
                if (h.flags & SIFT_KJ_HDR_EMPTY) != 0 {
                    *out = true;
                    return Ok(());
                }
                let mut cached = JrnlShmCache::default();
                let mut seq0 = 0u64;
                let mut can_publish = false;
                if sift_f2s3_jrnl_shm_lookup(
                    index,
                    h.lineage,
                    &mut cached,
                    &mut seq0,
                    &mut can_publish,
                ) && !is_trimmed(cached.max_trim, from)
                    && (!xid_is_normal(cached.max_xid) || xid_precedes(cached.max_xid, from))
                {
                    *out = true;
                    return Ok(());
                }
                let mut j = PgJournal::new(index, &h);
                let mut totals = Totals::default();
                let ok = read::unchanged(&mut j, h.lineage, from, &mut totals)?;
                if ok && can_publish && totals.exact {
                    sift_f2s3_jrnl_shm_publish(index, h.lineage, seq0, &totals.cache);
                }
                *out = ok;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_state(
    index: *mut c_void,
    lineage: *mut u64,
    records: *mut u64,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                flush_held_impl()?;
                let Some(h) = read_header(index)? else {
                    *out = false;
                    return Ok(());
                };
                *lineage = h.lineage;
                *records = 0;
                if (h.flags & SIFT_KJ_HDR_EMPTY) == 0 {
                    let mut j = PgJournal::new(index, &h);
                    *records = read::count_records(&mut j, h.lineage)?;
                }
                *out = true;
                Ok(())
            })
        })
    }
}

/* ---- Create / enable / trim / check ---- */

unsafe fn check_key_and_bind(
    heap: *mut c_void,
    index: *mut c_void,
    referenced_key: i16,
) -> Result<i16, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut meta = CJrnlRelMeta::default();
    let st =
        unsafe { sift_f2s3_jrnl_rel_meta_try(ptr::null_mut(), index, false, &mut meta, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !meta.track_on {
        let name = unsafe { rel_or_att_name(index, 0)? };
        return Err(unsupported_err(
            format!("index \"{name}\" cannot be connected: it does not track a key column"),
            "Use a table with an integer primary key or a sole non-null integer unique column, or set track_changes.",
        ));
    }
    Ok(unsafe { bind_lock_identity(heap, index, referenced_key, "journal")? }.attnum)
}

pub(crate) unsafe fn make_journal_impl(
    heap: *mut c_void,
    index: *mut c_void,
    drained: bool,
    referenced_key: i16,
) -> Result<u64, SiftError> {
    let key_att = unsafe { check_key_and_bind(heap, index, referenced_key)? };
    let existing = unsafe { read_header(index)? };
    let mut eb = SiftErrBuf::zeroed();
    let mut meta = CJrnlRelMeta::default();
    let st =
        unsafe { sift_f2s3_jrnl_rel_meta_try(ptr::null_mut(), index, true, &mut meta, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut xinfo = CJrnlXactInfo::default();
    let st = unsafe { sift_f2s3_jrnl_xid_info_try(false, drained, drained, &mut xinfo, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut lineage = 0u64;
    let st = unsafe { sift_f2s3_jrnl_strong_rand_u64_try(&mut lineage, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let (trackable, ok, mut witness) = unsafe { track_state(heap, index, key_att)? };
    if !trackable {
        witness = [0; 2];
    } else if !(ok[0] && ok[1]) {
        let mut swap_ok = false;
        let st = unsafe {
            sift_f2s3_jrnl_hear_check_try(
                heap,
                index,
                ptr::null_mut(),
                ptr::null_mut(),
                witness.as_mut_ptr(),
                &mut swap_ok,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if !swap_ok {
            witness = [0; 2];
        }
    }
    let mut h = existing.unwrap_or(SiftKeyJrnlHeader {
        magic: 0,
        version: 0,
        nslots: 0,
        crc32c: 0,
        flags: 0,
        trim: 0,
        witness: [0; 2],
        baseline_xid: 0,
        lineage: 0,
        slot_blk: [0; SIFT_KJ_SLOTS],
    });
    h.magic = SIFT_KJ_MAGIC;
    h.version = if meta.minor >= SIFT_F2_FMT_2_1 {
        SIFT_KJ_VERSION_V2
    } else {
        SIFT_KJ_VERSION_LEGACY
    };
    h.nslots = SIFT_KJ_SLOTS as u16;
    h.flags = SIFT_KJ_HDR_EMPTY | kj_hdr_key_flags(key_att);
    h.lineage = lineage;
    h.baseline_xid = if drained { xinfo.top_xid } else { 0 };
    h.trim = if drained {
        xinfo.latest_xmin
    } else {
        xinfo.next_xid
    };
    h.witness = witness;

    if existing.is_some() {
        let st = unsafe {
            sift_f2s3_jrnl_write_hdr_try(index, &h, h.version == SIFT_KJ_VERSION_V2, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    } else {
        let st = unsafe { sift_f2s3_jrnl_create_pages_try(index, &mut h, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    let st = unsafe { sift_f2s3_jrnl_col_rel_set_try(index, 1, 0, 0, 0, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let st = unsafe { sift_f2s3_jrnl_send_inval_try(index, false, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(h.lineage)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_make(
    heap: *mut c_void,
    index: *mut c_void,
    drained: bool,
    referenced_key: i16,
) -> u64 {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, 0u64, |out, eb| {
            run_ffi(eb, || {
                *out = make_journal_impl(heap, index, drained, referenced_key)?;
                Ok(())
            })
        })
    }
}

pub(crate) unsafe fn journal_ready_inner(
    heap: *mut c_void,
    index: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let mut ceb = SiftErrBuf::zeroed();
        let mut meta = CJrnlRelMeta::default();
        let st = sift_f2s3_jrnl_rel_meta_try(ptr::null_mut(), index, false, &mut meta, &mut ceb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &ceb));
        }
        if !meta.track_on {
            return Ok(false);
        }
        let Some(h) = read_header(index)? else {
            return Ok(false);
        };
        triggers_match(heap, index, &h)
    }
}

pub(crate) unsafe fn journal_enable_inner(
    heap: *mut c_void,
    index: *mut c_void,
    referenced_key: i16,
) -> Result<(), SiftError> {
    unsafe {
        let _ = check_key_and_bind(heap, index, referenced_key)?;
        let mut ceb = SiftErrBuf::zeroed();
        let mut meta = CJrnlRelMeta::default();
        let st = sift_f2s3_jrnl_rel_meta_try(ptr::null_mut(), index, false, &mut meta, &mut ceb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &ceb));
        }
        if meta.track_on {
            if let Some(h) = read_header(index)?
                && triggers_match(heap, index, &h)?
            {
                return Ok(());
            }
        }
        let res = make_journal_impl(heap, index, true, referenced_key);
        let _ = sift_f2s3_jrnl_send_inval_try(index, true, &mut ceb);
        res.map(|_| ())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_ready(heap: *mut c_void, index: *mut c_void) -> bool {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                *out = journal_ready_inner(heap, index)?;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_enable(
    heap: *mut c_void,
    index: *mut c_void,
    referenced_key: i16,
) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || journal_enable_inner(heap, index, referenced_key))
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_raise_trim(index: *mut c_void, trim: u32) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| sift_f2s3_jrnl_raise_trim_try(index, trim, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_trim(index: *mut c_void) -> bool {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::zeroed();
                let mut xinfo = CJrnlXactInfo::default();
                let st = sift_f2s3_jrnl_xid_info_try(false, false, false, &mut xinfo, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                if xinfo.in_recovery {
                    *out = false;
                    return Ok(());
                }
                let Some(h) = read_header(index)? else {
                    *out = false;
                    return Ok(());
                };
                if (h.flags & SIFT_KJ_HDR_EMPTY) != 0 {
                    *out = false;
                    return Ok(());
                }
                let horizon = age_horizon_from(xinfo.next_xid);
                let mut changed = false;
                let mut all_empty = true;
                for s in 0..SIFT_KJ_SLOTS {
                    sift_f2s3_jrnl_visit(9, 1);
                    let mut j = PgJournal::new(index, &h);
                    let t = write::trim_slot(&mut j, s, h.lineage, horizon)?;
                    changed |= t.changed;
                    all_empty &= t.empty;
                }
                if all_empty {
                    sift_f2s3_jrnl_visit(10, 1);
                    let mut got = false;
                    let st = sift_f2s3_jrnl_lock_rel_try(index, false, &mut got, &mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    if got {
                        let rres = (|| -> Result<bool, SiftError> {
                            let mut j = PgJournal::new(index, &h);
                            if let Some(max_trim) = write::empty_trim(&mut j, h.lineage, h.trim)? {
                                let mut restored = false;
                                let st = sift_f2s3_jrnl_restore_empty_try(
                                    index,
                                    h.lineage,
                                    max_trim,
                                    &mut restored,
                                    &mut ceb,
                                );
                                if st != SiftStatus::Ok {
                                    return Err(err_from_buf(st, &ceb));
                                }
                                return Ok(restored);
                            }
                            Ok(false)
                        })();
                        let _ = sift_f2s3_jrnl_lock_rel_try(index, true, &mut got, &mut ceb);
                        changed |= rres?;
                    }
                }
                if changed {
                    let st = sift_f2s3_jrnl_col_rel_set_try(index, 3, 0, 0, 0, &mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                }
                *out = changed;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_check(index: *mut c_void) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                if let Some(h) = read_header(index)? {
                    let mut j = PgJournal::new(index, &h);
                    let _ = read::count_records(&mut j, h.lineage)?;
                }
                Ok(())
            })
        });
    }
}
