//! Format 1 row-key option validation, prepare & old-key tombstoning (`src/col/f1/rowkey.c` cutover).

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f1_bm_ffi::abi::SIFT_COL_FORMAT_PRESENCE;
use crate::r3_f1_bm_ffi::track::{INVALID_OID, oid_is_valid};

const DEAD_SHARE_MAX: usize = 4 << 20;

struct DeadShareState {
    registered: bool,
    heap: u32,
    uoid: u32,
    old: *mut c_void,
    cid: u32,
    sub: u32,
    keys: Vec<u64>,
    whole: bool,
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
            keys: Vec::new(),
            whole: false,
        }
    }

    fn reset(&mut self) {
        self.heap = INVALID_OID;
        self.uoid = INVALID_OID;
        self.old = ptr::null_mut();
        self.cid = 0;
        self.sub = 0;
        self.keys.clear();
        self.whole = false;
    }
}

struct SyncDeadShare(UnsafeCell<DeadShareState>);
// SAFETY: Postgres backend is single-threaded.
unsafe impl Sync for SyncDeadShare {}

static DEAD_SHARE: SyncDeadShare = SyncDeadShare(UnsafeCell::new(DeadShareState::new()));

unsafe extern "C" {
    fn sift_r3_rk_opt_row_key(index: *mut c_void) -> *const c_char;
    fn sift_r3_rk_opt_point_tid(index: *mut c_void) -> *const c_char;
    fn sift_col_track_ctid(index: *mut c_void) -> bool;
    fn sift_r3_rk_format_minor() -> c_int;
    fn sift_r3_rk_unique_key_att(
        index_oid: u32,
        out_att: *mut i16,
        out_primary: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_unique_on(
        heap: *mut c_void,
        att: i16,
        primary_only: bool,
        out_pk: *mut i16,
        out_oid: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_notnull(
        heap: *mut c_void,
        att: i16,
        out_ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_rel_meta(
        rel: *mut c_void,
        out_oid: *mut u32,
        out_relkind: *mut c_char,
        out_nsp: *mut u32,
        out_name: *mut *const c_char,
        out_nspname: *mut *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_rel_is_table_in_nsp(
        oid: u32,
        nsp: u32,
        out_yes: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_index_holds_att(index: *mut c_void, att: i16) -> bool;
    fn sift_r3_rk_track_deaf(
        heap: *mut c_void,
        out_why: *mut *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_check_column(
        heap: *mut c_void,
        index: *mut c_void,
        name: *const c_char,
        build: bool,
        repack: bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_open_heap_check(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_rk_set_auto_key(
        heap: *mut c_void,
        index: *mut c_void,
        pk: i16,
        out_rk: *mut *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_notice_minor_off(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_rk_add_point_tid(
        index: *mut c_void,
        rk: *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_index_attno_in(
        index: *mut c_void,
        att: c_int,
        rel: *mut c_void,
        out_att: *mut i16,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_row_key_attno(
        index: *mut c_void,
        rel: *mut c_void,
        out_att: *mut i16,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_rk_register_dead_share_reset(eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_rk_track_old_keys_exec(
        index: *mut c_void,
        heap: *mut c_void,
        old_rel: *mut c_void,
        old_rows: *mut c_void,
        tombstone: bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

fn cstr_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        return b"";
    }
    // SAFETY: caller guarantees NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_bytes()
}

pub(crate) fn row_key_on_impl(index: *mut c_void) -> bool {
    // SAFETY: `index` is valid.
    let b = cstr_bytes(unsafe { sift_r3_rk_opt_row_key(index) });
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

struct RkRelMeta {
    relid: u32,
    relkind: c_char,
    nsp: u32,
    name_p: *const c_char,
    nsp_p: *const c_char,
}

fn read_rk_rel_meta(rel: *mut c_void) -> Result<RkRelMeta, SiftError> {
    let mut m = RkRelMeta {
        relid: INVALID_OID,
        relkind: 0,
        nsp: INVALID_OID,
        name_p: ptr::null(),
        nsp_p: ptr::null(),
    };
    crate::guard::host_try(|eb| {
        // SAFETY: `rel` is valid.
        unsafe {
            sift_r3_rk_rel_meta(
                rel,
                &mut m.relid,
                &mut m.relkind,
                &mut m.nsp,
                &mut m.name_p,
                &mut m.nsp_p,
                eb,
            )
        }
    })?;
    Ok(m)
}

fn repack_copy_impl(heap: *mut c_void) -> Result<bool, SiftError> {
    let RkRelMeta {
        relid,
        relkind: _,
        nsp,
        name_p,
        nsp_p,
    } = read_rk_rel_meta(heap)?;
    let name = cstr_bytes(name_p);
    let nspname = cstr_bytes(nsp_p);
    if nspname == b"repack" && name.starts_with(b"table_") {
        return Ok(true);
    }
    if let Some(rest) = name.strip_prefix(b"tmp_")
        && let Some(oid) = parse_u32_decimal(rest)
        && oid != relid
    {
        let mut yes = false;
        crate::guard::host_try(|eb2| {
            // SAFETY: checks relkind == RELKIND_RELATION and matching namespace.
            unsafe { sift_r3_rk_rel_is_table_in_nsp(oid, nsp, &mut yes, eb2) }
        })?;
        return Ok(yes);
    }
    Ok(false)
}

fn row_key_why_impl(
    heap: *mut c_void,
    index: *mut c_void,
    pk_out: &mut i16,
) -> Result<*const c_char, SiftError> {
    *pk_out = 0;
    let mut pk_oid = INVALID_OID;
    crate::guard::host_try(|eb| {
        // SAFETY: `heap` is valid.
        unsafe { sift_r3_rk_unique_on(heap, 0, true, pk_out, &mut pk_oid, eb) }
    })?;
    if *pk_out == 0 {
        return Ok(c"the table has no one-column primary key".as_ptr());
    }
    // SAFETY: `index` is valid.
    if !unsafe { sift_r3_rk_index_holds_att(index, *pk_out) } {
        return Ok(c"the index lacks the primary key column".as_ptr());
    }
    // SAFETY: `index` is valid.
    if cstr_bytes(unsafe { sift_r3_rk_opt_point_tid(index) }) == b"off" {
        return Ok(c"point_tid_columns is off".as_ptr());
    }
    let mut why: *const c_char = ptr::null();
    crate::guard::host_try(|eb2| {
        // SAFETY: `heap` is valid.
        unsafe { sift_r3_rk_track_deaf(heap, &mut why, eb2) }
    })?;
    if !why.is_null() {
        let wb = cstr_bytes(why);
        if wb.windows(9).any(|w| w == b"extension") {
            return Ok(c"the extension is not updated yet".as_ptr());
        }
        return Ok(c"the table is a subscription target".as_ptr());
    }
    // SAFETY: reads format minor GUC.
    if unsafe { sift_r3_rk_format_minor() } < i32::from(SIFT_COL_FORMAT_PRESENCE) {
        return Ok(c"sift.col_format_minor is below 15".as_ptr());
    }
    Ok(ptr::null())
}

/// # Safety
/// `index` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_row_key_on(index: *mut c_void) -> bool {
    row_key_on_impl(index)
}

/// # Safety
/// `index` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_on(index: *mut c_void) -> bool {
    // SAFETY: `index` is valid; avoid reading block 0 of a quarantined index.
    if unsafe { crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(index) } {
        return false;
    }
    row_key_on_impl(index) || unsafe { sift_col_track_ctid(index) }
}

/// # Safety
/// `primary_out`, `att_out`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_unique_key_att(
    index_oid: u32,
    primary_out: *mut bool,
    att_out: *mut i16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut att: i16 = 0;
        let mut prim = false;
        crate::guard::host_try(|heb| {
            // SAFETY: looks up `INDEXRELID` syscache.
            unsafe { sift_r3_rk_unique_key_att(index_oid, &mut att, &mut prim, heb) }
        })?;
        // SAFETY: `att_out` is non-null; `primary_out` may be null.
        unsafe {
            *att_out = att;
            if !primary_out.is_null() {
                *primary_out = prim;
            }
        }
        Ok(())
    })
}

/// # Safety
/// `heap`, `out_ok`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_row_key_notnull(
    heap: *mut c_void,
    att: i16,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `heap` and `out_ok` are valid.
        crate::guard::host_try(|heb| unsafe { sift_r3_rk_notnull(heap, att, out_ok, heb) })
    })
}

/// # Safety
/// `heap`, `out_oid`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_row_key_unique(
    heap: *mut c_void,
    att: i16,
    out_oid: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut pk: i16 = 0;
        // SAFETY: `heap` and `out_oid` are valid.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_rk_unique_on(heap, att, false, &mut pk, out_oid, heb)
        })
    })
}

/// # Safety
/// `heap`, `pk_out`, `out_oid`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_primary_key(
    heap: *mut c_void,
    pk_out: *mut i16,
    out_oid: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `pk_out` is non-null.
        unsafe { *pk_out = 0 };
        // SAFETY: `heap`, `pk_out`, `out_oid` are valid.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_rk_unique_on(heap, 0, true, pk_out, out_oid, heb)
        })
    })
}

