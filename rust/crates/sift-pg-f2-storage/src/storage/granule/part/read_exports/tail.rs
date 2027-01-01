use super::*;
fn chunk_outside(col: c_int) -> SiftError {
    corrupt_err(format!("Chunk {} of a granule lies outside it.", col + 1))
}
/// The rows of the granule in which the column has a value, into `rows`; one more than its length when they do not fit.
fn read_nonnull_rows(
    rel: &HostRel,
    part: PartViewRef<'_>,
    gd: &CGranuleDesc,
    col: c_int,
    rows: &mut [u16],
) -> Result<u16, SiftError> {
    let Some(sec) = granule_section(part, gd).filter(|_| (0..c_int::from(part.ncols())).contains(&col)) else {
        return Err(corrupt_err(format!("Column {col} of a granule is outside the part.")));
    };
    let base = sec.entry().off + gd.data_off;
    let hdrlen = granule_hdrlen(part);
    let mut hdr = vec![0u8; hdrlen as usize];
    part.read_bytes(rel, base, &mut hdr)?;
    if !granule_head_ok(part, &hdr, gd) {
        return Err(corrupt_err("A granule of the part does not start with its header.".to_string()));
    }
    let r = chunk_ref(&hdr, col as usize + 1);
    let (nrows, cap) = (c_int::from(gd.nrows), rows.len() as u16);
    let mut vlen = 0u32;
    // SAFETY: both point to values of this function.
    unsafe { sift_r3_chunk_validity_len(&r, nrows, &mut vlen)? };
    let compressed = (r.flags & SIFT_CHUNK_COMPRESSED) != 0;
    if u64::from(r.off) + u64::from(r.len) > u64::from(gd.data_len)
        || r.off < hdrlen
        || (r.flags & SIFT_CHUNK_ELEMS) != 0
        || (!compressed && r.len < vlen)
    {
        return Err(chunk_outside(col));
    }
    if (r.flags & (SIFT_CHUNK_ALL_VALID | SIFT_CHUNK_ALL_NULL)) == 0 && r.nnonnull > u32::from(cap) {
        return Ok(cap + 1);
    }
    let mut count = 0u16;
    if compressed {
        let rec = alloc_bytes(None, gd.data_len as usize)?;
        // SAFETY: the memory was just allocated and nothing else names it.
        let bytes = unsafe { &mut *rec };
        bytes[..hdr.len()].copy_from_slice(&hdr);
        part.read_bytes(rel, base + u64::from(r.off), &mut bytes[r.off as usize..(r.off + r.len) as usize])?;
        let mut view = CGranuleView::new_zeroed();
        (view.rec, view.len, view.hdr) = (rec.cast(), gd.data_len, rec.cast());
        // SAFETY: the view holds the header and the chunk of this column; `rows` takes `cap` rows.
        unsafe { sift_r3_granule_nonnull_rows(&view, col, rows.as_mut_ptr(), cap, &mut count)? };
        return Ok(count);
    }
    let mut bytes = vec![0u8; (vlen as usize).max(1)];
    part.read_bytes(rel, base + u64::from(r.off), &mut bytes[..vlen as usize])?;
    // SAFETY: `bytes` holds the `vlen` bytes of the validity of `r`; `rows` takes `cap` rows.
    unsafe {
        sift_r3_chunk_nonnull_rows(&r, bytes.as_ptr().cast(), vlen, nrows, rows.as_mut_ptr(), cap, &mut count)?;
    }
    Ok(count)
}
pub unsafe fn sift_r3_part_read_nonnull_rows(
    rel: *mut HostRel,
    part: *const CSiftPart,
    gdesc: *const CGranuleDesc,
    col: c_int,
    out_rows: *mut u16,
    cap: u16,
    out: *mut u16,
) -> Result<(), SiftError> {
    unsafe {
        let rows = opt_slice_mut(out_rows, usize::from(cap));
        *out = read_nonnull_rows(&*rel, open_part(part)?, &*gdesc, col, rows)?;
    }
    Ok(())
}
/// How many versions the section stores before each granule, and in total.
fn vers_base<'a>(part: PartViewRef<'a>, dir: &[CGranuleDesc]) -> Result<&'a [u64], SiftError> {
    let kept = &part_aux(part)?.vers_base;
    if let Some(bases) = kept.get() {
        return Ok(bases);
    }
    let mut bases = Vec::with_capacity(dir.len() + 1);
    let mut stored = 0u64;
    for gd in dir {
        bases.push(stored);
        if (gd.flags & (SIFT_GDESC_ALL_FROZEN | SIFT_GDESC_SINGLE_XACT)) == 0 {
            stored += u64::from(gd.nrows);
        }
    }
    bases.push(stored);
    let bases = keep_records(part.context(), &bases)?;
    Ok(kept.get_or_init(|| bases))
}
fn compact_vers<'a>(rel: &HostRel, sec: PartSection<'a>, total_rows: u64) -> Result<CompactVers<'a>, SiftError> {
    let kept = &part_aux(sec.part())?.compact_vers;
    if let Some(vers) = kept.get() {
        return Ok(*vers);
    }
    let size = sec.entry().len;
    if size < 16 {
        return Err(corrupt_err("The compact version section header is truncated.".to_string()));
    }
    let mut stored = [0u8; 16];
    sec.read_at(rel, 0, &mut stored)?;
    let mut h = CVersV2Hdr::default();
    // SAFETY: `stored` is a whole header and `h` takes one; the message is a constant string.
    unsafe {
        let wrong = sift_r3_gp_vers_v2_validate_hdr(stored.as_ptr().cast(), size, total_rows, &mut h);
        if !wrong.is_null() {
            return Err(corrupt_err(format!("{}.", CStr::from_ptr(wrong).to_string_lossy())));
        }
    }
    let palette = sec.read_records::<CRowVer>(rel, 16, h.palette_n as usize)?;
    let vers = CompactVers {
        palette: keep_records(sec.part().context(), &palette)?,
        bit_width: h.bit_width,
        indices_off: sift_r3_gp_vers_v2_indices_off(h.palette_n),
    };
    Ok(*kept.get_or_init(|| vers))
}
fn read_compact_vers(
    rel: &HostRel,
    sec: PartSection<'_>,
    vers: CompactVers<'_>,
    before: u64,
    g: u32,
    nrows: u16,
) -> Result<Vec<CRowVer>, SiftError> {
    let width = u64::from(vers.bit_width);
    let start_bit = before * width;
    let (byte_off, bit_off) = (vers.indices_off + (start_bit >> 3), start_bit & 7);
    let mut packed = Vec::new();
    if width > 0 {
        let nbytes = (bit_off + u64::from(nrows) * width).div_ceil(8);
        if !sift_abi::bytes::range_within(byte_off, nbytes, sec.entry().len) {
            return Err(corrupt_err(format!(
                "The compact versions of granule {g} lie outside the version section of the part."
            )));
        }
        packed.resize(nbytes as usize, 0u8);
        sec.read_at(rel, byte_off, &mut packed)?;
    }
    let packed_ptr = if packed.is_empty() { ptr::null() } else { packed.as_ptr() };
    let mut rows = vec![CRowVer::default(); usize::from(nrows)];
    let (palette, n) = (vers.palette, vers.palette.len() as u32);
    // SAFETY: `packed` holds the indices of `nrows` rows from `bit_off`; `rows` takes `nrows` rows.
    let decoded = unsafe {
        sift_r3_gp_vers_v2_decode_slice(
            palette.as_ptr(),
            n,
            vers.bit_width,
            packed_ptr,
            bit_off as u32,
            nrows,
            rows.as_mut_ptr(),
        )
    };
    if !decoded {
        return Err(corrupt_err(format!("Granule {g} has a compact version index past the palette.")));
    }
    Ok(rows)
}
/// The versions of the rows of the granule `g`; `None` when all are frozen.
fn read_vers(
    rel: &HostRel,
    part: PartViewRef<'_>,
    dir: &[CGranuleDesc],
    g: u32,
) -> Result<Option<Vec<CRowVer>>, SiftError> {
    let gd = &dir[g as usize];
    if (gd.flags & SIFT_GDESC_ALL_FROZEN) != 0 {
        return Ok(None);
    }
    if (gd.flags & SIFT_GDESC_SINGLE_XACT) != 0 {
        let row = CRowVer { xmin: gd.min_xid as u32, cmin: gd.single_cmin };
        return Ok(Some(vec![row; usize::from(gd.nrows)]));
    }
    let Some(sec) = part.section(SEC_VERS) else {
        return Err(corrupt_err(format!("Granule {g} is not frozen and the part has no version section.")));
    };
    let outside = || corrupt_err(format!("The versions of granule {g} lie outside the version section of the part."));
    if u32::from(gd.nrows) > SIFT_GRANULE_ROWS as u32 {
        return Err(outside());
    }
    let bases = vers_base(part, dir)?;
    let before = bases[g as usize];
    if (part.hdr().fmt21_flags & SIFT_PART_F24_COMPACT_VERS) != 0 {
        let vers = compact_vers(rel, sec, bases[dir.len()])?;
        return read_compact_vers(rel, sec, vers, before, g, gd.nrows).map(Some);
    }
    if !sift_abi::bytes::range_within(before * 8, u64::from(gd.nrows) * 8, sec.entry().len) {
        return Err(outside());
    }
    sec.read_records(rel, before * 8, usize::from(gd.nrows)).map(Some)
}
/// `dir` holds the descriptors of all granules of the part.
pub unsafe fn sift_r3_part_read_vers(
    rel: *mut HostRel,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
    out: *mut *mut CRowVer,
) -> Result<(), SiftError> {
    unsafe {
        let part = open_part(part)?;
        let vers = read_vers(&*rel, part, opt_slice(dir, part.ngranules() as usize), g)?;
        *out = vers.map(|rows| scope_records(&rows)).transpose()?.map_or(ptr::null_mut(), |rows| rows.cast());
    }
    Ok(())
}
fn strides<'a>(rel: &HostRel, sec: PartSection<'a>) -> Result<Strides<'a>, SiftError> {
    let kept = &part_aux(sec.part())?.strides;
    if let Some(strides) = kept.get() {
        return Ok(*strides);
    }
    let h = sec.read_records::<CTStrideHeader>(rel, 0, 1)?[0];
    let data = maxalign_u64(8 + (u64::from(h.ngranules) + 1) * 4);
    if h.ngranules != sec.part().ngranules() || sec.entry().len != data + u64::from(h.total_strides) * 16 {
        return Err(corrupt_err("The time stride index of the part does not hold its granules.".to_string()));
    }
    let off = sec.read_records::<u32>(rel, 8, h.ngranules as usize + 1)?;
    if let Some(i) = off.windows(2).position(|w| w[1] < w[0] || w[1] > h.total_strides) {
        return Err(corrupt_err(format!("The time stride index of the part does not hold granule {i}.")));
    }
    let cx = sec.part().context();
    let vals = if (1..=4096).contains(&h.total_strides) {
        let vals = sec.read_records::<CTimeStride>(rel, data, h.total_strides as usize)?;
        Some(keep_records(cx, &vals)?)
    } else {
        None
    };
    let strides = Strides { off: keep_records(cx, &off)?, data, vals };
    Ok(*kept.get_or_init(|| strides))
}
/// The time strides of the granule `g`; `None` when the part has none.
fn read_tstride(rel: &HostRel, part: PartViewRef<'_>, g: u32) -> Result<Option<Vec<CTimeStride>>, SiftError> {
    let Some(sec) = part.section(SEC_GRANULE_TSTRIDE) else { return Ok(None) };
    let strides = strides(rel, sec)?;
    let [from, to] = strides
        .off
        .get(g as usize..)
        .and_then(|off| off.first_chunk())
        .copied()
        .ok_or_else(|| corrupt_err(format!("The time stride index of the part does not hold granule {g}.")))?;
    match strides.vals {
        Some(vals) => Ok(Some(vals[from as usize..to as usize].to_vec())),
        None => sec.read_records(rel, strides.data + u64::from(from) * 16, (to - from) as usize).map(Some),
    }
}
/// `n_out` is set only when the part has time strides.
pub unsafe fn sift_r3_part_read_tstride(
    rel: *mut HostRel,
    part: *const CSiftPart,
    g: u32,
    n_out: *mut c_int,
    out: *mut *mut CTimeStride,
) -> Result<(), SiftError> {
    unsafe {
        *out = ptr::null_mut();
        if let Some(strides) = read_tstride(&*rel, open_part(part)?, g)? {
            (*n_out, *out) = (strides.len() as c_int, scope_records(&strides)?.cast());
        }
    }
    Ok(())
}
