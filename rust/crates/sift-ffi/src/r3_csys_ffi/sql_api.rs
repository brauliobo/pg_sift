//! Live C-ABI cutover for `src/core/sql/{api,maintain,parts,space}.c` (deleted).
//!
//! Handles unified SQL API relation opening, access-method resolution,
//! TupleDesc validation, half-up hundredths percent/ratio formatting,
//! `sift.index_format`, `sift.parts`, `sift.space`, and `sift.maintain`.

pub(crate) use crate::r3_core_ffi::crt::sql_host::{
    sift_sql_host_api_close, sift_sql_host_api_open, sift_sql_host_derived_maintain,
    sift_sql_host_get_am_name, sift_sql_host_inspect_long_words, sift_sql_host_inspect_maintain,
    sift_sql_host_inspect_space, sift_sql_host_maintain_f2_probe,
    sift_sql_host_maintain_fg_pace_enter, sift_sql_host_maintain_fg_pace_leave,
    sift_sql_host_maintain_fg_pace_pay, sift_sql_host_note_maintain_obs, sift_sql_host_now_and_wal,
    sift_sql_host_parts_run, sift_sql_host_prevent_ro_or_recovery,
    sift_sql_host_raise_bm25_no_parts, sift_sql_host_recovery_in_progress, sift_sql_host_rel_am,
    sift_sql_host_rel_nblocks, sift_sql_host_relid_is_derived, sift_sql_host_resolve_format,
    sift_sql_host_shrink_block_name, sift_sql_host_text_datum,
};
use crate::st_try;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

pub const SIFT_API_BM25: u32 = 0;
pub const SIFT_API_COL: u32 = 1;
pub const SIFT_API_TABLE: u32 = 2;
pub const SIFT_API_PROJ: u32 = 3;
pub const SIFT_API_PREAGG: u32 = 4;
pub const SIFT_API_SCOPE: u32 = 5;

pub const SIFT_FMT_EMPTY: u32 = 0;
pub const SIFT_FMT_KNOWN: u32 = 1;
pub const SIFT_FMT_OTHER: u32 = 2;
pub const SIFT_FMT_BAD: u32 = 3;

pub const SIFT_SHRINK_OPEN: u16 = 0;
pub const SIFT_COL_FORMAT_MIN_READ: i32 = 3;
pub const SIFT_COL_FORMAT_MAX_READ: i32 = 55;
pub const MAX_BLOCK_NUMBER: i64 = 0xFFFF_FFFE;
pub const ACCESS_SHARE_LOCK: c_int = 1;

pub const SIFT_MSTEP_DONE: u32 = 0;
pub const SIFT_MSTEP_MORE: u32 = 1;
pub const SIFT_MSTEP_BUSY: u32 = 2;
pub const SIFT_MSTEP_DEFERRED: u32 = 3;
pub const SIFT_MSTEP_FAILED: u32 = 4;
pub const SIFT_MSTEP_GONE: u32 = 5;

pub const SPC_AM: usize = 0;
pub const SPC_RELATION_BLOCKS: usize = 1;
pub const SPC_HIGH_WATER: usize = 2;
pub const SPC_USED_BLOCKS: usize = 3;
pub const SPC_FREE_BLOCKS: usize = 4;
pub const SPC_REUSABLE_BLOCKS: usize = 5;
pub const SPC_PENDING_BLOCKS: usize = 6;
pub const SPC_FREE_EXTENTS: usize = 7;
pub const SPC_LARGEST_FREE_EXTENT: usize = 8;
pub const SPC_PARTS: usize = 9;
pub const SPC_ROWS: usize = 10;
pub const SPC_DEAD_ROWS: usize = 11;
pub const SPC_BYTES: usize = 12;
pub const SPC_MAINTENANCE_BUSY: usize = 13;
pub const SPC_LAST_SHRINK: usize = 14;
pub const SPC_SHRINK_BLOCKED_BY: usize = 15;
pub const SPC_VBLOCKS_LEFT: usize = 16;
pub const SPC_TAIL_BLOCKS: usize = 17;
pub const SPC_NCOLS: usize = 18;

static AM_NAMES: [&[u8]; 6] = [
    b"sift\0",
    b"sift_col\0",
    b"sift_table\0",
    b"sift_proj\0",
    b"sift_preagg\0",
    b"sift_scope\0",
];

