//! Live C-ABI cutover for `src/col/{cache_stats,shmstatus,proj,ixscan}.c`.
//!
//! All argument validation, DSM display-name stripping, projection SQL assembly,
//! and index-only scan state transitions live in Rust; PG catalog, parser, lock,
//! tuplestore, and visibility-map operations go through `SIFT_HOST_TRY`-guarded
//! hooks in `src/col/r3_col_pg.c`.

use crate::guard::host_try;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BUFFER;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::ffi_guard;

const SIFT_DSM_NAME_LEN: usize = 40;
const NOTES_MAX: usize = 24;
const NOTE_REASON_LEN: usize = 200;
const SIFT_IXSCAN_ATTS: usize = 2;
const SIFT_IXSCAN_ROW: c_int = -1;
/// C-ABI mirror of `CacheRow` emitted to `sift.cache_stats()`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3CacheRow {
    pub scope: *const c_char,
    pub name: *const c_char,
    pub counted: bool,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub sized: bool,
    pub bytes_used: u64,
    pub bytes_budget: u64,
    pub standby: bool,
    pub standby_bypassed: u64,
}

/// C-ABI mirror of `ShmNote` from `src/col/shmstatus.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3ShmNote {
    pub name: [u8; SIFT_DSM_NAME_LEN],
    pub reason: [u8; NOTE_REASON_LEN],
}

/// C-ABI mirror of `SiftIxScan` in `src/col/ixscan.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftIxScan {
    pub rel: *mut c_void,
    pub ix: *mut c_void,
    pub snap: *mut c_void,
    pub nkeys: c_int,
    pub natts: c_int,
    pub att: [i16; SIFT_IXSCAN_ATTS],
    pub pos: [c_int; SIFT_IXSCAN_ATTS],
    pub ios: bool,
    pub scan: *mut c_void,
    pub slot: *mut c_void,
    pub islot: *mut c_void,
    pub vmbuf: c_int,
}

const _: () = assert!(core::mem::size_of::<CSiftIxScan>() == 80);

