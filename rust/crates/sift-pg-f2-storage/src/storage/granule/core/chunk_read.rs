use super::*;
use sift_host::SiftError;

/// # Safety
/// Called via granule trampoline for `sift_granule_strs_range` (and `sift_granule_strs`).
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_granule_strs_range(
    v: *const CGranuleView,
    col: c_int,
    from: c_int,
    to_in: c_int,
    all_rows: bool,
    out: *mut CStrCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: opens chunk `col + 1`.
        let st = unsafe { sift_f2d_gran_chunk_open_try(v, col + 1, c.as_mut_ptr(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: `c` is initialized.
        let cr = unsafe { c.assume_init_mut() };
        let to = if all_rows { cr.nrows } else { to_in };
        // SAFETY: computes rank span `[k0..k1)`.
        let k0 = unsafe { sift_chunk_rank(cr, from) };
        let k1 = if to == cr.nrows {
            cr.nnonnull
        } else {
            // SAFETY: computes rank at `to`.
            unsafe { sift_chunk_rank(cr, to) }
        };
        let span = (k1 - k0).max(1) as usize;
        let mut p_arr: Vec<*const c_char> = vec![ptr::null(); span];
        let mut l_arr: Vec<u32> = vec![0u32; span];
        let mut seb = SiftErrBuf::zeroed();
        // SAFETY: decodes string range `[k0..k1)`.
        let sst = unsafe {
            sift_f2d_gran_chunk_strs_try(
                cr,
                k0,
                k1,
                p_arr.as_mut_ptr(),
                l_arr.as_mut_ptr(),
                &mut seb,
            )
        };
        if sst == SiftStatus::Ok {
            let mut k = 0usize;
            for i in from..to {
                let dst = (i - from) as usize;
                // SAFETY: checks validity and fills `out[dst]`.
                let valid = unsafe { chunk_row_valid(cr, i) };
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe {
                    *out.add(dst) = if valid {
                        let cell = CStrCell {
                            p: p_arr[k],
                            len: l_arr[k],
                            isnull: false,
                        };
                        k += 1;
                        cell
                    } else {
                        CStrCell {
                            p: ptr::null(),
                            len: 0,
                            isnull: true,
                        }
                    };
                }
            }
        }
        // SAFETY: releases non-string resources while preserving decoded strings.
        unsafe { sift_chunk_release_strs(cr) };
        if sst != SiftStatus::Ok {
            return Err(err_from_buf(sst, &seb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_dict_codes`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_granule_dict_codes(
    v: *const CGranuleView,
    col: c_int,
    map: *const u32,
    nmap: u32,
    out: *mut i64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: opens chunk `col + 1`.
        let st = unsafe { sift_f2d_gran_chunk_open_try(v, col + 1, c.as_mut_ptr(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: `c` is initialized.
        let cr = unsafe { c.assume_init_mut() };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let ref_enc = unsafe { (*cr.ref_).enc };
        let res = (|| -> Result<(), sift_host::SiftError> {
            if cr.enc != SIFT_CENC_ALL_NULL
                && !(cr.enc == SIFT_CENC_DICT_CODE && (ref_enc & SIFT_ENC_PART_DICT) != 0)
            {
                return Err(corrupt_err(format!(
                    "sift: column {col} is not coded by the dictionary of its part"
                )));
            }
            let mut codes = Vec::new();
            if cr.enc == SIFT_CENC_DICT_CODE && cr.nnonnull > 0 {
                codes.resize(cc_cap32(cr.nnonnull as usize), 0u32);
                let mut ueb = SiftErrBuf::zeroed();
                // SAFETY: decodes u32 dictionary codes.
                let ust = unsafe {
                    sift_rs_cc_blob_u32(
                        cr.body,
                        cr.body_len,
                        cr.nnonnull as u32,
                        nmap,
                        codes.as_mut_ptr(),
                        &mut ueb,
                    )
                };
                if ust != SiftStatus::Ok {
                    return Err(err_from_buf(ust, &ueb));
                }
            }
            let mut k = 0usize;
            for i in 0..(cr.nrows as usize) {
                // SAFETY: scatters mapped codes.
                let valid = unsafe { chunk_row_valid(cr, i as c_int) };
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe {
                    *isnull.add(i) = !valid;
                    if valid {
                        *out.add(i) = i64::from(*map.add(codes[k] as usize));
                        k += 1;
                    } else {
                        *out.add(i) = 0;
                    }
                }
            }
            Ok(())
        })();
        // SAFETY: closes chunk.
        unsafe { sift_chunk_close(cr) };
        res
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_chunk_len`.
pub unsafe fn sift_rs_granule_chunk_len(
    v: *const CGranuleView,
    col: c_int,
    len_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `v` is valid.
        let vr = unsafe { &*v };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { check_col(vr, col)? };
        // SAFETY: `col + 1 < nchunks`.
        let cref = unsafe { &*chunks_ptr(vr.hdr).add((col + 1) as usize) };
        if (cref.flags & SIFT_CHUNK_ELEMS) == 0 {
            // SAFETY: writes granule row count.
            unsafe { *len_out = c_int::from((*vr.hdr).nrows) };
            return Ok(());
        }
        let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: opens element chunk to read its element count.
        let st = unsafe { sift_f2d_gran_chunk_open_try(v, col + 1, c.as_mut_ptr(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: reads `c.nrows` and closes chunk.
        let cr = unsafe { c.assume_init_mut() };
        let nrows = cr.nrows;
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe {
            sift_chunk_close(cr);
            *len_out = nrows;
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_tags`.
pub unsafe fn sift_rs_granule_tags(
    v: *const CGranuleView,
    col: c_int,
    tag: *mut u8,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `v` is valid.
        let vr = unsafe { &*v };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { check_col(vr, col)? };
        // SAFETY: `col + 1 < nchunks`.
        let cref = unsafe { &*chunks_ptr(vr.hdr).add((col + 1) as usize) };
        if (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
            let n: c_int = if (cref.flags & SIFT_CHUNK_ELEMS) == 0 {
                // SAFETY: `vr.hdr` is valid.
                c_int::from(unsafe { (*vr.hdr).nrows })
            } else {
                let mut len: c_int = 0;
                crate::guard::host_try(|leb| {
                    // SAFETY: gets element chunk length.
                    unsafe { sift_rs_granule_chunk_len(v, col, &mut len, leb) }
                })?;
                len
            };
            // SAFETY: zeroes `tag[0..n)`.
            unsafe {
                ptr::write_bytes(tag, 0, n.max(0) as usize);
                *n_out = n;
            }
            return Ok(());
        }
        let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: opens chunk `col + 1`.
            unsafe { sift_f2d_gran_chunk_open_try(v, col + 1, c.as_mut_ptr(), eb) }
        })?;
        // SAFETY: `c` is initialized.
        let cr = unsafe { c.assume_init_mut() };
        let n = cr.nrows;
        // SAFETY: zeroes `tag[0..n)`.
        unsafe { ptr::write_bytes(tag, 0, n.max(0) as usize) };
        if !cr.exc.is_null() {
            // SAFETY: scatters exception tags into `tag`.
            let nent = usize::from(unsafe { (*cr.exc).n_entries });
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let ents = unsafe { slice::from_raw_parts(exc_entries(cr.exc), nent) };
            for e in ents {
                // SAFETY: `e.row_idx < n`.
                unsafe { *tag.add(usize::from(e.row_idx)) = e.reserved };
            }
        }
        // SAFETY: closes chunk and writes `n_out`.
        unsafe {
            sift_chunk_close(cr);
            *n_out = n;
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_exc_reader_open`.
pub unsafe fn sift_rs_exc_reader_open(
    v: *const CGranuleView,
    col: c_int,
    er: *mut CExcReader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: zeroes `er`.
        unsafe { ptr::write_bytes(er, 0, 1) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let vr = unsafe { &*v };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { check_col(vr, col)? };
        // SAFETY: `col + 1 < nchunks`.
        let cref = unsafe { &*chunks_ptr(vr.hdr).add((col + 1) as usize) };
        if (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
            return Ok(());
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let err_ref = unsafe { &mut *er };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: opens chunk `col + 1` into `er->chunk`.
        let st = unsafe { sift_f2d_gran_chunk_open_try(v, col + 1, &mut err_ref.chunk, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        err_ref.open = true;
        if err_ref.chunk.exc.is_null() {
            return Ok(());
        }
        // SAFETY: populates exception reader pointers from `chunk.exc`.
        unsafe {
            err_ref.entries = exc_entries(err_ref.chunk.exc);
            err_ref.n_entries = u32::from((*err_ref.chunk.exc).n_entries);
            err_ref.payloads = err_ref
                .entries
                .add((err_ref.n_entries as usize) + 1)
                .cast::<c_char>();
            err_ref.mask = exc_mask_of(err_ref.chunk.exc);
        }
        Ok(())
    })
}

pub fn exc_payload_one(
    v: &CGranuleView,
    col: c_int,
    i: c_int,
) -> Result<(*const c_char, u32), SiftError> {
    // SAFETY: zero-initialized `SiftExcReader` (128 bytes).
    let mut er: CExcReader = unsafe { core::mem::zeroed() };
    let mut len = 0u32;
    let mut p: *const c_char = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    let st =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_granule_exc_payload_in(v, col, i, &mut er, &mut len, &mut p, &mut eb) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_exc_reader_close(&mut er) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((p, len))
}

/// # Safety
/// Called via granule trampoline for `sift_granule_exc_payload_in`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_granule_exc_payload_in(
    v: *const CGranuleView,
    col: c_int,
    row: c_int,
    er: *mut CExcReader,
    len_out: *mut u32,
    pay_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: outputs are writable.
        unsafe {
            *len_out = 0;
            *pay_out = ptr::null();
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let vr = unsafe { &*v };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { check_col(vr, col)? };
        // SAFETY: `col + 1 < nchunks`.
        let cref = unsafe { &*chunks_ptr(vr.hdr).add((col + 1) as usize) };
        if (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
            return Ok(());
        }
        if (cref.flags & (SIFT_CHUNK_COMPRESSED | SIFT_CHUNK_ELEMS)) == 0 {
            // Fast in-place lookup directly inside uncompressed chunk record.
            // SAFETY: `vr.hdr` is valid.
            let nrows = c_int::from(unsafe { (*vr.hdr).nrows });
            // SAFETY: computes validity bitmap byte length.
            let vlen = unsafe { sift_chunk_validity_len(cref, nrows) };
            if u64::from(vlen) + 8 > u64::from(cref.len) {
                return Err(corrupt_err("sift: the exceptions of a chunk do not fit it"));
            }
            let chunk_base = if !vr.chunks.is_null() {
                if cref.len == 0 {
                    vr.rec.cast::<u8>()
                } else {
                    // SAFETY: `vr.chunks` holds `nchunks` chunk pointers.
                    let cp = unsafe { *vr.chunks.add((col + 1) as usize) };
                    if cp.is_null() {
                        return Err(crate::f2::storage::common::invalid_err(format!(
                            "sift: chunk {} is not loaded in the granule view",
                            col + 1
                        )));
                    }
                    cp.cast::<u8>()
                }
            } else {
                // SAFETY: `cref.off <= vr.len`.
                unsafe { vr.rec.cast::<u8>().add(cref.off as usize) }
            };
            // SAFETY: `vlen + 8 <= cref.len`.
            let h = unsafe { chunk_base.add(vlen as usize).cast::<CExcHeader>() };
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let hr = unsafe { *h };
            if usize::from(hr.n_entries) > SIFT_GRANULE_ROWS
                || u64::from(vlen) + exc_block_len(hr) > u64::from(cref.len)
            {
                return Err(corrupt_err("sift: the exceptions of a chunk do not fit it"));
            }
            if (hr.flags & SIFT_EXC_KINDS_PACKED) != 0
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                || !unsafe { exc_row_maybe(exc_mask_of(h), row as u32) }
            {
                return Ok(());
            }
            let nent = usize::from(hr.n_entries);
            // SAFETY: `exc_block_len(&hr)` verified within chunk bounds.
            let ents_ptr = unsafe { exc_entries(h) };
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let ents = unsafe { slice::from_raw_parts(ents_ptr, nent + 1) };
            let pos = ents[..nent].partition_point(|e| c_int::from(e.row_idx) < row);
            if pos >= nent || c_int::from(ents[pos].row_idx) != row {
                return Ok(());
            }
            let p0 = ents[pos].payload_off;
            let p1 = ents[pos + 1].payload_off;
            if p1 < p0 || p1 > hr.payload_bytes {
                return Err(corrupt_err(format!(
                    "sift: the payloads of the exceptions of a chunk do not fit their {} bytes",
                    hr.payload_bytes
                )));
            }
            let plen = p1 - p0;
            // SAFETY: writes `len_out` and `pay_out`.
            unsafe {
                *len_out = plen;
                if plen > 0 {
                    *pay_out = ents_ptr.add(nent + 1).cast::<c_char>().add(p0 as usize);
                }
            }
            return Ok(());
        }

        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let er_ref = unsafe { &mut *er };
        if !er_ref.open {
            let mut oeb = SiftErrBuf::zeroed();
            // SAFETY: lazily opens `er`.
            let ost = unsafe { sift_rs_exc_reader_open(v, col, er, &mut oeb) };
            if ost != SiftStatus::Ok {
                return Err(err_from_buf(ost, &oeb));
            }
        }
        // SAFETY: seeks exception entry for `row`.
        let e = unsafe { exc_seek(er_ref, row as u32) };
        if e.is_null() {
            return Ok(());
        }
        // SAFETY: `e` and `e.add(1)` are within `entries[..=n_entries]`.
        let (p0, p1) = unsafe { ((*e).payload_off, (*e.add(1)).payload_off) };
        let plen = p1 - p0;
        // SAFETY: writes `len_out`.
        unsafe { *len_out = plen };
        if plen == 0 {
            return Ok(());
        }
        // SAFETY: `p0 + plen <= payload_bytes`.
        let mut pay = unsafe { er_ref.payloads.add(p0 as usize) };
        if (er_ref.chunk.owned & SIFT_CHUNK_OWN_RAW) != 0 {
            let mut aeb = SiftErrBuf::zeroed();
            // SAFETY: copies payload out before `er` is closed.
            let copy = unsafe { sift_f2d_scope_alloc(plen as usize, false, &mut aeb) }.cast::<u8>();
            if copy.is_null() {
                return Err(oom_err());
            }
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { ptr::copy_nonoverlapping(pay.cast::<u8>(), copy, plen as usize) };
            pay = copy.cast::<c_char>();
        }
        // SAFETY: `pay_out` is writable.
        unsafe { *pay_out = pay };
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_visit_wide`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_granule_visit_wide(
    v: *const CGranuleView,
    c0_in: c_int,
    c1_in: c_int,
    cols: *const bool,
    r0_in: c_int,
    r1_in: c_int,
    visit: CGranuleWideVisitFn,
    arg: *mut c_void,
    stopped_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `stopped_out` is writable and `v` is valid.
        unsafe { *stopped_out = false };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let vr = unsafe { &*v };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let hdr = unsafe { &*vr.hdr };
        let ncols = c_int::from(hdr.nchunks) - 1;
        let c0 = c0_in.max(0);
        let c1 = c1_in.min(ncols);
        let r0 = r0_in.max(0);
        let r1 = r1_in.min(c_int::from(hdr.nrows));
        if c0 >= c1 || r0 >= r1 {
            return Ok(());
        }
        let mut tag: Vec<u8> = Vec::new();
        let mut stopped = false;
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let chunks = unsafe { chunks_ptr(vr.hdr) };
        for c in c0..c1 {
            if stopped {
                break;
            }
            // SAFETY: `c < ncols` and `cols` is null or holds `ncols` bools.
            if !cols.is_null() && !unsafe { *cols.add(c as usize) } {
                continue;
            }
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let cref = unsafe { &*chunks.add((c + 1) as usize) };
            if (cref.flags & SIFT_CHUNK_ELEMS) != 0
                || (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0
            {
                continue;
            }
            if tag.is_empty() {
                tag.resize(usize::from(hdr.nrows), 0u8);
            }
            let mut ntag: c_int = 0;
            let mut teb = SiftErrBuf::zeroed();
            // SAFETY: decodes exception tags for column `c`.
            let tst = unsafe { sift_rs_granule_tags(v, c, tag.as_mut_ptr(), &mut ntag, &mut teb) };
            if tst != SiftStatus::Ok {
                return Err(err_from_buf(tst, &teb));
            }
            let mut er = core::mem::MaybeUninit::<CExcReader>::zeroed();
            // SAFETY: zero-initialized `SiftExcReader`.
            let er_ref = unsafe { er.assume_init_mut() };
            let visit_res = (|| -> Result<(), sift_host::SiftError> {
                for r in r0..r1 {
                    if tag[r as usize] == SIFT_COLTAG_WIDE_BLOB {
                        let mut plen = 0u32;
                        let mut pay: *const c_char = ptr::null();
                        let mut peb = SiftErrBuf::zeroed();
                        // SAFETY: reads wide-blob exception payload for `(c, r)`.
                        let pst = unsafe {
                            sift_rs_granule_exc_payload_in(
                                v, c, r, er_ref, &mut plen, &mut pay, &mut peb,
                            )
                        };
                        if pst != SiftStatus::Ok {
                            return Err(err_from_buf(pst, &peb));
                        }
                        // SAFETY: invokes caller visitor callback.
                        if unsafe { visit(v, c, r as u16, pay, plen, arg) } {
                            stopped = true;
                            break;
                        }
                    }
                }
                Ok(())
            })();
            // SAFETY: closes exception reader.
            unsafe { sift_exc_reader_close(er_ref) };
            visit_res?;
        }
        // SAFETY: `stopped_out` is writable.
        unsafe { *stopped_out = stopped };
        Ok(())
    })
}
