//! Format 1 row-key validation, unique-key discovery, and dead-key sharing (`src/col/f1/rowkey.c`).

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_host::SiftError;

use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    NO_LOCK, call3, call3_infallible, list_free, list_len, list_nth_oid, opt_str, pg_notice,
    rel_meta_info, xid_op,
};
use crate::r3_f1_bm_ffi::root::a3_rk_tl::{DeadKeysReq, rk_add_point_tid_rs, rk_check_column_rs};
use crate::r3_f1_bm_ffi::root::am::{sift_col_format_minor, stmt_cid_impl};
use crate::r3_f1_bm_ffi::track::{INVALID_OID, sift_col_track_ctid};

use crate::r3_f1_bm_ffi::abi::SIFT_COL_FORMAT_PRESENCE;
const DEAD_SHARE_MAX: usize = 256 * 1024;

struct DeadShareState {
    registered: bool,
    heap: u32,
    uoid: u32,
    old: *mut c_void,
    cid: u32,
    sub: u32,
    whole: bool,
    keys: Vec<u64>,
}

impl DeadShareState {
    const fn new() -> Self {
        Self {
            registered: false,
            heap: INVALID_OID,
            uoid: INVALID_OID,
            old: ptr::null_mut(),
            cid: 0,
            sub: 0,
            whole: false,
            keys: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.whole = false;
        self.heap = INVALID_OID;
        self.keys.clear();
    }
}

struct SyncDeadShare(UnsafeCell<DeadShareState>);
// SAFETY: Postgres backend is single-threaded.
unsafe impl Sync for SyncDeadShare {}

static DEAD_SHARE: SyncDeadShare = SyncDeadShare(UnsafeCell::new(DeadShareState::new()));

fn cstr_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        return b"";
    }
    // SAFETY: caller guarantees NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_bytes()
}

pub(crate) fn row_key_on_impl(index: *mut c_void) -> bool {
    let b = cstr_bytes(unsafe { opt_str(index, 0) });
    !b.is_empty() && b != b"off" && b != b"auto" && b != b"ctid"
}

fn parse_u32_decimal(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut val: u64 = 0;
    for &ch in bytes {
        if !ch.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u64::from(ch - b'0'))?;
    }
    if val == 0 || val > u64::from(u32::MAX) {
        return None;
    }
    Some(val as u32)
}

pub(crate) unsafe fn unique_key_att_impl(index_oid: u32) -> Result<(i16, bool), SiftError> {
    let mut r = SiftF1APgReq::sub(0).u(0, index_oid).b(0, true);
    unsafe { call3(3, &mut r)? };
    Ok((r.i32s[2] as i16, r.b[2]))
}

pub(crate) unsafe fn unique_on_impl(
    heap: *mut c_void,
    att: i16,
    primary_only: bool,
    pk_out: &mut i16,
) -> Result<u32, SiftError> {
    let mut r_il = SiftF1APgReq::sub(7).p(0, heap);
    unsafe { call3(2, &mut r_il)? };
    let oids = r_il.p[1];
    let n = unsafe { list_len(oids) };
    let mut found = INVALID_OID;
    let res = (|| -> Result<(), SiftError> {
        for i in 0..n {
            let ioid = unsafe { list_nth_oid(oids, i) };
            let (key, primary) = unsafe { unique_key_att_impl(ioid)? };
            if key == 0 || (primary_only && !primary) {
                continue;
            }
            if primary {
                *pk_out = key;
            }
            if found == INVALID_OID && (att == 0 || key == att) {
                found = ioid;
            }
        }
        Ok(())
    })();
    unsafe { list_free(oids) };
    res?;
    Ok(found)
}

pub(crate) unsafe fn row_key_notnull_impl(heap: *mut c_void, att: i16) -> Result<bool, SiftError> {
    let mut r = SiftF1APgReq::sub(i32::from(att)).p(0, heap);
    unsafe { call3(4, &mut r)? };
    Ok(r.b[0])
}

pub(crate) unsafe fn row_key_unique_impl(heap: *mut c_void, att: i16) -> Result<u32, SiftError> {
    let mut pk = 0i16;
    unsafe { unique_on_impl(heap, att, false, &mut pk) }
}