unsafe extern "C" {
    // ---- cache_stats hooks ----
    fn sift_r3_require_stats_reader(what: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_cache_stats_init(fcinfo: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_cache_kind_next(
        idx: c_int,
        row_out: *mut CR3CacheRow,
        found_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_cache_stats_put(
        fcinfo: *mut c_void,
        row: *const CR3CacheRow,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // ---- shmstatus hooks ----
    fn sift_r3_shm_init_srf(fcinfo: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_shm_notes_copy(copy: *mut CR3ShmNote) -> c_int;
    fn sift_r3_shm_put_row(
        fcinfo: *mut c_void,
        name: *const c_char,
        has_size: bool,
        size: u64,
        shared: bool,
        reason: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // ---- proj hooks ----
    fn sift_r3_proj_filter_served_pg(
        heap_oid: u32,
        filter: *const c_char,
        index_oid: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_proj_validate_stmt(
        sql: *const c_char,
        nleaves: c_int,
        with: bool,
        filtered: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_proj_quote_ident(
        ident: *const c_char,
        out: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_proj_source_qualname(
        source: u32,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // ---- ixscan hooks ----
    fn sift_r3_ix_att_pos_pg(
        ix: *mut c_void,
        att: i16,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ix_rel_can_ios(rel: *mut c_void, snap: *mut c_void) -> bool;
    fn sift_r3_ixscan_open_and_rescan(
        s: *mut CSiftIxScan,
        keys: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ixscan_next_non_ios(
        s: *mut CSiftIxScan,
        slot_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ixscan_next_tid(
        s: *mut CSiftIxScan,
        has_tid_out: *mut bool,
        blk_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ixscan_vm_all_visible(
        s: *mut CSiftIxScan,
        blk: u32,
        vis_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ixscan_index_row(
        s: *mut CSiftIxScan,
        blk: u32,
        slot_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ixscan_fetch_heap(
        s: *mut CSiftIxScan,
        found_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ixscan_slot_pair(
        slot: *mut c_void,
        att0: i16,
        att1: i16,
        a: *mut usize,
        na: *mut bool,
        b: *mut usize,
        nb: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ixscan_end_pg(s: *mut CSiftIxScan, err: *mut SiftErrBuf) -> SiftStatus;
}

// =========================================================================
// cache_stats
// =========================================================================

/// # Safety
/// `fcinfo` is PG's `FunctionCallInfo`; `scope` is a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cache_stats(
    fcinfo: *mut c_void,
    scope: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `scope` is a NUL-terminated C string.
        let scope_s = unsafe { CStr::from_ptr(scope) }.to_string_lossy();
        let all = scope_s == "all";
        let shared = all || scope_s == "shared";
        let backend = all || scope_s == "backend";
        if !shared && !backend {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "sift.cache_stats: scope must be 'all', 'shared' or 'backend', not \"{scope_s}\""
                ),
            });
        }
        if !all && shared {
            // SAFETY: checks stats-reader privilege under `SIFT_HOST_TRY`.
            host_try(|eb| unsafe {
                sift_r3_require_stats_reader(c"sift.cache_stats('shared')".as_ptr(), eb)
            })?;
        }
        // SAFETY: initializes materialized SRF and checks tuple descriptor.
        host_try(|eb| unsafe { sift_r3_cache_stats_init(fcinfo, eb) })?;
        if backend {
            let mut i = 0;
            loop {
                let mut row = CR3CacheRow {
                    scope: c"backend".as_ptr(),
                    name: ptr::null(),
                    counted: false,
                    hits: 0,
                    misses: 0,
                    evictions: 0,
                    sized: false,
                    bytes_used: 0,
                    bytes_budget: 0,
                    standby: false,
                    standby_bypassed: 0,
                };
                let mut found = false;
                // SAFETY: reads `i`-th registered backend cache kind.
                host_try(|eb| unsafe { sift_r3_cache_kind_next(i, &mut row, &mut found, eb) })?;
                if !found {
                    break;
                }
                row.scope = c"backend".as_ptr();
                // SAFETY: inserts row into SRF tuplestore.
                host_try(|eb| unsafe { sift_r3_cache_stats_put(fcinfo, &row, eb) })?;
                i += 1;
            }
        }
        Ok(())
    })
}

// =========================================================================
// shmstatus
// =========================================================================

/// Strips layout version numbers (`sift_col_wbuf_arena_4_seg3` -> `sift_col_wbuf_arena_seg3`).
fn display_name(table: &[u8]) -> Vec<u8> {
    let mut i = 0usize;
    while i < table.len() {
        if table[i] == b'_' && i + 1 < table.len() && table[i + 1].is_ascii_digit() {
            let mut q = i + 1;
            while q < table.len() && table[q].is_ascii_digit() {
                q += 1;
            }
            if q == table.len() || table[q..].starts_with(b"_seg") {
                let mut out = Vec::with_capacity(i + (table.len() - q) + 1);
                out.extend_from_slice(&table[..i]);
                out.extend_from_slice(&table[q..]);
                out.truncate(SIFT_DSM_NAME_LEN - 1);
                out.push(0);
                return out;
            }
        }
        i += 1;
    }
    let mut out = Vec::with_capacity(table.len().min(SIFT_DSM_NAME_LEN - 1) + 1);
    out.extend_from_slice(&table[..table.len().min(SIFT_DSM_NAME_LEN - 1)]);
    out.push(0);
    out
}

fn cbytes_of(buf: &[u8]) -> &[u8] {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    &buf[..end]
}

/// # Safety
/// `fcinfo` is PG's `FunctionCallInfo`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shared_memory(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: checks stats-reader privilege and initializes materialized SRF.
        host_try(|eb| unsafe {
            sift_r3_require_stats_reader(c"sift.shared_memory()".as_ptr(), eb)
        })?;
        // SAFETY: initializes materialized SRF.
        host_try(|eb| unsafe { sift_r3_shm_init_srf(fcinfo, eb) })?;
        let mut copy = [CR3ShmNote {
            name: [0u8; SIFT_DSM_NAME_LEN],
            reason: [0u8; NOTE_REASON_LEN],
        }; NOTES_MAX];
        // SAFETY: copies up to `NOTES_MAX` notes under DSM spinlock.
        let ncopy = (unsafe { sift_r3_shm_notes_copy(copy.as_mut_ptr()) })
            .clamp(0, NOTES_MAX as c_int) as usize;
        let mut listed = [false; NOTES_MAX];
        let mut table = [0u8; SIFT_DSM_NAME_LEN];
        let mut size = 0u64;
        let mut i = 0;
        // SAFETY: `sift_dsm_list` writes a NUL-terminated table name into `table`.
        while unsafe {
            crate::r3_csys_ffi::dsmreg_entry::sift_dsm_list(i, table.as_mut_ptr().cast(), &mut size)
        } {
            i += 1;
            let tbytes = cbytes_of(&table);
            if tbytes.is_empty() || tbytes == b"sift_shm_notes_1" {
                continue;
            }
            let dname = display_name(tbytes);
            let mut reason: *const c_char = ptr::null();
            for j in 0..ncopy {
                if cbytes_of(&copy[j].name) == tbytes {
                    reason = copy[j].reason.as_ptr().cast();
                    listed[j] = true;
                }
            }
            // SAFETY: emits DSM row to tuplestore.
            host_try(|eb| unsafe {
                sift_r3_shm_put_row(fcinfo, dname.as_ptr().cast(), true, size, true, reason, eb)
            })?;
        }
        for j in 0..ncopy {
            if listed[j] {
                continue;
            }
            let dname = display_name(cbytes_of(&copy[j].name));
            // SAFETY: emits unshared-note row to tuplestore.
            host_try(|eb| unsafe {
                sift_r3_shm_put_row(
                    fcinfo,
                    dname.as_ptr().cast(),
                    false,
                    0,
                    false,
                    copy[j].reason.as_ptr().cast(),
                    eb,
                )
            })?;
        }
        Ok(())
    })
}

// =========================================================================
// proj
// =========================================================================

/// # Safety
/// `filter` is a valid NUL-terminated C string; `out` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_projection_filter_served(
    heap_oid: u32,
    filter: *const c_char,
    index_oid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut served = false;
        // SAFETY: runs PG relation/ACL/security-context/predicate proof under `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_proj_filter_served_pg(heap_oid, filter, index_oid, &mut served, eb)
        })?;
        // SAFETY: `out` is writable.
        unsafe { *out = served };
        Ok(())
    })
}

/// # Safety
/// `index_name` is a NUL-terminated C string; `leaves` holds `nleaves` C string pointers;
/// `options` and `filter` are null or NUL-terminated C strings; `out_sql` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_projection_index_sql(
    index_name: *const c_char,
    source_oid: u32,
    leaves: *const *const c_char,
    nleaves: c_int,
    options: *const c_char,
    filter: *const c_char,
    concurrently: bool,
    out_sql: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let mut qname: *mut c_char = ptr::null_mut();
        // SAFETY: resolves and qualifies `source_oid` under `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_proj_source_qualname(source_oid, &mut qname, eb) })?;
        // SAFETY: `qname` is a palloc'd NUL-terminated string.
        let qname_s = unsafe { CStr::from_ptr(qname).to_string_lossy().into_owned() };
        // SAFETY: frees `qname`.
        unsafe { sift_host_free(qname.cast()) };

        let mut qidx: *const c_char = ptr::null();
        // SAFETY: quotes `index_name` via PG `quote_identifier`.
        host_try(|eb| unsafe { sift_r3_proj_quote_ident(index_name, &mut qidx, eb) })?;
        // SAFETY: `qidx` is a NUL-terminated C string.
        let qidx_s = unsafe { CStr::from_ptr(qidx).to_string_lossy().into_owned() };

        let mut sql = String::with_capacity(128);
        sql.push_str("CREATE INDEX ");
        if concurrently {
            sql.push_str("CONCURRENTLY ");
        }
        sql.push_str(&qidx_s);
        sql.push_str(" ON ");
        sql.push_str(&qname_s);
        sql.push_str(" USING sift_col (");

        for i in 0..nleaves.max(0) as usize {
            // SAFETY: `i < nleaves`.
            let lp = unsafe { *leaves.add(i) };
            let leaf = if lp.is_null() {
                ""
            } else {
                // SAFETY: `lp` is a NUL-terminated C string.
                unsafe { CStr::from_ptr(lp) }.to_str().unwrap_or("")
            };
            let probe = format!("CREATE INDEX ON t USING sift_col ({leaf})\0");
            // SAFETY: validates single index element via PG `raw_parser`.
            host_try(|eb| unsafe {
                sift_r3_proj_validate_stmt(probe.as_ptr().cast(), 1, false, false, eb)
            })?;
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(leaf);
        }
        sql.push(')');
        if !options.is_null() {
            // SAFETY: `options` is a NUL-terminated C string.
            let opt_s = unsafe { CStr::from_ptr(options) }.to_string_lossy();
            sql.push_str(" WITH (");
            sql.push_str(&opt_s);
            sql.push(')');
        }
        if !filter.is_null() {
            // SAFETY: `filter` is a NUL-terminated C string.
            let flt_s = unsafe { CStr::from_ptr(filter) }.to_string_lossy();
            sql.push_str(" WHERE ");
            sql.push_str(&flt_s);
        }
        sql.push('\0');
        // SAFETY: validates complete statement via PG `raw_parser`.
        host_try(|eb| unsafe {
            sift_r3_proj_validate_stmt(
                sql.as_ptr().cast(),
                nleaves,
                !options.is_null(),
                !filter.is_null(),
                eb,
            )
        })?;
        // SAFETY: allocates NUL-terminated SQL copy in `CurrentMemoryContext`.
        let dst = unsafe {
            crate::c_host::sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                sql.len(),
                1,
                false,
                &mut eb,
            )
        }
        .cast::<c_char>();
        if dst.is_null() {
            return Err(SiftError::from_err_buf(
                SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        // SAFETY: `dst` has `sql.len()` writable bytes.
        unsafe {
            ptr::copy_nonoverlapping(sql.as_ptr().cast(), dst, sql.len());
            *out_sql = dst;
        }
        Ok(())
    })
}

// =========================================================================
// ixscan
// =========================================================================

/// # Safety
/// `ix` is a valid PG `Relation`; `out` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ix_att_pos(
    ix: *mut c_void,
    att: i16,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if att <= 0 {
            // SAFETY: `out` is writable.
            unsafe { *out = 0 };
            return Ok(());
        }
        // SAFETY: probes `ix->rd_index` and `index_can_return` under `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_ix_att_pos_pg(ix, att, out, eb) })
    })
}

