//! Live Rust engine for `src/agg/star/radix.h`, replacing `src/agg/star/radix.c` (410 LOC).
//!
//! Row serialization, dense/hash dimension draining, partition loading, and repartitioning run in
//! Rust using `SIFT_HOST_TRY`-wrapped spill I/O; `sift_star_radix_stream_nulls` is driven by a
//! thin C loop in `plan_agg2_spill_shells.c` so `emit` never `siglongjmp`s across Rust frames.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_check_interrupts, sift_host_free, sift_host_interrupt_pending};
use crate::flip5_agg_exec::CSiftBytes;

use super::host_alloc_in;
use super::host_spill::{
    set_err, sift_agg2_spill_create, sift_agg2_spill_free, sift_agg2_spill_put,
    sift_agg2_spill_rewind,
};
use super::star_abi::{
    CSiftStarDim, CSiftStarRow, CSiftStarShape, SSC_F64, SSC_STR, star_dense_bits, star_dense_has,
    star_period,
};
use super::star_exec::{
    sift_rs_star_dim_finish, sift_rs_star_dim_free_buffers, sift_star_dim_add,
    sift_star_dim_add_key, sift_star_dim_init, sift_star_table_est,
};
use super::star_probe::{sift_star_dim_splits, sift_star_row_part};

/// C-ABI mirror of `SiftStarRadix` (`src/agg/star/radix.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarRadix {
    pub cx: *mut HostMemCtx,
    pub parts: *mut c_void,
    pub nulls: *mut c_void,
    pub nparts: u32,
    pub nnull: u32,
    pub nrows: u64,
    pub bytes: u64,
    pub scan_buf: *mut u8,
    pub scan_cap: u32,
    pub rec: CSiftBytes,
    pub has_pending: bool,
    pub pend_row: CSiftStarRow,
    pub pend_cx: *mut HostMemCtx,
}

/// Returns `sizeof(CSiftStarRadix)` for C `Assert` parity check.
pub(crate) fn sift_rs_star_radix_size() -> usize {
    size_of::<CSiftStarRadix>()
}

#[inline]
fn encode_cells(
    buf: &mut Vec<u8>,
    n: usize,
    cls: &[u32],
    null: &[bool],
    len: &[u32],
    str_p: &[*const c_char],
    ival: &[i64],
) {
    for i in 0..n {
        let isnull = u8::from(null[i]);
        buf.push(isnull);
        if isnull != 0 {
            continue;
        }
        if cls[i] == SSC_STR {
            buf.extend_from_slice(&len[i].to_ne_bytes());
            if len[i] > 0 {
                // SAFETY: `str_p[i]` holds `len[i]` readable bytes.
                buf.extend_from_slice(unsafe {
                    slice::from_raw_parts(str_p[i].cast::<u8>(), len[i] as usize)
                });
            }
        } else {
            buf.extend_from_slice(&ival[i].to_ne_bytes());
        }
    }
}

fn encode_row(buf: &mut Vec<u8>, sh: &CSiftStarShape, row: &CSiftStarRow) {
    buf.clear();
    encode_cells(
        buf,
        sh.nkeys as usize,
        &sh.kcls,
        &row.key_null,
        &row.key_len,
        &row.key_p,
        &row.key_i,
    );
    if star_period(sh.mode) {
        buf.push(u8::from(row.lo_null));
        buf.push(u8::from(row.hi_null));
        buf.extend_from_slice(&row.lo.to_ne_bytes());
        buf.extend_from_slice(&row.hi.to_ne_bytes());
    }
    encode_cells(
        buf,
        sh.npay as usize,
        &sh.pcls,
        &row.pay_null,
        &row.pay_len,
        &row.pay_p,
        &row.pay_i,
    );
}