/// # Safety
/// `rel`, `out_oid`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_repack_origin(
    rel: *mut c_void,
    out_oid: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let RkRelMeta {
            relid: _,
            relkind,
            nsp: _,
            name_p,
            nsp_p,
        } = read_rk_rel_meta(rel)?;
        let prefix: &[u8] = if relkind as u8 == b'i' {
            b"index_"
        } else {
            b"table_"
        };
        let nspname = cstr_bytes(nsp_p);
        let name = cstr_bytes(name_p);
        let oid = if nspname == b"repack" {
            name.strip_prefix(prefix)
                .and_then(parse_u32_decimal)
                .unwrap_or(INVALID_OID)
        } else {
            INVALID_OID
        };
        // SAFETY: `out_oid` is non-null.
        unsafe { *out_oid = oid };
        Ok(())
    })
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_row_key_check(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if !row_key_on_impl(index) {
            return Ok(());
        }
        // SAFETY: opens heap briefly, calls `sift_rs_col_row_key_check_column`, closes heap.
        crate::guard::host_try(|heb| unsafe { sift_r3_rk_open_heap_check(index, heb) })
    })
}

/// # Safety
/// `heap`, `index`, `name`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_row_key_check_column(
    heap: *mut c_void,
    index: *mut c_void,
    name: *const c_char,
    build: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let repack = repack_copy_impl(heap)?;
        // SAFETY: validates attribute coverage, NOT NULL, and unique index.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_rk_check_column(heap, index, name, build, repack, heb)
        })
    })
}

