//! Live C-ABI cutover for `src/core/sql/status.c` (deleted).
//!
//! Orchestrates `sift.status(rel)`, `sift_internal.status_health(rel)`,
//! `sift.derived_lag(rel)`, `sift.table_options_unapplied(rel)`, and
//! `sift.l0_backlog_due(rel)`, including candidate filtering, format-note
//! generation, common footprint row assembly, and subtransaction-isolated
//! per-relation inspection.

pub(crate) use crate::crt::host::sql_host::{
    sift_sql_host_check_interrupts, sift_sql_host_derived_base_oid, sift_sql_host_derived_status,
    sift_sql_host_free_c_buf, sift_sql_host_inspect_status, sift_sql_host_l0_backlog_due_rel,
    sift_sql_host_may_inspect, sift_sql_host_percent_datum, sift_sql_host_ratio_datum,
    sift_sql_host_rel_nblocks, sift_sql_host_relation_close_share, sift_sql_host_scratch_create,
    sift_sql_host_scratch_delete, sift_sql_host_scratch_reset, sift_sql_host_status_active_indexes,
    sift_sql_host_status_collect_candidates, sift_sql_host_status_emit_row,
    sift_sql_host_status_guarded, sift_sql_host_status_peek_and_ops,
    sift_sql_host_table_options_unapplied_rel, sift_sql_host_text_datum,
    sift_sql_host_try_open_listed,
};
use crate::try_status;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::BLCKSZ;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::abi::consts::{SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED};
use crate::csys::sql_api::{
    CApiRel, CApiSpace, SIFT_API_BM25, SIFT_API_COL, SIFT_API_TABLE, SIFT_FMT_BAD, SIFT_FMT_EMPTY,
    SIFT_FMT_OTHER, api_am_is_derived, sift_api_am_name, sift_rs_api_space,
};

use crate::abi::consts::SIFT_FORMAT_MINOR;

const ST_RELATION: usize = 0;
const ST_TABLE_NAME: usize = 1;
const ST_AM: usize = 2;
const ST_FORMAT_MAJOR: usize = 3;
const ST_FORMAT_MINOR: usize = 4;
const ST_FORMAT_NOTE: usize = 5;
const ST_STATE: usize = 6;
const ST_QUARANTINED: usize = 7;
const ST_QUARANTINE_REASON: usize = 8;
const ST_LIVE_ROWS: usize = 9;
const ST_DEAD_ROWS: usize = 10;
const ST_DIRTY_ROWS: usize = 11;
const ST_DEAD_PCT: usize = 12;
const ST_SIZE_BYTES: usize = 13;
const ST_HEAP_BYTES: usize = 14;
const ST_B_PER_ROW: usize = 15;
const ST_COMPRESSION_RATIO: usize = 16;
const ST_FREE_BYTES: usize = 22;
const ST_REUSABLE_BYTES: usize = 23;
const ST_VBLOCKS_LEFT: usize = 34;
const ST_MAINT_RUNNING: usize = 35;
use sift_abi::engine::MAINT_FAILURES_COLUMN as ST_MAINT_FAILURES;
const ST_LAST_SHRINK_AT: usize = 39;
const ST_SHRINK_BLOCKED_BY: usize = 40;
pub use crate::abi::consts_shared::ST_NCOLS;

/// Exact C-ABI mirror of `StatusRow` in `src/core/sql/inspect_ops.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CStatusResult {
    pub v: [usize; ST_NCOLS],
    pub nulls: [bool; ST_NCOLS],
    pub derived_lag: *const c_char,
    pub check_derived_lag: bool,
}

impl CStatusResult {
    fn reset(&mut self) {
        self.v = [0usize; ST_NCOLS];
        self.nulls = [true; ST_NCOLS];
        self.derived_lag = ptr::null();
    }

    #[inline]
    fn put(&mut self, col: usize, d: usize) {
        self.v[col] = d;
        self.nulls[col] = false;
    }
}

