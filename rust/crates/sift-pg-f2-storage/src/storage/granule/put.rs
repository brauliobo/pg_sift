//! Live C-ABI cutover for `src/col/granule/put.c` and `src/col/granule/part/range_zone.c`.

use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_pg_base::host_result;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;

use crate::f2::storage::abi::base::{
    CColIn, CGranuleDesc, CPartBuf, CRangeZone, SEC_RANGE_ZONES, SIFT_GRANULE_ROWS,
    sift_f2d_part_buf_append_try, sift_f2d_part_read_sec_try,
};
use crate::f2::storage::abi::granule::{
    CChunkOpts, CChunkRef, CGranuleHeader, CGranuleIn, CStringInfoData, SIFT_CHUNK_ELEMS,
    SIFT_CHUNK_GROUP_MAX, SIFT_CHUNK_GROUP_SHIFT, SIFT_CHUNK_WIDE_STR_MIN, SIFT_COL_TID_IDX,
    SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_HAS_NULLS, SIFT_GRANULE_MAGIC, sift_chunk_payload,
    sift_f2d_gran_chunk_put_spliced_try, sift_f2d_gran_chunk_put_tids_try,
    sift_f2d_gran_chunk_put_try, sift_f2d_gran_col_range_span, sift_f2d_gran_part_buf_pad8,
    sift_f2d_gran_part_buf_reset, sift_f2d_gran_part_buf_zero, sift_f2d_gran_range_zone_types,
    sift_f2d_gran_sb_append, sift_f2d_gran_sb_init, sift_f2d_gran_sb_pad8, sift_f2d_gran_sb_spaces,
    sift_f2d_scope_free,
};
use crate::f2::storage::common::{err_from_buf, invalid_err, limit_err};
const VALUE_BYTES_MAX: u64 = 32;
const CHUNK_BYTES_MAX: u64 = (core::mem::size_of::<CChunkRef>() as u64) + 64;

unsafe fn chunk_rows(in_: &CGranuleIn, col: &CColIn) -> Result<c_int, sift_host::SiftError> {
    if col.group1 == 0 {
        return Ok(in_.nrows);
    }
    let gidx = c_int::from(col.group1) - 1;
    if gidx > SIFT_CHUNK_GROUP_MAX {
        return Err(limit_err(
            format!(
                "sift: column {gidx} holds the lengths of arrays whose elements are kept, past the {SIFT_CHUNK_GROUP_MAX} columns a granule can name"
            ),
            "Keep fewer arrays of objects in the paths of the index.",
        ));
    }
    // SAFETY: `gidx < in_.ncols` and `g.eoff` holds `in_.nrows + 1` offsets.
    let g = unsafe { &*in_.cols.add(gidx as usize) };
    let (e0, en) = unsafe { (*g.eoff, *g.eoff.add(in_.nrows as usize)) };
    Ok((en - e0) as c_int)
}

fn granule_rows_check(in_: &CGranuleIn) -> Result<(), sift_host::SiftError> {
    if in_.nrows < 1 || (in_.nrows as usize) > SIFT_GRANULE_ROWS {
        return Err(invalid_err(format!(
            "sift: a granule holds 1 to {SIFT_GRANULE_ROWS} rows, not {}",
            in_.nrows
        )));
    }
    Ok(())
}

unsafe fn chunk_opts(in_: &CGranuleIn, c: c_int) -> CChunkOpts {
    let mut opt = CChunkOpts {
        tier: in_.tier,
        alg: in_.compress_alg,
        dict: ptr::null(),
        fsst: ptr::null(),
        cdict: ptr::null(),
        framed: in_.framed,
        framed_large: in_.framed_large,
        _pad: [0; 6],
    };
    if c == SIFT_COL_TID_IDX {
        return opt;
    }
    let idx = (c - 1) as usize;
    if !in_.dicts.is_null() {
        // SAFETY: `in_.dicts` holds `in_.ncols` pointers.
        opt.dict = unsafe { *in_.dicts.add(idx) };
    }
    if !in_.part_fsst.is_null() {
        // SAFETY: `in_.part_fsst` holds `in_.ncols` pointers.
        opt.fsst = unsafe { *in_.part_fsst.add(idx) };
    }
    if !in_.part_cdict.is_null() {
        // SAFETY: `in_.part_cdict` holds `in_.ncols` pointers.
        opt.cdict = unsafe { *in_.part_cdict.add(idx) };
    }
    opt
}

