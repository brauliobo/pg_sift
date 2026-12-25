//! Live C-ABI cutover for `src/col/f2/part/granule_state.c`, backed by
//! `sift_f2_part::granule_state`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::granule_state::{
    GranuleColDigest, GranuleState, GranuleStateHeader, SIFT_GRANULE_STATE_MAGIC,
    SIFT_GRANULE_STATE_VERSION, SIFT_GRANULE_STATE_VERSION_LEGACY, SIFT_GSTATE_EXACT_DIGEST,
    SIFT_GSTATE_HASH_SEED0, SIFT_GSTATE_HASH_SEED1, SIFT_GSTATE_HDR_KNOWN, SIFT_GSTATE_KNOWN,
};

use crate::c_host::sift_host_realloc;
use crate::f2d_storage_ffi::abi::{
    CColDeltaPatch, PG_MAX_ALLOC_SIZE, SEC_GRANULE_STATE, SIFT_CELL_F8, SIFT_CELL_INT, pg_alloc,
    pg_free, sift_f2d_ensure_gstate_compat_try, sift_f2d_hash_bytes_ext,
    sift_f2d_part_read_sec_try,
};
use crate::f2d_storage_ffi::{corrupt_err, limit_err, oom_err};
use crate::ffi_guard;

#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::stor_pg::sift_f2d_phase_visit;

#[cfg(feature = "testing")]
#[inline]
fn f2d_phase_visit(which: c_int) {
    // SAFETY: pure counter increment under `SIFT_TESTING`, never throws.
    unsafe { sift_f2d_phase_visit(which) };
}

#[cfg(not(feature = "testing"))]
#[inline]
fn f2d_phase_visit(_which: c_int) {}

const SIFT_CDCOL_IS_NULL: u8 = 1 << 0;
const LEGACY_ENTRY_SIZE: usize = 48;

#[inline]
fn cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as u32) & 63)
}

#[inline]
unsafe fn mix_bytes(h0: &mut u64, h1: &mut u64, data: &[u8]) {
    let len = data.len() as c_int;
    // SAFETY: `hash_bytes_extended` reads `data[..len]`.
    *h0 = unsafe { sift_f2d_hash_bytes_ext(data.as_ptr(), len, *h0) };
    // SAFETY: same as above.
    *h1 = unsafe { sift_f2d_hash_bytes_ext(data.as_ptr(), len, *h1) };
}

/// # Safety
/// `h0`, `h1`, and `p` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_state_digest_patch(
    h0: *mut u64,
    h1: *mut u64,
    p: *const CColDeltaPatch,
) {
    if h0.is_null() || h1.is_null() || p.is_null() {
        return;
    }
    // SAFETY: pointers are valid.
    let (h0r, h1r, pr) = unsafe { (&mut *h0, &mut *h1, &*p) };
    #[repr(C)]
    struct Hdr {
        attnum: i16,
        row: u16,
        flags: u8,
        tag: u8,
        pad: u16,
    }
    let hdr = Hdr {
        attnum: pr.attnum,
        row: pr.row_ordinal,
        flags: pr.flags,
        tag: pr.tag,
        pad: 0,
    };
    let hdr_bytes = [
        hdr.attnum.to_ne_bytes()[0],
        hdr.attnum.to_ne_bytes()[1],
        hdr.row.to_ne_bytes()[0],
        hdr.row.to_ne_bytes()[1],
        hdr.flags,
        hdr.tag,
        0,
        0,
    ];
    // SAFETY: hashes 8-byte header.
    unsafe { mix_bytes(h0r, h1r, &hdr_bytes) };
    if (pr.flags & SIFT_CDCOL_IS_NULL) == 0 {
        let kind = i32::from((pr.flags >> 1) & 0x03);
        if kind == (SIFT_CELL_INT as i32) || kind == (SIFT_CELL_F8 as i32) {
            // SAFETY: hashes 8-byte value bits (matching C `int64`/`double`).
            unsafe { mix_bytes(h0r, h1r, &pr.val_bits.to_ne_bytes()) };
        } else {
            // SAFETY: hashes 2-byte vlen then string payload if non-empty.
            unsafe { mix_bytes(h0r, h1r, &pr.vlen.to_ne_bytes()) };
            if pr.vlen > 0 {
                let sptr = pr.val_bits as usize as *const u8;
                if !sptr.is_null() {
                    // SAFETY: `p->val.s` points to `p->vlen` readable bytes.
                    let sbytes = unsafe { slice::from_raw_parts(sptr, usize::from(pr.vlen)) };
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { mix_bytes(h0r, h1r, sbytes) };
                }
            }
        }
    }
}