/// Exact C-ABI mirror of `SiftMetaPeek` in `src/core/meta_peek.h`.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CMetaPeek {
    pub status: u32,
    pub major: u16,
    pub minor: u16,
    pub flags: u32,
    pub magic: u32,
    pub used: u32,
}

/// Exact C-ABI mirror of `SiftApiRel` in `src/core/sql/api.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CApiRel {
    pub rel: *mut c_void,
    pub am: u32,
    pub peek: CMetaPeek,
    pub inspect: *const c_void,
}

impl Default for CApiRel {
    fn default() -> Self {
        Self {
            rel: ptr::null_mut(),
            am: 0,
            peek: CMetaPeek::default(),
            inspect: ptr::null(),
        }
    }
}

/// Exact C-ABI mirror of `SiftApiSpace` in `src/core/sql/api.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CApiSpace {
    pub relation_blocks: i64,
    pub high_water: i64,
    pub used_blocks: i64,
    pub free_blocks: i64,
    pub reusable_blocks: i64,
    pub tail_blocks: i64,
    pub pending_blocks: i64,
    pub struct_pending_blocks: i64,
    pub free_extents: i64,
    pub largest_free_extent: i64,
    pub has_largest: bool,
    pub parts: i32,
    pub rows: i64,
    pub dead_rows: i64,
    pub bytes: i64,
    pub has_buffered: bool,
    pub buffered_rows: i64,
    pub busy_known: bool,
    pub busy: bool,
    pub last_shrink: i64,
    pub shrink_blocked_by: *const c_char,
    pub has_vblocks: bool,
    pub vblocks_left: i64,
    pub has_dir_summary: bool,
    pub l0_open: i32,
    pub l0_sealed: i32,
    pub l1_parts: i32,
    pub granules: i64,
    pub maint_failures: u32,
    pub last_maint_at: i64,
}

impl Default for CApiSpace {
    fn default() -> Self {
        // SAFETY: all fields are plain integers, bools, or raw pointers; zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

/// Exact C-ABI mirror of `MaintainResult` in `src/core/sql/inspect_ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CMaintainResult {
    pub busy: bool,
    pub dead_rows: i64,
    pub promoted: i32,
    pub merged: i32,
    pub blocks_before: i64,
    pub blocks_after: i64,
    pub step: u32,
    pub shrink_blocked: u16,
}

#[inline]
pub const fn api_am_is_derived(am: u32) -> bool {
    am >= SIFT_API_PROJ && am <= SIFT_API_SCOPE
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_api_am_name(am: u32) -> *const c_char {
    let idx = (am as usize).min(AM_NAMES.len() - 1);
    AM_NAMES[idx].as_ptr() as *const c_char
}

/// Resolves a PostgreSQL `pg_am` OID to `SiftApiAm`.
///
/// # Safety
/// `am_out` must point to a writable `u32`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_api_am_by_oid(amoid: u32, am_out: *mut u32) -> bool {
    if amoid == 0 || am_out.is_null() {
        return false;
    }
    // SAFETY: calls PG `get_am_name` via C shim (non-throwing syscache lookup).
    let name_ptr = unsafe { sift_sql_host_get_am_name(amoid) };
    if name_ptr.is_null() {
        return false;
    }
    // SAFETY: `name_ptr` is a valid NUL-terminated C string.
    let name = unsafe { CStr::from_ptr(name_ptr).to_bytes() };
    for (i, cand) in AM_NAMES.iter().enumerate() {
        if name == &cand[..cand.len() - 1] {
            // SAFETY: caller provides writable `am_out`.
            unsafe { *am_out = i as u32 };
            return true;
        }
    }
    false
}

/// Resolves the `SiftApiAm` of an already-open `Relation`.
///
/// # Safety
/// `rel` and `am_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_api_am_of(rel: *mut c_void, am_out: *mut u32) -> bool {
    if rel.is_null() {
        return false;
    }
    // SAFETY: reads `rel->rd_rel->relam`.
    let amoid = unsafe { sift_sql_host_rel_am(rel) };
    // SAFETY: forwarded to `sift_api_am_by_oid`.
    unsafe { sift_api_am_by_oid(amoid, am_out) }
}