fn chunk_mark_elems(ref_: &mut CChunkRef, col: &CColIn) {
    if col.group1 > 0 {
        ref_.flags |= SIFT_CHUNK_ELEMS | ((col.group1 - 1) << SIFT_CHUNK_GROUP_SHIFT);
    }
}

unsafe fn fill_desc(in_: &CGranuleIn, start: u64, len: u32, crc: u32, nulls: bool) -> CGranuleDesc {
    // SAFETY: `in_.tid` holds `in_.nrows >= 1` TIDs.
    let tids = unsafe { slice::from_raw_parts(in_.tid, in_.nrows as usize) };
    let (tmin, tmax) = tids[1..]
        .iter()
        .fold((tids[0], tids[0]), |(lo, hi), &t| (lo.min(t), hi.max(t)));
    let mut flags = 0u16;
    if in_.all_frozen {
        flags |= SIFT_GDESC_ALL_FROZEN;
    }
    if nulls {
        flags |= SIFT_GDESC_HAS_NULLS;
    }
    CGranuleDesc {
        data_off: start,
        data_len: len,
        nrows: in_.nrows as u16,
        flags,
        crc32c: crc,
        single_cmin: 0,
        min_xid: in_.min_xid,
        max_xid: in_.max_xid,
        tid_min: tmin,
        tid_max: tmax,
        row_base: in_.row_base,
    }
}

/// # Safety
/// Called via granule trampoline for `sift_granule_has_wide_str`.
pub(crate) unsafe fn sift_rs_granule_has_wide_str(
    ir: &CGranuleIn,
    wide_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut bytes = (ir.nrows as u64) * VALUE_BYTES_MAX + CHUNK_BYTES_MAX;
    for col in unsafe { sift_pg_base::guard::opt_slice(ir.cols, ir.ncols as usize) } {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let n = unsafe { chunk_rows(ir, col)? };
        // SAFETY: computes column payload size.
        let pay = unsafe { sift_chunk_payload(col, n) };
        bytes += pay + (n as u64) * VALUE_BYTES_MAX + CHUNK_BYTES_MAX;
    }
    *wide_out = bytes >= SIFT_CHUNK_WIDE_STR_MIN;
    Ok(())
}

pub fn sift_rs_granule_chunk_off(
    off: u64,
    len: u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    if off > u64::from(u32::MAX) || len > u64::from(u32::MAX) - off {
        return Err(limit_err(
            "sift: a granule record exceeds 4 GiB",
            "Keep fewer or smaller values per row.",
        ));
    }
    *out = off as u32;
    Ok(())
}

/// # Safety
/// Called via granule trampoline for `sift_granule_chunk_put`.
pub(crate) unsafe fn sift_rs_granule_chunk_put(
    body: *mut CStringInfoData,
    ref_: *mut CChunkRef,
    in_: *const CGranuleIn,
    c: c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `in_` and `ref_` are valid.
    let ir = unsafe { &*in_ };
    granule_rows_check(ir)?;
    // SAFETY: initializes `ref_` and `body`.
    unsafe { *ref_ = CChunkRef::default() };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    unsafe { host_result!(sift_f2d_gran_sb_init(body)) }?;
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let opt = unsafe { chunk_opts(ir, c) };
    if c == SIFT_COL_TID_IDX {
        let mut teb = SiftErrBuf::zeroed();
        // SAFETY: encodes TID chunk.
        let tst =
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_f2d_gran_chunk_put_tids_try(body, ir.tid, ir.nrows, ref_, &opt, &mut teb) };
        if tst != SiftStatus::Ok {
            return Err(err_from_buf(tst, &teb));
        }
    } else {
        // SAFETY: `c - 1 < ir.ncols`.
        let col = unsafe { &*ir.cols.add((c - 1) as usize) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let n = unsafe { chunk_rows(ir, col)? };
        // SAFETY: encodes data chunk.
        unsafe { sift_f2d_gran_chunk_put_try(body, col, n, ref_, &opt) }?;
        // SAFETY: `ref_` is writable.
        chunk_mark_elems(unsafe { &mut *ref_ }, col);
    }
    Ok(())
}