/// # Safety
/// `cols`, `ncols`, `cap`, and `p` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_state_digest_col_patch(
    cols: *mut *mut GranuleColDigest,
    ncols: *mut u32,
    cap: *mut u32,
    p: *const CColDeltaPatch,
) {
    if cols.is_null() || ncols.is_null() || cap.is_null() || p.is_null() {
        return;
    }
    // SAFETY: caller guarantees pointers are valid.
    let (mut arr, n, pr) = unsafe { (*cols, *ncols, &*p) };
    let mut idx = n;
    for i in 0..n {
        // SAFETY: `i < n`.
        if unsafe { (*arr.add(i as usize)).attnum } == pr.attnum {
            idx = i;
            break;
        }
    }
    if idx == n {
        // SAFETY: `cap` is valid.
        let cur_cap = unsafe { *cap };
        if n == cur_cap {
            let new_cap = if cur_cap == 0 { 8 } else { cur_cap * 2 };
            let bytes = (new_cap as usize) * core::mem::size_of::<GranuleColDigest>();
            arr = if arr.is_null() {
                // SAFETY: allocates in CurrentMemoryContext.
                unsafe { pg_alloc(ptr::null_mut(), bytes, false) }.cast::<GranuleColDigest>()
            } else {
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: reallocates in CurrentMemoryContext.
                unsafe { sift_host_realloc(arr.cast::<c_void>(), ptr::null_mut(), bytes, &mut eb) }
                    .cast::<GranuleColDigest>()
            };
            // SAFETY: output pointers are writable.
            unsafe {
                *cap = new_cap;
                *cols = arr;
            }
        }
        // SAFETY: `n < new_cap`.
        unsafe {
            *arr.add(n as usize) = GranuleColDigest {
                attnum: pr.attnum,
                reserved: [0; 3],
                hash_lo: SIFT_GSTATE_HASH_SEED0,
                hash_hi: SIFT_GSTATE_HASH_SEED1,
            };
            *ncols = n + 1;
        }
    }
    // SAFETY: `idx < *ncols`.
    let slot = unsafe { &mut *arr.add(idx as usize) };
    // SAFETY: digests patch into `slot`.
    unsafe { sift_granule_state_digest_patch(&mut slot.hash_lo, &mut slot.hash_hi, p) };
}

/// # Safety
/// `h0` and `h1` are valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_state_digest_finish(any: bool, h0: *mut u64, h1: *mut u64) {
    if h0.is_null() || h1.is_null() {
        return;
    }
    // SAFETY: pointers are writable.
    let (h0r, h1r) = unsafe { (&mut *h0, &mut *h1) };
    if !any {
        *h0r = 0;
        *h1r = 0;
        return;
    }
    if *h0r == 0 && *h1r == 0 {
        *h0r = 1;
    }
}

/// # Safety
/// `sec`, `st`, `h0_out`, and `h1_out` are valid pointers (first two nullable).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_state_project_digest(
    sec: *const GranuleStateHeader,
    st: *const GranuleState,
    att_bloom: u64,
    h0_out: *mut u64,
    h1_out: *mut u64,
) -> bool {
    // SAFETY: output pointers are writable.
    unsafe {
        *h0_out = 0;
        *h1_out = 0;
    }
    if sec.is_null() || st.is_null() || att_bloom == 0 {
        return false;
    }
    // SAFETY: `sec` and `st` are valid.
    let (hdr, s) = unsafe { (&*sec, &*st) };
    if s.col_count == 0 {
        return false;
    }
    let cols_off = core::mem::size_of::<GranuleStateHeader>()
        + (hdr.count as usize) * core::mem::size_of::<GranuleState>();
    // SAFETY: `sec` contains `hdr.count` entries followed by `hdr.col_count` column digests.
    let cols_base = unsafe { sec.cast::<u8>().add(cols_off).cast::<GranuleColDigest>() };
    let mut h0 = 0u64;
    let mut h1 = 0u64;
    let mut any = false;
    for i in 0..s.col_count {
        // SAFETY: `s.col_off + i < hdr.col_count`.
        let c = unsafe { &*cols_base.add((s.col_off + i) as usize) };
        if (cd_att_bit(c.attnum) & att_bloom) == 0 {
            continue;
        }
        h0 ^= c.hash_lo;
        h1 ^= c.hash_hi;
        any = true;
    }
    if !any {
        return false;
    }
    if h0 == 0 && h1 == 0 {
        h0 = 1;
    }
    // SAFETY: output pointers are writable.
    unsafe {
        *h0_out = h0;
        *h1_out = h1;
    }
    true
}

