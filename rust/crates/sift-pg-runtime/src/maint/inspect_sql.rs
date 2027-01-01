use super::runtime::sift_maint_diag;
use super::{
    RELPERSISTENCE_TEMP, maintenance_reads, now_ts, pg_call, recovery_in_progress, sift_cache_discard_all,
    sift_cache_total_bytes,
};
use crate::crt::host::cache_prog::sift_r3_host_prog_phase_count;
use crate::crt::memtrack::{sift_mem_heap_free_bytes, sift_mem_maint_kb, sift_mem_rss_anon_bytes, sift_mem_trim_os};
use crate::crt::progress::sift_progress_last;
use crate::crt::progress_sql::sift_progress_sum;
use crate::maint::pg;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_host::SiftError;
use sift_maint::sched::observe::CMaintHistoryEntry;
use sift_pg_agg_plan_cold::plan::maint::inspect::{
    CMaintDiag, sift_rs_maint_capacity_blocker, sift_rs_maint_worker_blocker_fmt,
};
use sift_pg_base::pg::RelFields;
use std::ffi::CString;
pub fn host_phase_visit_obs(which: c_int) {
    let _ = maintenance_reads::resource_id(which);
}
/// The memory budget of a worker, and its memory: anonymous, in caches and free in the heap.
pub fn host_rss_sample() -> [u64; 4] {
    [
        (sift_mem_maint_kb() as u64) * 1024,
        sift_mem_rss_anon_bytes(),
        // SAFETY: adds up the caches of this process.
        unsafe { sift_cache_total_bytes() } as u64,
        sift_mem_heap_free_bytes() as u64,
    ]
}
pub fn host_rss_trim(full_trim: bool) -> u64 {
    if full_trim {
        unsafe { sift_cache_discard_all() };
    }
    sift_mem_trim_os();
    sift_mem_rss_anon_bytes()
}
pub fn host_rss_log(before: u64, after: u64, released: u64, budget: u64) {
    pg_call(|| unsafe { pg::damage_or_log(ptr::null(), ptr::null(), 6, 0, before, after, released, budget, 0) });
}
pub fn host_fill_progress(rel: u32, ent: &mut CMaintHistoryEntry) {
    let _ = maintenance_reads::resource_id(5);
    let h = sift_progress_last();
    if h.is_null() {
        return;
    }
    let phase_count = sift_r3_host_prog_phase_count();
    unsafe {
        let hist = &*h;
        let mut prog_written = 0i64;
        for r in hist.rows.iter().take(hist.count.max(0) as usize) {
            if r.rel != rel || (ent.started_at != 0 && r.started < ent.started_at) {
                continue;
            }
            if r.phase == phase_count {
                let s = sift_progress_sum(&*r);
                let is_scan = CStr::from_ptr(r.label.as_ptr()).to_bytes() == b"scan";
                if is_scan {
                    ent.scanned_rows += s.done as i64;
                    ent.copied_rows += r.copied as i64;
                    ent.carried_rows += r.carried as i64;
                    ent.rebuild_reasons |= r.rebuild_reasons;
                    prog_written += if r.refresh_recorded && r.unique_written_bytes > 0 {
                        r.unique_written_bytes as i64
                    } else {
                        s.bytes as i64
                    };
                } else {
                    prog_written += s.bytes as i64;
                }
            }
        }
        if ent.bytes_written == 0 && prog_written > 0 {
            ent.bytes_written = prog_written;
        }
    }
}
pub fn host_rel_am_id(rel: u32) -> u8 {
    let mut am_id = 0u8;
    pg_call(|| {
        let (ok, am) = unsafe { pg::api_am_by_oid(false, rel)? };
        if ok {
            am_id = (am + 1) as u8;
        }
        Ok(())
    });
    am_id
}
pub fn host_now() -> i64 {
    now_ts()
}
/* ---- Helpers for PG text ---- */
pub(super) fn text_datum(text: &CStr) -> Result<usize, SiftError> {
    cstr_datum(text.as_ptr())
}
pub(super) fn cstr_datum(p: *const c_char) -> Result<usize, SiftError> {
    // SAFETY: `p` is a NUL-terminated C string; `cstring_to_text_with_len` allocates in PG context.
    let len = unsafe { sift_pg_base::cstr::cstr_bytes(p).len() } as c_int;
    let txt = unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::cstring_to_text_with_len(p, len)) }?;
    Ok(txt as usize)
}
/* ---- Exported C helpers ---- */
pub fn sift_maint_worker_blocker(diag: &CMaintDiag) -> Option<CString> {
    let mut buf = [0u8; 256];
    let mwp = maintenance_reads::max_worker_processes() as i64 as i32;
    let found = sift_rs_maint_worker_blocker_fmt(diag, recovery_in_progress(), mwp, &mut buf) != 0;
    found.then(|| CStr::from_bytes_until_nul(&buf).map_or_else(|_| CString::default(), CStr::to_owned))
}
pub unsafe extern "C" fn sift_maint_collect_blockers(rel: *mut sift_abi::HostRel, out: *mut usize) -> c_int {
    // SAFETY: C passes an open relation.
    let rel = unsafe { &*rel };
    unsafe {
        let mut n = 0usize;
        pg_call(|| {
            let diag = sift_maint_diag();
            let mut buf = [0u8; 256];
            let mut push = |p: *const c_char| -> Result<(), SiftError> {
                let d = cstr_datum(p)?;
                *out.add(n) = d;
                n += 1;
                Ok(())
            };
            if !diag.async_on {
                push(c"sift.async_maintenance is off".as_ptr())?;
            }
            if recovery_in_progress() {
                push(c"standby".as_ptr())?;
            }
            if rel.persistence() == RELPERSISTENCE_TEMP {
                push(c"temporary table".as_ptr())?;
            }
            let mwp = maintenance_reads::max_worker_processes() as i64 as i32;
            if sift_rs_maint_capacity_blocker(&diag, recovery_in_progress(), mwp, &mut buf) > 0 {
                push(buf.as_ptr().cast())?;
            }
            Ok(())
        });
        n as i32
    }
}