#[inline]
unsafe fn decode_cells(
    mut p: *const u8,
    n: usize,
    cls: &[u32],
    null: &mut [bool],
    len: &mut [u32],
    str_p: &mut [*const c_char],
    ival: &mut [i64],
) -> *const u8 {
    for i in 0..n {
        // SAFETY: `p` points within a valid encoded record produced by `encode_row`.
        let isnull = unsafe { *p } != 0;
        // SAFETY: advances past null byte.
        p = unsafe { p.add(1) };
        null[i] = isnull;
        if isnull {
            continue;
        }
        if cls[i] == SSC_STR {
            let mut lb = [0u8; 4];
            // SAFETY: reads 4-byte length.
            unsafe {
                ptr::copy_nonoverlapping(p, lb.as_mut_ptr(), 4);
                p = p.add(4);
            }
            let l = u32::from_ne_bytes(lb);
            len[i] = l;
            str_p[i] = p.cast();
            // SAFETY: advances past string bytes.
            p = unsafe { p.add(l as usize) };
        } else {
            let mut vb = [0u8; 8];
            // SAFETY: reads 8-byte integer value.
            unsafe {
                ptr::copy_nonoverlapping(p, vb.as_mut_ptr(), 8);
                p = p.add(8);
            }
            ival[i] = i64::from_ne_bytes(vb);
        }
    }
    p
}

unsafe fn decode_row(mut p: *const u8, sh: &CSiftStarShape, row: &mut CSiftStarRow) {
    // SAFETY: zeroes `row`.
    unsafe { ptr::write_bytes(row, 0, 1) };
    // SAFETY: `p` points to encoded row bytes.
    p = unsafe {
        decode_cells(
            p,
            sh.nkeys as usize,
            &sh.kcls,
            &mut row.key_null,
            &mut row.key_len,
            &mut row.key_p,
            &mut row.key_i,
        )
    };
    if star_period(sh.mode) {
        // SAFETY: reads lo_null, hi_null, lo, hi.
        unsafe {
            row.lo_null = *p != 0;
            row.hi_null = *p.add(1) != 0;
            let mut lob = [0u8; 8];
            let mut hib = [0u8; 8];
            ptr::copy_nonoverlapping(p.add(2), lob.as_mut_ptr(), 8);
            ptr::copy_nonoverlapping(p.add(10), hib.as_mut_ptr(), 8);
            row.lo = i64::from_ne_bytes(lob);
            row.hi = i64::from_ne_bytes(hib);
            p = p.add(18);
        }
    }
    // SAFETY: decodes payload cells.
    unsafe {
        decode_cells(
            p,
            sh.npay as usize,
            &sh.pcls,
            &mut row.pay_null,
            &mut row.pay_len,
            &mut row.pay_p,
            &mut row.pay_i,
        );
    }
}

/// Serializes one row into `rx.parts` or `rx.nulls`.
///
/// # Safety
/// `rx_ptr`, `sh_ptr`, `row_ptr`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_star_radix_put(
    rx_ptr: *mut CSiftStarRadix,
    sh_ptr: *const CSiftStarShape,
    row_ptr: *const CSiftStarRow,
    is_null: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    let rx = unsafe { &mut *rx_ptr };
    // SAFETY: `sh_ptr` is valid.
    let sh = unsafe { &*sh_ptr };
    // SAFETY: `row_ptr` is valid.
    let row = unsafe { &*row_ptr };
    let mut buf = Vec::new();
    encode_row(&mut buf, sh, row);
    if is_null {
        if rx.nulls.is_null() {
            // SAFETY: PG_TRY-wrapped spill create.
            crate::try_status!(unsafe { sift_agg2_spill_create(rx.cx, 2, &mut rx.nulls, err) });
        }
        // SAFETY: PG_TRY-wrapped spill put.
        let st =
            unsafe { sift_agg2_spill_put(rx.nulls, 0, 0, buf.as_ptr(), buf.len() as u32, err) };
        if st == SiftStatus::Ok {
            rx.nnull += 1;
        }
        return st;
    }
    let part = if rx.nparts > 1 {
        // SAFETY: computes hash partition of `row`.
        unsafe { sift_star_row_part(sh, row, rx.nparts) }
    } else {
        0
    };
    // SAFETY: PG_TRY-wrapped spill put.
    let st = unsafe {
        sift_agg2_spill_put(
            rx.parts,
            part,
            u64::from(part),
            buf.as_ptr(),
            buf.len() as u32,
            err,
        )
    };
    if st == SiftStatus::Ok {
        rx.nrows += 1;
        rx.bytes += buf.len() as u64;
    }
    st
}