/// # Safety
/// Called via granule trampoline for `sift_granule_chunk_put_buf`.
pub unsafe fn sift_rs_granule_chunk_put_buf(
    body: *mut CPartBuf,
    ref_: *mut CChunkRef,
    in_: *const CGranuleIn,
    c: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: `in_` is valid.
            let ir = unsafe { &*in_ };
            granule_rows_check(ir)?;
            // SAFETY: resets `body`.
            unsafe { sift_f2d_gran_part_buf_reset(body) };
            if c != SIFT_COL_TID_IDX {
                // SAFETY: `c - 1 < ir.ncols`.
                let col = unsafe { &*ir.cols.add((c - 1) as usize) };
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let n = unsafe { chunk_rows(ir, col)? };
                // SAFETY: computes column payload size.
                if unsafe { sift_chunk_payload(col, n) } >= SIFT_CHUNK_WIDE_STR_MIN {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let opt = unsafe { chunk_opts(ir, c) };
                    // SAFETY: resets `ref_` and encodes spliced wide chunk.
                    unsafe { *ref_ = CChunkRef::default() };
                    let mut seb = SiftErrBuf::zeroed();
                    let sst =
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { sift_f2d_gran_chunk_put_spliced_try(body, col, n, ref_, &opt, &mut seb) };
                    if sst != SiftStatus::Ok {
                        return Err(err_from_buf(sst, &seb));
                    }
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    chunk_mark_elems(unsafe { &mut *ref_ }, col);
                    return Ok(());
                }
            }
            let mut tmp = CStringInfoData {
                data: ptr::null_mut(),
                len: 0,
                maxlen: 0,
                cursor: 0,
                pad: 0,
            };
            unsafe { sift_rs_granule_chunk_put(&mut tmp, ref_, in_, c) }?;
            let mut aeb = SiftErrBuf::zeroed();
            // SAFETY: appends `tmp` bytes to `body` and frees `tmp.data`.
            let ast = unsafe {
                sift_f2d_part_buf_append_try(body, tmp.data.cast::<u8>(), tmp.len as u64, &mut aeb)
            };
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { sift_f2d_scope_free(tmp.data.cast::<c_void>()) };
            if ast != SiftStatus::Ok {
                return Err(err_from_buf(ast, &aeb));
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// # Safety
/// Called via granule trampoline for `sift_granule_assemble_buf`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_granule_assemble_buf(
    out: *mut CPartBuf,
    in_: *const CGranuleIn,
    bodies: *const CPartBuf,
    refs: *const CChunkRef,
    desc_out: *mut CGranuleDesc,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `in_` and `out` are valid.
    let ir = unsafe { &*in_ };
    let nchunks = (ir.ncols + 1) as usize;
    let hdrlen = (core::mem::size_of::<CGranuleHeader>()
        + nchunks * core::mem::size_of::<CChunkRef>()) as u64;
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let start = unsafe { (*out).len };
    // SAFETY: reserves zeroed header + chunk ref table.
    unsafe { host_result!(sift_f2d_gran_part_buf_zero(out, hdrlen)) }?;
    let mut nulls = false;
    for c in 0..nchunks {
        // SAFETY: `c < nchunks`.
        let mut r = unsafe { *refs.add(c) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let b = unsafe { &*bodies.add(c) };
        let mut off = 0u32;
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let cur_len = unsafe { (*out).len };
        sift_rs_granule_chunk_off(cur_len - start, b.len, &mut off)?;
        r.off = off;
        nulls |= r.nnonnull != ir.nrows as u32;
        r.len = b.len as u32;
        if b.len > 0 {
            let mut aeb = SiftErrBuf::zeroed();
            // SAFETY: appends chunk body bytes.
            let ast = unsafe { sift_f2d_part_buf_append_try(out, b.data, b.len, &mut aeb) };
            if ast != SiftStatus::Ok {
                return Err(err_from_buf(ast, &aeb));
            }
        }
        let mut peb = SiftErrBuf::zeroed();
        // SAFETY: pads to 8-byte alignment.
        let pst = unsafe { sift_f2d_gran_part_buf_pad8(out, &mut peb) };
        if pst != SiftStatus::Ok {
            return Err(err_from_buf(pst, &peb));
        }
        let ref_off = (start as usize)
            + core::mem::size_of::<CGranuleHeader>()
            + c * core::mem::size_of::<CChunkRef>();
        // SAFETY: writes `CChunkRef` into reserved table.
        unsafe { ptr::write_unaligned((*out).data.add(ref_off).cast::<CChunkRef>(), r) };
    }
    let h = CGranuleHeader {
        magic: SIFT_GRANULE_MAGIC,
        nrows: ir.nrows as u16,
        nchunks: nchunks as u16,
        _pad: [0; 2],
    };
    // SAFETY: writes header and computes CRC over header + chunk table.
    let crc = unsafe {
        let hp = (*out).data.add(start as usize);
        ptr::write_unaligned(hp.cast::<CGranuleHeader>(), h);
        crc32c(slice::from_raw_parts(hp, hdrlen as usize))
    };
    let mut total_len = 0u32;
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let end_len = unsafe { (*out).len };
    sift_rs_granule_chunk_off(end_len - start, 0, &mut total_len)?;
    // SAFETY: writes output descriptor.
    unsafe { *desc_out = fill_desc(ir, start, total_len, crc, nulls) };
    Ok(())
}

fn encode_all_chunks<B: Clone>(
    nchunks: usize,
    empty: B,
    mut put_chunk: impl FnMut(&mut B, &mut CChunkRef, c_int, *mut SiftErrBuf) -> SiftStatus,
) -> (Vec<B>, Vec<CChunkRef>, Result<(), sift_host::SiftError>) {
    let mut bodies = vec![empty; nchunks];
    let mut refs = vec![CChunkRef::default(); nchunks];
    for (c, (body, cref)) in bodies.iter_mut().zip(refs.iter_mut()).enumerate() {
        if let Err(e) = host_result!(put_chunk(body, cref, c as c_int)) {
            return (bodies, refs, Err(e));
        }
    }
    (bodies, refs, Ok(()))
}

/// # Safety
/// Called via granule trampoline for `sift_granule_encode_buf`.
pub unsafe fn sift_rs_granule_encode_buf(
    out: *mut CPartBuf,
    in_: *const CGranuleIn,
    desc_out: *mut CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: `in_` is valid.
            let nchunks = (unsafe { (*in_).ncols } + 1) as usize;
            let (bodies, refs, enc_res) = encode_all_chunks(
                nchunks,
                CPartBuf {
                    data: ptr::null_mut(),
                    len: 0,
                    cap: 0,
                },
                |b, r, c, eb| {
                    // SAFETY: encodes chunk `c`.
                    unsafe { sift_rs_granule_chunk_put_buf(b, r, in_, c, eb) }
                },
            );
            let res = enc_res.and_then(|()| unsafe {
                sift_rs_granule_assemble_buf(out, in_, bodies.as_ptr(), refs.as_ptr(), desc_out)
            });
            for b in &bodies {
                if !b.data.is_null() {
                    // SAFETY: frees temporary chunk buffer.
                    unsafe { sift_f2d_scope_free(b.data.cast::<c_void>()) };
                }
            }
            res
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// # Safety
/// Called via granule trampoline for `sift_granule_encode`.
pub unsafe fn sift_rs_granule_encode(
    out: *mut CStringInfoData,
    in_: *const CGranuleIn,
    desc_out: *mut CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: `in_` is valid.
            let ir = unsafe { &*in_ };
            let nchunks = (ir.ncols + 1) as usize;
            let (bodies, refs, enc_res) = encode_all_chunks(
                nchunks,
                CStringInfoData {
                    data: ptr::null_mut(),
                    len: 0,
                    maxlen: 0,
                    cursor: 0,
                    pad: 0,
                },
                |b, r, c, eb| {
                    // SAFETY: encodes chunk `c`.
                    unsafe {
                        sift_pg_base::guard::run_ffi(eb, || sift_rs_granule_chunk_put(b, r, in_, c))
                    }
                },
            );
            let res = enc_res.and_then(|()| -> Result<(), sift_host::SiftError> {
                let hdrlen = core::mem::size_of::<CGranuleHeader>()
                    + nchunks * core::mem::size_of::<CChunkRef>();
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let start = unsafe { (*out).len } as usize;
                let mut seb = SiftErrBuf::zeroed();
                // SAFETY: reserves header + chunk table in `out`.
                let sst = unsafe { sift_f2d_gran_sb_spaces(out, hdrlen as c_int, &mut seb) };
                if sst != SiftStatus::Ok {
                    return Err(err_from_buf(sst, &seb));
                }
                let mut nulls = false;
                for c in 0..nchunks {
                    let mut r = refs[c];
                    nulls |= r.nnonnull != ir.nrows as u32;
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let cur_len = unsafe { (*out).len } as usize;
                    r.off = (cur_len - start) as u32;
                    r.len = bodies[c].len as u32;
                    let mut aeb = SiftErrBuf::zeroed();
                    // SAFETY: appends chunk body and pads to 8 bytes.
                    let ast = unsafe {
                        sift_f2d_gran_sb_append(
                            out,
                            bodies[c].data.cast::<u8>(),
                            bodies[c].len as usize,
                            &mut aeb,
                        )
                    };
                    if ast != SiftStatus::Ok {
                        return Err(err_from_buf(ast, &aeb));
                    }
                    let mut peb = SiftErrBuf::zeroed();
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let pst = unsafe { sift_f2d_gran_sb_pad8(out, &mut peb) };
                    if pst != SiftStatus::Ok {
                        return Err(err_from_buf(pst, &peb));
                    }
                    let ref_off = start
                        + core::mem::size_of::<CGranuleHeader>()
                        + c * core::mem::size_of::<CChunkRef>();
                    // SAFETY: writes `CChunkRef` into reserved header table.
                    unsafe {
                        ptr::write_unaligned((*out).data.byte_add(ref_off).cast::<CChunkRef>(), r);
                    }
                }
                let h = CGranuleHeader {
                    magic: SIFT_GRANULE_MAGIC,
                    nrows: ir.nrows as u16,
                    nchunks: nchunks as u16,
                    _pad: [0; 2],
                };
                // SAFETY: writes header and computes CRC.
                let crc = unsafe {
                    let hp = (*out).data.cast::<u8>().add(start);
                    ptr::write_unaligned(hp.cast::<CGranuleHeader>(), h);
                    crc32c(slice::from_raw_parts(hp, hdrlen))
                };
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let end_len = unsafe { (*out).len } as usize;
                // SAFETY: writes output descriptor.
                unsafe {
                    *desc_out = fill_desc(ir, start as u64, (end_len - start) as u32, crc, nulls);
                }
                Ok(())
            });
            for b in &bodies {
                if !b.data.is_null() {
                    // SAFETY: frees temporary chunk buffer.
                    unsafe { sift_f2d_scope_free(b.data.cast::<c_void>()) };
                }
            }
            res
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/* ---- Range Zones (replaces src/col/granule/part/range_zone.c) ---- */

/// # Safety
/// `rel` and `rows` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_range_zone_types(rel: *mut HostRel, rows: *const c_void) -> *mut u32 {
    // SAFETY: delegates PG catalog lookup to C helper.
    unsafe { sift_f2d_gran_range_zone_types(rel, rows) }
}

unsafe fn zone_of_range(z: &mut CRangeZone, col: &CColIn, nrows: usize) -> bool {
    z.min = [i64::MAX, i64::MAX];
    z.max = [i64::MIN, i64::MIN];
    for r in 0..nrows {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        if !col.isnull.is_null() && unsafe { *col.isnull.add(r) } {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            if !col.tag.is_null() && unsafe { *col.tag.add(r) } != 0 {
                return false;
            }
            continue;
        }
        let (val, len) = if !col.pdict.is_null() {
            // SAFETY: reads dictionary string for `col.dcode[r]`.
            let code = unsafe { *col.dcode.add(r) } as usize;
            // SAFETY: `col.pdict` is non-null.
            let pd = unsafe { &*col.pdict };
            // SAFETY: `code < pd.n`.
            unsafe { (*pd.p.add(code), *pd.len.add(code) as usize) }
        } else {
            // SAFETY: reads raw string `col.s[r]`.
            unsafe { (*col.s.add(r), *col.slen.add(r) as usize) }
        };
        if len > 32 {
            return false;
        }
        let mut image = [0u64; 4];
        if len > 0 && !val.is_null() {
            // SAFETY: copies `len <= 32` bytes into aligned `image`.
            unsafe {
                ptr::copy_nonoverlapping(val.cast::<u8>(), image.as_mut_ptr().cast::<u8>(), len)
            };
        }
        let mut lo = 0i64;
        let mut hi = 0i64;
        // SAFETY: extracts range span from varlena image.
        if !unsafe { sift_f2d_gran_col_range_span(image.as_ptr(), &mut lo, &mut hi) } {
            return false;
        }
        z.nvalues += 1;
        z.min[0] = z.min[0].min(lo);
        z.max[0] = z.max[0].max(lo);
        z.min[1] = z.min[1].min(hi);
        z.max[1] = z.max[1].max(hi);
    }
    true
}

/// # Safety
/// Called via granule trampoline for `sift_range_zone_build`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_range_zone_build(
    out: *mut CPartBuf,
    g: u32,
    nrows: c_int,
    cols: *const CColIn,
    ncols: c_int,
    types: *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            if ncols <= 0 || cols.is_null() || types.is_null() {
                return Ok(());
            }
            let nc = ncols as usize;
            // SAFETY: `cols` and `types` hold `nc` entries.
            let (cslice, tslice) = unsafe {
                (
                    slice::from_raw_parts(cols, nc),
                    slice::from_raw_parts(types, nc),
                )
            };
            for c in 0..nc {
                if tslice[c] != 0 {
                    let mut z = CRangeZone {
                        granule: g,
                        col: c as i32,
                        type_oid: tslice[c],
                        nvalues: 0,
                        min: [0; 2],
                        max: [0; 2],
                    };
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    if unsafe { zone_of_range(&mut z, &cslice[c], nrows.max(0) as usize) } {
                        // SAFETY: appends 48-byte `CRangeZone` to `out`.
                        unsafe {
                            host_result!(sift_f2d_part_buf_append_try(
                                out,
                                (&raw const z).cast::<u8>(),
                                core::mem::size_of::<CRangeZone>() as u64
                            ))
                        }?;
                    }
                }
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// # Safety
/// Called via granule trampoline for `sift_range_zone_read`.
pub unsafe fn sift_rs_range_zone_read(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    n_out: *mut c_int,
    out_ptr: *mut *const CRangeZone,
) -> Result<(), sift_host::SiftError> {
    let mut raw = ptr::null_mut();
    let len = sift_pg_base::guard::host_out(0u64, |output, eb| {
        // SAFETY: SIFT_HOST_TRY-guarded `SEC_RANGE_ZONES` read.
        unsafe { sift_f2d_part_read_sec_try(rel, part, SEC_RANGE_ZONES, output, &mut raw, eb) }
    })?;
    let rz_sz = core::mem::size_of::<CRangeZone>() as u64;
    let n = if !raw.is_null() && len.is_multiple_of(rz_sz) {
        (len / rz_sz) as c_int
    } else {
        0
    };
    // SAFETY: outputs are writable.
    unsafe {
        *n_out = n;
        *out_ptr = raw.cast::<CRangeZone>();
    }
    Ok(())
}

/// # Safety
/// Called via granule trampoline for `sift_range_zone_join`.
pub unsafe fn sift_rs_range_zone_join(
    out: *mut CPartBuf,
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    goff: u32,
) -> Result<(), sift_host::SiftError> {
    let mut n: c_int = 0;
    let mut src = ptr::null();
    unsafe { sift_rs_range_zone_read(rel, part, &mut n, &mut src) }?;
    if n <= 0 || src.is_null() {
        return Ok(());
    }
    // SAFETY: `src` holds `n` entries.
    let rzs = unsafe { slice::from_raw_parts(src, n as usize) };
    for &rz in rzs {
        let mut shifted = rz;
        shifted.granule += goff;
        let mut aeb = SiftErrBuf::zeroed();
        // SAFETY: appends shifted range zone.
        let ast = unsafe {
            sift_f2d_part_buf_append_try(
                out,
                (&raw const shifted).cast::<u8>(),
                core::mem::size_of::<CRangeZone>() as u64,
                &mut aeb,
            )
        };
        if ast != SiftStatus::Ok {
            return Err(err_from_buf(ast, &aeb));
        }
    }
    Ok(())
}
