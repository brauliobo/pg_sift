use crate::f2::storage::abi::base::{
    CColIn, CGranuleDesc, CPartBuf, CRangeZone, SEC_RANGE_ZONES, SIFT_GRANULE_ROWS, sift_f2d_part_buf_append_try,
    sift_f2d_part_read_sec_try,
};
use crate::f2::storage::abi::granule::{
    CChunkOpts, CChunkRef, CGranuleHeader, CGranuleIn, CStringInfoData, SIFT_CHUNK_ELEMS, SIFT_CHUNK_GROUP_MAX,
    SIFT_CHUNK_GROUP_SHIFT, SIFT_CHUNK_WIDE_STR_MIN, SIFT_COL_TID_IDX, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_HAS_NULLS,
    SIFT_GRANULE_MAGIC, sift_chunk_payload, sift_f2d_gran_chunk_put_spliced_try, sift_f2d_gran_chunk_put_tids_try,
    sift_f2d_gran_chunk_put_try, sift_f2d_gran_col_range_span, sift_f2d_gran_part_buf_pad8,
    sift_f2d_gran_part_buf_reset, sift_f2d_gran_part_buf_zero, sift_f2d_gran_range_zone_types, sift_f2d_gran_sb_append,
    sift_f2d_gran_sb_init, sift_f2d_gran_sb_pad8, sift_f2d_gran_sb_spaces, sift_f2d_scope_free,
};
use crate::f2::storage::common::{invalid_err, limit_err};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_wire::page::crc32c;
use sift_pg_base::host_result;
const VALUE_BYTES_MAX: u64 = 32;
const CHUNK_BYTES_MAX: u64 = (core::mem::size_of::<CChunkRef>() as u64) + 64;
fn chunk_rows(in_: &CGranuleIn, col: &CColIn) -> Result<c_int, sift_host::SiftError> {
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
    let g = &crate::f2::storage::granule::granule_cols(in_)[gidx as usize];
    let eoff = crate::f2::storage::granule::col_eoff(g, in_.nrows as usize + 1);
    Ok((eoff[in_.nrows as usize] - eoff[0]) as i32)
}
fn granule_rows_check(in_: &CGranuleIn) -> Result<(), sift_host::SiftError> {
    if in_.nrows < 1 || (in_.nrows as usize) > SIFT_GRANULE_ROWS {
        return Err(invalid_err(format!("sift: a granule holds 1 to {SIFT_GRANULE_ROWS} rows, not {}", in_.nrows)));
    }
    Ok(())
}
fn chunk_opts(in_: &CGranuleIn, c: c_int) -> CChunkOpts {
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
    if let Some(&d) = crate::f2::storage::granule::granule_dicts(in_).get(idx) {
        opt.dict = d;
    }
    if let Some(&f) = crate::f2::storage::granule::granule_part_fsst(in_).get(idx) {
        opt.fsst = f;
    }
    if let Some(&cd) = crate::f2::storage::granule::granule_part_cdict(in_).get(idx) {
        opt.cdict = cd;
    }
    opt
}
fn chunk_mark_elems(ref_: &mut CChunkRef, col: &CColIn) {
    if col.group1 > 0 {
        ref_.flags |= SIFT_CHUNK_ELEMS | ((col.group1 - 1) << SIFT_CHUNK_GROUP_SHIFT);
    }
}
fn fill_desc(in_: &CGranuleIn, start: u64, len: u32, crc: u32, nulls: bool) -> CGranuleDesc {
    let tids = crate::f2::storage::granule::granule_tids(in_);
    let (tmin, tmax) = tids[1..].iter().fold((tids[0], tids[0]), |(lo, hi), &t| (lo.min(t), hi.max(t)));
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
pub(crate) fn sift_rs_granule_has_wide_str(ir: &CGranuleIn, wide_out: &mut bool) -> Result<(), sift_host::SiftError> {
    let mut bytes = (ir.nrows as u64) * VALUE_BYTES_MAX + CHUNK_BYTES_MAX;
    for col in crate::f2::storage::granule::granule_cols(ir) {
        let n = chunk_rows(ir, col)?;
        let pay = sift_chunk_payload(col, n);
        bytes += pay + (n as u64) * VALUE_BYTES_MAX + CHUNK_BYTES_MAX;
    }
    *wide_out = bytes >= SIFT_CHUNK_WIDE_STR_MIN;
    Ok(())
}
pub fn sift_rs_granule_chunk_off(off: u64, len: u64, out: &mut u32) -> Result<(), sift_host::SiftError> {
    if off > u64::from(u32::MAX) || len > u64::from(u32::MAX) - off {
        return Err(limit_err("sift: a granule record exceeds 4 GiB", "Keep fewer or smaller values per row."));
    }
    *out = off as u32;
    Ok(())
}
pub(crate) fn sift_rs_granule_chunk_put(
    body: &mut CStringInfoData,
    ref_: &mut CChunkRef,
    ir: &CGranuleIn,
    c: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        granule_rows_check(ir)?;
        *ref_ = CChunkRef::default();
        host_result!(sift_f2d_gran_sb_init(body))?;
        let opt = chunk_opts(ir, c);
        if c == SIFT_COL_TID_IDX {
            sift_pg_base::host_result!(sift_f2d_gran_chunk_put_tids_try(body, ir.tid, ir.nrows, ref_, &opt))?;
        } else {
            let col = &crate::f2::storage::granule::granule_cols(ir)[(c - 1) as usize];
            let n = chunk_rows(ir, col)?;
            sift_f2d_gran_chunk_put_try(body, col, n, ref_, &opt)?;
            chunk_mark_elems(ref_, col);
        }
        Ok(())
    }
}
pub fn sift_rs_granule_chunk_put_buf(
    body: &mut CPartBuf,
    ref_: &mut CChunkRef,
    ir: &CGranuleIn,
    c: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        granule_rows_check(ir)?;
        sift_f2d_gran_part_buf_reset(Some(&mut *body));
        if c != SIFT_COL_TID_IDX {
            let col = &crate::f2::storage::granule::granule_cols(ir)[(c - 1) as usize];
            let n = chunk_rows(ir, col)?;
            if sift_chunk_payload(col, n) >= SIFT_CHUNK_WIDE_STR_MIN {
                let opt = chunk_opts(ir, c);
                *ref_ = CChunkRef::default();
                sift_f2d_gran_chunk_put_spliced_try(body, col, n, ref_, &opt)?;
                chunk_mark_elems(ref_, col);
                return Ok(());
            }
        }
        let mut tmp = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
        sift_rs_granule_chunk_put(&mut tmp, ref_, ir, c)?;
        let res = sift_f2d_part_buf_append_try(
            &mut *body,
            sift_pg_base::guard::opt_slice(tmp.data.cast::<u8>(), tmp.len as usize),
        );
        sift_f2d_scope_free(tmp.data.cast());
        res
    }
}
pub fn sift_rs_granule_assemble_buf(
    out: &mut CPartBuf,
    ir: &CGranuleIn,
    bodies: &[CPartBuf],
    refs: &[CChunkRef],
) -> Result<CGranuleDesc, sift_host::SiftError> {
    unsafe {
        let nchunks = (ir.ncols + 1) as usize;
        let hdrlen = (core::mem::size_of::<CGranuleHeader>() + nchunks * core::mem::size_of::<CChunkRef>()) as u64;
        let start = out.len;
        host_result!(sift_f2d_gran_part_buf_zero(out, hdrlen))?;
        let mut nulls = false;
        for (c, (mut r, b)) in refs.iter().take(nchunks).copied().zip(bodies).enumerate() {
            let (mut off, cur_len) = (0u32, out.len);
            sift_rs_granule_chunk_off(cur_len - start, b.len, &mut off)?;
            r.off = off;
            nulls |= r.nnonnull != ir.nrows as u32;
            r.len = b.len as u32;
            if b.len > 0 {
                sift_f2d_part_buf_append_try(&mut *out, sift_pg_base::guard::opt_slice(b.data, b.len as usize))?;
            }
            sift_pg_base::host_result!(sift_f2d_gran_part_buf_pad8(out))?;
            let ref_off =
                (start as usize) + core::mem::size_of::<CGranuleHeader>() + c * core::mem::size_of::<CChunkRef>();
            let out_sl = sift_pg_base::guard::opt_slice_mut(out.data, out.len as usize);
            ptr::write_unaligned(out_sl[ref_off..].as_mut_ptr().cast::<CChunkRef>(), r);
        }
        let h =
            CGranuleHeader { magic: SIFT_GRANULE_MAGIC, nrows: ir.nrows as u16, nchunks: nchunks as u16, _pad: [0; 2] };
        let crc = {
            let hdr_sl = &mut sift_pg_base::guard::opt_slice_mut(out.data, out.len as usize)[start as usize..]
                [..hdrlen as usize];
            ptr::write_unaligned(hdr_sl.as_mut_ptr().cast::<CGranuleHeader>(), h);
            crc32c(hdr_sl)
        };
        let (mut total_len, end_len) = (0u32, out.len);
        sift_rs_granule_chunk_off(end_len - start, 0, &mut total_len)?;
        Ok(fill_desc(ir, start, total_len, crc, nulls))
    }
}
fn encode_all_chunks<B: Clone>(
    nchunks: usize,
    empty: B,
    mut put_chunk: impl FnMut(&mut B, &mut CChunkRef, c_int) -> Result<(), sift_host::SiftError>,
) -> (Vec<B>, Vec<CChunkRef>, Result<(), sift_host::SiftError>) {
    let mut bodies = vec![empty; nchunks];
    let mut refs = vec![CChunkRef::default(); nchunks];
    for (c, (body, cref)) in bodies.iter_mut().zip(refs.iter_mut()).enumerate() {
        if let Err(e) = put_chunk(body, cref, c as i32) {
            return (bodies, refs, Err(e));
        }
    }
    (bodies, refs, Ok(()))
}
pub fn sift_rs_granule_encode_buf(out: &mut CPartBuf, ir: &CGranuleIn) -> Result<CGranuleDesc, sift_host::SiftError> {
    let nchunks = (ir.ncols + 1) as usize;
    let (mut bodies, refs, enc_res) =
        encode_all_chunks(nchunks, CPartBuf { data: ptr::null_mut(), len: 0, cap: 0 }, |b, r, c| {
            sift_rs_granule_chunk_put_buf(b, r, ir, c)
        });
    let res = enc_res.and_then(|()| sift_rs_granule_assemble_buf(out, ir, &bodies, &refs));
    for b in &mut bodies {
        crate::f2::storage::granule::pbuf_free(b);
    }
    res
}
pub fn sift_rs_granule_encode(
    out: &mut CStringInfoData,
    ir: &CGranuleIn,
) -> Result<CGranuleDesc, sift_host::SiftError> {
    unsafe {
        let nchunks = (ir.ncols + 1) as usize;
        let (bodies, refs, enc_res) = encode_all_chunks(
            nchunks,
            CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 },
            |b, r, c| sift_rs_granule_chunk_put(b, r, ir, c),
        );
        let res = enc_res.and_then(|()| -> Result<CGranuleDesc, sift_host::SiftError> {
            let hdrlen = core::mem::size_of::<CGranuleHeader>() + nchunks * core::mem::size_of::<CChunkRef>();
            let start = out.len as usize;
            sift_pg_base::host_result!(sift_f2d_gran_sb_spaces(out, hdrlen as i32))?;
            let mut nulls = false;
            for c in 0..nchunks {
                let mut r = refs[c];
                nulls |= r.nnonnull != ir.nrows as u32;
                let cur_len = out.len as usize;
                r.off = (cur_len - start) as u32;
                r.len = bodies[c].len as u32;
                sift_pg_base::host_result!(sift_f2d_gran_sb_append(
                    out,
                    bodies[c].data.cast::<u8>(),
                    bodies[c].len as usize
                ))?;
                sift_pg_base::host_result!(sift_f2d_gran_sb_pad8(out))?;
                let ref_off = start + core::mem::size_of::<CGranuleHeader>() + c * core::mem::size_of::<CChunkRef>();
                let out_sl = sift_pg_base::guard::opt_slice_mut(out.data.cast::<u8>(), out.len as usize);
                ptr::write_unaligned(out_sl[ref_off..].as_mut_ptr().cast::<CChunkRef>(), r);
            }
            let h = CGranuleHeader {
                magic: SIFT_GRANULE_MAGIC,
                nrows: ir.nrows as u16,
                nchunks: nchunks as u16,
                _pad: [0; 2],
            };
            let crc = {
                let hdr_sl =
                    &mut sift_pg_base::guard::opt_slice_mut(out.data.cast::<u8>(), out.len as usize)[start..][..hdrlen];
                ptr::write_unaligned(hdr_sl.as_mut_ptr().cast::<CGranuleHeader>(), h);
                crc32c(hdr_sl)
            };
            let end_len = out.len as usize;
            Ok(fill_desc(ir, start as u64, (end_len - start) as u32, crc, nulls))
        });
        for b in &bodies {
            if !b.data.is_null() {
                sift_f2d_scope_free(b.data.cast());
            }
        }
        res
    }
}
/* ---- Range Zones (replaces src/col/granule/part/range_zone.c) ---- */
#[unsafe(no_mangle)]
pub extern "C" fn sift_range_zone_types(rel: &HostRel, rows: Option<&sift_abi::handles::SiftRows>) -> *mut u32 {
    let Some(rows) = rows else {
        return ptr::null_mut();
    };
    unsafe {
        let rows = &*ptr::from_ref(rows).cast::<crate::storage::l0::rowbuf::CRows>();
        let ids = sift_pg_base::guard::opt_slice(rows.col_ids.cast(), rows.ncol_ids.max(0) as usize);
        sift_f2d_gran_range_zone_types(rel, ids)
    }
}
fn zone_of_range(z: &mut CRangeZone, col: &CColIn, nrows: usize) -> bool {
    unsafe {
        z.min = [i64::MAX, i64::MAX];
        z.max = [i64::MIN, i64::MIN];
        let nulls = sift_pg_base::guard::opt_slice(col.isnull, nrows);
        let tags = sift_pg_base::guard::opt_slice(col.tag, nrows);
        let dcodes = sift_pg_base::guard::opt_slice(col.dcode, nrows);
        let s_sl = sift_pg_base::guard::opt_slice(col.s, nrows);
        let slen_sl = sift_pg_base::guard::opt_slice(col.slen, nrows);
        let (pd_p, pd_len) = match col.pdict.as_ref() {
            Some(pd) => (
                sift_pg_base::guard::opt_slice(pd.p, pd.n as usize),
                sift_pg_base::guard::opt_slice(pd.len, pd.n as usize),
            ),
            None => (&[][..], &[][..]),
        };
        for r in 0..nrows {
            if nulls.get(r).copied().unwrap_or(false) {
                if tags.get(r).copied().unwrap_or(0) != 0 {
                    return false;
                }
                continue;
            }
            let (val, len) = if !col.pdict.is_null() {
                let code = dcodes[r] as usize;
                (pd_p[code], pd_len[code] as usize)
            } else {
                (s_sl[r], slen_sl[r] as usize)
            };
            if len > 32 {
                return false;
            }
            let mut image = [0u64; 4];
            if len > 0 && !val.is_null() {
                sift_pg_base::guard::copy_opt(val.cast::<u8>(), image.as_mut_ptr().cast::<u8>(), len);
            }
            let Some((lo, hi)) = sift_f2d_gran_col_range_span(&image) else {
                return false;
            };
            z.nvalues += 1;
            z.min[0] = z.min[0].min(lo);
            z.max[0] = z.max[0].max(lo);
            z.min[1] = z.min[1].min(hi);
            z.max[1] = z.max[1].max(hi);
        }
        true
    }
}
fn pbuf_append_zone(out: &mut CPartBuf, z: &CRangeZone) -> Result<(), sift_host::SiftError> {
    sift_f2d_part_buf_append_try(out, unsafe {
        core::slice::from_raw_parts(ptr::from_ref(z).cast::<u8>(), core::mem::size_of::<CRangeZone>())
    })
}
pub fn sift_rs_range_zone_build(
    out: &mut CPartBuf,
    g: u32,
    nrows: c_int,
    cslice: &[CColIn],
    tslice: &[u32],
) -> Result<(), sift_host::SiftError> {
    for (c, (col, &ty)) in cslice.iter().zip(tslice.iter()).enumerate() {
        if ty != 0 {
            let mut z =
                CRangeZone { granule: g, col: c as u16, pad: 0, type_oid: ty, nvalues: 0, min: [0; 2], max: [0; 2] };
            if zone_of_range(&mut z, col, nrows.max(0) as usize) {
                pbuf_append_zone(out, &z)?;
            }
        }
    }
    Ok(())
}
pub fn sift_rs_range_zone_read(
    reader: sift_pg_col::host::types::PartReader<'_>,
) -> Result<Option<sift_pg_base::pg::PgSlice<'_, CRangeZone>>, sift_host::SiftError> {
    let Some(bytes) = sift_f2d_part_read_sec_try(reader, SEC_RANGE_ZONES)? else { return Ok(None) };
    let size = core::mem::size_of::<CRangeZone>();
    if !bytes.len().is_multiple_of(size) {
        return Ok(None);
    }
    let n = bytes.len() / size;
    Ok(unsafe { sift_pg_base::pg::PgBox::from_raw(ptr::slice_from_raw_parts_mut(bytes.into_raw().cast(), n)) })
}
pub fn sift_rs_range_zone_join(
    out: &mut CPartBuf,
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    goff: u32,
) -> Result<(), sift_host::SiftError> {
    let reader = unsafe { sift_pg_col::host::types::PartReader::borrow(rel, part)? };
    let Some(rzs) = sift_rs_range_zone_read(reader)? else { return Ok(()) };
    for &rz in rzs.iter() {
        let mut shifted = rz;
        shifted.granule += goff;
        pbuf_append_zone(out, &shifted)?;
    }
    Ok(())
}