/// Drains all rows currently in `dim` into `rx.parts` (`nparts` partitions).
///
/// # Safety
/// `rx_ptr`, `dim_ptr`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_star_radix_spill_dim(
    rx_ptr: *mut CSiftStarRadix,
    dim_ptr: *const CSiftStarDim,
    nparts: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    let rx = unsafe { &mut *rx_ptr };
    // SAFETY: `dim_ptr` is valid.
    let dim = unsafe { &*dim_ptr };
    let sh = &dim.shape;

    rx.nparts = nparts.max(1);
    // SAFETY: PG_TRY-wrapped spill create.
    crate::try_status!(unsafe {
        sift_agg2_spill_create(rx.cx, rx.nparts.max(2), &mut rx.parts, err)
    });
    rx.nrows = 0;
    rx.bytes = 0;

    let mut row = core::mem::MaybeUninit::<CSiftStarRow>::zeroed();
    if dim.dense {
        for s in 0..dim.dcap {
            // SAFETY: `s < dim.dcap`.
            if !unsafe { star_dense_has(dim, u64::from(s)) } {
                continue;
            }
            // SAFETY: zero-initializes `row`.
            unsafe { ptr::write_bytes(row.as_mut_ptr(), 0, 1) };
            // SAFETY: initialized.
            let r = unsafe { &mut *row.as_mut_ptr() };
            r.key_i[0] = dim.dbase.wrapping_add(i64::from(s));
            for c in 0..(sh.npay as usize) {
                // SAFETY: `dnull[c]` covers `s`.
                let isnull =
                    ((unsafe { *dim.dnull[c].add((s >> 6) as usize) } >> (s & 63)) & 1) != 0;
                r.pay_null[c] = isnull;
                if isnull {
                    continue;
                }
                if sh.pcls[c] == SSC_STR {
                    // SAFETY: `dpay[c]` holds u64 offsets and `dlen[c]` holds lengths.
                    unsafe {
                        let off = *dim.dpay[c].cast::<u64>().add(s as usize) as usize;
                        r.pay_p[c] = dim.arena.add(off);
                        r.pay_len[c] = *dim.dlen[c].add(s as usize);
                    }
                } else if sh.pcls[c] == SSC_F64 {
                    // SAFETY: `dpay[c]` holds i64/f64 bits.
                    r.pay_i[c] = unsafe { *dim.dpay[c].cast::<i64>().add(s as usize) };
                } else {
                    // SAFETY: reads narrow/wide signed integer payload.
                    r.pay_i[c] = unsafe { star_dense_bits(dim, c, s) } as i64;
                }
            }
            // SAFETY: spills reconstructed dense row.
            crate::try_status!(unsafe { sift_rs_star_radix_put(rx, sh, r, false, err) });
        }
        return SiftStatus::Ok;
    }

    let load_slots = |base_col: usize,
                      n: usize,
                      idx: usize,
                      cls: &[u32],
                      nulls: &mut [bool],
                      ptrs: &mut [*const core::ffi::c_char],
                      lens: &mut [u32],
                      ints: &mut [i64]| {
        for j in 0..n {
            // SAFETY: `dim` columns cover `idx`.
            unsafe {
                load_dim_slot(
                    dim,
                    base_col + j,
                    idx,
                    cls[j],
                    &mut nulls[j],
                    &mut ptrs[j],
                    &mut lens[j],
                    &mut ints[j],
                );
            }
        }
    };

    for i in 0..dim.nrows {
        let idx = i as usize;
        // SAFETY: zero-initializes `row`.
        unsafe { ptr::write_bytes(row.as_mut_ptr(), 0, 1) };
        // SAFETY: initialized.
        let r = unsafe { &mut *row.as_mut_ptr() };
        load_slots(
            0,
            sh.nkeys as usize,
            idx,
            &sh.kcls,
            &mut r.key_null,
            &mut r.key_p,
            &mut r.key_len,
            &mut r.key_i,
        );
        if star_period(sh.mode) {
            // SAFETY: `lo`, `hi`, and `period_ok` cover `idx`.
            unsafe {
                r.lo = *dim.lo.add(idx);
                r.hi = *dim.hi.add(idx);
                let bad = *dim.period_ok.add(idx) == 0;
                r.lo_null = bad;
                r.hi_null = bad;
            }
        }
        load_slots(
            sh.nkeys as usize,
            sh.npay as usize,
            idx,
            &sh.pcls,
            &mut r.pay_null,
            &mut r.pay_p,
            &mut r.pay_len,
            &mut r.pay_i,
        );
        // SAFETY: spills reconstructed hash row.
        crate::try_status!(unsafe { sift_rs_star_radix_put(rx, sh, r, false, err) });
    }
    SiftStatus::Ok
}

