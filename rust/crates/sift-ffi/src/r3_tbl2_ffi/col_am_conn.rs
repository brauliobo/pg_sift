//! Live C-ABI cutover for `src/col/am/conn_route.c`, backed by `sift-col-am::route`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::dispatch::{FormatMajor, SIFT_FORMAT1_MAJOR, SIFT_FORMAT2_MAJOR_ID};
use sift_col_am::route::{
    ParentIndexCandidate, jrnl_covers_rows, parse_repack_index_oid, scope_journal_read_stamp,
    select_serving_index, xid_precedes,
};
use sift_col_api::{ConnStamp, HostAttrNum, HostRelId};

use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::{
    INVALID_OID, R3_ERR_FEATURE_NOT_SUPPORTED, R3_ERR_UNDEFINED_COLUMN, R3_ERR_UNDEFINED_OBJECT,
    cstr_str, raise_pg_err,
};

pub use sift_abi::ffi::CSiftConnStamp;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftConnSpec {
    pub fk: *mut c_char,
    pub parent_schema: *mut c_char,
    pub parent_table: *mut c_char,
    pub parent_key: *mut c_char,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftConnSpecs {
    pub n: c_int,
    pub automatic: bool,
    pub c: [*mut CSiftConnSpec; 8],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftConnParent {
    pub table: u32,
    pub index: u32,
    pub spec: *const CSiftConnSpec,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CServingCandInfo {
    pub index_oid: u32,
    pub is_sift_col: bool,
    pub is_ready: bool,
    pub is_valid: bool,
    pub is_quarantined: bool,
    pub track_changes: *const c_char,
    pub tracks_key: bool,
    pub covers_key_col: bool,
    pub parent_track_deaf: bool,
    pub f2_jid_uninspected_ok: bool,
    pub f2_jid_inspected_ok: bool,
    pub in_service_major: u16,
    pub accepts_auto_key: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CJrnlCoversInfo {
    pub index_ready: bool,
    pub indisvalid: bool,
    pub indislive: bool,
    pub is_col_index: bool,
    pub is_partial: bool,
    pub jrnl_on: bool,
    pub format_major: u16,
    pub track_ctid: bool,
    pub key_not_null_validated: bool,
}

const SIFT_CONN_OK: c_int = 0;

#[inline]
unsafe fn sift_conn_specs_free(specs: *mut CSiftConnSpecs) {
    unsafe { crate::r3_f1_bm_ffi::conn::decl::sift_conn_specs_free(specs.cast()) }
}

unsafe extern "C" {
    fn sift_r3_conn_jrnl_on_try(
        index: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_jrnl_covers_info_try(
        heap: *mut c_void,
        index: *mut c_void,
        out: *mut CJrnlCoversInfo,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_jrnl_take_try(
        heap: *mut c_void,
        index: *mut c_void,
        snap: *mut c_void,
        stamp: *mut CSiftConnStamp,
        out_why: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_jrnl_vouches_try(
        heap: *mut c_void,
        index: *mut c_void,
        stamp: *const CSiftConnStamp,
        snap: *mut c_void,
        out_why: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_snap_xmin(snap: *mut c_void) -> u32;
    fn sift_r3_conn_rel_is_f1_index_try(
        rel: *mut c_void,
        out_is_f1_index: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_jrnl_inserted_rows_try(
        heap: *mut c_void,
        index: *mut c_void,
        from: *const CSiftConnStamp,
        out_rows: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_jrnl_changed_try(
        heap: *mut c_void,
        index: *mut c_void,
        stamp: *const CSiftConnStamp,
        snap: *mut c_void,
        cap: u32,
        heap_rows: bool,
        out_keys: *mut c_void,
        out_why: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_jrnl_unchanged_try(
        heap: *mut c_void,
        index: *mut c_void,
        stamp: *const CSiftConnStamp,
        snap: *mut c_void,
        out_ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_collect_serving_cands_try(
        parent: *mut c_void,
        key: i16,
        out_cands: *mut *mut CServingCandInfo,
        out_n: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_resolve_parent_rel_try(
        heap: *mut c_void,
        index: *mut c_void,
        spec: *const CSiftConnSpec,
        parent_out: *mut *mut c_void,
        key_out: *mut i16,
        err_kind: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_table_close_nolock_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_conn_major_of_try(
        indexoid: u32,
        out_major: *mut u16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_rel_name_try(
        oid: u32,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_format_major_try(
        index: *mut c_void,
        out_major: *mut u16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_specs_try(
        index: *mut c_void,
        out_specs: *mut *mut CSiftConnSpecs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_route_format1_precheck_try(
        heap: *mut c_void,
        index: *mut c_void,
        out_f1: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_journal_alter_try(
        heap: *mut c_void,
        index: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Pure-Rust `sift_col_repack_index_oid` (`pg_repack --only-indexes`).
///
/// # Safety
/// `name` may be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_repack_index_oid(name: *const c_char) -> u32 {
    if name.is_null() {
        return INVALID_OID;
    }
    // SAFETY: `name` is non-null and valid C string per contract.
    parse_repack_index_oid(unsafe { cstr_str(name) }).map_or(INVALID_OID, |id| id.0)
}

#[inline]
fn read_stamp(stamp: CSiftConnStamp, snap_xmin: u32) -> CSiftConnStamp {
    let mut from = stamp;
    if xid_precedes(snap_xmin, from.xmin) {
        from.xmin = snap_xmin;
    }
    from
}

/// Entrypoint for `sift_jrnl_on`.
///
/// # Safety
/// `index`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_jrnl_on(
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut on = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_jrnl_on_try(index, &mut on, eb) }
        })?;
        // SAFETY: caller provides writable `out`.
        unsafe { *out = on };
        Ok(())
    })
}

/// Entrypoint for `sift_jrnl_covers_rows`.
///
/// # Safety
/// `heap`, `index`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_jrnl_covers_rows(
    heap: *mut c_void,
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut info = CJrnlCoversInfo::default();
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_jrnl_covers_info_try(heap, index, &mut info, eb) }
        })?;
        let fmt = if info.format_major == SIFT_FORMAT2_MAJOR_ID {
            FormatMajor::F2
        } else {
            FormatMajor::F1
        };
        let covers = jrnl_covers_rows(
            info.index_ready,
            info.indisvalid,
            info.indislive,
            info.is_col_index,
            info.is_partial,
            info.jrnl_on,
            fmt,
            info.track_ctid,
            info.key_not_null_validated,
        );
        // SAFETY: caller provides writable `out`.
        unsafe { *out = covers };
        Ok(())
    })
}

/// Entrypoint for `sift_jrnl_take`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_jrnl_take(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    stamp: *mut CSiftConnStamp,
    out_why: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut why = SIFT_CONN_OK;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_jrnl_take_try(heap, index, snap, stamp, &mut why, eb) }
        })?;
        // SAFETY: caller provides writable `out_why`.
        unsafe { *out_why = why };
        Ok(())
    })
}

/// Entrypoint for `sift_jrnl_vouches`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_jrnl_vouches(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const CSiftConnStamp,
    snap: *mut c_void,
    out_why: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut why = SIFT_CONN_OK;
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_conn_jrnl_vouches_try(heap, index, stamp, snap, &mut why, eb)
        })?;
        // SAFETY: caller provides writable `out_why`.
        unsafe { *out_why = why };
        Ok(())
    })
}

