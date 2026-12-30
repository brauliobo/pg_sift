use super::*;
use sift_host::SiftError;
pub unsafe fn sift_rs_granule_strs_range(
    v: *const CGranuleView,
    col: c_int,
    from: c_int,
    to_in: c_int,
    all_rows: bool,
    out: *mut CStrCell,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let to = if all_rows { cr.nrows } else { to_in };
        let k0 = sift_chunk_rank(&*cr, from);
        let k1 = if to == cr.nrows {
            cr.nnonnull
        } else {
            sift_chunk_rank(&*cr, to)
        };
        let span = (k1 - k0).max(1) as usize;
        let mut p_arr: Vec<*const c_char> = vec![ptr::null(); span];
        let mut l_arr: Vec<u32> = vec![0u32; span];
        let mut seb = SiftErrBuf::default();
        let sst = sift_f2d_gran_chunk_strs_try(
            cr,
            k0,
            k1,
            p_arr.as_mut_ptr(),
            l_arr.as_mut_ptr(),
            &mut seb,
        );
        if sst == SiftStatus::Ok {
            let mut k = 0usize;
            for i in from..to {
                let dst = (i - from) as usize;
                let valid = chunk_row_valid(cr, i);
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
        sift_chunk_release_strs(cr);
        sift_pg_base::pg::error::check_status(sst, &seb)?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_granule_dict_codes(
    v: *const CGranuleView,
    col: c_int,
    map: *const u32,
    nmap: u32,
    out: *mut i64,
    isnull: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = CChunk::default();
            sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
            let cr = &mut c;
            let ref_enc = (*cr.ref_).enc;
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
                    sift_rs_cc_blob_u32(
                        cr.body,
                        cr.body_len,
                        cr.nnonnull as u32,
                        nmap,
                        codes.as_mut_ptr(),
                    )?;
                }
                let mut k = 0usize;
                for i in 0..(cr.nrows as usize) {
                    let valid = chunk_row_valid(cr, i as i32);
                    *isnull.add(i) = !valid;
                    if valid {
                        *out.add(i) = i64::from(*map.add(codes[k] as usize));
                        k += 1;
                    } else {
                        *out.add(i) = 0;
                    }
                }
                Ok(())
            })();
            sift_chunk_close(cr);
            res
        })
    }
}
pub unsafe fn sift_rs_granule_chunk_len(
    v: *const CGranuleView,
    col: c_int,
    len_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let vr = &*v;
        check_col(vr, col)?;
        let cref = &*chunks_ptr(vr.hdr).add((col + 1) as usize);
        if (cref.flags & SIFT_CHUNK_ELEMS) == 0 {
            *len_out = c_int::from((*vr.hdr).nrows);
            return Ok(());
        }
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let nrows = cr.nrows;
        sift_chunk_close(cr);
        *len_out = nrows;
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_tags(
    v: *const CGranuleView,
    col: c_int,
    tag: *mut u8,
    n_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let vr = &*v;
        check_col(vr, col)?;
        let cref = &*chunks_ptr(vr.hdr).add((col + 1) as usize);
        if (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
            let n: c_int = if (cref.flags & SIFT_CHUNK_ELEMS) == 0 {
                c_int::from((*vr.hdr).nrows)
            } else {
                let mut len: c_int = 0;
                sift_rs_granule_chunk_len(v, col, &mut len)?;
                len
            };
            sift_pg_base::guard::opt_slice_mut(tag, n.max(0) as usize)
                .fill(sift_pg_base::zero::FromZeros::new_zeroed());
            *n_out = n;
            return Ok(());
        }
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let n = cr.nrows;
        sift_pg_base::guard::opt_slice_mut(tag, n.max(0) as usize)
            .fill(sift_pg_base::zero::FromZeros::new_zeroed());
        if !cr.exc.is_null() {
            let nent = usize::from((*cr.exc).n_entries);
            let ents = sift_pg_base::guard::opt_slice(exc_entries(cr.exc), nent);
            for e in ents {
                *tag.add(usize::from(e.row_idx)) = e.reserved;
            }
        }
        sift_chunk_close(cr);
        *n_out = n;
        Ok(())
    }
}
pub unsafe fn sift_rs_exc_reader_open(
    v: *const CGranuleView,
    col: c_int,
    er: *mut CExcReader,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *er = sift_pg_base::zero::FromZeros::new_zeroed();
        let vr = &*v;
        check_col(vr, col)?;
        let cref = &*chunks_ptr(vr.hdr).add((col + 1) as usize);
        if (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
            return Ok(());
        }
        let err_ref = &mut *er;
        sift_f2d_gran_chunk_open_try(v, col + 1, &mut err_ref.chunk)?;
        err_ref.open = true;
        if err_ref.chunk.exc.is_null() {
            return Ok(());
        }
        err_ref.entries = exc_entries(err_ref.chunk.exc);
        err_ref.n_entries = u32::from((*err_ref.chunk.exc).n_entries);
        err_ref.payloads = err_ref
            .entries
            .add((err_ref.n_entries as usize) + 1)
            .cast::<c_char>();
        err_ref.mask = exc_mask_of(err_ref.chunk.exc);
        Ok(())
    }
}
pub fn exc_payload_one(
    v: &CGranuleView,
    col: c_int,
    i: c_int,
) -> Result<(*const c_char, u32), SiftError> {
    let mut er = CExcReader::default();
    let mut len = 0u32;
    let mut p = ptr::null();
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_granule_exc_payload_in(v, col, i, &mut er, &mut len, &mut p)
        })
    };
    unsafe { sift_exc_reader_close(&mut er) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok((p, len))
}
pub unsafe fn sift_rs_granule_exc_payload_in(
    v: *const CGranuleView,
    col: c_int,
    row: c_int,
    er: *mut CExcReader,
    len_out: *mut u32,
    pay_out: *mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *len_out = 0;
        *pay_out = ptr::null();
        let vr = &*v;
        check_col(vr, col)?;
        let cref = &*chunks_ptr(vr.hdr).add((col + 1) as usize);
        if (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
            return Ok(());
        }
        if (cref.flags & (SIFT_CHUNK_COMPRESSED | SIFT_CHUNK_ELEMS)) == 0 {
            let nrows = c_int::from((*vr.hdr).nrows);
            let vlen = sift_chunk_validity_len(cref, nrows);
            if u64::from(vlen) + 8 > u64::from(cref.len) {
                return Err(corrupt_err("sift: the exceptions of a chunk do not fit it"));
            }
            let chunk_base = if !vr.chunks.is_null() {
                if cref.len == 0 {
                    vr.rec.cast::<u8>()
                } else {
                    let cp = *vr.chunks.add((col + 1) as usize);
                    if cp.is_null() {
                        return Err(crate::f2::storage::common::invalid_err(format!(
                            "sift: chunk {} is not loaded in the granule view",
                            col + 1
                        )));
                    }
                    cp.cast::<u8>()
                }
            } else {
                vr.rec.cast::<u8>().add(cref.off as usize)
            };
            let h = chunk_base.add(vlen as usize).cast::<CExcHeader>();
            let hr = *h;
            if usize::from(hr.n_entries) > SIFT_GRANULE_ROWS
                || u64::from(vlen) + exc_block_len(hr) > u64::from(cref.len)
            {
                return Err(corrupt_err("sift: the exceptions of a chunk do not fit it"));
            }
            if (hr.flags & SIFT_EXC_KINDS_PACKED) != 0 || !exc_row_maybe(exc_mask_of(h), row as u32)
            {
                return Ok(());
            }
            let nent = usize::from(hr.n_entries);
            let ents_ptr = exc_entries(h);
            let ents = sift_pg_base::guard::opt_slice(ents_ptr, nent + 1);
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
            *len_out = plen;
            if plen > 0 {
                *pay_out = ents_ptr.add(nent + 1).cast::<c_char>().add(p0 as usize);
            }
            return Ok(());
        }
        let er_ref = &mut *er;
        if !er_ref.open {
            sift_rs_exc_reader_open(v, col, er)?;
        }
        let e = exc_seek(er_ref, row as u32);
        if e.is_null() {
            return Ok(());
        }
        let (p0, p1) = ((*e).payload_off, (*e.add(1)).payload_off);
        let plen = p1 - p0;
        *len_out = plen;
        if plen == 0 {
            return Ok(());
        }
        let mut pay = er_ref.payloads.add(p0 as usize);
        if (er_ref.chunk.owned & SIFT_CHUNK_OWN_RAW) != 0 {
            let mut aeb = SiftErrBuf::default();
            let copy = sift_f2d_scope_alloc(plen as usize, false, &mut aeb).cast::<u8>();
            if copy.is_null() {
                return Err(oom_err());
            }
            sift_pg_base::guard::copy_opt(pay.cast::<u8>(), copy, plen as usize);
            pay = copy.cast::<c_char>();
        }
        *pay_out = pay;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsGranuleVisitWideArgs {
    pub v: *const CGranuleView,
    pub c0_in: c_int,
    pub c1_in: c_int,
    pub cols: *const bool,
    pub r0_in: c_int,
    pub r1_in: c_int,
    pub visit: CGranuleWideVisitFn,
    pub arg: *mut c_void,
    pub stopped_out: *mut bool,
}
pub unsafe fn sift_rs_granule_visit_wide(
    SiftRsGranuleVisitWideArgs {
        v,
        c0_in,
        c1_in,
        cols,
        r0_in,
        r1_in,
        visit,
        arg,
        stopped_out,
    }: SiftRsGranuleVisitWideArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *stopped_out = false;
        let vr = &*v;
        let hdr = &*vr.hdr;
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
        let chunks = chunks_ptr(vr.hdr);
        for c in c0..c1 {
            if stopped {
                break;
            }
            if !cols.is_null() && !*cols.add(c as usize) {
                continue;
            }
            let cref = &*chunks.add((c + 1) as usize);
            if (cref.flags & SIFT_CHUNK_ELEMS) != 0
                || (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0
            {
                continue;
            }
            if tag.is_empty() {
                tag.resize(usize::from(hdr.nrows), 0u8);
            }
            let mut ntag: c_int = 0;
            sift_rs_granule_tags(v, c, tag.as_mut_ptr(), &mut ntag)?;
            let mut er = CExcReader::default();
            let er_ref = &mut er;
            let visit_res = (|| -> Result<(), sift_host::SiftError> {
                for r in r0..r1 {
                    if tag[r as usize] == SIFT_COLTAG_WIDE_BLOB {
                        let (mut plen, mut pay) = (0u32, ptr::null());
                        sift_rs_granule_exc_payload_in(v, c, r, er_ref, &mut plen, &mut pay)?;
                        if visit(v, c, r as u16, pay, plen, arg) {
                            stopped = true;
                            break;
                        }
                    }
                }
                Ok(())
            })();
            sift_exc_reader_close(er_ref);
            visit_res?;
        }
        *stopped_out = stopped;
        Ok(())
    }
}