/// Reads the next row from spill partition `(set, part)` into `row_out`.
///
/// # Safety
/// `rx_ptr`, `sh_ptr`, `row_out`, `got_out`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_star_radix_get(
    rx_ptr: *mut CSiftStarRadix,
    set: *mut c_void,
    part: u32,
    sh_ptr: *const CSiftStarShape,
    row_out: *mut CSiftStarRow,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `got_out` is writable.
    unsafe {
        *got_out = false;
    }
    if set.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `rx_ptr`, `sh_ptr`, and `row_out` are valid.
    let rx = unsafe { &mut *rx_ptr };
    // SAFETY: `sh_ptr` is valid.
    let sh = unsafe { &*sh_ptr };
    // SAFETY: PG_TRY-wrapped spill get.
    let got = match unsafe {
        super::join_grace::spill_get_next(set, part, &mut rx.scan_buf, &mut rx.scan_cap, err)
    } {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(st) => return st,
    };
    if !got {
        return SiftStatus::Ok;
    }
    // SAFETY: `rx.scan_buf` holds encoded row bytes; `row_out` is writable.
    unsafe {
        decode_row(rx.scan_buf, sh, &mut *row_out);
        *got_out = true;
    }
    SiftStatus::Ok
}

unsafe fn save_pending_row(rx: &mut CSiftStarRadix, sh: &CSiftStarShape, row: &CSiftStarRow) {
    // Free any previously copied pending strings stored in `rx.pend_cx` (we store a simple host
    // allocation buffer inside `rx.cx` and track/free on next save or `free` via `rx.pend_row`).
    // SAFETY: frees any previously saved pending strings.
    unsafe { free_pending_strings(rx, sh) };
    rx.pend_row = *row;
    for k in 0..(sh.nkeys as usize) {
        if sh.kcls[k] == SSC_STR && !row.key_null[k] && row.key_len[k] > 0 {
            let l = row.key_len[k] as usize;
            // SAFETY: allocates copy in `rx.cx`.
            let dst = unsafe { host_alloc_in(rx.cx, l, false) }.cast::<u8>();
            // SAFETY: copies key string bytes.
            unsafe { ptr::copy_nonoverlapping(row.key_p[k].cast::<u8>(), dst, l) };
            rx.pend_row.key_p[k] = dst.cast();
        }
    }
    for c in 0..(sh.npay as usize) {
        if sh.pcls[c] == SSC_STR && !row.pay_null[c] && row.pay_len[c] > 0 {
            let l = row.pay_len[c] as usize;
            // SAFETY: allocates copy in `rx.cx`.
            let dst = unsafe { host_alloc_in(rx.cx, l, false) }.cast::<u8>();
            // SAFETY: copies payload string bytes.
            unsafe { ptr::copy_nonoverlapping(row.pay_p[c].cast::<u8>(), dst, l) };
            rx.pend_row.pay_p[c] = dst.cast();
        }
    }
    rx.has_pending = true;
}