fn repack_copy_impl(heap: *mut c_void) -> Result<bool, SiftError> {
    let meta = unsafe { rel_meta_info(heap)? };
    let name = cstr_bytes(meta.name);
    let nspname = cstr_bytes(meta.nspname);
    if nspname == b"repack" && name.starts_with(b"table_") {
        return Ok(true);
    }
    if let Some(rest) = name.strip_prefix(b"tmp_")
        && let Some(oid) = parse_u32_decimal(rest)
        && oid != meta.oid
    {
        let mut r = SiftF1APgReq::sub(1).u(0, oid).u(1, meta.nsp);
        unsafe { call3(0, &mut r)? };
        return Ok(r.b[0]);
    }
    Ok(false)
}

pub(crate) fn row_key_why_impl(
    heap: *mut c_void,
    index: *mut c_void,
    pk_out: &mut i16,
) -> Result<*const c_char, SiftError> {
    *pk_out = 0;
    let _ = unsafe { unique_on_impl(heap, 0, true, pk_out)? };
    if *pk_out == 0 {
        return Ok(c"the table has no one-column primary key".as_ptr());
    }
    let imeta = unsafe { rel_meta_info(index)? };
    let mut holds = false;
    for i in 0..(imeta.nkeyatts.max(0) as usize) {
        if unsafe { *imeta.indkey.add(i) } == *pk_out {
            holds = true;
            break;
        }
    }
    if !holds {
        return Ok(c"the index lacks the primary key column".as_ptr());
    }
    if cstr_bytes(unsafe { opt_str(index, 1) }) == b"off" {
        return Ok(c"point_tid_columns is off".as_ptr());
    }
    let mut r_df = SiftF1APgReq::sub(2).p(0, heap);
    unsafe { call3(2, &mut r_df)? };
    let why: *const c_char = r_df.p[1].cast();
    if !why.is_null() {
        let wb = cstr_bytes(why);
        if wb.windows(9).any(|w| w == b"extension") {
            return Ok(c"the extension is not updated yet".as_ptr());
        }
        return Ok(c"the table is a subscription target".as_ptr());
    }
    if sift_col_format_minor.load(Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE) {
        return Ok(c"sift.col_format_minor is below 15".as_ptr());
    }
    Ok(ptr::null())
}

pub(crate) unsafe fn index_attno_in_impl(
    index: *mut c_void,
    att: c_int,
    rel: *mut c_void,
) -> Result<i16, SiftError> {
    let imeta = unsafe { rel_meta_info(index)? };
    let rmeta = unsafe { rel_meta_info(rel)? };
    let hatt = unsafe { *imeta.indkey.add((att - 1) as usize) };
    if rmeta.oid == imeta.indrelid || hatt == 0 {
        return Ok(hatt);
    }
    let mut r_nm = SiftF1APgReq::sub(1)
        .u(0, imeta.indrelid)
        .i(2, i32::from(hatt))
        .b(0, false);
    unsafe { call3(2, &mut r_nm)? };
    let mut r_an = SiftF1APgReq::sub(10).u(0, rmeta.oid).p(0, r_nm.p[1]);
    unsafe { call3(2, &mut r_an)? };
    Ok(r_an.i32s[2] as i16)
}

pub(crate) unsafe fn row_key_attno_impl(
    index: *mut c_void,
    rel: *mut c_void,
) -> Result<i16, SiftError> {
    let mut r_cr = SiftF1APgReq::sub(2).p(0, index);
    unsafe { call3(5, &mut r_cr)? };
    unsafe { index_attno_in_impl(index, r_cr.i32s[2], rel) }
}

/* ---- Internal Dead-Share Helpers (zero C micro-FFIs) ---- */

pub(crate) fn dead_share_reset_impl() {
    unsafe { (*DEAD_SHARE.0.get()).reset() };
}

pub(crate) fn dead_share_get_impl(
    heap_oid: u32,
    uoid: u32,
    old_rows: *mut c_void,
    cid: u32,
    sub: u32,
    out_keys: &mut *const u64,
    out_n: &mut c_int,
) -> bool {
    let ds = unsafe { &*DEAD_SHARE.0.get() };
    if ds.whole
        && ds.heap == heap_oid
        && ds.uoid == uoid
        && ds.old == old_rows
        && ds.cid == cid
        && ds.sub == sub
    {
        *out_keys = ds.keys.as_ptr();
        *out_n = ds.keys.len() as c_int;
        return true;
    }
    false
}

pub(crate) fn dead_share_begin_impl() -> Result<(), SiftError> {
    let ds = unsafe { &mut *DEAD_SHARE.0.get() };
    if !ds.registered {
        let mut r = SiftF1APgReq::sub(3);
        unsafe { call3(9, &mut r)? };
        ds.registered = true;
    }
    ds.reset();
    Ok(())
}

