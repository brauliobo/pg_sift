use crate::core::unit::UNIT_HEAD;
use crate::core::unit::{
    chunk_fits_leaf, get_packed, keyed_corrupt_err, keyed_decode, keyed_dir_bytes, keyed_get, keyed_load_inner,
    keyed_page_offsets_inner, page_offsets_plain, page_sparse_len_inner, page_sparse_off, sparse_valid,
};
#[cfg(feature = "host-pg")]
use crate::core::unit_find::find_keyed_inner;
use crate::core::unit_view::UnitView;
use crate::core::{
    COLK_MAGIC, COLK_TABFIRST, COLU_MAGIC, MAX_HEAP_TUPLES_PER_PAGE, SIFT_COL_UNIT_MAX_ROWS, SIFT_PAGEMASK_WORDS,
    SIFT_SB_PAGES, SiftCUnitViewC, swar_popcount64,
};
use crate::table::col::api::SiftColSchema;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::chunk::Chunk;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
fn unit_parse_chunks(
    raw: &[u8],
    len: u32,
    schema: &SiftColSchema,
    v: &mut SiftCUnitViewC,
    chunks: bool,
    mut pos: u64,
) -> bool {
    unsafe {
        let avail = raw.len() as u32;
        pos = (pos + 3) & !3u64;
        let ncols = schema.ncols();
        if pos + 8 * (ncols as u64) > u64::from(avail) {
            return false;
        }
        v.chunk_off = raw[pos as usize..].as_ptr().cast::<u32>();
        v.chunk_len = raw[pos as usize + ncols * 4..].as_ptr().cast::<u32>();
        let mut dirend = pos + 8 * (ncols as u64);
        if (v.kwidths & COLK_TABFIRST) != 0 {
            v.kbody_at = dirend as u32;
            dirend += u64::from(v.kbody_end);
            v.kbody_end = dirend as u32;
            v.kbody_here = dirend <= u64::from(avail);
        }
        dirend = (dirend + 7) & !7u64;
        let (coff, clen, cols) =
            (crate::guard::opt_slice(v.chunk_off, ncols), crate::guard::opt_slice(v.chunk_len, ncols), schema.cols());
        for col in 0..ncols {
            if clen[col] == 0 {
                continue;
            }
            if !coff[col].is_multiple_of(8)
                || u64::from(coff[col]) < dirend
                || u64::from(coff[col]) + u64::from(clen[col]) > u64::from(len)
            {
                return false;
            }
            if chunks {
                let chunk_raw = &raw[coff[col] as usize..(coff[col] + clen[col]) as usize];
                let fits = |c: Chunk<'_>| (cols[col].parent >= 0 || c.n == v.nrows) && chunk_fits_leaf(&cols[col], &c);
                if !Chunk::parse(chunk_raw).is_some_and(fits) {
                    return false;
                }
            }
        }
        true
    }
}
fn unit_parse_inner(raw: &[u8], len: u32, schema: &SiftColSchema, vr: &mut SiftCUnitViewC, chunks: bool) -> bool {
    unsafe {
        if raw.len() < 24 || raw.len() > len as usize {
            return false;
        }
        let avail = raw.len() as u32;
        let rec = raw.as_ptr();
        if ((rec as usize) & 7) != 0 {
            return false;
        }
        if raw.starts_with(&COLK_MAGIC.to_le_bytes()) {
            let head: [u32; 6] = core::array::from_fn(|i| {
                u32::from_le_bytes([raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]])
            });
            sift_pg_base::zero::zero_slice(core::ptr::from_mut(vr), 1);
            vr.rec = rec;
            vr.len = len;
            vr.schema = schema;
            vr.nrows = head[1];
            let nrows = head[1];
            let np = head[2];
            let bw = [head[3] & 0xFF, (head[3] >> 8) & 0xFF, (head[3] >> 16) & 0xFF];
            if nrows > SIFT_COL_UNIT_MAX_ROWS
                || np > nrows
                || (np == 0) != (nrows == 0)
                || bw[0] > 32
                || bw[1] > 32
                || bw[2] > 16
                || (head[3] >> 24) > (COLK_TABFIRST >> 24)
                || head[5] < head[4]
            {
                return false;
            }
            let mut pos = keyed_dir_bytes(nrows, np, bw);
            if (head[3] & COLK_TABFIRST) != 0 {
                vr.kbody_end = (pos - 24) as u32;
                pos = 24;
            }
            if pos > u64::from(avail) {
                return false;
            }
            vr.keyed = true;
            vr.npages = np;
            vr.kdir = raw[24..].as_ptr();
            vr.kwidths = head[3];
            vr.kblk0 = head[4];
            vr.kblk1 = head[5];
            if !unit_parse_chunks(raw, len, schema, vr, chunks, pos) {
                return false;
            }
            return !chunks || ((vr.kbody_at == 0 || vr.kbody_here) && keyed_decode(vr, avail));
        }
        if (avail as usize) < UNIT_HEAD {
            return false;
        }
        sift_pg_base::zero::zero_slice(core::ptr::from_mut(vr), 1);
        let magic = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let nrows = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let np = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let mut pop = 0u64;
        for (slot, ch) in vr.pagemask.iter_mut().zip(raw[16..].chunks_exact(8)).take(SIFT_PAGEMASK_WORDS) {
            let word = u64::from_le_bytes([ch[0], ch[1], ch[2], ch[3], ch[4], ch[5], ch[6], ch[7]]);
            *slot = word;
            pop += u64::from(swar_popcount64(word));
        }
        if magic != COLU_MAGIC
            || nrows > SIFT_COL_UNIT_MAX_ROWS
            || (np as usize) > SIFT_SB_PAGES
            || pop != u64::from(np)
            || (np == 0) != (nrows == 0)
        {
            return false;
        }
        vr.rec = rec;
        vr.len = len;
        vr.schema = schema;
        vr.nrows = nrows;
        vr.npages = np;
        let mut pidx = 0usize;
        for w in 0..SIFT_PAGEMASK_WORDS {
            let mut m = vr.pagemask[w];
            while m != 0 {
                vr.page[pidx] = (w * 64 + (m.trailing_zeros() as usize)) as u8;
                pidx += 1;
                m &= m - 1;
            }
        }
        let mut pos = UNIT_HEAD as u64;
        if pos + u64::from(np + 1) * 4 + u64::from(np) * 2 > u64::from(avail) {
            return false;
        }
        vr.rowstart = raw[pos as usize..].as_ptr().cast::<u32>();
        pos += u64::from(np + 1) * 4;
        vr.maxoff = raw[pos as usize..].as_ptr().cast::<u16>();
        pos += u64::from(np) * 2;
        vr.sparse = raw[pos as usize..].as_ptr();
        let (rs, mo) =
            (crate::guard::opt_slice(vr.rowstart, (np as usize) + 1), crate::guard::opt_slice(vr.maxoff, np as usize));
        if rs[0] != 0 || rs[np as usize] != nrows {
            return false;
        }
        for p in 0..(np as usize) {
            if rs[p + 1] <= rs[p]
                || u32::from(mo[p]) < (rs[p + 1] - rs[p])
                || u32::from(mo[p]) > MAX_HEAP_TUPLES_PER_PAGE
            {
                return false;
            }
            let cnt = rs[p + 1] - rs[p];
            let sl = if u32::from(mo[p]) == cnt { 0 } else { u32::from(mo[p]).div_ceil(8) };
            if pos + u64::from(sl) > u64::from(avail) {
                return false;
            }
            if sl > 0 && !sparse_valid(&raw[pos as usize..(pos as usize) + (sl as usize)], u32::from(mo[p]), cnt) {
                return false;
            }
            pos += u64::from(sl);
        }
        unit_parse_chunks(raw, len, schema, vr, chunks, pos)
    }
}
#[cfg(feature = "host-pg")]
pub(crate) fn unit_parse(raw: &[u8], schema: &SiftColSchema, vr: &mut SiftCUnitViewC) -> bool {
    unit_parse_inner(raw, raw.len() as u32, schema, vr, true)
}
pub unsafe extern "C" fn sift_cunit_parse(
    rec: *const u8,
    len: u32,
    schema: *const SiftColSchema,
    v: *mut SiftCUnitViewC,
) -> bool {
    if rec.is_null() {
        return false;
    }
    // SAFETY: C caller guarantees `rec` has `len` readable bytes, `schema` and `v` are valid if non-null.
    unsafe {
        let (Some(sr), Some(vr)) = (schema.as_ref(), v.as_mut()) else {
            return false;
        };
        unit_parse_inner(opt_slice(rec, len as usize), len, sr, vr, true)
    }
}
pub unsafe extern "C" fn sift_cunit_parse_head(
    rec: *const u8,
    avail: u32,
    len: u32,
    schema: *const SiftColSchema,
    v: *mut SiftCUnitViewC,
) -> bool {
    if rec.is_null() {
        return false;
    }
    // SAFETY: C caller guarantees `rec` has `avail` readable bytes, `schema` and `v` are valid if non-null.
    unsafe {
        let (Some(sr), Some(vr)) = (schema.as_ref(), v.as_mut()) else {
            return false;
        };
        unit_parse_inner(opt_slice(rec, avail as usize), len, sr, vr, false)
    }
}
pub(crate) fn unit_chunk_span(view: &UnitView<'_>, col: usize) -> Result<(u32, u32), SiftError> {
    let view = &view.raw;
    // SAFETY: the parsed directory has one pair per schema column.
    let (at, len) = unsafe {
        let schema = view.schema.as_ref().ok_or_else(|| SiftError::invariant("unit has no column directory"))?;
        let ncols = schema.ncols();
        if col >= ncols || view.chunk_off.is_null() || view.chunk_len.is_null() {
            return Err(SiftError::corrupt_data(format!("invalid unit directory for leaf {col}")));
        }
        (opt_slice(view.chunk_off, ncols)[col], opt_slice(view.chunk_len, ncols)[col])
    };
    if len > 0 && u64::from(at) + u64::from(len) > u64::from(view.len) {
        return Err(SiftError::corrupt_data(format!("invalid unit directory span for leaf {col}")));
    }
    Ok((at, len))
}