/// Candidate relation collected from `pg_class` / syscache.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CStatusCandidate {
    pub relid: u32,
    pub heap: u32,
    pub am: u32,
    pub valid: bool,
    pub building: bool,
}

fn put_text_checked(
    row: &mut CStatusResult,
    col: usize,
    s: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut d = 0usize;
    // SAFETY: converts C string to PG `text` Datum inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_sql_host_text_datum(s, &mut d, err) };
    if st == SiftStatus::Ok {
        row.put(col, d);
    }
    st
}

fn row_begin(row: &mut CStatusResult, c: &CStatusCandidate, err: *mut SiftErrBuf) -> SiftStatus {
    row.reset();
    row.put(ST_RELATION, c.relid as usize);
    row.put(ST_TABLE_NAME, c.heap as usize);
    put_text_checked(row, ST_AM, sift_api_am_name(c.am), err)
}

fn fill_heap_bytes(
    row: &mut CStatusResult,
    c: &CStatusCandidate,
    size: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if c.heap == c.relid {
        return SiftStatus::Ok;
    }
    let mut heap: *mut HostRel = ptr::null_mut();
    let mut busy = false;
    // SAFETY: attempts conditional open of heap relation inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_sql_host_try_open_listed(c.heap, &mut heap, &mut busy, err) };
    if st != SiftStatus::Ok || heap.is_null() {
        return st;
    }
    let mut nblks = 0i64;
    // SAFETY: reads `RelationGetNumberOfBlocks`.
    let mut st = unsafe { sift_sql_host_rel_nblocks(heap, &mut nblks, err) };
    // SAFETY: always closes heap relation.
    unsafe { sift_sql_host_relation_close_share(heap) };
    if st != SiftStatus::Ok {
        return st;
    }
    let heap_bytes = nblks * (BLCKSZ as i64);
    row.put(ST_HEAP_BYTES, heap_bytes as usize);
    if size > 0 {
        let mut d = 0usize;
        // SAFETY: computes PG numeric ratio Datum inside `SIFT_HOST_TRY`.
        st = unsafe {
            sift_sql_host_ratio_datum(heap_bytes.max(0) as u64, size as u64, &mut d, err)
        };
        if st == SiftStatus::Ok {
            row.put(ST_COMPRESSION_RATIO, d);
        }
    }
    st
}

fn fill_common(
    row: &mut CStatusResult,
    c: &CStatusCandidate,
    r: &CApiRel,
    sp: &CApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let size = sp.relation_blocks * (BLCKSZ as i64);
    let live = sp.rows - sp.dead_rows;

    row.put(ST_LIVE_ROWS, live as usize);
    row.put(ST_DEAD_ROWS, sp.dead_rows as usize);
    if sp.has_buffered {
        row.put(ST_DIRTY_ROWS, sp.buffered_rows as usize);
    }
    if sp.rows > 0 {
        let mut d = 0usize;
        // SAFETY: computes PG numeric percent Datum inside `SIFT_HOST_TRY`.
        try_status!(unsafe {
            sift_sql_host_percent_datum(sp.dead_rows.max(0) as u64, sp.rows as u64, &mut d, err)
        });
        row.put(ST_DEAD_PCT, d);
    }
    row.put(ST_SIZE_BYTES, size as usize);
    try_status!(fill_heap_bytes(row, c, size, err));
    if live > 0 {
        let mut d = 0usize;
        // SAFETY: computes PG numeric ratio Datum inside `SIFT_HOST_TRY`.
        try_status!(unsafe {
            sift_sql_host_ratio_datum(size.max(0) as u64, live as u64, &mut d, err)
        });
        row.put(ST_B_PER_ROW, d);
    }
    row.put(ST_FREE_BYTES, (sp.free_blocks * (BLCKSZ as i64)) as usize);
    row.put(
        ST_REUSABLE_BYTES,
        (sp.reusable_blocks * (BLCKSZ as i64)) as usize,
    );
    if r.am == SIFT_API_TABLE {
        row.put(ST_VBLOCKS_LEFT, sp.vblocks_left as usize);
    }
    if sp.busy_known {
        row.put(ST_MAINT_RUNNING, sp.busy as usize);
    }
    if sp.last_shrink != 0 {
        row.put(ST_LAST_SHRINK_AT, sp.last_shrink as usize);
    }
    if !sp.shrink_blocked_by.is_null() {
        try_status!(put_text_checked(
            row,
            ST_SHRINK_BLOCKED_BY,
            sp.shrink_blocked_by,
            err
        ));
    }
    SiftStatus::Ok
}