pub(crate) fn dead_share_push_impl(key: u64) -> bool {
    let ds = unsafe { &mut *DEAD_SHARE.0.get() };
    if ds.keys.len() >= DEAD_SHARE_MAX {
        return false;
    }
    ds.keys.push(key);
    true
}

pub(crate) fn dead_share_finish_impl(
    keep: bool,
    heap_oid: u32,
    uoid: u32,
    old_rows: *mut c_void,
    cid: u32,
    sub: u32,
) {
    let ds = unsafe { &mut *DEAD_SHARE.0.get() };
    if keep && heap_oid != INVALID_OID {
        ds.heap = heap_oid;
        ds.uoid = uoid;
        ds.old = old_rows;
        ds.cid = cid;
        ds.sub = sub;
        ds.whole = true;
    } else {
        ds.reset();
    }
}

/* ---- Direct PostgreSQL C-ABI entrypoints ---- */

/// Public C entrypoint `sift_col_row_key_on`.
///
/// # Safety
/// `index` must be a valid open relation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_row_key_on(index: *mut c_void) -> bool {
    row_key_on_impl(index)
}

/// Public C entrypoint `sift_col_track_on`.
///
/// # Safety
/// `index` must be a valid open relation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_on(index: *mut c_void) -> bool {
    if unsafe { crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(index) } {
        return false;
    }
    row_key_on_impl(index) || unsafe { sift_col_track_ctid(index) }
}

/// Public C entrypoint `sift_col_unique_key_att`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unique_key_att(index_oid: u32, primary: *mut bool) -> i16 {
    let mut att = 0i16;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let (a, prim) = unique_key_att_impl(index_oid)?;
                att = a;
                if !primary.is_null() {
                    *primary = prim;
                }
                Ok(())
            })
        });
    }
    att
}

/// Public C entrypoint `sift_col_row_key_notnull`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_row_key_notnull(heap: *mut c_void, att: i16) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                ok = row_key_notnull_impl(heap, att)?;
                Ok(())
            })
        });
    }
    ok
}

/// Public C entrypoint `sift_col_row_key_unique`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_row_key_unique(heap: *mut c_void, att: i16) -> u32 {
    let mut oid = INVALID_OID;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                oid = row_key_unique_impl(heap, att)?;
                Ok(())
            })
        });
    }
    oid
}

/// Public C entrypoint `sift_col_primary_key`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_primary_key(heap: *mut c_void, pk: *mut i16) -> u32 {
    let mut oid = INVALID_OID;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut p = 0i16;
                oid = unique_on_impl(heap, 0, true, &mut p)?;
                if !pk.is_null() {
                    *pk = p;
                }
                Ok(())
            })
        });
    }
    oid
}

pub(crate) unsafe fn sift_rs_col_repack_origin(
    rel: *mut c_void,
    out: *mut u32,
    eb: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    crate::ffi_guard!(eb, {
        let meta = unsafe { rel_meta_info(rel)? };
        let prefix: &[u8] = if meta.relkind as u8 == b'i' {
            b"index_"
        } else {
            b"table_"
        };
        let nspname = unsafe { cstr_bytes(meta.nspname) };
        let name = unsafe { cstr_bytes(meta.name) };
        let oid = if nspname == b"repack" {
            name.strip_prefix(prefix)
                .and_then(parse_u32_decimal)
                .unwrap_or(INVALID_OID)
        } else {
            INVALID_OID
        };
        // SAFETY: caller provides valid out pointer.
        unsafe { *out = oid };
        Ok(())
    })
}

/// Public C entrypoint `sift_col_repack_origin`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_repack_origin(rel: *mut c_void) -> u32 {
    let mut oid = INVALID_OID;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_repack_origin(rel, &mut oid, eb)
        });
    }
    oid
}

/// Public C entrypoint `sift_col_row_key_check`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_row_key_check(index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                if !row_key_on_impl(index) {
                    return Ok(());
                }
                let mut r_hb = SiftF1APgReq::sub(3).p(0, index).p(
                    2,
                    c"check its track_changes column".as_ptr().cast_mut().cast(),
                );
                call3(2, &mut r_hb)?;
                let heap = r_hb.p[1];
                let res = (|| -> Result<(), SiftError> {
                    let mut rk_vec = cstr_bytes(opt_str(index, 0)).to_vec();
                    rk_vec.push(0);
                    let repack = repack_copy_impl(heap)?;
                    rk_check_column_rs(heap, index, rk_vec.as_ptr().cast(), false, repack)
                })();
                let mut r_cl = SiftF1APgReq::sub(7).p(0, heap).i(2, NO_LOCK);
                call3_infallible(8, &mut r_cl);
                res
            })
        });
    }
}