/// # Safety
/// `heap`, `index`, `pk_out`, `why_out`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_row_key_why(
    heap: *mut c_void,
    index: *mut c_void,
    pk_out: *mut i16,
    why_out: *mut *const c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut pk: i16 = 0;
        let why = row_key_why_impl(heap, index, &mut pk)?;
        // SAFETY: `pk_out` and `why_out` are non-null.
        unsafe {
            *pk_out = pk;
            *why_out = why;
        }
        Ok(())
    })
}

/// # Safety
/// `heap`, `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_row_key_prepare(
    heap: *mut c_void,
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `index` is valid.
        let rk_orig = cstr_bytes(unsafe { sift_r3_rk_opt_row_key(index) }).to_vec();
        if rk_orig.is_empty() || rk_orig == b"off" {
            return Ok(());
        }
        let mut rk_cstr: Vec<u8> = rk_orig.clone();
        rk_cstr.push(0);

        if rk_orig == b"auto" {
            let mut pk: i16 = 0;
            if !row_key_why_impl(heap, index, &mut pk)?.is_null() {
                return Ok(());
            }
            let mut new_rk: *const c_char = ptr::null();
            crate::guard::host_try(|heb| {
                // SAFETY: sets `track_changes` option to primary key column name.
                unsafe { sift_r3_rk_set_auto_key(heap, index, pk, &mut new_rk, heb) }
            })?;
            rk_cstr = cstr_bytes(new_rk).to_vec();
            rk_cstr.push(0);
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_rk_format_minor`.
        } else if unsafe { sift_r3_rk_format_minor() } < i32::from(SIFT_COL_FORMAT_PRESENCE) {
            // SAFETY: emits notice and sets `track_changes = 'off'`.
            return crate::guard::host_try(|heb| unsafe {
                sift_r3_rk_notice_minor_off(index, heb)
            });
        }

        if rk_cstr.as_slice() == b"ctid\0" {
            return Ok(());
        }
        let repack = repack_copy_impl(heap)?;
        crate::guard::host_try(|heb_c| {
            // SAFETY: validates column in build mode.
            unsafe {
                sift_r3_rk_check_column(
                    heap,
                    index,
                    rk_cstr.as_ptr().cast::<c_char>(),
                    true,
                    repack,
                    heb_c,
                )
            }
        })?;
        // SAFETY: ensures `rk` is in `point_tid_columns`.
        crate::guard::host_try(|heb_p| unsafe {
            sift_r3_rk_add_point_tid(index, rk_cstr.as_ptr().cast::<c_char>(), heb_p)
        })
    })
}

/// # Safety
/// `index`, `rel`, `out_att`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_index_attno_in(
    index: *mut c_void,
    att: c_int,
    rel: *mut c_void,
    out_att: *mut i16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `index`, `rel`, `out_att` are valid.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_rk_index_attno_in(index, att, rel, out_att, heb)
        })
    })
}

/// # Safety
/// `index`, `rel`, `out_att`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_row_key_attno(
    index: *mut c_void,
    rel: *mut c_void,
    out_att: *mut i16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `index`, `rel`, `out_att` are valid.
        crate::guard::host_try(|heb| unsafe { sift_r3_rk_row_key_attno(index, rel, out_att, heb) })
    })
}

/* ---- Dead-share cache callbacks (called from C `dead_keys_write` under quarantine) ---- */

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dead_share_reset() {
    // SAFETY: single-threaded backend state.
    unsafe { (*DEAD_SHARE.0.get()).reset() };
}

/// # Safety
/// `old_rows`, `out_keys`, `out_n` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dead_share_get(
    heap_oid: u32,
    uoid: u32,
    old_rows: *mut c_void,
    cid: u32,
    sub: u32,
    out_keys: *mut *const u64,
    out_n: *mut c_int,
) -> bool {
    // SAFETY: single-threaded backend state.
    let ds = unsafe { &*DEAD_SHARE.0.get() };
    if ds.whole
        && ds.heap == heap_oid
        && ds.uoid == uoid
        && ds.old == old_rows
        && ds.cid == cid
        && ds.sub == sub
    {
        // SAFETY: `out_keys` and `out_n` are non-null.
        unsafe {
            *out_keys = ds.keys.as_ptr();
            *out_n = ds.keys.len() as c_int;
        }
        return true;
    }
    false
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dead_share_begin(eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: single-threaded backend state.
        let ds = unsafe { &mut *DEAD_SHARE.0.get() };
        if !ds.registered {
            crate::guard::host_try(|heb| {
                // SAFETY: registers xact callback to reset `DEAD_SHARE`.
                unsafe { sift_r3_rk_register_dead_share_reset(heb) }
            })?;
            ds.registered = true;
        }
        ds.reset();
        Ok(())
    })
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dead_share_push(key: u64) -> bool {
    // SAFETY: single-threaded backend state.
    let ds = unsafe { &mut *DEAD_SHARE.0.get() };
    if ds.keys.len() >= DEAD_SHARE_MAX {
        return false;
    }
    ds.keys.push(key);
    true
}

/// # Safety
/// `old_rows` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dead_share_finish(
    keep: bool,
    heap_oid: u32,
    uoid: u32,
    old_rows: *mut c_void,
    cid: u32,
    sub: u32,
) {
    // SAFETY: single-threaded backend state.
    let ds = unsafe { &mut *DEAD_SHARE.0.get() };
    if keep && oid_is_valid(heap_oid) {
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

/// # Safety
/// `index`, `heap`, `old_rel`, `old_rows`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_old_keys(
    index: *mut c_void,
    heap: *mut c_void,
    old_rel: *mut c_void,
    old_rows: *mut c_void,
    tombstone: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: runs quarantined `dead_keys_write` via PG host hook.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_rk_track_old_keys_exec(index, heap, old_rel, old_rows, tombstone, heb)
        })
    })
}