fn put_format(
    row: &mut CStatusResult,
    r: &CApiRel,
    size: i64,
    inspect_note: *const c_char,
    is_scope_journal: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !r.inspect.is_null() || r.peek.status == SIFT_FMT_OTHER {
        row.put(ST_FORMAT_MAJOR, (r.peek.major as i16) as u16 as usize);
        row.put(ST_FORMAT_MINOR, (r.peek.minor as i16) as u16 as usize);
    }
    if !row.nulls[ST_FORMAT_NOTE] {
        return SiftStatus::Ok;
    }
    let formatted: String;
    let note_ptr: *const c_char = if r.peek.status == SIFT_FMT_OTHER {
        formatted = format!(
            "Format {}.{}, written by a newer release\0",
            r.peek.major, r.peek.minor
        );
        formatted.as_ptr() as *const c_char
    } else if r.peek.status == SIFT_FMT_BAD {
        c"block 0 is not a metapage of pg_sift".as_ptr()
    } else if size == 0 || r.inspect.is_null() {
        c"empty".as_ptr()
    } else if !inspect_note.is_null() {
        if r.am == SIFT_API_COL && r.peek.major == SIFT_FORMAT_MAJOR && is_scope_journal {
            formatted = format!(
                "Format {}.{} (stays in Format 1)\0",
                r.peek.major, r.peek.minor
            );
            formatted.as_ptr() as *const c_char
        } else {
            inspect_note
        }
    } else if r.am == SIFT_API_BM25
        && r.peek.major == SIFT_FORMAT_MAJOR
        && r.peek.minor >= SIFT_FORMAT_MINOR
    {
        formatted = format!("Format {}.{} (current)\0", r.peek.major, r.peek.minor);
        formatted.as_ptr() as *const c_char
    } else {
        formatted = format!("Format {}.{}\0", r.peek.major, r.peek.minor);
        formatted.as_ptr() as *const c_char
    };
    put_text_checked(row, ST_FORMAT_NOTE, note_ptr, err)
}

#[inline]
fn state_of(busy: bool, failures: i64) -> *const c_char {
    if failures > 0 {
        c"failing".as_ptr()
    } else if busy {
        c"maintaining".as_ptr()
    } else {
        c"ready".as_ptr()
    }
}

