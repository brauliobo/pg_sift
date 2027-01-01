use super::*;
use crate::storage::granule::StringSlots;
use crate::storage::granule::slots;
use sift_host::SiftError;
pub unsafe fn sift_rs_granule_strs_range(
    v: &CGranuleView,
    col: c_int,
    from: c_int,
    to_in: c_int,
    all_rows: bool,
    out: &mut [CStrCell],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &mut c)?;
        let cr = &mut c;
        let to = if all_rows { cr.nrows } else { to_in };
        let k0 = sift_chunk_rank(&*cr, from);
        let k1 = if to == cr.nrows { cr.nnonnull } else { sift_chunk_rank(&*cr, to) };
        let span = (k1 - k0).max(1) as usize;
        let mut p_arr: Vec<*const c_char> = vec![ptr::null(); span];
        let mut l_arr: Vec<u32> = vec![0u32; span];
        let res = sift_f2d_gran_chunk_strs_try(
            cr,
            k0,
            k1,
            StringSlots { pointers: slots(&mut p_arr), lengths: slots(&mut l_arr) },
            None,
        );
        if res.is_ok() {
            let mut k = 0usize;
            let dst_slice = &mut out[..(to - from).max(0) as usize];
            let valid = validity(cr);
            for (i, slot) in (from..to).zip(dst_slice.iter_mut()) {
                *slot = if valid.contains(i as usize) {
                    let cell = CStrCell { p: p_arr[k], len: l_arr[k], isnull: false };
                    k += 1;
                    cell
                } else {
                    CStrCell { p: ptr::null(), len: 0, isnull: true }
                };
            }
        }
        sift_chunk_release_strs(cr);
        res
    }
}
pub(crate) unsafe fn sift_rs_granule_dict_codes(
    vr: &CGranuleView,
    col: c_int,
    map: &[u32],
    out: &mut [i64],
    isnull: &mut [bool],
) -> Result<(), SiftError> {
    unsafe {
        decode_column(
            vr,
            col,
            |n| (&mut out[..n], &mut isnull[..n]),
            |cr, values| {
                if cr.enc == SIFT_CENC_ALL_NULL {
                    return Ok(());
                }
                if cr.enc != SIFT_CENC_DICT_CODE || (*cr.ref_).enc & SIFT_ENC_PART_DICT == 0 {
                    return Err(corrupt_err(format!("sift: column {col} is not coded by the dictionary of its part")));
                }
                if !values.is_empty() {
                    let mut codes = vec![0; cc_cap32(values.len())];
                    sift_rs_cc_blob_u32(
                        opt_slice(cr.body.cast::<u8>(), cr.body_len as usize),
                        cr.nnonnull as u32,
                        map.len() as u32,
                        &mut codes,
                    )?;
                    for (value, code) in values.iter_mut().zip(codes) {
                        *value = i64::from(map[code as usize]);
                    }
                }
                Ok(())
            },
        )
    }
}
pub unsafe fn sift_rs_granule_chunk_len(
    v: &CGranuleView,
    col: c_int,
    len_out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let view = GranuleViewRef::from_ref(v);
        let cref = column(view.chunk_refs(), col)?;
        if (cref.flags & SIFT_CHUNK_ELEMS) == 0 {
            *len_out = c_int::from(view.nrows());
            return Ok(());
        }
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &mut c)?;
        let cr = &mut c;
        let nrows = cr.nrows;
        sift_chunk_close(cr);
        *len_out = nrows;
        Ok(())
    }
}
fn tag_slots(tag: &mut [u8], n: c_int) -> Result<&mut [u8], SiftError> {
    tag.get_mut(..n.max(0) as usize).ok_or_else(|| SiftError::invariant("a tag buffer shorter than its column"))
}
/// Fills the tag of each value of the column and returns how many there are.
pub unsafe fn sift_rs_granule_tags(
    v: &CGranuleView,
    col: c_int,
    tag: &mut [u8],
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let view = GranuleViewRef::from_ref(v);
        let cref = column(view.chunk_refs(), col)?;
        if (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
            let n: c_int = if (cref.flags & SIFT_CHUNK_ELEMS) == 0 {
                c_int::from(view.nrows())
            } else {
                let mut len: c_int = 0;
                sift_rs_granule_chunk_len(v, col, &mut len)?;
                len
            };
            tag_slots(tag, n)?.fill(0);
            return Ok(n);
        }
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &mut c)?;
        let cr = &mut c;
        let n = cr.nrows;
        let tags = tag_slots(tag, n)?;
        tags.fill(0);
        if !cr.exc.is_null() {
            let nent = usize::from((&*cr.exc).n_entries);
            let ents = &exc_entries(&*cr.exc)[..nent];
            for e in ents {
                tags[usize::from(e.row_idx)] = e.reserved;
            }
        }
        sift_chunk_close(cr);
        Ok(n)
    }
}
pub unsafe fn sift_rs_exc_reader_open(
    v: &CGranuleView,
    col: c_int,
    er: &mut CExcReader,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *er = sift_pg_base::zero::FromZeros::new_zeroed();
        let view = GranuleViewRef::from_ref(v);
        let cref = column(view.chunk_refs(), col)?;
        if (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
            return Ok(());
        }
        sift_f2d_gran_chunk_open_try(v, col + 1, &mut er.chunk)?;
        er.open = true;
        if er.chunk.exc.is_null() {
            return Ok(());
        }
        er.entries = exc_entries(&*er.chunk.exc).as_ptr();
        er.n_entries = u32::from((&*er.chunk.exc).n_entries);
        er.payloads = er.entries.add((er.n_entries as usize) + 1).cast::<c_char>();
        let m = exc_mask_of(&*er.chunk.exc, (*er.chunk.exc).flags);
        er.mask = if m.is_empty() { ptr::null() } else { m.as_ptr() };
        Ok(())
    }
}
pub fn exc_payload_one(v: &CGranuleView, col: c_int, i: c_int) -> Result<Option<&[u8]>, SiftError> {
    let mut er = CExcReader::default();
    let found = unsafe { sift_rs_granule_exc_payload_in(v, col, i, &mut er) };
    unsafe { sift_exc_reader_close(&mut er) };
    found
}
/// The payload of the exception that the row of the column holds, if any.
pub unsafe fn sift_rs_granule_exc_payload_in<'a>(
    v: &'a CGranuleView,
    col: c_int,
    row: c_int,
    er: &mut CExcReader,
) -> Result<Option<&'a [u8]>, sift_host::SiftError> {
    unsafe {
        let view = GranuleViewRef::from_ref(v);
        let cref = column(view.chunk_refs(), col)?;
        if (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0 {
            return Ok(None);
        }
        let (base, offsets, owned) = if (cref.flags & (SIFT_CHUNK_COMPRESSED | SIFT_CHUNK_ELEMS)) == 0 {
            let nrows = c_int::from(view.nrows());
            let vlen = sift_chunk_validity_len(cref, nrows);
            if u64::from(vlen) + 8 > u64::from(cref.len) {
                return Err(corrupt_err("sift: the exceptions of a chunk do not fit it"));
            }
            let chunk_base = crate::f2::storage::granule::dec::chunk_checked(v, col + 1)?;
            let h = chunk_base.as_ptr().add(vlen as usize).cast::<CExcHeader>();
            let hr = *h;
            if usize::from(hr.n_entries) > SIFT_GRANULE_ROWS
                || u64::from(vlen) + exc_block_len(hr) > u64::from(cref.len)
            {
                return Err(corrupt_err("sift: the exceptions of a chunk do not fit it"));
            }
            if (hr.flags & SIFT_EXC_KINDS_PACKED) != 0 || !exc_row_maybe(exc_mask_of(&*h, hr.flags), row as u32) {
                return Ok(None);
            }
            let nent = usize::from(hr.n_entries);
            let ents = exc_entries(&*h);
            let pos = ents[..nent].partition_point(|e| c_int::from(e.row_idx) < row);
            if pos >= nent || c_int::from(ents[pos].row_idx) != row {
                return Ok(None);
            }
            let (p0, p1) = (ents[pos].payload_off, ents[pos + 1].payload_off);
            if p1 < p0 || p1 > hr.payload_bytes {
                return Err(corrupt_err(format!(
                    "sift: the payloads of the exceptions of a chunk do not fit their {} bytes",
                    hr.payload_bytes
                )));
            }
            (ents.as_ptr().add(nent + 1).cast::<u8>(), p0..p1, false)
        } else {
            if !er.open {
                sift_rs_exc_reader_open(v, col, er)?;
            }
            let mask = opt_slice(er.mask, SIFT_GRANULE_ROWS.div_ceil(64));
            let entries = opt_slice(er.entries, er.n_entries as usize + 1);
            let Some(entries) = exc_seek(entries, &mut er.cursor, mask, row as u32) else {
                return Ok(None);
            };
            let offsets = entries[0].payload_off..entries[1].payload_off;
            (er.payloads.cast::<u8>(), offsets, (er.chunk.owned & SIFT_CHUNK_OWN_RAW) != 0)
        };
        if offsets.is_empty() {
            return Ok(None);
        }
        let plen = offsets.len();
        let mut pay = base.add(offsets.start as usize);
        if owned {
            let copy = crate::f2::storage::common::scope_alloc(plen, false)?.leak().as_mut_ptr().cast::<u8>();
            sift_pg_base::guard::copy_opt(pay, copy, plen);
            pay = copy;
        }
        Ok(Some(opt_slice(pay, plen)))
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
        let chunks = GranuleViewRef::from_ref(vr).chunk_refs();
        let cols = opt_slice(cols, c1 as usize);
        for c in c0..c1 {
            if stopped {
                break;
            }
            if !cols.is_empty() && !cols[c as usize] {
                continue;
            }
            let cref = &chunks[(c + 1) as usize];
            if (cref.flags & SIFT_CHUNK_ELEMS) != 0
                || (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0
            {
                continue;
            }
            if tag.is_empty() {
                tag.resize(usize::from(hdr.nrows), 0u8);
            }
            sift_rs_granule_tags(&*v, c, &mut tag)?;
            let mut er = CExcReader::default();
            let er_ref = &mut er;
            let visit_res = (|| -> Result<(), sift_host::SiftError> {
                for r in r0..r1 {
                    if tag[r as usize] == SIFT_COLTAG_WIDE_BLOB {
                        let pay = sift_rs_granule_exc_payload_in(vr, c, r, er_ref)?;
                        let (pay, plen) = pay.map_or((ptr::null(), 0), |p| (p.as_ptr().cast(), p.len() as u32));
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