/// Entrypoint for `sift_scope_journal_read_stamp`.
///
/// # Safety
/// `rel`, `stamp`, `snap`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_journal_read_stamp(
    rel: *mut c_void,
    stamp: *const CSiftConnStamp,
    snap: *mut c_void,
    out: *mut CSiftConnStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut is_f1_index = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_rel_is_f1_index_try(rel, &mut is_f1_index, eb) }
        })?;
        // SAFETY: `stamp` and `snap` are valid non-null PG pointers.
        let s = unsafe { *stamp };
        // SAFETY: `snap` is a valid PG Snapshot.
        let xmin = unsafe { sift_r3_conn_snap_xmin(snap) };
        let res = scope_journal_read_stamp(
            is_f1_index,
            if is_f1_index {
                FormatMajor::F1
            } else {
                FormatMajor::F2
            },
            ConnStamp {
                lineage: s.lineage,
                xmin: s.xmin,
                reserved: s.reserved,
            },
            xmin,
        );
        // SAFETY: caller provides writable `out`.
        unsafe {
            *out = CSiftConnStamp {
                lineage: res.lineage,
                xmin: res.xmin,
                reserved: res.reserved,
            };
        }
        Ok(())
    })
}

/// Entrypoint for `sift_jrnl_inserted_rows`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_jrnl_inserted_rows(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const CSiftConnStamp,
    snap: *mut c_void,
    out_rows: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `stamp` and `snap` are valid non-null pointers.
        let from = read_stamp(unsafe { *stamp }, unsafe { sift_r3_conn_snap_xmin(snap) });
        let mut rows = 0u64;
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_conn_jrnl_inserted_rows_try(heap, index, &from, &mut rows, eb)
        })?;
        // SAFETY: caller provides writable `out_rows`.
        unsafe { *out_rows = rows };
        Ok(())
    })
}