/// Core FFI entry called inside the per-relation subtransaction (`status_one_cb`).
///
/// # Safety
/// `cand`, `row`, `out_emit`, and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_status_one(
    cand: *const CStatusCandidate,
    row: *mut CStatusResult,
    out_emit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    let c = unsafe { &*cand };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let row = unsafe { &mut *row };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *out_emit = false };

    let mut may = false;
    // SAFETY: checks ACL visibility of `c.heap`.
    let st = unsafe { sift_sql_host_may_inspect(c.heap, &mut may, err) };
    if st != SiftStatus::Ok || !may {
        return st;
    }
    try_status!(row_begin(row, c, err));
    if !c.valid {
        let state = if c.building {
            c"building".as_ptr()
        } else {
            c"invalid".as_ptr()
        };
        let st = put_text_checked(row, ST_STATE, state, err);
        if st == SiftStatus::Ok {
            // SAFETY: caller provided writable `out_emit`.
            unsafe { *out_emit = true };
        }
        return st;
    }

    let derived = api_am_is_derived(c.am);
    let mut heap: *mut HostRel = ptr::null_mut();
    let mut base: *mut HostRel = ptr::null_mut();
    let mut busy = false;

    if derived {
        // SAFETY: conditionally opens heap relation.
        try_status!(unsafe { sift_sql_host_try_open_listed(c.heap, &mut heap, &mut busy, err) });
        if heap.is_null() {
            if busy {
                try_status!(put_text_checked(row, ST_STATE, c"locked".as_ptr(), err));
                // SAFETY: caller provided writable `out_emit`.
                unsafe { *out_emit = true };
            }
            return SiftStatus::Ok;
        }
        let mut base_oid = 0u32;
        // SAFETY: resolves derived base OID inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_sql_host_derived_base_oid(heap, c.relid, &mut base_oid, err) };
        if st != SiftStatus::Ok {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_sql_host_relation_close_share(heap) };
            return st;
        }
        if base_oid == c.heap {
            base = heap;
        } else if base_oid != 0 {
            // SAFETY: conditionally opens derived base relation.
            let st = unsafe { sift_sql_host_try_open_listed(base_oid, &mut base, &mut busy, err) };
            if st != SiftStatus::Ok {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_sql_host_relation_close_share(heap) };
                return st;
            }
            if base.is_null() && busy {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_sql_host_relation_close_share(heap) };
                let st = put_text_checked(row, ST_STATE, c"locked".as_ptr(), err);
                if st == SiftStatus::Ok {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *out_emit = true };
                }
                return st;
            }
        }
    }

    let mut r = CApiRel {
        am: c.am,
        ..CApiRel::default()
    };
    let mut rel_busy = false;
    // SAFETY: conditionally opens target relation.
    let st = unsafe { sift_sql_host_try_open_listed(c.relid, &mut r.rel, &mut rel_busy, err) };
    if st != SiftStatus::Ok {
        close_derived_rels(base, heap);
        return st;
    }
    if r.rel.is_null() {
        close_derived_rels(base, heap);
        if rel_busy {
            let st = put_text_checked(row, ST_STATE, c"locked".as_ptr(), err);
            if st == SiftStatus::Ok {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out_emit = true };
            }
            return st;
        }
        return SiftStatus::Ok;
    }

    let mut compat = false;
    let mut index_quar = false;
    let mut quar_reason: *const c_char = ptr::null();
    let mut inspect_note: *const c_char = ptr::null();
    let mut is_scope_journal = false;
    // SAFETY: peeks format, resolves inspect ops, quarantine status, and scope journal flag.
    let mut st = unsafe {
        sift_sql_host_status_peek_and_ops(
            &mut r,
            &mut compat,
            &mut index_quar,
            &mut quar_reason,
            &mut inspect_note,
            &mut is_scope_journal,
            err,
        )
    };
    let mut nblks = 0i64;
    if st == SiftStatus::Ok {
        // SAFETY: reads block count.
        st = unsafe { sift_sql_host_rel_nblocks(r.rel, &mut nblks, err) };
    }
    if st != SiftStatus::Ok {
        // SAFETY: closes all opened relations before returning error.
        unsafe { sift_sql_host_relation_close_share(r.rel) };
        close_derived_rels(base, heap);
        return st;
    }

    let size = nblks * (BLCKSZ as i64);
    let quarantined = (r.peek.status != SIFT_FMT_BAD
        && (r.peek.flags & SIFT_META_QUARANTINED) != 0)
        || index_quar;
    row.put(ST_QUARANTINED, quarantined as usize);
    if quarantined && !quar_reason.is_null() {
        st = put_text_checked(row, ST_QUARANTINE_REASON, quar_reason, err);
    }

    if st == SiftStatus::Ok {
        if r.peek.status == SIFT_FMT_OTHER
            || r.peek.status == SIFT_FMT_BAD
            || quarantined
            || !compat
        {
            let state = if quarantined {
                c"quarantined".as_ptr()
            } else {
                c"invalid".as_ptr()
            };
            st = put_text_checked(row, ST_STATE, state, err);
            if st == SiftStatus::Ok {
                row.put(ST_SIZE_BYTES, size as usize);
            }
        } else if derived {
            row.put(ST_SIZE_BYTES, size as usize);
            st = fill_heap_bytes(row, c, size, err);
            if st == SiftStatus::Ok {
                if r.peek.status == SIFT_FMT_EMPTY {
                    st = put_text_checked(row, ST_STATE, c"building".as_ptr(), err);
                } else {
                    // SAFETY: invokes `sift_derived_status` inside `SIFT_HOST_TRY`.
                    st =
                        unsafe { sift_sql_host_derived_status(row, heap, base.cast(), r.rel, err) };
                }
            }
        } else {
            let mut sp = CApiSpace::default();
            // SAFETY: computes `SiftApiSpace`.
            st = unsafe { sift_rs_api_space(&r, &mut sp, err) };
            if st == SiftStatus::Ok {
                st = fill_common(row, c, &r, &sp, err);
            }
            if st == SiftStatus::Ok && !r.inspect.is_null() {
                // SAFETY: calls `r.inspect->status` inside `SIFT_HOST_TRY`.
                st = unsafe { sift_sql_host_inspect_status(row, &r, &sp, err) };
            }
            if st == SiftStatus::Ok {
                let failures = if row.nulls[ST_MAINT_FAILURES] {
                    0i64
                } else {
                    (row.v[ST_MAINT_FAILURES] as i32) as i64
                };
                st = put_text_checked(row, ST_STATE, state_of(sp.busy, failures), err);
            }
        }
    }

    if st == SiftStatus::Ok {
        st = put_format(row, &r, size, inspect_note, is_scope_journal, err);
    }

    // SAFETY: always closes all opened relations.
    unsafe { sift_sql_host_relation_close_share(r.rel) };
    close_derived_rels(base, heap);

    if st == SiftStatus::Ok {
        // SAFETY: caller provided writable `out_emit`.
        unsafe { *out_emit = true };
    }
    st
}

