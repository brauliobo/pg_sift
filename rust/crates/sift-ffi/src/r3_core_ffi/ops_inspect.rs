//! Rust cutover of `src/core/ops.c` and `src/core/inspect.c` (warn rate-limiter, xact file stack, maint logging, inspect expect/trigger checks).

use crate::flip7_core_root::format_ux::sift_fmt_bytes;
use crate::flip7_core_root::format_ux::sift_fmt_count;
use crate::flip7_core_root::format_ux::sift_fmt_duration;
pub(crate) use crate::r3_core_ffi::crt::runtime::sift_r3_host_current_subxid;
pub(crate) use crate::r3_core_ffi::crt::worker_par::{
    sift_r3_host_ops_can_track_file, sift_r3_host_ops_emit_log,
    sift_r3_host_ops_file_in_pending_deletes, sift_r3_host_ops_log_min_duration,
};
use crate::tbc_rest_ffi::shm_manifest_epoch::sift_shm_manifest_invalidate;
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    CRelFileLocator, copy_cstr, cstr_or_empty, set_err, sift_r3_host_now_us, sift_r3_host_rel_name,
    sift_r3_host_rel_oid, sift_r3_host_xact_touch,
};

const WARN_SLOTS: usize = 8;
const SIFT_WARN_KINDS: usize = 2;
const USECS_PER_MINUTE: i64 = 60 * 1_000_000;

#[derive(Clone, Copy, Default)]
struct WarnSeen {
    relid: u32,
    at: i64,
}

#[derive(Clone, Copy)]
struct XactFile {
    loc: CRelFileLocator,
    subid: u32,
}

struct OpsState {
    warn_seen: [[WarnSeen; WARN_SLOTS]; SIFT_WARN_KINDS],
    last_stall_log: i64,
    xact_files: Vec<XactFile>,
}

impl OpsState {
    const fn new() -> Self {
        Self {
            warn_seen: [[WarnSeen { relid: 0, at: 0 }; WARN_SLOTS]; SIFT_WARN_KINDS],
            last_stall_log: 0,
            xact_files: Vec::new(),
        }
    }
}

thread_local! {
    static OPS: RefCell<OpsState> = const { RefCell::new(OpsState::new()) };
}

fn fmt_ux(f: unsafe extern "C" fn(*mut c_char, usize, u64) -> *const c_char, v: u64) -> String {
    let mut buf: [c_char; 64] = [0; 64];
    // SAFETY: `buf` is 64 bytes writable.
    unsafe { cstr_or_empty(f(buf.as_mut_ptr(), buf.len(), v)).to_owned() }
}

fn fmt_dur(us: i64) -> String {
    let mut buf: [c_char; 64] = [0; 64];
    // SAFETY: `buf` is 64 bytes writable.
    unsafe { cstr_or_empty(sift_fmt_duration(buf.as_mut_ptr(), buf.len(), us)).to_owned() }
}

/// Replaces `sift_warn_due` from `src/core/ops.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_warn_due(index: *mut c_void, kind: i32) -> bool {
    let k = kind as usize;
    if k >= SIFT_WARN_KINDS {
        return true;
    }
    // SAFETY: reads OID and timestamp.
    let (oid, now) = unsafe { (sift_r3_host_rel_oid(index), sift_r3_host_now_us()) };
    OPS.with(|cell| {
        let mut s = cell.borrow_mut();
        let row = &mut s.warn_seen[k];
        let mut tmp = [(0u32, 0i64); WARN_SLOTS];
        for (dst, src) in tmp.iter_mut().zip(row.iter()) {
            *dst = (src.relid, src.at);
        }
        let due = crate::guard::warn_due_in_slots(&mut tmp, oid, now, USECS_PER_MINUTE);
        for (dst, &(relid, at)) in row.iter_mut().zip(tmp.iter()) {
            *dst = WarnSeen { relid, at };
        }
        due
    })
}

/// Replaces `sift_log_maint` from `src/core/ops.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_log_maint(
    index: *mut c_void,
    what: *const c_char,
    start: i64,
    docs: i64,
    bytes: i64,
) {
    // SAFETY: reads GUC and timestamp.
    let (min_ms, now) = unsafe { (sift_r3_host_ops_log_min_duration(), sift_r3_host_now_us()) };
    let us = now - start;
    if min_ms < 0 || us / 1000 < i64::from(min_ms) {
        return;
    }
    // SAFETY: reads relation name and `what`.
    let (rname, what_s) = unsafe {
        (
            cstr_or_empty(sift_r3_host_rel_name(index)),
            cstr_or_empty(what),
        )
    };
    let mut extra = String::new();
    if docs >= 0 {
        extra.push_str(", ");
        extra.push_str(&fmt_ux(sift_fmt_count, docs as u64));
        extra.push_str(" documents");
    }
    if bytes >= 0 {
        extra.push_str(", ");
        extra.push_str(&fmt_ux(sift_fmt_bytes, bytes as u64));
    }
    let took = fmt_dur(us);
    let msg = format!("sift: {what_s} index \"{rname}\" in {took}{extra}");
    let mut cbuf: [c_char; 512] = [0; 512];
    copy_cstr(&mut cbuf, &msg);
    // SAFETY: logs message in C host.
    unsafe { sift_r3_host_ops_emit_log(cbuf.as_ptr(), core::ptr::null()) };
}