/// # Safety
/// `sec` is null or points to a valid `SiftGranuleStateSec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_state_find(
    sec: *const GranuleStateHeader,
    slot: u32,
) -> *const GranuleState {
    f2d_phase_visit(20);
    if sec.is_null() {
        return ptr::null();
    }
    // SAFETY: `sec` is valid.
    let count = unsafe { (*sec).count } as usize;
    if count == 0 {
        return ptr::null();
    }
    // SAFETY: entries immediately follow `GranuleStateHeader`.
    let base = unsafe {
        sec.cast::<u8>()
            .add(core::mem::size_of::<GranuleStateHeader>())
            .cast::<GranuleState>()
    };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let entries = unsafe { slice::from_raw_parts(base, count) };
    match entries.binary_search_by_key(&slot, |e| e.slot) {
        // SAFETY: `idx < count`.
        Ok(idx) => unsafe { base.add(idx) },
        Err(_) => ptr::null(),
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_granule_state_serialize_cols`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_granule_state_serialize_cols(
    entries: *const GranuleState,
    count: u32,
    cols: *const GranuleColDigest,
    col_count: u32,
    hdr_flags: u16,
    len_out: *mut u64,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: outputs are writable.
        unsafe {
            *len_out = 0;
            *out_ptr = ptr::null_mut();
        }
        f2d_phase_visit(22);
        if entries.is_null() || count == 0 {
            return Ok(());
        }
        let hdr_sz = core::mem::size_of::<GranuleStateHeader>();
        let ent_sz = core::mem::size_of::<GranuleState>();
        let col_sz = core::mem::size_of::<GranuleColDigest>();
        if (count as usize) > (PG_MAX_ALLOC_SIZE - hdr_sz) / ent_sz {
            return Err(limit_err(
                format!("sift: granule state section exceeds allocation limit ({count} entries)"),
                "Compact or rebuild the relation to reduce per-granule state entries.",
            ));
        }
        let entry_bytes = (count as usize) * ent_sz;
        if (col_count as usize) > (PG_MAX_ALLOC_SIZE - hdr_sz - entry_bytes) / col_sz {
            return Err(limit_err(
                format!(
                    "sift: granule state section exceeds allocation limit ({col_count} column digests)"
                ),
                "Compact or rebuild the relation to reduce per-granule state entries.",
            ));
        }
        let col_bytes = (col_count as usize) * col_sz;
        let bytes = hdr_sz + entry_bytes + col_bytes;
        // SAFETY: allocates in CurrentMemoryContext.
        let buf = unsafe { pg_alloc(ptr::null_mut(), bytes, false) };
        if buf.is_null() {
            return Err(oom_err());
        }
        let hdr = GranuleStateHeader {
            magic: SIFT_GRANULE_STATE_MAGIC,
            version: SIFT_GRANULE_STATE_VERSION,
            flags: hdr_flags,
            count,
            col_count,
        };
        // SAFETY: `buf` holds `bytes` writable bytes.
        unsafe {
            ptr::write(buf.cast::<GranuleStateHeader>(), hdr);
            ptr::copy_nonoverlapping(entries.cast::<u8>(), buf.add(hdr_sz), entry_bytes);
            if col_count > 0 && !cols.is_null() {
                ptr::copy_nonoverlapping(
                    cols.cast::<u8>(),
                    buf.add(hdr_sz + entry_bytes),
                    col_bytes,
                );
            }
            *len_out = bytes as u64;
            *out_ptr = buf.cast::<c_void>();
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_granule_state_read`.
pub unsafe extern "C" fn sift_rs_granule_state_read(
    rel: *mut c_void,
    part: *const c_void,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = ptr::null_mut() };
        if part.is_null() {
            return Ok(());
        }
        f2d_phase_visit(21);
        let mut raw: *mut c_void = ptr::null_mut();
        let mut len = 0u64;
        crate::guard::host_try(|eb| {
            // SAFETY: SIFT_HOST_TRY-guarded section read.
            unsafe {
                sift_f2d_part_read_sec_try(rel, part, SEC_GRANULE_STATE, &mut len, &mut raw, eb)
            }
        })?;
        if raw.is_null() {
            return Ok(());
        }
        let hdr_sz = core::mem::size_of::<GranuleStateHeader>();
        let ent_sz = core::mem::size_of::<GranuleState>();
        let col_sz = core::mem::size_of::<GranuleColDigest>();
        if (len as usize) < hdr_sz {
            return Err(corrupt_err("The granule state section is invalid."));
        }
        // SAFETY: `len >= hdr_sz`.
        let hdr = unsafe { ptr::read(raw.cast::<GranuleStateHeader>()) };
        if hdr.magic != SIFT_GRANULE_STATE_MAGIC || (hdr.flags & !SIFT_GSTATE_HDR_KNOWN) != 0 {
            return Err(corrupt_err("The granule state section is invalid."));
        }
        let mut sec_ptr = raw.cast::<u8>();
        let mut legacy = false;
        let rem = (len as usize) - hdr_sz;
        if hdr.version == SIFT_GRANULE_STATE_VERSION_LEGACY {
            if hdr.col_count != 0
                || rem / LEGACY_ENTRY_SIZE != (hdr.count as usize)
                || !rem.is_multiple_of(LEGACY_ENTRY_SIZE)
                || (hdr.count as usize) > (PG_MAX_ALLOC_SIZE - hdr_sz) / ent_sz
            {
                return Err(corrupt_err("The granule state section is invalid."));
            }
            let out_bytes = hdr_sz + (hdr.count as usize) * ent_sz;
            // SAFETY: allocates upgraded buffer in CurrentMemoryContext.
            let out = unsafe { pg_alloc(ptr::null_mut(), out_bytes, false) };
            if out.is_null() {
                return Err(oom_err());
            }
            let mut new_hdr = hdr;
            new_hdr.version = SIFT_GRANULE_STATE_VERSION;
            // SAFETY: writes upgraded v2 entries from v1 entries.
            unsafe {
                ptr::write(out.cast::<GranuleStateHeader>(), new_hdr);
                let src_base = sec_ptr.add(hdr_sz);
                let dst_base = out.add(hdr_sz).cast::<GranuleState>();
                for i in 0..(hdr.count as usize) {
                    let dst = dst_base.add(i);
                    ptr::copy_nonoverlapping(
                        src_base.add(i * LEGACY_ENTRY_SIZE),
                        dst.cast::<u8>(),
                        LEGACY_ENTRY_SIZE,
                    );
                    (*dst).col_off = 0;
                    (*dst).col_count = 0;
                }
                pg_free(raw);
            }
            sec_ptr = out;
            legacy = true;
        } else if hdr.version != SIFT_GRANULE_STATE_VERSION
            || rem < (hdr.count as usize) * ent_sz
            || rem - (hdr.count as usize) * ent_sz != (hdr.col_count as usize) * col_sz
        {
            return Err(corrupt_err("The granule state section is invalid."));
        }

        // SAFETY: `sec_ptr` holds `hdr.count` `GranuleState` entries after header.
        let entries = unsafe {
            slice::from_raw_parts_mut(
                sec_ptr.add(hdr_sz).cast::<GranuleState>(),
                hdr.count as usize,
            )
        };
        for i in 0..entries.len() {
            let e = &entries[i];
            if (e.flags & !SIFT_GSTATE_KNOWN) != 0
                || (i > 0 && e.slot <= entries[i - 1].slot)
                || u64::from(e.col_off) + u64::from(e.col_count) > u64::from(hdr.col_count)
            {
                return Err(corrupt_err(
                    "The granule state section entries are invalid.",
                ));
            }
            if legacy {
                entries[i].flags &= !SIFT_GSTATE_EXACT_DIGEST;
            }
        }
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = sec_ptr.cast::<c_void>() };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_granule_state_ensure_compat`.
pub unsafe extern "C" fn sift_rs_granule_state_ensure_compat(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: SIFT_HOST_TRY-guarded meta check/upgrade.
            unsafe { sift_f2d_ensure_gstate_compat_try(rel, eb) }
        })?;
        Ok(())
    })
}