#[inline]
fn close_derived_rels(base: *mut HostRel, heap: *mut HostRel) {
    if !base.is_null() && base != heap {
        // SAFETY: `base` was opened with `AccessShareLock`.
        unsafe { sift_sql_host_relation_close_share(base) };
    }
    if !heap.is_null() {
        // SAFETY: `heap` was opened with `AccessShareLock`.
        unsafe { sift_sql_host_relation_close_share(heap) };
    }
}

/// Formats an unreadable-relation fallback row when `status_one` failed in its subxact.
///
/// # Safety
/// `row`, `cand`, `msg`, and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_status_row_unreadable(
    row: *mut CStatusResult,
    cand: *const CStatusCandidate,
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    let row = unsafe { &mut *row };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let c = unsafe { &*cand };
    try_status!(row_begin(row, c, err));
    try_status!(put_text_checked(row, ST_STATE, c"invalid".as_ptr(), err));
    // SAFETY: `msg` is a valid C string (or null).
    let text = if msg.is_null() {
        "unreadable: \0".to_owned()
    } else {
        // SAFETY: caller guarantees a valid NUL-terminated C string pointer.
        let s = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
        format!("unreadable: {s}\0")
    };
    put_text_checked(row, ST_FORMAT_NOTE, text.as_ptr() as *const c_char, err)
}