unsafe fn free_pending_strings(rx: &mut CSiftStarRadix, sh: &CSiftStarShape) {
    if !rx.has_pending {
        return;
    }
    for k in 0..(sh.nkeys as usize) {
        if sh.kcls[k] == SSC_STR && !rx.pend_row.key_null[k] && rx.pend_row.key_len[k] > 0 {
            // SAFETY: frees copy allocated by `save_pending_row`.
            unsafe { sift_host_free(rx.pend_row.key_p[k].cast_mut().cast()) };
            rx.pend_row.key_p[k] = ptr::null();
        }
    }
    for c in 0..(sh.npay as usize) {
        if sh.pcls[c] == SSC_STR && !rx.pend_row.pay_null[c] && rx.pend_row.pay_len[c] > 0 {
            // SAFETY: frees copy allocated by `save_pending_row`.
            unsafe { sift_host_free(rx.pend_row.pay_p[c].cast_mut().cast()) };
            rx.pend_row.pay_p[c] = ptr::null();
        }
    }
    rx.has_pending = false;
}

/// Loads partition `part` (full, distinct-keys, or streamed chunk) into `dim`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_star_radix_load(
    rx_ptr: *mut CSiftStarRadix,
    part: u32,
    sh_ptr: *const CSiftStarShape,
    dim_ptr: *mut CSiftStarDim,
    chunked: bool,
    rewind: bool,
    in_keys: bool,
    chunk_more: *mut bool,
    fits_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    let rx = unsafe { &mut *rx_ptr };
    // SAFETY: `sh_ptr` is valid.
    let sh = unsafe { &*sh_ptr };
    // SAFETY: `dim_ptr` is valid.
    let dim = unsafe { &mut *dim_ptr };

    if rewind {
        // SAFETY: PG_TRY-wrapped rewind.
        crate::try_status!(unsafe { sift_agg2_spill_rewind(rx.parts, part, err) });
        // SAFETY: frees any saved pending strings.
        unsafe { free_pending_strings(rx, sh) };
    }
    // SAFETY: initializes `dim`.
    unsafe { sift_star_dim_init(dim, sh) };

    let mut row = core::mem::MaybeUninit::<CSiftStarRow>::zeroed();
    if chunked {
        if rx.has_pending {
            let pend = rx.pend_row;
            // SAFETY: adds pending row to `dim`.
            let ok = unsafe { sift_star_dim_add(dim, &pend) };
            // SAFETY: frees pending string copies after copying into `dim.arena`.
            unsafe { free_pending_strings(rx, sh) };
            if !ok {
                set_err(
                    err,
                    SiftStatus::ErrLimit,
                    "a row of a dimension of the star join does not fit one allocation",
                );
                return SiftStatus::ErrLimit;
            }
        }
        // SAFETY: `chunk_more` is writable.
        unsafe {
            *chunk_more = false;
        }
        // SAFETY: reads next row and checks interrupts.
        while let Some(r) = match unsafe { next_radix_row_checked(rx, part, sh, &mut row, err) } {
            Ok(v) => v,
            Err(st) => return st,
        } {
            // SAFETY: adds row to `dim`.
            if !unsafe { sift_star_dim_add(dim, r) } {
                if dim.nrows == 0 {
                    set_err(
                        err,
                        SiftStatus::ErrLimit,
                        "a row of a dimension of the star join does not fit one allocation",
                    );
                    return SiftStatus::ErrLimit;
                }
                // SAFETY: saves `r` for next chunk.
                unsafe {
                    save_pending_row(rx, sh, r);
                    *chunk_more = true;
                }
                break;
            }
        }
        // SAFETY: finishes `dim`, propagating any PG interrupt error.
        crate::try_status!(unsafe { sift_rs_star_dim_finish(dim, err) });
        dim.nnull = rx.nnull;
        // SAFETY: `fits_out` is writable.
        unsafe {
            *fits_out = true;
        }
        return SiftStatus::Ok;
    }

    let mut fits = true;
    while fits {
        // SAFETY: reads next row and checks interrupts.
        let Some(r) = (match unsafe { next_radix_row_checked(rx, part, sh, &mut row, err) } {
            Ok(v) => v,
            Err(st) => return st,
        }) else {
            break;
        };
        fits = if in_keys {
            // SAFETY: adds key to `dim`.
            unsafe { sift_star_dim_add_key(dim, r) }
        } else {
            // SAFETY: adds row to `dim`.
            unsafe { sift_star_dim_add(dim, r) }
        };
    }
    if fits {
        // SAFETY: finalizes loaded `dim`, propagating any PG interrupt error.
        crate::try_status!(unsafe { sift_rs_star_dim_finish(dim, err) });
    }
    dim.nnull = rx.nnull;
    // SAFETY: `fits_out` is writable.
    unsafe {
        *fits_out = fits;
    }
    SiftStatus::Ok
}