/// # Safety
/// `s`, `rel`, `ix`, `snap` are valid; `atts` holds `natts` elements when `natts > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ixscan_init(
    s: *mut CSiftIxScan,
    rel: *mut c_void,
    ix: *mut c_void,
    snap: *mut c_void,
    nkeys: c_int,
    atts: *const i16,
    natts: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: initializes `SiftIxScan` and checks index-only scan eligibility.
        unsafe {
            *s = CSiftIxScan {
                rel,
                ix,
                snap,
                nkeys,
                natts,
                att: [0; SIFT_IXSCAN_ATTS],
                pos: [0; SIFT_IXSCAN_ATTS],
                ios: natts != SIFT_IXSCAN_ROW && sift_r3_ix_rel_can_ios(rel, snap),
                scan: ptr::null_mut(),
                slot: ptr::null_mut(),
                islot: ptr::null_mut(),
                vmbuf: INVALID_BUFFER,
            };
            for i in 0..natts.max(0) as usize {
                let a = *atts.add(i);
                (*s).att[i] = a;
                let mut p = 0;
                if a > 0 {
                    host_try(|eb| sift_r3_ix_att_pos_pg(ix, a, &mut p, eb))?;
                }
                (*s).pos[i] = p;
                (*s).ios &= p > 0;
            }
        }
        Ok(())
    })
}