/// Entrypoint for `sift_jrnl_changed`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_jrnl_changed(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const CSiftConnStamp,
    snap: *mut c_void,
    cap: u32,
    heap_rows: bool,
    out_keys: *mut c_void,
    out_why: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut why = SIFT_CONN_OK;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_conn_jrnl_changed_try(
                    heap, index, stamp, snap, cap, heap_rows, out_keys, &mut why, eb,
                )
            }
        })?;
        // SAFETY: caller provides writable `out_why`.
        unsafe { *out_why = why };
        Ok(())
    })
}

/// Entrypoint for `sift_jrnl_unchanged`.
///
/// # Safety
/// `heap`, `index`, `snap`, `out_ok`, and `err` must be valid; `stamp` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_jrnl_unchanged(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const CSiftConnStamp,
    snap: *mut c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if stamp.is_null() {
            // SAFETY: caller provides writable `out_ok`.
            unsafe { *out_ok = true };
            return Ok(());
        }
        let mut ok = false;
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_conn_jrnl_unchanged_try(heap, index, stamp, snap, &mut ok, eb)
        })?;
        // SAFETY: caller provides writable `out_ok`.
        unsafe { *out_ok = ok };
        Ok(())
    })
}

fn serving_index_impl(
    parent: *mut c_void,
    key: i16,
    want_major: u16,
) -> Result<u32, sift_host::SiftError> {
    let mut raw: *mut CServingCandInfo = ptr::null_mut();
    let mut n: c_int = 0;
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe {
        sift_r3_conn_collect_serving_cands_try(parent, key, &mut raw, &mut n, eb)
    })?;
    let mut cands: Vec<ParentIndexCandidate> = Vec::new();
    if !raw.is_null() && n > 0 {
        // SAFETY: `raw` holds `n` entries from host callback.
        let slice = unsafe { core::slice::from_raw_parts(raw, n as usize) };
        for c in slice {
            let Ok(fmt) = FormatMajor::from_u16(c.in_service_major) else {
                continue;
            };
            // SAFETY: `track_changes` is valid C string or null.
            let rk = unsafe { cstr_str(c.track_changes) }.to_owned();
            let auto_or_off = rk == "auto" || rk == "ctid" || rk == "off";
            let f2_ok = if fmt == FormatMajor::F2 {
                if auto_or_off {
                    c.f2_jid_uninspected_ok && c.f2_jid_inspected_ok
                } else {
                    c.f2_jid_inspected_ok
                }
            } else if auto_or_off {
                c.f2_jid_uninspected_ok
            } else {
                true
            };
            if fmt == FormatMajor::F2 && !auto_or_off && !c.f2_jid_inspected_ok {
                continue;
            }
            cands.push(ParentIndexCandidate {
                index_oid: HostRelId(c.index_oid),
                format_major: fmt,
                is_sift_col: c.is_sift_col,
                is_ready: c.is_ready,
                is_valid: c.is_valid,
                is_quarantined: c.is_quarantined,
                track_changes: rk,
                tracked_heap_attno: if c.tracks_key {
                    Some(HostAttrNum(key))
                } else {
                    None
                },
                covers_key_column: c.covers_key_col,
                parent_track_deaf: c.parent_track_deaf,
                f2_journal_id_ok: f2_ok,
                accepts_auto_key: c.accepts_auto_key,
            });
        }
        // SAFETY: frees host-allocated buffer.
        unsafe { sift_r3_conn_pfree(raw.cast()) };
    }
    let want = if want_major == 0 {
        None
    } else {
        FormatMajor::from_u16(want_major).ok()
    };
    Ok(select_serving_index(&cands, HostAttrNum(key), want).map_or(INVALID_OID, |(oid, _)| oid.0))
}

/// Entrypoint for `sift_conn_serving_index`.
///
/// # Safety
/// `parent`, `out_oid`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_serving_index(
    parent: *mut c_void,
    key: i16,
    want_major: u16,
    out_oid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let oid = serving_index_impl(parent, key, want_major)?;
        // SAFETY: caller provides writable `out_oid`.
        unsafe { *out_oid = oid };
        Ok(())
    })
}