/// Replaces `sift_log_stall` from `src/core/ops.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_log_stall(index: *mut c_void, start: i64) {
    // SAFETY: reads GUC and timestamp.
    let (min_ms, now) = unsafe { (sift_r3_host_ops_log_min_duration(), sift_r3_host_now_us()) };
    let ms = (now - start) / 1000;
    if min_ms < 0 || ms < i64::from(min_ms) {
        return;
    }
    let ok = OPS.with(|cell| {
        let mut s = cell.borrow_mut();
        if now - s.last_stall_log < USECS_PER_MINUTE {
            return false;
        }
        s.last_stall_log = now;
        true
    });
    if !ok {
        return;
    }
    // SAFETY: reads relation name.
    let rname = unsafe { cstr_or_empty(sift_r3_host_rel_name(index)) };
    let msg =
        format!("sift: an insert waited {ms} ms for room in the directory of index \"{rname}\"");
    let mut cbuf: [c_char; 512] = [0; 512];
    copy_cstr(&mut cbuf, &msg);
    let hint = b"The maintenance worker is behind: it promotes and merges the segments, and a seal waits for it when the directory is nearly full.\0";
    // SAFETY: logs stall message with hint.
    unsafe { sift_r3_host_ops_emit_log(cbuf.as_ptr(), hint.as_ptr().cast::<c_char>()) };
}

/// Replaces `sift_xact_track_file` from `src/core/ops.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xact_track_file(loc: *const CRelFileLocator) {
    // SAFETY: checks transaction/extension state and pending deletes.
    if !unsafe {
        sift_r3_host_ops_can_track_file() && sift_r3_host_ops_file_in_pending_deletes(loc)
    } {
        return;
    }
    // SAFETY: reads `loc` and current subxid.
    let (target, subid) = unsafe { (*loc, sift_r3_host_current_subxid()) };
    let added = OPS.with(|cell| {
        let mut s = cell.borrow_mut();
        for f in s.xact_files.iter().rev() {
            if f.loc == target && f.subid == subid {
                return false;
            }
        }
        s.xact_files.push(XactFile { loc: target, subid });
        true
    });
    if added {
        // SAFETY: marks transaction dirty.
        unsafe { sift_r3_host_xact_touch() };
    }
}

/// Clears tracked files on xact commit or invalidates them on xact abort.
pub(crate) extern "C" fn sift_rs_r3_ops_xact_files_end(is_abort: bool) {
    let files = OPS.with(|cell| core::mem::take(&mut cell.borrow_mut().xact_files));
    if is_abort {
        for f in files {
            // SAFETY: invalidates manifest slot for aborted file.
            unsafe { sift_shm_manifest_invalidate((&raw const f.loc).cast()) };
        }
    }
}

/// Updates or invalidates tracked files on subtransaction commit/abort.
pub(crate) extern "C" fn sift_rs_r3_ops_subxact_files(
    is_abort: bool,
    my_subid: u32,
    parent_subid: u32,
) {
    if !is_abort {
        OPS.with(|cell| {
            let mut s = cell.borrow_mut();
            for f in &mut s.xact_files {
                if f.subid == my_subid {
                    f.subid = parent_subid;
                }
            }
        });
        return;
    }
    let to_inval: Vec<CRelFileLocator> = OPS.with(|cell| {
        let mut s = cell.borrow_mut();
        let mut drop_list = Vec::new();
        s.xact_files.retain(|f| {
            if f.subid == my_subid {
                drop_list.push(f.loc);
                false
            } else {
                true
            }
        });
        drop_list
    });
    for loc in to_inval {
        // SAFETY: invalidates manifest slot for aborted subxact file.
        unsafe { sift_shm_manifest_invalidate((&raw const loc).cast()) };
    }
}

/* ---- inspect.c classification & error formatting helpers ---- */

/// Validates `sift_inspect_expect` classification in Rust.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_inspect_expect_check(
    name: *const c_char,
    am: *const c_char,
    is_index: bool,
    partitioned: bool,
    want: *const c_char,
    use_fn: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: inputs are NUL-terminated or null.
    let (name_s, am_opt, want_opt, use_opt) = unsafe {
        (
            cstr_or_empty(name),
            if am.is_null() {
                None
            } else {
                Some(cstr_or_empty(am))
            },
            if want.is_null() {
                None
            } else {
                Some(cstr_or_empty(want))
            },
            if use_fn.is_null() {
                None
            } else {
                Some(cstr_or_empty(use_fn))
            },
        )
    };
    let is_sift = am_opt.is_some_and(|a| a.starts_with("sift"));
    if is_sift && (want_opt.is_none() || am_opt == want_opt) {
        if partitioned {
            let msg = format!("\"{name_s}\" is a partitioned index, which holds no data");
            // SAFETY: sets wrong object type error (raised with `ERRCODE_WRONG_OBJECT_TYPE` in C).
            return unsafe {
                set_err(
                    err,
                    SiftStatus::ErrInvalidParam,
                    &msg,
                    None,
                    Some("Use the index of one of its partitions."),
                )
            };
        }
        return SiftStatus::Ok;
    }
    if !is_sift {
        let w = want_opt.unwrap_or("sift");
        let msg = format!("\"{name_s}\" is not a {w} index");
        // SAFETY: populates error buffer.
        return unsafe { set_err(err, SiftStatus::ErrInvalidParam, &msg, None, None) };
    }
    let am_s = am_opt.unwrap_or("");
    let kind_w = if is_index { "index" } else { "table" };
    let msg = format!("\"{name_s}\" is a {am_s} {kind_w}");
    let hint = use_opt.map(|u| format!("Use sift.{u}."));
    // SAFETY: populates error buffer.
    unsafe {
        set_err(
            err,
            SiftStatus::ErrInvalidParam,
            &msg,
            None,
            hint.as_deref(),
        )
    }
}