/// # Safety
/// `s` initialized; `keys` valid `ScanKey` array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ixscan_rescan(
    s: *mut CSiftIxScan,
    keys: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: opens scan/slots on first call and calls `index_rescan`.
        host_try(|eb| unsafe { sift_r3_ixscan_open_and_rescan(s, keys, eb) })
    })
}

unsafe fn ixscan_next_slot_impl(s: *mut CSiftIxScan) -> Result<*mut c_void, SiftError> {
    // SAFETY: `s` is initialized.
    if !unsafe { (*s).ios } {
        let mut slot: *mut c_void = ptr::null_mut();
        // SAFETY: calls `index_getnext_slot`.
        host_try(|eb| unsafe { sift_r3_ixscan_next_non_ios(s, &mut slot, eb) })?;
        return Ok(slot);
    }
    loop {
        let mut has_tid = false;
        let mut blk = 0u32;
        // SAFETY: calls `index_getnext_tid`.
        host_try(|eb| unsafe { sift_r3_ixscan_next_tid(s, &mut has_tid, &mut blk, eb) })?;
        if !has_tid {
            return Ok(ptr::null_mut());
        }
        // SAFETY: checks PG interrupts under `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
        let mut vis = false;
        // SAFETY: checks `VM_ALL_VISIBLE`.
        host_try(|eb| unsafe { sift_r3_ixscan_vm_all_visible(s, blk, &mut vis, eb) })?;
        if vis {
            let mut slot: *mut c_void = ptr::null_mut();
            // SAFETY: takes predicate lock and populates virtual index slot.
            host_try(|eb| unsafe { sift_r3_ixscan_index_row(s, blk, &mut slot, eb) })?;
            return Ok(slot);
        }
        let mut found = false;
        // SAFETY: fetches visible heap tuple via `index_fetch_heap`.
        host_try(|eb| unsafe { sift_r3_ixscan_fetch_heap(s, &mut found, eb) })?;
        if found {
            // SAFETY: `s.slot` holds the fetched heap tuple.
            return Ok(unsafe { (*s).slot });
        }
    }
}