fn serving_parent_impl(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const CSiftConnSpec,
    parent_out: *mut *mut c_void,
    key_out: *mut i16,
    want_major: u16,
) -> Result<u32, sift_host::SiftError> {
    let mut err_kind: c_int = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_conn_resolve_parent_rel_try(
                heap,
                index,
                spec,
                parent_out,
                key_out,
                &mut err_kind,
                eb,
            )
        }
    })?;
    // SAFETY: `spec` is non-null and valid.
    let s = unsafe { &*spec };
    // SAFETY: spec strings are valid NUL-terminated C strings.
    let fk = unsafe { cstr_str(s.fk) };
    // SAFETY: spec strings are valid NUL-terminated C strings.
    let ptable = unsafe { cstr_str(s.parent_table) };
    // SAFETY: spec strings are valid NUL-terminated C strings.
    let pkey = unsafe { cstr_str(s.parent_key) };
    match err_kind {
        1 => {
            return Err(raise_pg_err(
                R3_ERR_UNDEFINED_COLUMN,
                &format!("connect: \"{fk}\" is not a column of this index"),
                None,
                Some("Name the column of the index that holds the key of the parent table."),
            ));
        }
        2 => {
            return Err(raise_pg_err(
                R3_ERR_FEATURE_NOT_SUPPORTED,
                &format!("connect: column \"{fk}\" is not an integer"),
                None,
                Some("The key of a connection is an int2, int4 or int8 column."),
            ));
        }
        3 => {
            return Err(raise_pg_err(
                R3_ERR_FEATURE_NOT_SUPPORTED,
                "connect: the parent table is the table of the index",
                None,
                Some("Name the table that this table joins."),
            ));
        }
        4 => {
            return Err(raise_pg_err(
                R3_ERR_FEATURE_NOT_SUPPORTED,
                &format!("connect: \"{ptable}\" is not a heap table"),
                None,
                Some("The parent is a plain heap table."),
            ));
        }
        5 => {
            return Err(raise_pg_err(
                R3_ERR_UNDEFINED_COLUMN,
                &format!("connect: table \"{ptable}\" has no column \"{pkey}\""),
                None,
                None,
            ));
        }
        _ => {}
    }
    // SAFETY: `parent_out` and `key_out` were populated by `sift_r3_conn_resolve_parent_rel_try`.
    let parent = unsafe { *parent_out };
    // SAFETY: `key_out` was populated by `sift_r3_conn_resolve_parent_rel_try`.
    let key = unsafe { *key_out };
    serving_index_impl(parent, key, want_major)
}

fn route_parent_impl(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const CSiftConnSpec,
    parent_out: *mut *mut c_void,
    want_major: u16,
) -> Result<u32, sift_host::SiftError> {
    let mut key: i16 = 0;
    let pidx = serving_parent_impl(heap, index, spec, parent_out, &mut key, want_major)?;
    if pidx != INVALID_OID {
        return Ok(pidx);
    }
    // SAFETY: `parent_out` was populated by `serving_parent_impl`.
    let parent = unsafe { *parent_out };
    fn fetch_rel_name_and_major(oid: u32) -> Result<(String, u16), sift_host::SiftError> {
        let mut rname: *mut c_char = ptr::null_mut();
        let mut maj: u16 = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_rel_name_try(oid, &mut rname, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_major_of_try(oid, &mut maj, eb) }
        })?;
        // SAFETY: `rname` is valid C string or null.
        Ok((unsafe { cstr_str(rname) }.to_owned(), maj))
    }

    if want_major != 0 {
        let other = serving_index_impl(parent, key, 0)?;
        if other != INVALID_OID {
            let (pname, maj) = fetch_rel_name_and_major(other)?;
            return Err(raise_pg_err(
                R3_ERR_FEATURE_NOT_SUPPORTED,
                &format!(
                    "connect: index \"{pname}\" is in format major {maj}, and the index that connects to it is built in format major {want_major}"
                ),
                None,
                Some(
                    "REINDEX the parent index, then this one: a connection joins two indexes of one format.",
                ),
            ));
        }
    }
    // SAFETY: `spec` is non-null and valid.
    let s = unsafe { &*spec };
    // SAFETY: spec strings are valid C strings.
    let ptable = unsafe { cstr_str(s.parent_table) };
    // SAFETY: spec strings are valid C strings.
    let pkey = unsafe { cstr_str(s.parent_key) };
    Err(raise_pg_err(
        R3_ERR_UNDEFINED_OBJECT,
        &format!("connect: table \"{ptable}\" has no sift_col index that tracks \"{pkey}\""),
        None,
        Some(&format!(
            "CREATE INDEX .. ON {ptable} USING sift_col ({pkey}, ...) with track_changes naming {pkey} (the default for a primary key)."
        )),
    ))
}