unsafe fn radix_repart(
    rx: &mut CSiftStarRadix,
    sh: &CSiftStarShape,
    new_nparts: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old_parts = rx.parts;
    let old_nparts = rx.nparts;
    let mut new_parts = ptr::null_mut();
    let eff = new_nparts.max(1);
    // SAFETY: PG_TRY-wrapped spill create.
    crate::try_status!(unsafe { sift_agg2_spill_create(rx.cx, eff.max(2), &mut new_parts, err) });
    rx.nparts = eff;
    rx.parts = new_parts;
    rx.nrows = 0;
    rx.bytes = 0;
    // SAFETY: frees pending strings if any.
    unsafe { free_pending_strings(rx, sh) };

    let mut row = core::mem::MaybeUninit::<CSiftStarRow>::zeroed();
    for p in 0..old_nparts {
        // SAFETY: rewinds old partition.
        let st = unsafe { sift_agg2_spill_rewind(old_parts, p, err) };
        if st != SiftStatus::Ok {
            // SAFETY: frees old spill set.
            unsafe { sift_agg2_spill_free(old_parts) };
            return st;
        }
        loop {
            let mut got = false;
            // SAFETY: reads row from old partition.
            let st = unsafe {
                sift_rs_star_radix_get(rx, old_parts, p, sh, row.as_mut_ptr(), &mut got, err)
            };
            if st != SiftStatus::Ok {
                // SAFETY: frees old spill set.
                unsafe { sift_agg2_spill_free(old_parts) };
                return st;
            }
            if !got {
                break;
            }
            // SAFETY: reads volatile PG interrupt flag without throwing.
            if unsafe { sift_host_interrupt_pending() } {
                // SAFETY: `sift_host_check_interrupts` runs `CHECK_FOR_INTERRUPTS()` inside `SIFT_HOST_TRY`.
                let st = unsafe { sift_host_check_interrupts(err) };
                if st != SiftStatus::Ok {
                    // SAFETY: frees old spill set.
                    unsafe { sift_agg2_spill_free(old_parts) };
                    return st;
                }
            }
            // SAFETY: writes row to new partition set.
            let st = unsafe { sift_rs_star_radix_put(rx, sh, row.as_ptr(), false, err) };
            if st != SiftStatus::Ok {
                // SAFETY: frees old spill set.
                unsafe { sift_agg2_spill_free(old_parts) };
                return st;
            }
        }
    }
    // SAFETY: frees old spill set.
    unsafe { sift_agg2_spill_free(old_parts) };
    SiftStatus::Ok
}

