use crate::core::chunk::sift_cchunk_parse;
use crate::core::unit::UNIT_HEAD;
use crate::core::unit::{
    chunk_fits_leaf, get_packed, keyed_corrupt_err, keyed_decode, keyed_dir_bytes, keyed_get,
    keyed_load_inner, keyed_page_offsets_inner, page_offsets_plain, page_sparse_len_inner,
    page_sparse_off, sparse_valid,
};
use crate::core::unit_find::find_keyed_inner;
use crate::core::{
    COLK_MAGIC, COLK_TABFIRST, COLU_MAGIC, MAX_HEAP_TUPLES_PER_PAGE, SIFT_COL_UNIT_MAX_ROWS,
    SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SiftCChunkC, SiftCUnitViewC, swar_popcount64,
};
use crate::table::col::api::SiftColSchema;
use core::ffi::c_int;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
fn unit_parse_chunks(
    rec: *const u8,
    avail: u32,
    len: u32,
    schema: &SiftColSchema,
    v: &mut SiftCUnitViewC,
    chunks: bool,
    mut pos: u64,
) -> bool {
    unsafe {
        pos = (pos + 3) & !3u64;
        let ncols = schema.ncols.max(0) as usize;
        if pos + 8 * (ncols as u64) > u64::from(avail) {
            return false;
        }
        v.chunk_off = rec.add(pos as usize).cast::<u32>();
        v.chunk_len = v.chunk_off.add(ncols);
        let mut dirend = pos + 8 * (ncols as u64);
        if (v.kwidths & COLK_TABFIRST) != 0 {
            v.kbody_at = dirend as u32;
            dirend += u64::from(v.kbody_end);
            v.kbody_end = dirend as u32;
            v.kbody_here = dirend <= u64::from(avail);
        }
        dirend = (dirend + 7) & !7u64;
        let (coff, clen, cols) = (
            crate::guard::opt_slice(v.chunk_off, ncols),
            crate::guard::opt_slice(v.chunk_len, ncols),
            crate::guard::opt_slice(schema.cols, ncols),
        );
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
                let mut c = SiftCChunkC::zero();
                let ok = sift_cchunk_parse(rec.add(coff[col] as usize), clen[col], &mut c);
                if !ok
                    || (cols[col].parent < 0 && c.n != v.nrows)
                    || !chunk_fits_leaf(&cols[col], &c)
                {
                    return false;
                }
            }
        }
        true
    }
}
fn unit_parse_inner(
    rec: *const u8,
    avail: u32,
    len: u32,
    schema: *const SiftColSchema,
    v: *mut SiftCUnitViewC,
    chunks: bool,
) -> bool {
    unsafe {
        if rec.is_null()
            || schema.is_null()
            || v.is_null()
            || avail > len
            || ((rec as usize) & 7) != 0
        {
            return false;
        }
        let (sr, raw) = (&*schema, crate::guard::opt_slice(rec, avail as usize));
        if avail >= 24 {
            let mut head = [0u32; 6];
            for (i, h) in head.iter_mut().enumerate() {
                *h = u32::from_le_bytes([
                    raw[4 * i],
                    raw[4 * i + 1],
                    raw[4 * i + 2],
                    raw[4 * i + 3],
                ]);
            }
            if head[0] == COLK_MAGIC {
                sift_pg_base::zero::zero_slice(v, 1);
                let vr = &mut *v;
                vr.rec = rec;
                vr.len = len;
                vr.schema = schema;
                vr.nrows = head[1];
                let nrows = head[1];
                let np = head[2];
                let bw = [
                    head[3] & 0xFF,
                    (head[3] >> 8) & 0xFF,
                    (head[3] >> 16) & 0xFF,
                ];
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
                vr.kdir = rec.add(24);
                vr.kwidths = head[3];
                vr.kblk0 = head[4];
                vr.kblk1 = head[5];
                if !unit_parse_chunks(rec, avail, len, sr, vr, chunks, pos) {
                    return false;
                }
                return !chunks || ((vr.kbody_at == 0 || vr.kbody_here) && keyed_decode(vr, avail));
            }
        }
        if (avail as usize) < UNIT_HEAD {
            return false;
        }
        sift_pg_base::zero::zero_slice(v, 1);
        let vr = &mut *v;
        let magic = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let nrows = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let np = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let mut pop = 0u64;
        for w in 0..SIFT_PAGEMASK_WORDS {
            let o = 16 + w * 8;
            let word = u64::from_le_bytes([
                raw[o],
                raw[o + 1],
                raw[o + 2],
                raw[o + 3],
                raw[o + 4],
                raw[o + 5],
                raw[o + 6],
                raw[o + 7],
            ]);
            vr.pagemask[w] = word;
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
        vr.rowstart = rec.add(pos as usize).cast::<u32>();
        pos += u64::from(np + 1) * 4;
        vr.maxoff = rec.add(pos as usize).cast::<u16>();
        pos += u64::from(np) * 2;
        vr.sparse = rec.add(pos as usize);
        let (rs, mo) = (
            crate::guard::opt_slice(vr.rowstart, (np as usize) + 1),
            crate::guard::opt_slice(vr.maxoff, np as usize),
        );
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
            let sl = if u32::from(mo[p]) == cnt {
                0
            } else {
                u32::from(mo[p]).div_ceil(8)
            };
            if pos + u64::from(sl) > u64::from(avail) {
                return false;
            }
            if sl > 0
                && !sparse_valid(
                    &raw[pos as usize..(pos as usize) + (sl as usize)],
                    u32::from(mo[p]),
                    cnt,
                )
            {
                return false;
            }
            pos += u64::from(sl);
        }
        unit_parse_chunks(rec, avail, len, sr, vr, chunks, pos)
    }
}
pub unsafe extern "C" fn sift_cunit_parse(
    rec: *const u8,
    len: u32,
    schema: *const SiftColSchema,
    v: *mut SiftCUnitViewC,
) -> bool {
    unit_parse_inner(rec, len, len, schema, v, true)
}
pub unsafe extern "C" fn sift_cunit_parse_head(
    rec: *const u8,
    avail: u32,
    len: u32,
    schema: *const SiftColSchema,
    v: *mut SiftCUnitViewC,
) -> bool {
    unit_parse_inner(rec, avail, len, schema, v, false)
}
pub unsafe extern "C" fn sift_rs_cunit_chunk(
    v: *const SiftCUnitViewC,
    col: c_int,
    c: *mut SiftCChunkC,
    present_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if v.is_null() || c.is_null() || present_out.is_null() || col < 0 {
                return Ok(());
            }
            let vr = &*v;
            let ncols = (&*vr.schema).ncols.max(0) as usize;
            let clen = opt_slice(vr.chunk_len, ncols)[col as usize];
            if clen == 0 {
                *present_out = false;
                return Ok(());
            }
            let coff = opt_slice(vr.chunk_off, ncols)[col as usize];
            if !sift_cchunk_parse(vr.rec.add(coff as usize), clen, c) {
                return Err(SiftError::corrupt_data(format!(
                    "invalid column unit: the chunk of leaf {col} does not parse"
                )));
            }
            *present_out = true;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_cunit_page_block(
    v: *const SiftCUnitViewC,
    sb: u32,
    p: u32,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if v.is_null() || blk_out.is_null() {
                return Ok(());
            }
            let vr = &*v;
            if vr.keyed {
                keyed_load_inner(&mut *v.cast_mut())?;
                let vr2 = &*v;
                let blk = opt_slice(vr2.blocks, vr2.npages as usize)[p as usize];
                *blk_out = blk;
            } else {
                if p >= vr.npages {
                    return Err(SiftError::invalid(format!(
                        "sift_col: page index {p} is outside the unit"
                    )));
                }
                let blk = sb * (SIFT_SB_PAGES as u32) + u32::from(vr.page[p as usize]);
                *blk_out = blk;
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub fn sift_cunit_page_sparse_len(v: &SiftCUnitViewC, p: u32) -> u32 {
    page_sparse_len_inner(v, p)
}
pub unsafe fn sift_rs_cunit_page_offmask_at(
    v: *const SiftCUnitViewC,
    p: u32,
    soff: u32,
    offmask: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        if v.is_null() || offmask.is_null() {
            return Ok(());
        }
        let om = crate::guard::opt_slice_mut(offmask, SIFT_OFFMASK_WORDS);
        om.fill(0);
        let vr = &*v;
        if vr.keyed {
            let ko = keyed_page_offsets_inner(v.cast_mut(), p)?;
            for &o in ko {
                let bit = (o - 1) as usize;
                om[bit / 64] |= 1u64 << (bit % 64);
            }
        } else {
            let rs = opt_slice(vr.rowstart, vr.npages as usize + 1);
            let cnt = rs[p as usize + 1] - rs[p as usize];
            let sl = page_sparse_len_inner(vr, p);
            if sl > 0 {
                sift_pg_base::guard::copy_opt(
                    vr.sparse.add(soff as usize),
                    offmask.cast::<u8>(),
                    sl as usize,
                );
            } else {
                for w in 0..cnt.div_ceil(64) as usize {
                    let rem = cnt - (w as u32) * 64;
                    om[w] = if rem >= 64 {
                        u64::MAX
                    } else {
                        (1u64 << rem) - 1
                    };
                }
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_cunit_page_offmask(
    v: *const SiftCUnitViewC,
    p: u32,
    offmask: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if v.is_null() {
            return SiftStatus::Ok;
        }
        let soff = page_sparse_off(&*v, p);
        crate::guard::run_ffi(err, || sift_rs_cunit_page_offmask_at(v, p, soff, offmask))
    }
}
fn row_page_inner(v: &SiftCUnitViewC, row: u32) -> u32 {
    let rs = unsafe { opt_slice(v.rowstart, v.npages as usize + 1) };
    let (mut lo, mut hi) = (0u32, v.npages);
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
pub unsafe extern "C" fn sift_rs_cunit_row_page(
    v: *const SiftCUnitViewC,
    row: u32,
    page_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if v.is_null() || page_out.is_null() {
                return Ok(());
            }
            keyed_load_inner(&mut *v.cast_mut())?;
            *page_out = row_page_inner(&*v, row);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_cunit_row_page_from(v: *const SiftCUnitViewC, p: u32, row: u32) -> u32 {
    unsafe {
        if v.is_null() {
            return 0;
        }
        let vr = &*v;
        let rs = opt_slice(vr.rowstart, vr.npages as usize + 1);
        if row < rs[p as usize + 1] {
            return p;
        }
        if p + 1 < vr.npages && row < rs[p as usize + 2] {
            return p + 1;
        }
        row_page_inner(vr, row)
    }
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
            let vr = &*v;
            let out = opt_slice_mut(keys, vr.nrows as usize);
            if vr.keyed {
                keyed_load_inner(&mut *v.cast_mut())?;
                let vr2 = &*v;
                let blocks = opt_slice(vr2.blocks, vr2.npages as usize);
                let rs = opt_slice(vr2.rowstart, vr2.npages as usize + 1);
                for p in 0..vr2.npages {
                    let ko = keyed_page_offsets_inner(v.cast_mut(), p)?;
                    let blk = u64::from(blocks[p as usize]) << 16;
                    let r0 = rs[p as usize] as usize;
                    for (i, &o) in ko.iter().enumerate() {
                        out[r0 + i] = blk | u64::from(o);
                    }
                }
                return Ok(());
            }
            let rs = opt_slice(vr.rowstart, vr.npages as usize + 1);
            let mut bm_off = 0usize;
            let mut offs = [0u16; MAX_HEAP_TUPLES_PER_PAGE as usize];
            for p in 0..vr.npages {
                let sl = page_sparse_len_inner(vr, p);
                let blk =
                    u64::from(sb * (SIFT_SB_PAGES as u32) + u32::from(vr.page[p as usize])) << 16;
                let bm = if sl > 0 {
                    Some(opt_slice(vr.sparse.add(bm_off), sl as usize))
                } else {
                    None
                };
                page_offsets_plain(vr, p, bm, &mut offs);
                let r0 = rs[p as usize] as usize;
                let r1 = rs[p as usize + 1] as usize;
                for r in r0..r1 {
                    out[r] = blk | u64::from(offs[r - r0]);
                }
                bm_off += sl as usize;
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
fn find_rows_plain(
    v: &SiftCUnitViewC,
    sb: u32,
    keys: &[u64],
    rows: &mut [u32],
    mut at: Option<&mut [u64]>,
) -> u32 {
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
                let bm = crate::guard::opt_slice(v.sparse.add(soff), sl as usize);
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
pub fn sift_cunit_find_rows(
    v: &SiftCUnitViewC,
    sb: u32,
    keys: &[u64],
    n: u32,
    rows: &mut [u32],
) -> u32 {
    if keys.is_empty() || rows.is_empty() || n == 0 {
        return 0;
    }
    let (vr, ks, rs) = (v, keys, rows);
    find_rows_plain(vr, sb, ks, rs, None)
}
pub unsafe fn sift_rs_cunit_find_hits(
    v: *const SiftCUnitViewC,
    sb: u32,
    keys: &[u64],
    n: u32,
    rows: &mut [u32],
    at: &mut [u64],
    found_out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        if v.is_null() {
            return Ok(());
        }
        if n == 0 || keys.is_empty() || rows.is_empty() || at.is_empty() {
            *found_out = 0;
            return Ok(());
        }
        let (vr, ks, rs, ats) = (&*v, keys, rows, at);
        let found = if vr.keyed {
            find_keyed_inner(v.cast_mut(), ks, rs, ats)?
        } else {
            find_rows_plain(vr, sb, ks, rs, Some(ats))
        };
        *found_out = found;
        Ok(())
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
pub unsafe fn sift_rs_cunit_row_keys(
    v: *const SiftCUnitViewC,
    sb: u32,
    ords: *const u32,
    n: u32,
    out: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if v.is_null() || n == 0 || ords.is_null() || out.is_null() {
                return Ok(());
            }
            let (vr, oslice, dst) = (
                &*v,
                crate::guard::opt_slice(ords, n as usize),
                crate::guard::opt_slice_mut(out, n as usize),
            );
            if vr.keyed {
                keyed_load_inner(&mut *v.cast_mut())?;
                let vr2 = &*v;
                let bits = (vr2.kwidths >> 16) & 0xFF;
                let all = if n.saturating_mul(3) >= vr2.nrows {
                    let mut a = vec![0u32; (vr2.nrows as usize).max(1)];
                    let kbits = crate::guard::opt_slice(vr2.koff_bits, vr2.koff_left as usize);
                    if !get_packed(kbits, vr2.nrows, bits, &mut a) {
                        return Err(keyed_corrupt_err());
                    }
                    Some(a)
                } else {
                    None
                };
                let blocks = opt_slice(vr2.blocks, vr2.npages as usize);
                let rs = opt_slice(vr2.rowstart, vr2.npages as usize + 1);
                let (mut k, mut p) = (0usize, 0u32);
                loop {
                    if k >= oslice.len() {
                        break;
                    }
                    p = sift_cunit_row_page_from(v, p, oslice[k]);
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
                                vr2.koff_bits,
                                vr2.koff_left,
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
            let rs = opt_slice(vr.rowstart, vr.npages as usize + 1);
            let (mut k, mut bm_off) = (0usize, 0usize);
            for p in 0..vr.npages {
                if k >= oslice.len() {
                    break;
                }
                let sl = page_sparse_len_inner(vr, p);
                let (r0, r1) = (rs[p as usize], rs[p as usize + 1]);
                if oslice[k] < r1 {
                    let blk =
                        u64::from(sb * (SIFT_SB_PAGES as u32) + u32::from(vr.page[p as usize]))
                            << 16;
                    for (&ord, out_slot) in oslice[k..].iter().zip(&mut dst[k..]) {
                        if ord >= r1 {
                            break;
                        }
                        let off = if sl == 0 {
                            ord - r0 + 1
                        } else {
                            let bm = crate::guard::opt_slice(vr.sparse.add(bm_off), sl as usize);
                            sparse_offset(bm, ord - r0)
                        };
                        *out_slot = blk | u64::from(off);
                        k += 1;
                    }
                }
                bm_off += sl as usize;
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