/// Validates a SQL function's `TupleDesc` column count and OIDs.
///
/// # Safety
/// `actual_types` has `natts` elements; `expected_types` has `ncols` elements.
pub(crate) unsafe extern "C" fn sift_rs_api_check_desc(
    natts: c_int,
    actual_types: *const u32,
    expected_types: *const u32,
    nmin: c_int,
    ncols: c_int,
) -> bool {
    if natts < nmin || natts > ncols {
        return false;
    }
    for i in 0..(natts as usize) {
        // SAFETY: `i < natts <= ncols`.
        let a = unsafe { *actual_types.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let b = unsafe { *expected_types.add(i) };
        if a != b {
            return false;
        }
    }
    true
}

/// Formats signed hundredths as `"[-]int.frac\0"` into `buf`.
pub fn format_hundredths(hundredths: i64, buf: &mut [u8]) {
    let neg = hundredths < 0;
    let abs: u64 = if neg {
        hundredths.wrapping_neg() as u64
    } else {
        hundredths as u64
    };
    let whole = abs / 100;
    let frac = abs % 100;
    let s = if neg {
        format!("-{whole}.{frac:02}")
    } else {
        format!("{whole}.{frac:02}")
    };
    let bytes = s.as_bytes();
    let copy_len = bytes.len().min(buf.len().saturating_sub(1));
    buf[..copy_len].copy_from_slice(&bytes[..copy_len]);
    if !buf.is_empty() {
        buf[copy_len] = 0;
    }
}

/// Formats rounded percentage `(part * 10000 + whole/2) / whole` hundredths.
///
/// # Safety
/// `buf` must have `cap` writable bytes; `whole` must be non-zero.
pub(crate) unsafe extern "C" fn sift_rs_api_percent_str(
    part: u64,
    whole: u64,
    buf: *mut c_char,
    cap: usize,
) {
    let h = (((part as i128) * 10000 + (whole / 2) as i128) / (whole as i128)) as i64;
    // SAFETY: caller provides writable `buf[..cap]`.
    let out = unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, cap) };
    format_hundredths(h, out);
}

/// Formats rounded ratio `(num * 100 + den/2) / den` hundredths.
///
/// # Safety
/// `buf` must have `cap` writable bytes; `den` must be non-zero.
pub(crate) unsafe extern "C" fn sift_rs_api_ratio_str(
    num: u64,
    den: u64,
    buf: *mut c_char,
    cap: usize,
) {
    let h = (((num as i128) * 100 + (den / 2) as i128) / (den as i128)) as i64;
    // SAFETY: caller provides writable `buf[..cap]`.
    let out = unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, cap) };
    format_hundredths(h, out);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_api_shrink_blocked_by(shrink_blocked: u16) -> *const c_char {
    if shrink_blocked == SIFT_SHRINK_OPEN {
        ptr::null()
    } else {
        // SAFETY: calls `sift_shrink_block_name`.
        unsafe { sift_sql_host_shrink_block_name(shrink_blocked as c_int) }
    }
}

/// Sets `busy_known` and `busy` on `SiftApiSpace` accounting for recovery mode.
///
/// # Safety
/// `space` must point to a valid writable `SiftApiSpace`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inspect_set_busy(space: *mut CApiSpace, busy: bool) {
    if space.is_null() {
        return;
    }
    // SAFETY: reads `RecoveryInProgress()` and updates `space`.
    unsafe {
        let known = !sift_sql_host_recovery_in_progress();
        (*space).busy_known = known;
        (*space).busy = known && busy;
    }
}

/// Populates `SiftApiSpace` for an already-open `SiftApiRel`.
///
/// # Safety
/// `r`, `out_space`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_api_space(
    r: *const CApiRel,
    out_space: *mut CApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    let rel_ref = unsafe { &*r };
    let mut sp = CApiSpace::default();
    let mut nblocks = 0i64;
    // SAFETY: reads `RelationGetNumberOfBlocks` inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_sql_host_rel_nblocks(rel_ref.rel, &mut nblocks, err) });
    sp.relation_blocks = nblocks;
    if rel_ref.peek.status == SIFT_FMT_EMPTY {
        sp.busy_known = true;
        sp.has_vblocks = rel_ref.am == SIFT_API_TABLE;
        sp.vblocks_left = MAX_BLOCK_NUMBER;
        // SAFETY: caller provides writable `out_space`.
        unsafe { *out_space = sp };
        return SiftStatus::Ok;
    }
    // SAFETY: calls `r->inspect->space` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_sql_host_inspect_space(r, &mut sp, err) };
    if st == SiftStatus::Ok {
        // SAFETY: caller provides writable `out_space`.
        unsafe { *out_space = sp };
    }
    st
}

