use super::identity::bind_lock_identity;
use super::prims::*;
use super::*;
use crate::f2::storage::common::{pg_alloc_cur, pg_rs_call, unsupported_err};
use crate::guard::run_ffi;
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::{HostRel, HostSnap};
use sift_f2_manifest::journal::{SIFT_KJ_MAGIC, SiftKeyJrnlHeader};
use sift_f2_wire::key_journal::read::{self, NoKeys, Totals};
use sift_f2_wire::key_journal::{Edit, write};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
pub(super) fn journal_on_impl(index: &HostRel) -> Result<bool, SiftError> {
    let meta = jrnl_index_meta(index, false)?;
    if !meta.track_on {
        return Ok(false);
    }
    let (_, rc) = jrnl_col_rel_get(index, false)?;
    if !rc.known {
        let hdr = read_header(index)?;
        let (lin, att) = match hdr {
            Some(h) => (h.lineage, kj_hdr_key_att(h.flags)),
            None => (0, 0),
        };
        jrnl_cache_key(index, lin, att)?;
        return Ok(lin != 0);
    }
    Ok(rc.lineage != 0)
}
fn journal_for(
    heap: &HostRel,
    index: &HostRel,
    snap: &HostSnap,
    latest: bool,
) -> Result<(c_int, Option<SiftKeyJrnlHeader>, u32, u32), SiftError> {
    let xinfo = jrnl_xid_info(false, false, false)?;
    let sinfo = sift_f2s3_jrnl_snap_info_try(snap, 0)?;
    if !sinfo.is_mvcc
        || xinfo.is_serializable
        || !xid_is_normal(sinfo.xmin)
        || (xinfo.is_par_worker && xinfo.top_xid != 0)
    {
        return Ok((JOURNAL_SNAPSHOT, None, sinfo.xmin, xinfo.next_xid));
    }
    flush_held_impl()?;
    let rmeta = jrnl_pair_meta(heap, index)?;
    if !rmeta.track_on {
        return Ok((SIFT_CONN_NO_JOURNAL, None, sinfo.xmin, xinfo.next_xid));
    }
    let Some(h) = read_header(index)? else {
        return Ok((SIFT_CONN_NO_JOURNAL, None, sinfo.xmin, xinfo.next_xid));
    };
    let horizon = age_horizon_from(xinfo.next_xid);
    if xid_is_normal(h.baseline_xid) && !xid_precedes(h.baseline_xid, horizon) {
        let sinfo2 = sift_f2s3_jrnl_snap_info_try(snap, h.baseline_xid)?;
        let is_cur = xinfo.top_xid != 0 && h.baseline_xid == xinfo.top_xid;
        if if is_cur { !latest } else { sinfo2.baseline_in_snap } {
            return Ok((JOURNAL_TRIMMED, Some(h), sinfo.xmin, xinfo.next_xid));
        }
    }
    let complete = triggers_match(heap, index, &h)? && !(xinfo.top_xid != 0 && rmeta.after_trig_pending);
    Ok((if complete { SIFT_CONN_OK } else { JOURNAL_INCOMPLETE }, Some(h), sinfo.xmin, xinfo.next_xid))
}
fn vouch(
    heap: &HostRel,
    index: &HostRel,
    stamp: &CConnStamp,
    snap: &HostSnap,
) -> Result<Result<(SiftKeyJrnlHeader, u32), c_int>, SiftError> {
    let (why, hdr_opt, snap_xmin, next_xid) = journal_for(heap, index, snap, false)?;
    if why != SIFT_CONN_OK {
        return Ok(Err(why));
    }
    let Some(h) = hdr_opt else {
        return Ok(Err(SIFT_CONN_NO_JOURNAL));
    };
    if h.lineage != stamp.lineage {
        return Ok(Err(JOURNAL_LINEAGE));
    }
    let from = if xid_precedes(snap_xmin, stamp.xmin) { snap_xmin } else { stamp.xmin };
    let horizon = age_horizon_from(next_xid);
    if !xid_is_normal(from) || xid_precedes(from, horizon) {
        return Ok(Err(JOURNAL_AGED));
    }
    if is_trimmed(h.trim, from) {
        return Ok(Err(JOURNAL_TRIMMED));
    }
    Ok(Ok((h, from)))
}
fn check_unaffected(
    heap: &HostRel,
    index: &HostRel,
    stamp: &CConnStamp,
    snap: &HostSnap,
    attrs: Option<u64>,
) -> Result<bool, SiftError> {
    jrnl_visit(if attrs.is_some() { 3 } else { 4 }, 1);
    let Ok((h, from)) = vouch(heap, index, stamp, snap)? else {
        return Ok(false);
    };
    if (h.flags & SIFT_KJ_HDR_EMPTY) != 0 {
        return Ok(true);
    }
    let (cached, pub_token) = JrnlShmView::lookup(index, h.lineage);
    if let Some(cached) = cached
        && !is_trimmed(cached.max_trim, from)
        && (attrs.is_some_and(|mask| (cached.attrs & mask) == 0)
            || !xid_is_normal(cached.max_xid)
            || xid_precedes(cached.max_xid, from))
    {
        return Ok(true);
    }
    let mut j = PgJournal::new(index, &h);
    let mut totals = Totals::default();
    let ok = match attrs {
        Some(mask) => read::unaffected(&mut j, h.lineage, from, mask, &mut totals)?,
        None => read::unchanged(&mut j, h.lineage, from, &mut totals)?,
    };
    if ok
        && totals.exact
        && let Some(token) = pub_token
    {
        token.publish(&totals.cache);
    }
    Ok(ok)
}
pub(super) fn unaffected_impl(
    heap: &HostRel,
    index: &HostRel,
    stamp: &CConnStamp,
    snap: &HostSnap,
    attrs: u64,
) -> Result<bool, SiftError> {
    check_unaffected(heap, index, stamp, snap, Some(attrs))
}
pub(super) fn walk_edits_rust<F: FnMut(&Edit) -> Result<(), SiftError>>(
    heap: &HostRel,
    index: &HostRel,
    stamp: &CConnStamp,
    snap: &HostSnap,
    mut f: F,
) -> Result<c_int, SiftError> {
    let (h, from) = match vouch(heap, index, stamp, snap)? {
        Ok(range) => range,
        Err(why) => return Ok(why),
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
    Ok(if done.is_none() { JOURNAL_TRIMMED } else { SIFT_CONN_OK })
}
/* ---- Direct C-ABI entrypoints ---- */
pub fn sift_f2_journal_flush() {
    unsafe { pg_global::call(|eb| run_ffi(eb, || flush_held_impl())) };
}
pub unsafe extern "C" fn sift_f2_journal_on(index: *mut HostRel) -> bool {
    let index = unsafe { &*index };
    jrnl_call(index, false, || journal_on_impl(index))
}
pub fn sift_f2_journal_take(
    heap: &HostRel,
    index: &HostRel,
    snap: &HostSnap,
    latest: bool,
    stamp: &mut core::mem::MaybeUninit<CConnStamp>,
) -> c_int {
    jrnl_call(index, SIFT_CONN_NO_JOURNAL, || {
        let (why, hdr_opt, snap_xmin, _) = journal_for(heap, index, snap, latest)?;
        if why != SIFT_CONN_OK {
            return Ok(why);
        }
        let Some(h) = hdr_opt else {
            return Ok(SIFT_CONN_NO_JOURNAL);
        };
        if is_trimmed(journal_trim_xid(index, &h)?, snap_xmin) {
            return Ok(JOURNAL_TRIMMED);
        }
        stamp.write(CConnStamp { lineage: h.lineage, xmin: snap_xmin, reserved: 0 });
        Ok(SIFT_CONN_OK)
    })
}
pub unsafe extern "C" fn sift_f2_journal_unaffected(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const CConnStamp,
    snap: *mut HostSnap,
    attrs: u64,
) -> bool {
    let index = unsafe { &*index };
    jrnl_call(index, false, || unsafe { unaffected_impl(&*heap, index, &*stamp, &*snap, attrs) })
}
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_take(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
    stamp: *mut CConnStamp,
) -> c_int {
    unsafe { sift_f2_journal_take(&*heap, &*index, &*snap, false, &mut *stamp.cast()) }
}
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_vouches(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const CConnStamp,
    snap: *mut HostSnap,
) -> c_int {
    let index = unsafe { &*index };
    jrnl_call(index, SIFT_CONN_NO_JOURNAL, || {
        Ok(match unsafe { vouch(&*heap, index, &*stamp, &*snap)? } {
            Err(why) => why,
            Ok((h, from)) if is_trimmed(journal_trim_xid(index, &h)?, from) => JOURNAL_TRIMMED,
            Ok(_) => SIFT_CONN_OK,
        })
    })
}
fn with_flushed_header<T>(
    index: &HostRel,
    f: impl FnOnce(&SiftKeyJrnlHeader, Option<&mut PgJournal<'_>>) -> Result<T, SiftError>,
) -> Result<Option<T>, SiftError> {
    flush_held_impl()?;
    let Some(h) = read_header(index)? else {
        return Ok(None);
    };
    let mut j = PgJournal::new(index, &h);
    let active = ((h.flags & SIFT_KJ_HDR_EMPTY) == 0).then_some(&mut j);
    f(&h, active).map(Some)
}
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_inserted_rows(
    _heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const CConnStamp,
) -> u64 {
    let index = unsafe { &*index };
    jrnl_call(index, 0u64, || {
        Ok(with_flushed_header(index, |h, j| match j {
            Some(j) => read::inserted_rows(j, h.lineage, unsafe { (*stamp).xmin }),
            None => Ok(0),
        })?
        .unwrap_or(0))
    })
}
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_changed(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const CConnStamp,
    snap: *mut HostSnap,
    cap: u32,
    heap_rows: bool,
    out: *mut CConnKeys,
) -> c_int {
    let index = unsafe { &*index };
    unsafe { *out = CConnKeys::default() };
    jrnl_call(index, SIFT_CONN_NO_JOURNAL, || {
        let (h, from) = match unsafe { vouch(&*heap, index, &*stamp, &*snap)? } {
            Ok(range) => range,
            Err(why) => return Ok(why),
        };
        if (h.flags & SIFT_KJ_HDR_EMPTY) != 0 {
            return Ok(SIFT_CONN_OK);
        }
        let mut j = PgJournal::new(index, &h);
        match read::changed_keys(&mut j, h.lineage, from, cap, heap_rows)? {
            Ok(found) => {
                let n = found.len();
                if n > 0 {
                    unsafe {
                        let kp = pg_alloc_cur(n * size_of::<i64>(), false)?.cast::<i64>();
                        sift_pg_base::guard::copy_opt(found.as_ptr(), kp, n);
                        let kept = pg_alloc_cur(n, true)?.cast::<bool>();
                        let added = pg_alloc_cur(n, true)?.cast::<bool>();
                        *out = CConnKeys { keys: kp, kept, added, n: n as u32, cap: n as u32, nkept: 0 };
                    }
                }
                Ok(SIFT_CONN_OK)
            }
            Err(NoKeys::Trimmed) => Ok(JOURNAL_TRIMMED),
            Err(NoKeys::Overflow) => Ok(SIFT_CONN_OVERFLOW),
        }
    })
}
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_unchanged(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const CConnStamp,
    snap: *mut HostSnap,
) -> bool {
    let index = unsafe { &*index };
    jrnl_call(index, false, || unsafe { check_unaffected(&*heap, index, &*stamp, &*snap, None) })
}
pub unsafe extern "C" fn sift_f2s3_jrnl_ops_state(index: *mut HostRel, lineage: *mut u64, records: *mut u64) -> bool {
    let index = unsafe { &*index };
    jrnl_call(index, false, || {
        Ok(with_flushed_header(index, |h, j| {
            let count = match j {
                Some(j) => read::count_records(j, h.lineage)?,
                None => 0,
            };
            unsafe {
                *lineage = h.lineage;
                *records = count;
            }
            Ok(())
        })?
        .is_some())
    })
}
/* ---- Create / enable / trim / check ---- */
fn check_key_and_bind(heap: &HostRel, index: &HostRel, referenced_key: i16) -> Result<i16, SiftError> {
    let meta = jrnl_index_meta(index, false)?;
    if !meta.track_on {
        let name = rel_or_att_name(index, 0)?;
        return Err(unsupported_err(
            format!("index \"{name}\" cannot be connected: it does not track a key column"),
            "Use a table with an integer primary key or a sole non-null integer unique column, or set track_changes.",
        ));
    }
    Ok(bind_lock_identity(heap, index, referenced_key, "journal")?.attnum)
}
pub(crate) fn make_journal_impl(
    heap: &HostRel,
    index: &HostRel,
    drained: bool,
    referenced_key: i16,
) -> Result<u64, SiftError> {
    let key_att = check_key_and_bind(heap, index, referenced_key)?;
    let existing = read_header(index)?;
    let meta = jrnl_index_meta(index, true)?;
    let xinfo = jrnl_xid_info(false, drained, drained)?;
    let lineage = jrnl_strong_rand_u64()?;
    let (trackable, ok, mut witness) = track_state(heap, index, key_att)?;
    if !trackable {
        witness = [0; 2];
    } else if !(ok[0] && ok[1]) {
        let (sw, swap_ok) = jrnl_hear_swap_witness(heap, index)?;
        witness = if swap_ok { sw } else { [0; 2] };
    }
    let mut h = existing.unwrap_or_else(zero_jrnl_header);
    h.magic = SIFT_KJ_MAGIC;
    h.version = if meta.minor >= SIFT_F2_FMT_2_1 { SIFT_KJ_VERSION_V2 } else { SIFT_KJ_VERSION_LEGACY };
    h.nslots = SIFT_KJ_SLOTS as u16;
    h.flags = SIFT_KJ_HDR_EMPTY | kj_hdr_key_flags(key_att);
    h.lineage = lineage;
    h.baseline_xid = if drained { xinfo.top_xid } else { 0 };
    h.trim = if drained { xinfo.latest_xmin } else { xinfo.next_xid };
    h.witness = witness;
    if existing.is_some() {
        write_journal_header(index, &h, h.version == SIFT_KJ_VERSION_V2)?;
    } else {
        sift_f2s3_jrnl_create_pages_try(index, &mut h)?;
    }
    jrnl_forget_key(index)?;
    jrnl_send_inval(index, false)?;
    Ok(h.lineage)
}
pub(crate) fn journal_ready_inner(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    let meta = jrnl_index_meta(index, false)?;
    if !meta.track_on {
        return Ok(false);
    }
    let Some(h) = read_header(index)? else {
        return Ok(false);
    };
    triggers_match(heap, index, &h)
}
pub(crate) fn journal_enable_inner(heap: &HostRel, index: &HostRel, referenced_key: i16) -> Result<(), SiftError> {
    let _ = check_key_and_bind(heap, index, referenced_key)?;
    let meta = jrnl_index_meta(index, false)?;
    if meta.track_on
        && let Some(h) = read_header(index)?
        && triggers_match(heap, index, &h)?
    {
        return Ok(());
    }
    let res = make_journal_impl(heap, index, true, referenced_key);
    let sent = jrnl_send_inval(index, true);
    res?;
    sent
}
pub unsafe extern "C" fn sift_f2_journal_ready(heap: *mut HostRel, index: *mut HostRel) -> bool {
    let index = unsafe { &*index };
    jrnl_call(index, false, || unsafe { journal_ready_inner(&*heap, index) })
}
pub fn sift_f2_journal_enable(heap: &HostRel, index: &HostRel, referenced_key: i16) {
    unsafe {
        pg_rs_call(index.as_ptr(), |eb| run_ffi(eb, || journal_enable_inner(heap, index, referenced_key)));
    }
}
pub fn sift_f2_journal_trim(index: &HostRel) -> bool {
    jrnl_call(index, false, || {
        let xinfo = jrnl_xid_info(false, false, false)?;
        if xinfo.in_recovery {
            return Ok(false);
        }
        let Some(h) = read_header(index)? else {
            return Ok(false);
        };
        if (h.flags & SIFT_KJ_HDR_EMPTY) != 0 {
            return Ok(false);
        }
        let horizon = age_horizon_from(xinfo.next_xid);
        let mut changed = false;
        let mut all_empty = true;
        for s in 0..SIFT_KJ_SLOTS {
            jrnl_visit(9, 1);
            let mut j = PgJournal::new(index, &h);
            let t = write::trim_slot(&mut j, s, h.lineage, horizon)?;
            changed |= t.changed;
            all_empty &= t.empty;
        }
        if all_empty {
            jrnl_visit(10, 1);
            if let Some(_lock) = JournalShareLock::try_acquire(index)? {
                let mut j = PgJournal::new(index, &h);
                if let Some(max_trim) = write::empty_trim(&mut j, h.lineage, h.trim)? {
                    let mut restored = false;
                    sift_f2s3_jrnl_restore_empty_try(index, h.lineage, max_trim, &mut restored)?;
                    changed |= restored;
                }
            }
        }
        if changed {
            jrnl_set_full_mask(index, 0)?;
        }
        Ok(changed)
    })
}
pub extern "C" fn sift_f2_journal_check(index: &HostRel) {
    unsafe {
        pg_rs_call(index.as_ptr(), |eb| {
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