/// Public C entrypoint `sift_col_row_key_why`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_row_key_why(
    heap: *mut c_void,
    index: *mut c_void,
    pk: *mut i16,
) -> *const c_char {
    let mut why = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut p = 0i16;
                why = row_key_why_impl(heap, index, &mut p)?;
                if !pk.is_null() {
                    *pk = p;
                }
                Ok(())
            })
        });
    }
    why
}

pub(crate) unsafe fn row_key_prepare_impl(
    heap: *mut c_void,
    index: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let rk_orig = cstr_bytes(opt_str(index, 0)).to_vec();
        if rk_orig.is_empty() || rk_orig == b"off" {
            return Ok(());
        }
        let mut rk_cstr = rk_orig.clone();
        rk_cstr.push(0);

        if rk_orig == b"auto" {
            let mut pk = 0i16;
            if !row_key_why_impl(heap, index, &mut pk)?.is_null() {
                return Ok(());
            }
            let hmeta = rel_meta_info(heap)?;
            let mut r_nm = SiftF1APgReq::sub(1)
                .u(0, hmeta.oid)
                .i(2, i32::from(pk))
                .b(0, false);
            call3(2, &mut r_nm)?;
            let mut r_set = SiftF1APgReq::sub(16)
                .p(0, index)
                .p(2, c"track_changes".as_ptr().cast_mut().cast())
                .p(3, r_nm.p[1]);
            call3(2, &mut r_set)?;
            rk_cstr = cstr_bytes(opt_str(index, 0)).to_vec();
            rk_cstr.push(0);
        } else if sift_col_format_minor.load(Ordering::Relaxed)
            < i32::from(SIFT_COL_FORMAT_PRESENCE)
        {
            let imeta = rel_meta_info(index)?;
            let inm = CStr::from_ptr(imeta.name).to_str().unwrap_or("");
            pg_notice(
                &format!(
                    "sift_col index \"{inm}\" does not track changes: sift.col_format_minor is below 15"
                ),
                None,
                Some(
                    "Raise sift.col_format_minor to 15 or more to track changes, or write WITH (track_changes = 'off').",
                ),
            )?;
            let mut r_set = SiftF1APgReq::sub(16)
                .p(0, index)
                .p(2, c"track_changes".as_ptr().cast_mut().cast())
                .p(3, c"off".as_ptr().cast_mut().cast());
            return call3(2, &mut r_set);
        }

        if rk_cstr.as_slice() == b"ctid\0" {
            return Ok(());
        }
        let repack = repack_copy_impl(heap)?;
        rk_check_column_rs(heap, index, rk_cstr.as_ptr().cast(), true, repack)?;
        rk_add_point_tid_rs(index, rk_cstr.as_ptr().cast())
    }
}

/// Public C entrypoint `sift_col_row_key_prepare`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_row_key_prepare(heap: *mut c_void, index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { row_key_prepare_impl(heap, index) })
        });
    }
}

/// Public C entrypoint `sift_col_index_attno_in`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_attno_in(
    index: *mut c_void,
    att: c_int,
    rel: *mut c_void,
) -> i16 {
    let mut out = 0i16;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = index_attno_in_impl(index, att, rel)?;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_col_row_key_attno`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_row_key_attno(index: *mut c_void, rel: *mut c_void) -> i16 {
    let mut out = 0i16;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = row_key_attno_impl(index, rel)?;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_col_track_old_keys`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_old_keys(
    index: *mut c_void,
    heap: *mut c_void,
    old_rel: *mut c_void,
    old_rows: *mut c_void,
    tombstone: bool,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut dk = DeadKeysReq {
                    index,
                    heap,
                    old_rel,
                    old_rows,
                    cid: stmt_cid_impl()?,
                    sub: xid_op(2)?,
                    tombstone,
                };
                let mut r_q = SiftF1APgReq::sub(1)
                    .p(0, index)
                    .p(1, (&raw mut dk).cast())
                    .i(2, 1);
                call3(15, &mut r_q)
            })
        });
    }
}