pub(crate) extern "C" fn sift_rs_maintain_status_name(step: u32, busy: bool) -> *const c_char {
    let s: &[u8] = if busy && step == SIFT_MSTEP_DONE {
        b"busy\0"
    } else {
        match step {
            SIFT_MSTEP_MORE => b"more\0",
            SIFT_MSTEP_BUSY => b"busy\0",
            SIFT_MSTEP_DEFERRED => b"deferred\0",
            SIFT_MSTEP_FAILED => b"failed\0",
            SIFT_MSTEP_GONE => b"gone\0",
            _ => b"done\0",
        }
    };
    s.as_ptr() as *const c_char
}

/// Computes the 4-column result row of `sift.index_format(rel)`.
///
/// # Safety
/// `values` and `nulls` must hold 4 elements; `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_index_format(
    relid: u32,
    values: *mut usize,
    nulls: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = CApiRel::default();
    // SAFETY: opens relation under `AccessShareLock` inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_sql_host_api_open(relid, ACCESS_SHARE_LOCK, &mut r, err) });
    let bm25 = r.am == SIFT_API_BM25;
    let empty = r.peek.status == SIFT_FMT_EMPTY;
    let (major, minor) = if empty {
        let mut maj = 0u16;
        let mut min = 0u16;
        // SAFETY: resolves default format for empty relation inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_sql_host_resolve_format(r.rel, &mut maj, &mut min, err) };
        if st != SiftStatus::Ok {
            // SAFETY: closes relation before returning error.
            unsafe { sift_sql_host_api_close(&mut r, ACCESS_SHARE_LOCK) };
            return st;
        }
        (maj, min)
    } else {
        (r.peek.major, r.peek.minor)
    };

    let mut lw = true;
    let mut reads_datum = 0usize;
    let st = if bm25 {
        // SAFETY: checks `r.inspect->long_words` inside `SIFT_HOST_TRY`.
        unsafe { sift_sql_host_inspect_long_words(&r, &mut lw, err) }
    } else {
        let text = format!("{SIFT_COL_FORMAT_MIN_READ} to {SIFT_COL_FORMAT_MAX_READ}\0");
        // SAFETY: converts C string to PG `text` Datum inside `SIFT_HOST_TRY`.
        unsafe { sift_sql_host_text_datum(text.as_ptr() as *const c_char, &mut reads_datum, err) }
    };
    // SAFETY: closes relation on both success and error.
    unsafe { sift_sql_host_api_close(&mut r, ACCESS_SHARE_LOCK) };
    if st != SiftStatus::Ok {
        return st;
    }

    // SAFETY: caller provides 4-element `values` and `nulls` arrays.
    unsafe {
        *values.add(0) = (major as i32) as usize;
        *values.add(1) = (minor as i32) as usize;
        *values.add(2) = if bm25 { lw as usize } else { 0 };
        *values.add(3) = if bm25 { 0 } else { reads_datum };
        *nulls.add(0) = false;
        *nulls.add(1) = false;
        *nulls.add(2) = !bm25;
        *nulls.add(3) = bm25;
    }
    SiftStatus::Ok
}

/// Drives `sift.parts(rel)` via `r.inspect->parts`.
///
/// # Safety
/// `row` and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_parts_exec(
    relid: u32,
    row: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = CApiRel::default();
    // SAFETY: opens relation inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_sql_host_api_open(relid, ACCESS_SHARE_LOCK, &mut r, err) });
    if r.am == SIFT_API_BM25 {
        // SAFETY: raises wrong-object-type error for BM25 inside `SIFT_HOST_TRY`.
        let est = unsafe { sift_sql_host_raise_bm25_no_parts(r.rel, err) };
        // SAFETY: closes relation before returning error.
        unsafe { sift_sql_host_api_close(&mut r, ACCESS_SHARE_LOCK) };
        return est;
    }
    // SAFETY: registers transaction snapshot and calls `r.inspect->parts` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_sql_host_parts_run(&r, row, err) };
    // SAFETY: always closes relation.
    unsafe { sift_sql_host_api_close(&mut r, ACCESS_SHARE_LOCK) };
    st
}