/// Loads partition `part`, repartitioning locally when needed (`sift_rs_star_radix_fit`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_star_radix_fit(
    rx_ptr: *mut CSiftStarRadix,
    part: u32,
    sh_ptr: *const CSiftStarShape,
    dim_ptr: *mut CSiftStarDim,
    max_parts: u32,
    can_repart: bool,
    nparts_io: *mut u32,
    chunk_more: *mut bool,
    fits_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    let rx = unsafe { &mut *rx_ptr };
    // SAFETY: `sh_ptr` is valid.
    let sh = unsafe { &*sh_ptr };
    // SAFETY: `dim_ptr` is valid.
    let dim = unsafe { &mut *dim_ptr };
    let splits = !star_period(sh.mode) && sh.nkeys > 0;
    // SAFETY: `nparts_io` is valid.
    let mut nparts = unsafe { *nparts_io };

    if can_repart && nparts < max_parts && splits {
        let avg_str = if rx.nrows > 0 {
            (rx.bytes as f64) / (rx.nrows as f64)
        } else {
            0.0
        };
        let mut want = nparts;
        while want < max_parts {
            // SAFETY: `sh` is valid.
            let est =
                unsafe { sift_star_table_est(sh, (rx.nrows as f64) / f64::from(want), avg_str) };
            if est <= (sh.budget as f64) {
                break;
            }
            want <<= 1;
        }
        if want > nparts {
            // SAFETY: repartitions `rx.parts` to `want`.
            crate::try_status!(unsafe { radix_repart(rx, sh, want, err) });
            nparts = want;
            // SAFETY: `nparts_io` is writable.
            unsafe {
                *nparts_io = nparts;
            }
        }
    }

    loop {
        let mut fits = false;
        // SAFETY: loads partition `part` into `dim`.
        crate::try_status!(unsafe {
            sift_rs_star_radix_load(
                rx, part, sh, dim, false, true, false, chunk_more, &mut fits, err,
            )
        });
        // SAFETY: `dim` is valid when `!fits`.
        let can_double = !fits
            && can_repart
            && nparts < max_parts
            && splits
            && unsafe { sift_star_dim_splits(dim, nparts * 2) };
        if !can_double {
            // SAFETY: `fits_out` is writable.
            unsafe {
                *fits_out = fits;
            }
            return SiftStatus::Ok;
        }
        // SAFETY: frees `dim` buffers (`dim.lazy` is null for radix loads).
        unsafe { sift_rs_star_dim_free_buffers(dim) };
        nparts *= 2;
        // SAFETY: `nparts_io` is writable.
        unsafe {
            *nparts_io = nparts;
        }
        // SAFETY: repartitions `rx.parts`.
        crate::try_status!(unsafe { radix_repart(rx, sh, nparts, err) });
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn load_dim_slot(
    dim: &CSiftStarDim,
    col: usize,
    idx: usize,
    cls: u32,
    out_null: &mut bool,
    out_p: &mut *const core::ffi::c_char,
    out_len: &mut u32,
    out_i: &mut i64,
) {
    // SAFETY: caller guarantees `dim` columns cover `idx`.
    unsafe {
        *out_null = *dim.null[col].add(idx) != 0;
        if *out_null {
            return;
        }
        if cls == SSC_STR {
            *out_p = dim.arena.add(*dim.col[col].add(idx) as usize);
            *out_len = *dim.len[col].add(idx);
        } else {
            *out_i = *dim.col[col].add(idx) as i64;
        }
    }
}

unsafe fn next_radix_row_checked(
    rx: *mut CSiftStarRadix,
    part: u32,
    sh: *const CSiftStarShape,
    row: &mut core::mem::MaybeUninit<CSiftStarRow>,
    err: *mut SiftErrBuf,
) -> Result<Option<&CSiftStarRow>, SiftStatus> {
    let mut got = false;
    // SAFETY: reads next row from `(*rx).parts`.
    let st = unsafe {
        sift_rs_star_radix_get(rx, (*rx).parts, part, sh, row.as_mut_ptr(), &mut got, err)
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !got {
        return Ok(None);
    }
    // SAFETY: reads volatile PG interrupt flag without throwing.
    if unsafe { sift_host_interrupt_pending() } {
        // SAFETY: `sift_host_check_interrupts` runs `CHECK_FOR_INTERRUPTS()` inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_host_check_interrupts(err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    // SAFETY: `row` was initialized by `sift_rs_star_radix_get`.
    Ok(Some(unsafe { &*row.as_ptr() }))
}
