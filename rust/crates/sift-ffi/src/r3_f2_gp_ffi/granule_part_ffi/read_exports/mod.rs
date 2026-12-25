//! C-ABI throwing exports for `granule_part_ffi::read`.

mod tail;
pub use self::tail::{
    sift_r3_part_read_nonnull_rows, sift_r3_part_read_tstride, sift_r3_part_read_vers,
    sift_r3_part_tid_ends,
};

use super::read::*;
use super::*;
use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::granule_abi::{CChunkRef, CGranuleView};
use crate::r3_f2_gp_ffi::del_ops_ffi::delete::{
    sift_r3_del_part_read_sec_bytes_try, sift_r3_del_part_read_sec_try, sift_r3_del_part_section,
};
use crate::r3_f2_gp_ffi::gbuf_ffi::CByteRange;
use crate::r3_f2_gp_ffi::granule_abi::{
    SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_ELEMS,
    sift_r3_mcxt_current, sift_r3_mcxt_switch,
};
use crate::r3_f2_gp_ffi::granule_dec_ffi::{
    sift_r3_chunk_nonnull_rows, sift_r3_chunk_validity_len, sift_r3_granule_nonnull_rows,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{sift_r3_rb_ctx_create, sift_r3_rb_ctx_delete};
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, maxalign_u64, scope_alloc, status_from_eb};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_dicts(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut *const CPartDicts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = part_dicts_impl(rel, part)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_dict_strings(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ds = part_dicts_impl(rel, part)?;
        if ds.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = ptr::null_mut() };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dsr = unsafe { &*ds };
        let nc = (part_ncols(part) as usize).max(1);
        let n = scope_alloc(nc * 4, true)?.cast::<u32>();
        for i in 0..dsr.n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let d = unsafe { &*dsr.d.add(i) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let e = unsafe { &*dsr.dir.add(i) };
            if d.kind == SIFT_DICT_KIND_STR {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *n.add(e.col as usize) = e.n };
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = n };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_dicts_verify(
    rel: *mut c_void,
    part: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ds = part_dicts_impl(rel, part)?;
        if ds.is_null() {
            return Ok(());
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let sec = unsafe { sift_r3_del_part_section(part, SEC_DICTS) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dsr = unsafe { &*ds };
        let mut eb = SiftErrBuf::zeroed();
        for i in 0..dsr.n as usize {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let st_i = unsafe { sift_host_check_interrupts(&mut eb) };
            if st_i != SiftStatus::Ok {
                return Err(err_from_buf(st_i, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let e = unsafe { &*dsr.dir.add(i) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let kind = unsafe { (*dsr.d.add(i)).kind };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let parent = unsafe { sift_r3_mcxt_current() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cx = unsafe {
                sift_r3_rb_ctx_create(parent, c"sift f2 check dictionary".as_ptr(), &mut eb)
            };
            if cx.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let old = unsafe { sift_r3_mcxt_switch(cx) };
            let res = (|| -> Result<(), SiftError> {
                let mut d = CPartDict {
                    col: e.col,
                    kind,
                    n: 0,
                    off: ptr::null_mut(),
                    bytes: ptr::null_mut(),
                    fsst: ptr::null_mut(),
                    zstd_ddict: ptr::null_mut(),
                };
                if kind == SIFT_DICT_KIND_STR {
                    read_str_dict(rel, part, cx, e, &mut d)?;
                    for s_i in 1..d.n as usize {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let o0 = unsafe { *d.off.add(s_i - 1) } as usize;
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let o1 = unsafe { *d.off.add(s_i) } as usize;
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let o2 = unsafe { *d.off.add(s_i + 1) } as usize;
                        let a =
                            // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                            unsafe { slice::from_raw_parts(d.bytes.add(o0).cast::<u8>(), o1 - o0) };
                        let b =
                            // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                            unsafe { slice::from_raw_parts(d.bytes.add(o1).cast::<u8>(), o2 - o1) };
                        if a >= b {
                            return Err(corrupt_err(format!(
                                "The strings of the dictionary of column {} of the part do not ascend at string {s_i}.",
                                d.col
                            )));
                        }
                    }
                } else {
                    let mut bytes = vec![0u8; (e.len as usize).max(1)];
                    crate::guard::host_try(|eb2| {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe {
                            sift_r3_del_part_read_sec_bytes_try(
                                rel,
                                part,
                                sec,
                                e.off,
                                e.len,
                                bytes.as_mut_ptr().cast(),
                                eb2,
                            )
                        }
                    })?;
                    if kind == SIFT_DICT_KIND_FSST {
                        read_fsst_dict(cx, bytes.as_ptr(), e, &mut d)?;
                    } else if kind == SIFT_DICT_KIND_ZSTD {
                        read_zstd_dict(cx, bytes.as_ptr(), e, &mut d)?;
                    }
                }
                Ok(())
            })();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                let _ = sift_r3_mcxt_switch(old);
                sift_r3_rb_ctx_delete(cx);
            }
            res?;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_dict_load(
    rel: *mut c_void,
    part: *const c_void,
    col: c_int,
    kind: u16,
    out: *mut *const CPartDict,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = part_dict_load_impl(rel, part, col, kind)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_codec_dicts(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut *const CPartDicts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ds = part_dicts_impl(rel, part)?;
        if !ds.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let dsr = unsafe { &*ds };
            for i in 0..dsr.n as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let d = unsafe { &*dsr.d.add(i) };
                let _ = part_dict_load_impl(rel, part, d.col as c_int, d.kind)?;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = ds };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_granule_dir(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut *mut CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut len = 0u64;
        let mut dir = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_del_part_read_sec_try(rel, part, SEC_GRANULE_DIR, &mut len, &mut dir, eb)
            }
        })?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_gp_count_gdir_load() };
        let ng = part_ngranules(part);
        if dir.is_null() || len != (ng as u64) * 64 {
            return Err(corrupt_err(format!(
                "The granule directory of the part holds {len} bytes for {ng} granules."
            )));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = dir.cast() };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_read_gdesc(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    out: *mut CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = part_read_gdesc_impl(rel, part, g)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_read_granule_into(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    want: *const bool,
    d: *const CGranuleDesc,
    rec: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, { read_granule_into_impl(rel, part, g, want, d, rec) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_read_granule_cols(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    want: *const bool,
    desc: *mut CGranuleDesc,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let d = part_read_gdesc_impl(rel, part, g)?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let gs = unsafe { sift_r3_del_part_section(part, SEC_GRANULES) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_part_granule_fits(part, gs, &d) } {
            return Err(corrupt_err(format!(
                "Granule {g} of the part is outside its section."
            )));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cx = unsafe { sift_r3_mcxt_current() };
        let rec = alloc_in(cx, gd_data_len(&d) as usize, false, true)?.cast::<c_char>();
        read_granule_into_impl(rel, part, g, want, &d, rec)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *desc = d;
            *out = rec;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_lazy_granule_open_desc(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    gd: *const CGranuleDesc,
    lg: *mut CLazyGranule,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let lg = unsafe { &mut *lg };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let gs = unsafe { sift_r3_del_part_section(part, SEC_GRANULES) };
        lazy_granule_init(part, gs, g, gd, lg)?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cx = unsafe { sift_r3_mcxt_current() };
        lg.rec = alloc_in(cx, gd_data_len(gd) as usize, false, true)?.cast::<c_char>();
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_gp_part_read_bytes_try(
                    rel,
                    part,
                    lg.base,
                    lg.prefix_len as u64,
                    lg.rec.cast(),
                    eb,
                )
            }
        })?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_part_granule_head_ok(lg.part, lg.rec, &lg.gd) } {
            return Err(corrupt_err(format!(
                "Granule {g} of the part does not start with its header."
            )));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_lazy_granule_open_batch(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    granules: *const u32,
    n: c_int,
    batch: *mut CLazyGranule,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let gs = unsafe { sift_r3_del_part_section(part, SEC_GRANULES) };
        let nu = n as usize;
        for i in 0..nu {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let g = unsafe { *granules.add(i) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            lazy_granule_init(part, gs, g, unsafe { dir.add(g as usize) }, unsafe {
                &mut *batch.add(i)
            })?;
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cx = unsafe { sift_r3_mcxt_current() };
        let mut from = 0usize;
        while from < nu {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let g0 = unsafe { *granules.add(from) };
            let first_sz =
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                maxalign_u64(gd_data_len(unsafe { dir.add(g0 as usize) }) as u64) as usize;
            if first_sz > GRANULE_BATCH_BYTES {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let b = unsafe { &mut *batch.add(from) };
                b.rec = alloc_in(
                    cx,
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    gd_data_len(unsafe { dir.add(g0 as usize) }) as usize,
                    false,
                    true,
                )?
                .cast();
                let r = CByteRange {
                    off: b.base,
                    len: b.prefix_len,
                    dst_off: 0,
                };
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_gp_part_read_ranges_try(
                            rel,
                            part,
                            &r,
                            1,
                            b.rec.cast(),
                            SIFT_IOS_SELECTIVE,
                            eb,
                        )
                    }
                })?;
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                if !unsafe { sift_part_granule_head_ok(b.part, b.rec, &b.gd) } {
                    return Err(corrupt_err(format!(
                        "Granule {g0} of the part does not start with its header."
                    )));
                }
                from += 1;
            } else {
                let mut total = 0usize;
                let mut to = from;
                let mut prefixes = Vec::with_capacity(nu - from);
                while to < nu {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let g = unsafe { *granules.add(to) };
                    let sz =
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        maxalign_u64(gd_data_len(unsafe { dir.add(g as usize) }) as u64) as usize;
                    if (to > from && total + sz > GRANULE_BATCH_BYTES) || sz > GRANULE_BATCH_BYTES {
                        break;
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let b = unsafe { &*batch.add(to) };
                    prefixes.push(CByteRange {
                        off: b.base,
                        len: b.prefix_len,
                        dst_off: total as u32,
                    });
                    total += sz;
                    to += 1;
                }
                let records = scope_alloc(total.max(1), false)?.cast::<c_char>();
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_gp_part_read_ranges_try(
                            rel,
                            part,
                            prefixes.as_ptr(),
                            prefixes.len() as c_int,
                            records.cast(),
                            SIFT_IOS_SELECTIVE,
                            eb,
                        )
                    }
                })?;
                for j in from..to {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let b = unsafe { &mut *batch.add(j) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    b.rec = unsafe { records.add(prefixes[j - from].dst_off as usize) };
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    if !unsafe { sift_part_granule_head_ok(b.part, b.rec, &b.gd) } {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let g = unsafe { *granules.add(j) };
                        return Err(corrupt_err(format!(
                            "Granule {g} of the part does not start with its header."
                        )));
                    }
                }
                from = to;
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_lazy_granule_load(
    rel: *mut c_void,
    lg: *mut CLazyGranule,
    chunks: *const c_int,
    n: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = lazy_load_impl(rel, &mut *lg, chunks, n)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_lazy_granule_load_framed(
    rel: *mut c_void,
    lg: *mut CLazyGranule,
    chunks: *const c_int,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    sparse_decodes: *mut u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let lg = unsafe { &mut *lg };
        if rows.is_null() || nrows <= 0 || n <= 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = lazy_load_impl(rel, lg, chunks, n)? };
            return Ok(());
        }
        let hdrlen = 16 + lg.nchunks * 16;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let chunks_arr = unsafe { lg.rec.add(16).cast::<CChunkRef>() };
        let mut ranges: Vec<CByteRange> = Vec::with_capacity((n as usize * 4).max(32));
        let mut bytes = 0u64;
        for i in 0..n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let ci = unsafe { *chunks.add(i) };
            let Some((r, end)) = lazy_chunk_ref(lg, chunks_arr, hdrlen, ci)? else {
                continue;
            };
            let mut partial = false;
            if let Some((nframes, table_sz)) = sift_granule::part::chunk_partial_frame_table(
                r.enc, r.flags, r.len, r.nnonnull, 8192,
            ) {
                let table = table_sz as u32;
                let mut need = [0u64; 4];
                let mut nf_need = 0u32;
                for j in 0..nrows as usize {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let f = (unsafe { *rows.add(j) } as u32) / SIFT_FRAME_ROWS;
                    if f < nframes && ((need[(f >> 6) as usize] >> (f & 63)) & 1) == 0 {
                        need[(f >> 6) as usize] |= 1u64 << (f & 63);
                        nf_need += 1;
                    }
                }
                if nf_need > 0 && nf_need * 2 < nframes {
                    if r.off + table > lg.prefix_len {
                        let tfrom = r.off.max(lg.prefix_len);
                        let tr = CByteRange {
                            off: lg.base + tfrom as u64,
                            len: (r.off + table) - tfrom,
                            dst_off: tfrom,
                        };
                        let mut one = vec![tr];
                        read_granule_ranges(rel, lg.part, &mut one, lg.rec)?;
                        bytes += tr.len as u64;
                    }
                    let mut fhdr = CChunkFrameHdr::default();
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            lg.rec.add(r.off as usize).cast::<u8>(),
                            (&mut fhdr as *mut CChunkFrameHdr).cast::<u8>(),
                            8,
                        );
                    }
                    if fhdr.frame_rows == SIFT_FRAME_ROWS && fhdr.nframes == nframes {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let foff = unsafe { lg.rec.add(r.off as usize + 8).cast::<u32>() };
                        let mut run_start = nframes;
                        for f in 0..=nframes {
                            let w = f < nframes && ((need[(f >> 6) as usize] >> (f & 63)) & 1) != 0;
                            if w {
                                if run_start == nframes {
                                    run_start = f;
                                }
                            } else if run_start < nframes {
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                let lo = unsafe { *foff.add(run_start as usize) };
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                let hi = unsafe { *foff.add(f as usize) };
                                if lo <= hi && hi <= r.len - table {
                                    let abs_lo = r.off + table + lo;
                                    let abs_hi = r.off + table + hi;
                                    let rfrom = abs_lo.max(lg.prefix_len);
                                    if rfrom < abs_hi {
                                        ranges.push(CByteRange {
                                            off: lg.base + rfrom as u64,
                                            len: abs_hi - rfrom,
                                            dst_off: rfrom,
                                        });
                                        bytes += (abs_hi - rfrom) as u64;
                                    }
                                }
                                run_start = nframes;
                            }
                        }
                        partial = true;
                        if !sparse_decodes.is_null() {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { *sparse_decodes += 1 };
                        }
                    }
                }
            }
            if !partial {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *lg.loaded.add(ci as usize) = true };
                let from = r.off.max(lg.prefix_len);
                if (from as u64) < end {
                    ranges.push(CByteRange {
                        off: lg.base + from as u64,
                        len: (end - from as u64) as u32,
                        dst_off: from,
                    });
                    bytes += end - from as u64;
                }
            }
        }
        read_granule_ranges(rel, lg.part, &mut ranges, lg.rec)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = bytes };
        Ok(())
    })
}