/// Populates the 18-column result row of `sift.space(rel)`.
///
/// # Safety
/// `values` and `nulls` must hold `SPC_NCOLS` elements; `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_space_exec(
    relid: u32,
    values: *mut usize,
    nulls: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = CApiRel::default();
    // SAFETY: opens relation inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_sql_host_api_open(relid, ACCESS_SHARE_LOCK, &mut r, err) });
    let mut s = CApiSpace::default();
    // SAFETY: computes `SiftApiSpace`.
    let st = unsafe { sift_rs_api_space(&r, &mut s, err) };
    if st != SiftStatus::Ok {
        // SAFETY: closes relation before returning error.
        unsafe { sift_sql_host_api_close(&mut r, ACCESS_SHARE_LOCK) };
        return st;
    }

    let mut am_datum = 0usize;
    // SAFETY: converts AM name to PG `text` Datum inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_sql_host_text_datum(sift_api_am_name(r.am), &mut am_datum, err) };
    if st != SiftStatus::Ok {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_sql_host_api_close(&mut r, ACCESS_SHARE_LOCK) };
        return st;
    }
    let mut shrink_datum = 0usize;
    if !s.shrink_blocked_by.is_null() {
        // SAFETY: converts `shrink_blocked_by` C string to PG `text` Datum.
        let st = unsafe { sift_sql_host_text_datum(s.shrink_blocked_by, &mut shrink_datum, err) };
        if st != SiftStatus::Ok {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_sql_host_api_close(&mut r, ACCESS_SHARE_LOCK) };
            return st;
        }
    }

    // SAFETY: closes relation cleanly before returning values.
    unsafe { sift_sql_host_api_close(&mut r, ACCESS_SHARE_LOCK) };

    // SAFETY: caller provides `SPC_NCOLS`-element `values` and `nulls` arrays.
    unsafe {
        for i in 0..SPC_NCOLS {
            *values.add(i) = 0;
            *nulls.add(i) = false;
        }
        *values.add(SPC_AM) = am_datum;
        *values.add(SPC_RELATION_BLOCKS) = s.relation_blocks as usize;
        *values.add(SPC_HIGH_WATER) = s.high_water as usize;
        *values.add(SPC_USED_BLOCKS) = s.used_blocks as usize;
        *values.add(SPC_FREE_BLOCKS) = s.free_blocks as usize;
        *values.add(SPC_REUSABLE_BLOCKS) = s.reusable_blocks as usize;
        *values.add(SPC_PENDING_BLOCKS) = s.pending_blocks as usize;
        *values.add(SPC_FREE_EXTENTS) = s.free_extents as usize;
        *nulls.add(SPC_LARGEST_FREE_EXTENT) = !s.has_largest;
        *values.add(SPC_LARGEST_FREE_EXTENT) = s.largest_free_extent as usize;
        *values.add(SPC_PARTS) = (s.parts as u32) as usize;
        *values.add(SPC_ROWS) = s.rows as usize;
        *values.add(SPC_DEAD_ROWS) = s.dead_rows as usize;
        *values.add(SPC_BYTES) = s.bytes as usize;
        *nulls.add(SPC_MAINTENANCE_BUSY) = !s.busy_known;
        *values.add(SPC_MAINTENANCE_BUSY) = s.busy as usize;
        *nulls.add(SPC_LAST_SHRINK) = s.last_shrink == 0;
        *values.add(SPC_LAST_SHRINK) = s.last_shrink as usize;
        *nulls.add(SPC_SHRINK_BLOCKED_BY) = s.shrink_blocked_by.is_null();
        *values.add(SPC_SHRINK_BLOCKED_BY) = shrink_datum;
        *nulls.add(SPC_VBLOCKS_LEFT) = !s.has_vblocks;
        *values.add(SPC_VBLOCKS_LEFT) = s.vblocks_left as usize;
        *values.add(SPC_TAIL_BLOCKS) = s.tail_blocks as usize;
    }
    SiftStatus::Ok
}