/// The chunk of the leaf `col`, or `None` when the unit has none.
///
/// # Safety
/// The view is parsed, and its record is alive for `'u` and holds the bytes of the chunk.
pub(crate) fn unit_chunk<'u>(view: &SiftCUnitViewC, col: usize) -> Result<Option<Chunk<'u>>, SiftError> {
    // SAFETY: a parsed view has the offset and the length of each leaf, inside its record.
    let raw = unsafe {
        let (at, len) = unit_chunk_span(UnitView::from_raw(view), col)?;
        if len == 0 {
            return Ok(None);
        }
        &opt_slice(view.rec, view.len as usize)[at as usize..][..len as usize]
    };
    let refused = || SiftError::corrupt_data(format!("invalid column unit: the chunk of leaf {col} does not parse"));
    Chunk::parse(raw).map(Some).ok_or_else(refused)
}
pub extern "C" fn sift_rs_cunit_page_block(
    v: Option<&mut SiftCUnitViewC>,
    sb: u32,
    p: u32,
    blk_out: Option<&mut u32>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    unsafe {
        let err = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
        crate::guard::run_ffi(err, || {
            let (Some(v), Some(blk_out)) = (v, blk_out) else {
                return Ok(());
            };
            if v.keyed && v.blocks.is_null() {
                keyed_load_inner(v)?;
            }
            *blk_out = page_block(UnitView::from_raw(v), sb, p)?;
            Ok(())
        })
    }
}
pub(crate) fn page_block(view: &UnitView<'_>, sb: u32, p: u32) -> Result<u32, SiftError> {
    let v = &view.raw;
    if p >= v.npages {
        return Err(SiftError::invalid(format!("sift_col: page index {p} is outside the unit")));
    }
    Ok(if v.keyed {
        unsafe { opt_slice(v.blocks, v.npages as usize)[p as usize] }
    } else {
        sb * (SIFT_SB_PAGES as u32) + u32::from(v.page[p as usize])
    })
}
pub fn sift_cunit_page_sparse_len(v: &SiftCUnitViewC, p: u32) -> u32 {
    page_sparse_len_inner(v, p)
}
pub(crate) fn sift_rs_cunit_page_offmask_at(
    view: &UnitView<'_>,
    p: u32,
    soff: u32,
    om: &mut [u64; SIFT_OFFMASK_WORDS],
) -> Result<(), SiftError> {
    let vr = &view.raw;
    if p >= vr.npages {
        return Err(SiftError::corrupt_data(format!("sift_col: page index {p} is outside the unit")));
    }
    om.fill(0);
    unsafe {
        if vr.keyed {
            for &o in keyed_page_offsets_inner(view, p)? {
                let bit = (o - 1) as usize;
                om[bit / 64] |= 1u64 << (bit % 64);
            }
        } else {
            let (rs, sl) = (row_starts(view), page_sparse_len_inner(vr, p));
            let cnt = rs[p as usize + 1] - rs[p as usize];
            if sl > 0 {
                if (sl as usize) > core::mem::size_of_val(om) {
                    return Err(SiftError::corrupt_data("sift_col: sparse page bitmap exceeds offset mask"));
                }
                let sp = opt_slice(vr.sparse, (soff + sl) as usize);
                sift_pg_base::guard::copy_opt(sp[soff as usize..].as_ptr(), om.as_mut_ptr().cast::<u8>(), sl as usize);
            } else {
                for w in 0..cnt.div_ceil(64) as usize {
                    let rem = cnt - (w as u32) * 64;
                    om[w] = if rem >= 64 { u64::MAX } else { (1u64 << rem) - 1 };
                }
            }
        }
        Ok(())
    }
}
pub extern "C" fn sift_rs_cunit_page_offmask(
    v: Option<&mut SiftCUnitViewC>,
    p: u32,
    offmask: Option<&mut [u64; SIFT_OFFMASK_WORDS]>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let Some(view) = v else { return SiftStatus::Ok };
    unsafe {
        let err = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
        crate::guard::run_ffi(err, || {
            let Some(mask) = offmask else { return Ok(()) };
            keyed_load_inner(view)?;
            sift_rs_cunit_page_offmask_at(UnitView::from_raw(view), p, page_sparse_off(view, p), mask)
        })
    }
}
pub(crate) fn row_starts<'u>(view: &'u UnitView<'u>) -> &'u [u32] {
    unsafe { opt_slice(view.raw.rowstart, view.raw.npages as usize + 1) }
}
fn row_page_inner(rs: &[u32], row: u32) -> u32 {
    let (mut lo, mut hi) = (0u32, (rs.len() - 1) as u32);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if rs[mid as usize] <= row {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}
pub extern "C" fn sift_rs_cunit_row_page(
    v: Option<&mut SiftCUnitViewC>,
    row: u32,
    page_out: Option<&mut u32>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    unsafe {
        let err = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
        crate::guard::run_ffi(err, || {
            let (Some(v), Some(page_out)) = (v, page_out) else {
                return Ok(());
            };
            keyed_load_inner(v)?;
            *page_out = row_page_inner(row_starts(UnitView::from_raw(v)), row);
            Ok(())
        })
    }
}
pub(crate) fn sift_cunit_row_page_from(rs: &[u32], p: u32, row: u32) -> u32 {
    if row < rs[p as usize + 1] {
        return p;
    }
    if rs.get(p as usize + 2).is_some_and(|&end| row < end) {
        return p + 1;
    }
    row_page_inner(rs, row)
}
pub unsafe extern "C" fn sift_rs_cunit_keys(
    v: *const SiftCUnitViewC,
    sb: u32,
    keys: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if v.is_null() || keys.is_null() {
                return Ok(());
            }
            let out = opt_slice_mut(keys, (*v).nrows as usize);
            unit_keys(UnitView::from_raw_mut(&mut *v.cast_mut()), sb, out)
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub(crate) fn unit_keys(view: &mut UnitView<'_>, sb: u32, out: &mut [u64]) -> Result<(), SiftError> {
    if out.len() < view.raw.nrows as usize {
        return Err(SiftError::invalid("sift_col: unit_keys output buffer too small"));
    }
    unsafe {
        if view.raw.keyed {
            keyed_load_inner(&mut view.raw)?;
            let vr = &view.raw;
            let blocks = opt_slice(vr.blocks, vr.npages as usize);
            let rs = row_starts(view);
            for p in 0..vr.npages {
                let ko = keyed_page_offsets_inner(view, p)?;
                let blk = u64::from(blocks[p as usize]) << 16;
                let r0 = rs[p as usize] as usize;
                for (i, &o) in ko.iter().enumerate() {
                    out[r0 + i] = blk | u64::from(o);
                }
            }
            return Ok(());
        }
        let vr = &view.raw;
        let rs = row_starts(view);
        let mut bm_off = 0usize;
        let mut offs = [0u16; MAX_HEAP_TUPLES_PER_PAGE as usize];
        for p in 0..vr.npages {
            let sl = page_sparse_len_inner(vr, p);
            let blk = u64::from(sb * (SIFT_SB_PAGES as u32) + u32::from(vr.page[p as usize])) << 16;
            let bm = (sl > 0).then(|| &opt_slice(vr.sparse, bm_off + sl as usize)[bm_off..]);
            page_offsets_plain(vr, p, bm, &mut offs);
            let r0 = rs[p as usize] as usize;
            let r1 = rs[p as usize + 1] as usize;
            for r in r0..r1 {
                out[r] = blk | u64::from(offs[r - r0]);
            }
            bm_off += sl as usize;
        }
        Ok(())
    }
}
fn find_rows_plain(v: &SiftCUnitViewC, sb: u32, keys: &[u64], rows: &mut [u32], mut at: Option<&mut [u64]>) -> u32 {
    unsafe {
        let mo_sl = opt_slice(v.maxoff, v.npages as usize);
        let rs_sl = opt_slice(v.rowstart, v.npages as usize + 1);
        let (mut p, mut soff, mut found) = (0u32, 0usize, 0usize);
        for &key in keys {
            if p >= v.npages {
                break;
            }
            let pg = ((key >> 16) as u32).wrapping_sub(sb * (SIFT_SB_PAGES as u32));
            let off = (key & 0xFFFF) as u32;
            for &pv in &v.page[p as usize..v.npages as usize] {
                if u32::from(pv) >= pg {
                    break;
                }
                soff += page_sparse_len_inner(v, p) as usize;
                p += 1;
            }
            if p == v.npages {
                break;
            }
            let mo = u32::from(mo_sl[p as usize]);
            if u32::from(v.page[p as usize]) != pg || off < 1 || off > mo {
                continue;
            }
            let r0 = rs_sl[p as usize];
            let sl = page_sparse_len_inner(v, p);
            if sl == 0 {
                rows[found] = r0 + off - 1;
            } else {
                let bm = &crate::guard::opt_slice(v.sparse, soff + sl as usize)[soff..];
                let bit = (off - 1) as usize;
                if ((bm[bit / 8] >> (bit % 8)) & 1) == 0 {
                    continue;
                }
                let mut below = 0u32;
                for &b in &bm[..bit / 8] {
                    below += swar_popcount64(u64::from(b));
                }
                below += swar_popcount64(u64::from(bm[bit / 8] & ((1u8 << (bit % 8)) - 1)));
                rows[found] = r0 + below;
            }
            if let Some(ref mut a) = at {
                a[found] = key;
            }
            found += 1;
        }
        found as u32
    }
}
pub fn sift_cunit_find_rows(v: &SiftCUnitViewC, sb: u32, keys: &[u64], n: u32, rows: &mut [u32]) -> u32 {
    if keys.is_empty() || rows.is_empty() || n == 0 {
        return 0;
    }
    let (vr, ks, rs) = (v, keys, rows);
    find_rows_plain(vr, sb, ks, rs, None)
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_cunit_find_hits(
    v: &mut SiftCUnitViewC,
    sb: u32,
    keys: &[u64],
    rows: &mut [u32],
    at: &mut [u64],
) -> Result<u32, SiftError> {
    if keys.is_empty() || rows.is_empty() || at.is_empty() {
        return Ok(0);
    }
    if v.keyed {
        find_keyed_inner({ UnitView::from_raw_mut(v) }, keys, rows, at)
    } else {
        Ok(find_rows_plain(v, sb, keys, rows, Some(at)))
    }
}
fn sparse_offset(bm: &[u8], mut i: u32) -> u32 {
    let mut o = 0u32;
    loop {
        let c = swar_popcount64(u64::from(bm[(o / 8) as usize]));
        if i < c {
            break;
        }
        i -= c;
        o += 8;
    }
    let mut b = u32::from(bm[(o / 8) as usize]);
    loop {
        if i == 0 {
            return o + b.trailing_zeros() + 1;
        }
        b &= b - 1;
        i -= 1;
    }
}
pub(crate) fn sift_rs_cunit_row_keys(
    vr: &mut SiftCUnitViewC,
    sb: u32,
    oslice: &[u32],
    dst: &mut [u64],
) -> Result<(), SiftError> {
    unit_row_keys(UnitView::from_raw_mut(vr), sb, oslice, dst)
}
pub(crate) fn unit_row_keys(
    view: &mut UnitView<'_>,
    sb: u32,
    oslice: &[u32],
    dst: &mut [u64],
) -> Result<(), SiftError> {
    if dst.len() < oslice.len() {
        return Err(SiftError::invalid("sift_col: row_keys output buffer too small"));
    }
    unsafe {
        if oslice.is_empty() {
            return Ok(());
        }
        let n = oslice.len() as u32;
        if view.raw.keyed {
            keyed_load_inner(&mut view.raw)?;
            let vr = &view.raw;
            let bits = (vr.kwidths >> 16) & 0xFF;
            let all = if n.saturating_mul(3) >= vr.nrows {
                let mut a = vec![0u32; (vr.nrows as usize).max(1)];
                let kbits = crate::guard::opt_slice(vr.koff_bits, vr.koff_left as usize);
                if !get_packed(kbits, vr.nrows, bits, &mut a) {
                    return Err(keyed_corrupt_err());
                }
                Some(a)
            } else {
                None
            };
            let blocks = opt_slice(vr.blocks, vr.npages as usize);
            let rs = row_starts(view);
            let (mut k, mut p) = (0usize, 0u32);
            loop {
                if k >= oslice.len() {
                    break;
                }
                if oslice[k] >= vr.nrows {
                    return Err(keyed_corrupt_err());
                }
                p = sift_cunit_row_page_from(rs, p, oslice[k]);
                let blk = u64::from(blocks[p as usize]) << 16;
                let end = rs[p as usize + 1];
                let mut prev = 0u32;
                for (&ord, out_slot) in oslice[k..].iter().zip(&mut dst[k..]) {
                    if ord >= end {
                        break;
                    }
                    let off = if let Some(ref a) = all {
                        a[ord as usize] + 1
                    } else {
                        keyed_get(
                            opt_slice(vr.koff_bits, vr.koff_left as usize),
                            u64::from(ord) * u64::from(bits),
                            bits,
                        ) + 1
                    };
                    if off > MAX_HEAP_TUPLES_PER_PAGE || off <= prev {
                        return Err(keyed_corrupt_err());
                    }
                    *out_slot = blk | u64::from(off);
                    prev = off;
                    k += 1;
                }
            }
            return Ok(());
        }
        let vr = &view.raw;
        let rs = row_starts(view);
        let (mut k, mut bm_off) = (0usize, 0usize);
        for p in 0..vr.npages {
            if k >= oslice.len() {
                break;
            }
            let sl = page_sparse_len_inner(vr, p);
            let (r0, r1) = (rs[p as usize], rs[p as usize + 1]);
            if oslice[k] < r1 {
                let blk = u64::from(sb * (SIFT_SB_PAGES as u32) + u32::from(vr.page[p as usize])) << 16;
                for (&ord, out_slot) in oslice[k..].iter().zip(&mut dst[k..]) {
                    if ord >= r1 {
                        break;
                    }
                    let off = if sl == 0 {
                        ord - r0 + 1
                    } else {
                        let bm = &crate::guard::opt_slice(vr.sparse, bm_off + sl as usize)[bm_off..];
                        sparse_offset(bm, ord - r0)
                    };
                    *out_slot = blk | u64::from(off);
                    k += 1;
                }
            }
            bm_off += sl as usize;
        }
        Ok(())
    }
}