/// # Safety
/// `s` initialized; `slot_out` and `err` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ixscan_next_slot(
    s: *mut CSiftIxScan,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` is initialized.
        let slot = unsafe { ixscan_next_slot_impl(s)? };
        // SAFETY: `slot_out` is writable.
        unsafe { *slot_out = slot };
        Ok(())
    })
}

/// # Safety
/// `s` initialized; output pointers writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ixscan_next(
    s: *mut CSiftIxScan,
    a: *mut usize,
    na: *mut bool,
    b: *mut usize,
    nb: *mut bool,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` is initialized.
        let slot = unsafe { ixscan_next_slot_impl(s)? };
        if slot.is_null() {
            // SAFETY: `found_out` is writable.
            unsafe { *found_out = false };
            return Ok(());
        }
        // SAFETY: extracts `att[0]` and `att[1]` from `slot`.
        host_try(|eb| unsafe {
            sift_r3_ixscan_slot_pair(slot, (*s).att[0], (*s).att[1], a, na, b, nb, eb)
        })?;
        // SAFETY: `found_out` is writable.
        unsafe { *found_out = true };
        Ok(())
    })
}

/// # Safety
/// `s` initialized; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ixscan_end(
    s: *mut CSiftIxScan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: releases VM buffer, drops slots, and ends index scan.
        host_try(|eb| unsafe { sift_r3_ixscan_end_pg(s, eb) })
    })
}