/// Entrypoint for `sift_conn_parents`.
///
/// # Safety
/// `heap`, `index`, `out`, `out_n`, and `err` must be valid; `specs` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_parents(
    heap: *mut c_void,
    index: *mut c_void,
    specs: *const CSiftConnSpecs,
    out: *mut CSiftConnParent,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if specs.is_null() {
            // SAFETY: caller provides writable `out_n`.
            unsafe { *out_n = 0 };
            return Ok(());
        }
        let mut major = 0u16;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_format_major_try(index, &mut major, eb) }
        })?;
        // SAFETY: `specs` is non-null and valid.
        let sp = unsafe { &*specs };
        let count = (sp.n.max(0) as usize).min(8);
        let mut refs: Vec<CSiftConnParent> = Vec::with_capacity(count);
        for spec_ptr in &sp.c[..count] {
            let mut parent: *mut c_void = ptr::null_mut();
            let pidx = route_parent_impl(heap, index, *spec_ptr, &mut parent, major)?;
            // SAFETY: `parent` is a valid open PG `Relation`.
            let table_oid = unsafe { sift_r3_conn_rel_oid(parent) };
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_conn_table_close_nolock_try(parent, eb) }
            })?;
            if !refs.iter().any(|r| r.index == pidx) {
                refs.push(CSiftConnParent {
                    table: table_oid,
                    index: pidx,
                    spec: *spec_ptr,
                });
            }
        }
        refs.sort_by(|a, b| a.table.cmp(&b.table).then_with(|| a.index.cmp(&b.index)));
        for (i, item) in refs.iter().enumerate() {
            // SAFETY: `out` has capacity for at least `specs->n` elements.
            unsafe { *out.add(i) = *item };
        }
        // SAFETY: caller provides writable `out_n`.
        unsafe { *out_n = refs.len() as c_int };
        Ok(())
    })
}

/// Entrypoint for `sift_conn_route_serving`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_route_serving(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const CSiftConnSpec,
    parent_out: *mut *mut c_void,
    out_oid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut major = 0u16;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_format_major_try(index, &mut major, eb) }
        })?;
        let mut key: i16 = 0;
        let pidx = serving_parent_impl(heap, index, spec, parent_out, &mut key, major)?;
        // SAFETY: caller provides writable `out_oid`.
        unsafe { *out_oid = pidx };
        Ok(())
    })
}

fn any_parent_check(
    heap: *mut c_void,
    index: *mut c_void,
    want_major: u16,
    check_f1: bool,
) -> Result<bool, sift_host::SiftError> {
    let mut specs: *mut CSiftConnSpecs = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_conn_specs_try(index, &mut specs, eb) }
    })?;
    if specs.is_null() {
        return Ok(false);
    }
    struct SpecsGuard(*mut CSiftConnSpecs);
    impl Drop for SpecsGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: frees specs returned by `sift_conn_specs`.
                unsafe { sift_conn_specs_free(self.0) };
            }
        }
    }
    let _guard = SpecsGuard(specs);
    // SAFETY: `specs` is valid non-null pointer.
    let sp = unsafe { &*specs };
    let count = (sp.n.max(0) as usize).min(8);
    for spec_ptr in &sp.c[..count] {
        let mut parent: *mut c_void = ptr::null_mut();
        let pidx = route_parent_impl(heap, index, *spec_ptr, &mut parent, want_major)?;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_table_close_nolock_try(parent, eb) }
        })?;
        if check_f1 {
            let mut maj = 0u16;
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_conn_major_of_try(pidx, &mut maj, eb) }
            })?;
            if maj == SIFT_FORMAT1_MAJOR {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Entrypoint for `sift_conn_route_format1`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_route_format1(
    heap: *mut c_void,
    index: *mut c_void,
    out_f1: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut f1 = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_route_format1_precheck_try(heap, index, &mut f1, eb) }
        })?;
        if !f1 {
            f1 = any_parent_check(heap, index, 0, true)?;
        }
        // SAFETY: caller provides writable `out_f1`.
        unsafe { *out_f1 = f1 };
        Ok(())
    })
}

/// Entrypoint for `sift_conn_route_check_parents`.
///
/// # Safety
/// `heap`, `index`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_route_check_parents(
    heap: *mut c_void,
    index: *mut c_void,
    major: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let _ = any_parent_check(heap, index, major, false)?;
        Ok(())
    })
}

/// Entrypoint for `sift_conn_route_alter`.
///
/// # Safety
/// `heap`, `index`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_route_alter(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut major = 0u16;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_format_major_try(index, &mut major, eb) }
        })?;
        let _ = any_parent_check(heap, index, major, false)?;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_conn_journal_alter_try(heap, index, eb) }
        })?;
        Ok(())
    })
}

use crate::r3_col_ffi::pg_prim::{
    sift_cpg_pfree as sift_r3_conn_pfree, sift_cpg_rel_oid as sift_r3_conn_rel_oid,
};