/// Core driver for `sift.status(rel)` and `sift_internal.status_health(rel)`.
///
/// # Safety
/// `rsi` and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_status_run(
    has_relid: bool,
    relid: u32,
    with_health: bool,
    rsi: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cands_ptr: *mut CStatusCandidate = ptr::null_mut();
    let mut ncands = 0usize;
    // SAFETY: collects candidate relations from `pg_class` / syscache inside `SIFT_HOST_TRY`.
    try_status!(unsafe {
        sift_sql_host_status_collect_candidates(has_relid, relid, &mut cands_ptr, &mut ncands, err)
    });
    let mut cands: Vec<CStatusCandidate> = if ncands > 0 && !cands_ptr.is_null() {
        // SAFETY: host allocated `ncands` initialized `CStatusCandidate` entries.
        let s = unsafe { core::slice::from_raw_parts(cands_ptr, ncands) }.to_vec();
        // SAFETY: frees temporary C buffer.
        unsafe { sift_sql_host_free_c_buf(cands_ptr as *mut c_void) };
        s
    } else {
        Vec::new()
    };

    let mut scratch: *mut c_void = ptr::null_mut();
    // SAFETY: creates scratch MemoryContext inside `SIFT_HOST_TRY`.
    try_status!(unsafe {
        sift_sql_host_scratch_create(c"sift status".as_ptr(), &mut scratch, err)
    });

    let mut active_builds: Option<Vec<u32>> = None;
    let mut ret_st = SiftStatus::Ok;

    for c in &mut cands {
        // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_sql_host_check_interrupts(err) };
        if st != SiftStatus::Ok {
            ret_st = st;
            break;
        }
        if !c.valid {
            if active_builds.is_none() {
                let mut oids_ptr: *mut u32 = ptr::null_mut();
                let mut noids = 0usize;
                // SAFETY: scans backend progress/locks for active index builds inside `SIFT_HOST_TRY`.
                let st =
                    unsafe { sift_sql_host_status_active_indexes(&mut oids_ptr, &mut noids, err) };
                if st != SiftStatus::Ok {
                    ret_st = st;
                    break;
                }
                let vec = if noids > 0 && !oids_ptr.is_null() {
                    // SAFETY: host allocated `noids` OIDs.
                    let v = unsafe { core::slice::from_raw_parts(oids_ptr, noids) }.to_vec();
                    // SAFETY: frees temporary C buffer.
                    unsafe { sift_sql_host_free_c_buf(oids_ptr as *mut c_void) };
                    v
                } else {
                    Vec::new()
                };
                active_builds = Some(vec);
            }
            if let Some(ref builds) = active_builds {
                c.building = builds.contains(&c.relid);
            }
        }
        let mut row = CStatusResult {
            v: [0usize; ST_NCOLS],
            nulls: [true; ST_NCOLS],
            derived_lag: ptr::null(),
            check_derived_lag: with_health,
        };
        let mut emit = false;
        // SAFETY: runs `sift_rs_status_one` inside a subtransaction with `scratch`.
        let st = unsafe { sift_sql_host_status_guarded(c, &mut row, scratch, &mut emit, err) };
        if st != SiftStatus::Ok {
            ret_st = st;
            break;
        }
        if emit {
            // SAFETY: emits row into SRF tuplestore inside `SIFT_HOST_TRY`.
            let st = unsafe { sift_sql_host_status_emit_row(rsi, &row, with_health, err) };
            if st != SiftStatus::Ok {
                ret_st = st;
                break;
            }
        }
        // SAFETY: resets per-row scratch MemoryContext.
        unsafe { sift_sql_host_scratch_reset(scratch) };
    }

    // SAFETY: deletes scratch MemoryContext before returning.
    unsafe { sift_sql_host_scratch_delete(scratch) };
    ret_st
}