/// Core FFI entry for `sift_maintain_f2`.
///
/// # Safety
/// All output pointers and `what`/`err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_maintain_f2(
    relid: u32,
    what: *const c_char,
    force: bool,
    promoted: *mut i32,
    merged: *mut i32,
    out_handled: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out_handled`.
    unsafe { *out_handled = false };
    let mut can_promote = false;
    // SAFETY: probes relation ACL, AM, and `ops->maintain_with_promote` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_sql_host_maintain_f2_probe(relid, &mut can_promote, err) };
    if st != SiftStatus::Ok || !can_promote {
        return st;
    }
    // SAFETY: enforces read-only and recovery checks inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_sql_host_prevent_ro_or_recovery(what, err) });
    let mut r = CApiRel::default();
    // SAFETY: opens relation inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_sql_host_api_open(relid, ACCESS_SHARE_LOCK, &mut r, err) });
    let mut res = CMaintainResult::default();
    // SAFETY: runs `r.inspect->maintain` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_sql_host_inspect_maintain(&r, &mut res, force, err) };
    // SAFETY: always closes relation.
    unsafe { sift_sql_host_api_close(&mut r, ACCESS_SHARE_LOCK) };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: caller provides valid writable out pointers.
    unsafe {
        *promoted = res.promoted;
        *merged = res.merged;
        *out_handled = true;
    }
    SiftStatus::Ok
}

/// Core FFI entry for `sift.maintain(rel)` execution & WAL/history accounting.
///
/// # Safety
/// `res_out` and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_maintain_exec(
    relid: u32,
    res_out: *mut CMaintainResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut res = CMaintainResult::default();
    let mut fg_paced = false;
    // SAFETY: enters foreground WAL pacer if configured.
    st_try!(unsafe { sift_sql_host_maintain_fg_pace_enter(relid, &mut fg_paced, err) });

    let mut is_derived = false;
    // SAFETY: checks whether `relid` uses a derived AM.
    let mut st = unsafe { sift_sql_host_relid_is_derived(relid, &mut is_derived, err) };
    if st == SiftStatus::Ok {
        if is_derived {
            // SAFETY: runs derived maintenance inside `SIFT_HOST_TRY`.
            st = unsafe { sift_sql_host_derived_maintain(relid, &mut res, err) };
        } else {
            let mut r = CApiRel::default();
            // SAFETY: opens relation inside `SIFT_HOST_TRY`.
            st = unsafe { sift_sql_host_api_open(relid, ACCESS_SHARE_LOCK, &mut r, err) };
            if st == SiftStatus::Ok {
                let mut start_ts = 0i64;
                let mut wal_before = 0u64;
                // SAFETY: snapshots current timestamp and `pgWalUsage.wal_bytes`.
                unsafe { sift_sql_host_now_and_wal(&mut start_ts, &mut wal_before) };
                if !r.inspect.is_null() {
                    // SAFETY: runs `r.inspect->maintain` inside `SIFT_HOST_TRY`.
                    st = unsafe { sift_sql_host_inspect_maintain(&r, &mut res, false, err) };
                }
                // SAFETY: closes relation on both success and failure.
                unsafe { sift_sql_host_api_close(&mut r, ACCESS_SHARE_LOCK) };
                if st == SiftStatus::Ok {
                    let mut end_ts = 0i64;
                    let mut wal_after = 0u64;
                    // SAFETY: snapshots post-maintenance timestamp and WAL bytes.
                    unsafe { sift_sql_host_now_and_wal(&mut end_ts, &mut wal_after) };
                    let wal_delta = wal_after.saturating_sub(wal_before);
                    let dur_ms = (end_ts.saturating_sub(start_ts) / 1000).max(0) as u64;
                    let eff_step = if res.busy && res.step == SIFT_MSTEP_DONE {
                        SIFT_MSTEP_BUSY
                    } else {
                        res.step
                    };
                    // SAFETY: records observation & history entries.
                    unsafe {
                        sift_sql_host_note_maintain_obs(
                            relid, start_ts, wal_delta, dur_ms, &res, eff_step,
                        );
                    }
                }
            }
        }
    }

    if st == SiftStatus::Ok && fg_paced {
        // SAFETY: pays foreground WAL pace token inside `SIFT_HOST_TRY`.
        st = unsafe { sift_sql_host_maintain_fg_pace_pay(err) };
    }
    if fg_paced {
        // SAFETY: mirrors `PG_FINALLY` release of foreground pace token.
        unsafe { sift_sql_host_maintain_fg_pace_leave() };
    }
    if st == SiftStatus::Ok {
        // SAFETY: caller provides writable `res_out`.
        unsafe { *res_out = res };
    }
    st
}