/// Core FFI entry for `sift.derived_lag(rel)`.
///
/// # Safety
/// `out_datum`, `out_isnull`, and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_derived_lag(
    relid: u32,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable out pointers.
    unsafe {
        *out_datum = 0;
        *out_isnull = true;
    }
    let mut cands_ptr: *mut CStatusCandidate = ptr::null_mut();
    let mut ncands = 0usize;
    // SAFETY: resolves single candidate via syscache.
    let st = unsafe {
        sift_sql_host_status_collect_candidates(true, relid, &mut cands_ptr, &mut ncands, err)
    };
    if st != SiftStatus::Ok || ncands == 0 || cands_ptr.is_null() {
        return st;
    }
    // SAFETY: `ncands >= 1` and `cands_ptr` is valid.
    let cand = unsafe { *cands_ptr };
    // SAFETY: frees temporary C buffer.
    unsafe { sift_sql_host_free_c_buf(cands_ptr as *mut c_void) };
    if !api_am_is_derived(cand.am) {
        return SiftStatus::Ok;
    }

    let mut scratch: *mut c_void = ptr::null_mut();
    // SAFETY: creates scratch MemoryContext.
    try_status!(unsafe {
        sift_sql_host_scratch_create(c"sift derived health".as_ptr(), &mut scratch, err)
    });

    let mut row = CStatusResult {
        v: [0usize; ST_NCOLS],
        nulls: [true; ST_NCOLS],
        derived_lag: ptr::null(),
        check_derived_lag: true,
    };
    let mut emit = false;
    // SAFETY: runs `status_one` inside a rolling-back subtransaction.
    let mut st = unsafe { sift_sql_host_status_guarded(&cand, &mut row, scratch, &mut emit, err) };
    if st == SiftStatus::Ok && emit && !row.derived_lag.is_null() {
        let mut d = 0usize;
        // SAFETY: converts `row.derived_lag` into PG `text` Datum in caller context.
        st = unsafe { sift_sql_host_text_datum(row.derived_lag, &mut d, err) };
        if st == SiftStatus::Ok {
            // SAFETY: caller provided writable out pointers.
            unsafe {
                *out_datum = d;
                *out_isnull = false;
            }
        }
    }
    // SAFETY: deletes scratch context after copying `derived_lag` into caller context.
    unsafe { sift_sql_host_scratch_delete(scratch) };
    st
}

fn inspect_rel_flag(
    relid: u32,
    which: c_int,
    out_res: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out_res`.
    unsafe { *out_res = false };
    let mut may = false;
    // SAFETY: checks ACL visibility.
    let st = unsafe { sift_sql_host_may_inspect(relid, &mut may, err) };
    if st != SiftStatus::Ok || !may {
        return st;
    }
    let mut rel: *mut HostRel = ptr::null_mut();
    let mut busy = false;
    // SAFETY: conditionally opens relation.
    let st = unsafe { sift_sql_host_try_open_listed(relid, &mut rel, &mut busy, err) };
    if st != SiftStatus::Ok || rel.is_null() {
        return st;
    }
    let mut res = false;
    let st = if which == 0 {
        // SAFETY: checks `table_options_unapplied`.
        unsafe { sift_sql_host_table_options_unapplied_rel(rel, &mut res, err) }
    } else {
        // SAFETY: checks `l0_backlog_due`.
        unsafe { sift_sql_host_l0_backlog_due_rel(rel, &mut res, err) }
    };
    // SAFETY: closes relation on both success and failure.
    unsafe { sift_sql_host_relation_close_share(rel) };
    if st == SiftStatus::Ok {
        // SAFETY: caller provided writable `out_res`.
        unsafe { *out_res = res };
    }
    st
}

/// Core FFI entry for `sift.table_options_unapplied(rel)`.
///
/// # Safety
/// `out_res` and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_table_options_unapplied(
    relid: u32,
    out_res: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    inspect_rel_flag(relid, 0, out_res, err)
}

/// Core FFI entry for `sift.l0_backlog_due(rel)`.
///
/// # Safety
/// `out_res` and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_l0_backlog_due(
    relid: u32,
    out_res: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    inspect_rel_flag(relid, 1, out_res, err)
}
