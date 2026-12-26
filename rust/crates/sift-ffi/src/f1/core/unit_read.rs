//! C-ABI FFI exports for Format 1 unit parsing, chunk lookup, offmasks, and row keys.

use core::ffi::c_int;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::ffi_guard;
use crate::f1::core::chunk::sift_cchunk_parse;
use crate::f1::core::unit::{
    chunk_fits_leaf, get_packed, keyed_corrupt_err, keyed_decode, keyed_dir_bytes, keyed_get,
    keyed_load_inner, keyed_page_offsets_inner, page_offsets_plain, page_sparse_len_inner,
    page_sparse_off, sparse_valid,
};
use crate::f1::core::unit_find::find_keyed_inner;
use crate::f1::core::{
    COLK_MAGIC, COLK_TABFIRST, COLU_MAGIC, MAX_HEAP_TUPLES_PER_PAGE, SIFT_COL_UNIT_MAX_ROWS,
    SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SiftCChunkC, SiftCUnitViewC, swar_popcount64,
};

const UNIT_HEAD: usize = 16 + SIFT_PAGEMASK_WORDS * 8;

fn unit_parse_chunks(
    rec: *const u8,
    avail: u32,
    len: u32,
    schema: &SiftColSchema,
    v: &mut SiftCUnitViewC,
    chunks: bool,
    mut pos: u64,
) -> bool {
    pos = (pos + 3) & !3u64;
    let ncols = schema.ncols.max(0) as usize;
    if pos + 8 * (ncols as u64) > u64::from(avail) {
        return false;
    }
    // SAFETY: `rec` is 8-byte aligned and `pos` is 4-byte aligned, bounds-checked against `avail`.
    v.chunk_off = unsafe { rec.add(pos as usize) }.cast::<u32>();
    // SAFETY: `pos + 8 * ncols <= avail`.
    v.chunk_len = unsafe { v.chunk_off.add(ncols) };
    let mut dirend = pos + 8 * (ncols as u64);
    if (v.kwidths & COLK_TABFIRST) != 0 {
        v.kbody_at = dirend as u32;
        dirend += u64::from(v.kbody_end);
        v.kbody_end = dirend as u32;
        v.kbody_here = dirend <= u64::from(avail);
    }
    dirend = (dirend + 7) & !7u64;
    // SAFETY: `v.chunk_off` and `v.chunk_len` each have `ncols` entries.
    let coff = unsafe { slice::from_raw_parts(v.chunk_off, ncols) };
    // SAFETY: `v.chunk_len` has `ncols` entries.
    let clen = unsafe { slice::from_raw_parts(v.chunk_len, ncols) };
    // SAFETY: `schema.cols` has `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(schema.cols, ncols) };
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
            let mut c = SiftCChunkC::zeroed();
            // SAFETY: `coff[col] + clen[col] <= len` and `avail == len` when `chunks` is true.
            let ok = unsafe { sift_cchunk_parse(rec.add(coff[col] as usize), clen[col], &mut c) };
            if !ok || (cols[col].parent < 0 && c.n != v.nrows) || !chunk_fits_leaf(&cols[col], &c) {
                return false;
            }
        }
    }
    true
}

fn unit_parse_inner(
    rec: *const u8,
    avail: u32,
    len: u32,
    schema: *const SiftColSchema,
    v: *mut SiftCUnitViewC,
    chunks: bool,
) -> bool {
    if rec.is_null() || schema.is_null() || v.is_null() || avail > len || ((rec as usize) & 7) != 0
    {
        return false;
    }
    // SAFETY: caller guarantees valid `schema` and `rec[0..avail]`.
    let sr = unsafe { &*schema };
    // SAFETY: `rec` holds `avail` readable bytes.
    let raw = unsafe { slice::from_raw_parts(rec, avail as usize) };
    if avail >= 24 {
        let mut head = [0u32; 6];
        for (i, h) in head.iter_mut().enumerate() {
            *h = u32::from_le_bytes([raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]]);
        }
        if head[0] == COLK_MAGIC {
            // SAFETY: `v` is writable; zero-initialize first.
            unsafe { ptr::write_bytes(v, 0, 1) };
            // SAFETY: `v` is initialized.
            let vr = unsafe { &mut *v };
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
            // SAFETY: `avail >= 24`.
            vr.kdir = unsafe { rec.add(24) };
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
    // SAFETY: `v` is writable; zero-initialize.
    unsafe { ptr::write_bytes(v, 0, 1) };
    // SAFETY: `v` is initialized.
    let vr = unsafe { &mut *v };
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
    // SAFETY: `rec` is 8-byte aligned and `pos == UNIT_HEAD` is 8-byte aligned.
    vr.rowstart = unsafe { rec.add(pos as usize) }.cast::<u32>();
    pos += u64::from(np + 1) * 4;
    // SAFETY: `pos` is 4-byte aligned.
    vr.maxoff = unsafe { rec.add(pos as usize) }.cast::<u16>();
    pos += u64::from(np) * 2;
    // SAFETY: `pos <= avail`.
    vr.sparse = unsafe { rec.add(pos as usize) };
    // SAFETY: `vr.rowstart` has `np + 1` entries.
    let rs = unsafe { slice::from_raw_parts(vr.rowstart, (np as usize) + 1) };
    // SAFETY: `vr.maxoff` has `np` entries.
    let mo = unsafe { slice::from_raw_parts(vr.maxoff, np as usize) };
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

/// Parses and validates a complete unit record (`sift_cunit_parse`).
///
/// # Safety
/// `rec` must be 8-byte aligned and readable for `len` bytes; `schema` and `v` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cunit_parse(
    rec: *const u8,
    len: u32,
    schema: *const SiftColSchema,
    v: *mut SiftCUnitViewC,
) -> bool {
    unit_parse_inner(rec, len, len, schema, v, true)
}

/// Parses the prefix header and chunk table of a lazily read unit record (`sift_cunit_parse_head`).
///
/// # Safety
/// `rec` must be 8-byte aligned and readable for `avail` bytes; `schema` and `v` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cunit_parse_head(
    rec: *const u8,
    avail: u32,
    len: u32,
    schema: *const SiftColSchema,
    v: *mut SiftCUnitViewC,
) -> bool {
    unit_parse_inner(rec, avail, len, schema, v, false)
}

/// Rust backend for `sift_cunit_chunk`.
///
/// # Safety
/// `v`, `c`, `present_out` must be valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_chunk(
    v: *const SiftCUnitViewC,
    col: c_int,
    c: *mut SiftCChunkC,
    present_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() || c.is_null() || present_out.is_null() || col < 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `v` and `col < schema.ncols`.
        let vr = unsafe { &*v };
        // SAFETY: `col` is within `chunk_len`.
        let clen = unsafe { *vr.chunk_len.add(col as usize) };
        if clen == 0 {
            // SAFETY: `present_out` is writable.
            unsafe { *present_out = false };
            return Ok(());
        }
        // SAFETY: `col` is within `chunk_off`.
        let coff = unsafe { *vr.chunk_off.add(col as usize) };
        // SAFETY: `vr.rec + coff` has `clen` readable bytes.
        if !unsafe { sift_cchunk_parse(vr.rec.add(coff as usize), clen, c) } {
            return Err(SiftError::CorruptData {
                msg: format!("invalid column unit: the chunk of leaf {col} does not parse"),
                detail: String::new(),
            });
        }
        // SAFETY: `present_out` is writable.
        unsafe { *present_out = true };
        Ok(())
    })
}

/// Rust backend for `sift_cunit_page_block`.
///
/// # Safety
/// `v` must be valid with `kbody` loaded; `blk_out` writable; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_page_block(
    v: *const SiftCUnitViewC,
    sb: u32,
    p: u32,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() || blk_out.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `v`.
        let vr = unsafe { &*v };
        if vr.keyed {
            // SAFETY: `v` is valid.
            unsafe { keyed_load_inner(v.cast_mut())? };
            // SAFETY: `p < vr.npages`.
            let blk = unsafe { *(*v).blocks.add(p as usize) };
            // SAFETY: `blk_out` is writable.
            unsafe { *blk_out = blk };
        } else {
            if p >= vr.npages {
                return Err(SiftError::InvalidParam {
                    msg: format!("sift_col: page index {p} is outside the unit"),
                });
            }
            let blk = sb * (SIFT_SB_PAGES as u32) + u32::from(vr.page[p as usize]);
            // SAFETY: `blk_out` is writable.
            unsafe { *blk_out = blk };
        }
        Ok(())
    })
}

/// Returns sparse bitmap byte length for page `p` (`sift_cunit_page_sparse_len`).
///
/// # Safety
/// `v` must be valid and `p < v.npages`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cunit_page_sparse_len(v: *const SiftCUnitViewC, p: u32) -> u32 {
    if v.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `v`.
    page_sparse_len_inner(unsafe { &*v }, p)
}

/// Rust backend for `sift_cunit_page_offmask_at`.
///
/// # Safety
/// `v` must be valid with `kbody` present; `offmask` must hold `SIFT_OFFMASK_WORDS` writable `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_page_offmask_at(
    v: *const SiftCUnitViewC,
    p: u32,
    soff: u32,
    offmask: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() || offmask.is_null() {
            return Ok(());
        }
        // SAFETY: `offmask` holds `SIFT_OFFMASK_WORDS` writable words.
        let om = unsafe { slice::from_raw_parts_mut(offmask, SIFT_OFFMASK_WORDS) };
        om.fill(0);
        // SAFETY: caller guarantees valid `v`.
        let vr = unsafe { &*v };
        if vr.keyed {
            // SAFETY: `v` is valid.
            let ko = unsafe { keyed_page_offsets_inner(v.cast_mut(), p)? };
            for &o in ko {
                let bit = (o - 1) as usize;
                om[bit / 64] |= 1u64 << (bit % 64);
            }
        } else {
            // SAFETY: `p + 1 <= vr.npages`.
            let cnt = unsafe { *vr.rowstart.add(p as usize + 1) - *vr.rowstart.add(p as usize) };
            let sl = page_sparse_len_inner(vr, p);
            if sl > 0 {
                // SAFETY: `vr.sparse + soff` holds `sl` readable bytes; `om` has `SIFT_OFFMASK_WORDS * 8` bytes.
                unsafe {
                    ptr::copy_nonoverlapping(
                        vr.sparse.add(soff as usize),
                        offmask.cast::<u8>(),
                        sl as usize,
                    );
                }
            } else {
                let mut w = 0usize;
                while (w as u32) * 64 < cnt {
                    let rem = cnt - (w as u32) * 64;
                    om[w] = if rem >= 64 {
                        u64::MAX
                    } else {
                        (1u64 << rem) - 1
                    };
                    w += 1;
                }
            }
        }
        Ok(())
    })
}

/// Rust backend for `sift_cunit_page_offmask`.
///
/// # Safety
/// `v` must be valid with `kbody` present; `offmask` must hold `SIFT_OFFMASK_WORDS` writable `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_page_offmask(
    v: *const SiftCUnitViewC,
    p: u32,
    offmask: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if v.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: caller guarantees valid `v`.
    let soff = page_sparse_off(unsafe { &*v }, p);
    // SAFETY: forwards to `sift_rs_cunit_page_offmask_at`.
    unsafe { sift_rs_cunit_page_offmask_at(v, p, soff, offmask, err) }
}

fn row_page_inner(v: &SiftCUnitViewC, row: u32) -> u32 {
    let mut lo = 0u32;
    let mut hi = v.npages;
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        // SAFETY: `mid < v.npages`.
        if unsafe { *v.rowstart.add(mid as usize) } <= row {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Rust backend for `sift_cunit_row_page`.
///
/// # Safety
/// `v` must be valid with `kbody` present; `page_out` writable; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_row_page(
    v: *const SiftCUnitViewC,
    row: u32,
    page_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() || page_out.is_null() {
            return Ok(());
        }
        // SAFETY: `v` is valid.
        unsafe { keyed_load_inner(v.cast_mut())? };
        // SAFETY: `v` is valid and `rowstart` is populated; `page_out` is writable.
        unsafe { *page_out = row_page_inner(&*v, row) };
        Ok(())
    })
}

/// Returns page index of `row` starting hint at page `p` (`sift_cunit_row_page_from`).
///
/// # Safety
/// `v` must be valid with `rowstart` loaded.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cunit_row_page_from(
    v: *const SiftCUnitViewC,
    p: u32,
    row: u32,
) -> u32 {
    if v.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `v` and `p < v.npages`.
    let vr = unsafe { &*v };
    // SAFETY: `p + 1 <= vr.npages`.
    if row < unsafe { *vr.rowstart.add(p as usize + 1) } {
        return p;
    }
    if p + 1 < vr.npages {
        // SAFETY: `p + 2 <= vr.npages`.
        if row < unsafe { *vr.rowstart.add(p as usize + 2) } {
            return p + 1;
        }
    }
    row_page_inner(vr, row)
}

/// Rust backend for `sift_cunit_keys`.
///
/// # Safety
/// `v` must be valid with `kbody` present; `keys` must hold `v.nrows` writable `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_keys(
    v: *const SiftCUnitViewC,
    sb: u32,
    keys: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() || keys.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `v`.
        let vr = unsafe { &*v };
        // SAFETY: `keys` holds `vr.nrows` writable entries.
        let out = unsafe { slice::from_raw_parts_mut(keys, vr.nrows as usize) };
        if vr.keyed {
            // SAFETY: `v` is valid.
            unsafe { keyed_load_inner(v.cast_mut())? };
            // SAFETY: `v` is valid and `blocks`/`rowstart` are populated.
            let vr2 = unsafe { &*v };
            for p in 0..vr2.npages {
                // SAFETY: `p < vr2.npages`.
                let ko = unsafe { keyed_page_offsets_inner(v.cast_mut(), p)? };
                // SAFETY: `p < vr2.npages`.
                let blk = u64::from(unsafe { *vr2.blocks.add(p as usize) }) << 16;
                // SAFETY: `p + 1 <= vr2.npages`.
                let r0 = unsafe { *vr2.rowstart.add(p as usize) } as usize;
                for (i, &o) in ko.iter().enumerate() {
                    out[r0 + i] = blk | u64::from(o);
                }
            }
            return Ok(());
        }
        let mut bm_off = 0usize;
        let mut offs = [0u16; MAX_HEAP_TUPLES_PER_PAGE as usize];
        for p in 0..vr.npages {
            let sl = page_sparse_len_inner(vr, p);
            let blk = u64::from(sb * (SIFT_SB_PAGES as u32) + u32::from(vr.page[p as usize])) << 16;
            let bm = if sl > 0 {
                // SAFETY: `vr.sparse + bm_off` holds `sl` readable bytes.
                Some(unsafe { slice::from_raw_parts(vr.sparse.add(bm_off), sl as usize) })
            } else {
                None
            };
            page_offsets_plain(vr, p, bm, &mut offs);
            // SAFETY: `p + 1 <= vr.npages`.
            let r0 = unsafe { *vr.rowstart.add(p as usize) } as usize;
            // SAFETY: `p + 1 <= vr.npages`.
            let r1 = unsafe { *vr.rowstart.add(p as usize + 1) } as usize;
            for r in r0..r1 {
                out[r] = blk | u64::from(offs[r - r0]);
            }
            bm_off += sl as usize;
        }
        Ok(())
    })
}

fn find_rows_plain(
    v: &SiftCUnitViewC,
    sb: u32,
    keys: &[u64],
    rows: &mut [u32],
    mut at: Option<&mut [u64]>,
) -> u32 {
    let mut p = 0u32;
    let mut soff = 0usize;
    let mut found = 0usize;
    for &key in keys {
        if p >= v.npages {
            break;
        }
        let pg = ((key >> 16) as u32).wrapping_sub(sb * (SIFT_SB_PAGES as u32));
        let off = (key & 0xFFFF) as u32;
        while p < v.npages && u32::from(v.page[p as usize]) < pg {
            soff += page_sparse_len_inner(v, p) as usize;
            p += 1;
        }
        if p == v.npages {
            break;
        }
        // SAFETY: `p < v.npages`.
        let mo = u32::from(unsafe { *v.maxoff.add(p as usize) });
        if u32::from(v.page[p as usize]) != pg || off < 1 || off > mo {
            continue;
        }
        // SAFETY: `p < v.npages`.
        let r0 = unsafe { *v.rowstart.add(p as usize) };
        let sl = page_sparse_len_inner(v, p);
        if sl == 0 {
            rows[found] = r0 + off - 1;
        } else {
            // SAFETY: `v.sparse + soff` holds `sl` readable bytes.
            let bm = unsafe { slice::from_raw_parts(v.sparse.add(soff), sl as usize) };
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

/// Finds row ordinals in a plain unit matching ascending `keys[0..n]` (`sift_cunit_find_rows`).
///
/// # Safety
/// `v` must be valid; `keys` and `rows` must cover `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cunit_find_rows(
    v: *const SiftCUnitViewC,
    sb: u32,
    keys: *const u64,
    n: u32,
    rows: *mut u32,
) -> u32 {
    if v.is_null() || keys.is_null() || rows.is_null() || n == 0 {
        return 0;
    }
    // SAFETY: caller guarantees valid `v`, `keys[0..n]`, `rows[0..n]`.
    let vr = unsafe { &*v };
    // SAFETY: `keys` has `n` readable entries.
    let ks = unsafe { slice::from_raw_parts(keys, n as usize) };
    // SAFETY: `rows` has `n` writable entries.
    let rs = unsafe { slice::from_raw_parts_mut(rows, n as usize) };
    find_rows_plain(vr, sb, ks, rs, None)
}

/// Rust backend for `sift_cunit_find_hits`.
///
/// # Safety
/// `v` must be valid with `kbody` present; `keys`, `rows`, `at` must cover `n` entries.
pub unsafe extern "C" fn sift_rs_cunit_find_hits(
    v: *const SiftCUnitViewC,
    sb: u32,
    keys: *const u64,
    n: u32,
    rows: *mut u32,
    at: *mut u64,
    found_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() || found_out.is_null() {
            return Ok(());
        }
        if n == 0 || keys.is_null() || rows.is_null() || at.is_null() {
            // SAFETY: `found_out` is writable.
            unsafe { *found_out = 0 };
            return Ok(());
        }
        // SAFETY: caller guarantees valid `v`, `keys[0..n]`, `rows[0..n]`, `at[0..n]`.
        let vr = unsafe { &*v };
        // SAFETY: `keys` has `n` readable entries.
        let ks = unsafe { slice::from_raw_parts(keys, n as usize) };
        // SAFETY: `rows` has `n` writable entries.
        let rs = unsafe { slice::from_raw_parts_mut(rows, n as usize) };
        // SAFETY: `at` has `n` writable entries.
        let ats = unsafe { slice::from_raw_parts_mut(at, n as usize) };
        let found = if vr.keyed {
            // SAFETY: `v` is valid.
            unsafe { find_keyed_inner(v.cast_mut(), ks, rs, ats)? }
        } else {
            find_rows_plain(vr, sb, ks, rs, Some(ats))
        };
        // SAFETY: `found_out` is writable.
        unsafe { *found_out = found };
        Ok(())
    })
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

/// Rust backend for `sift_cunit_row_keys`.
///
/// # Safety
/// `v` must be valid with `kbody` present; `ords` and `out` must cover `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_row_keys(
    v: *const SiftCUnitViewC,
    sb: u32,
    ords: *const u32,
    n: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() || n == 0 || ords.is_null() || out.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `v`, `ords[0..n]`, `out[0..n]`.
        let vr = unsafe { &*v };
        // SAFETY: `ords` has `n` readable entries.
        let oslice = unsafe { slice::from_raw_parts(ords, n as usize) };
        // SAFETY: `out` has `n` writable entries.
        let dst = unsafe { slice::from_raw_parts_mut(out, n as usize) };
        if vr.keyed {
            // SAFETY: `v` is valid.
            unsafe { keyed_load_inner(v.cast_mut())? };
            // SAFETY: `v` is valid and populated.
            let vr2 = unsafe { &*v };
            let bits = (vr2.kwidths >> 16) & 0xFF;
            let all = if n.saturating_mul(3) >= vr2.nrows {
                let mut a = vec![0u32; (vr2.nrows as usize).max(1)];
                // SAFETY: `vr2.koff_bits` has `vr2.koff_left` readable bytes.
                let kbits = unsafe { slice::from_raw_parts(vr2.koff_bits, vr2.koff_left as usize) };
                if !get_packed(kbits, vr2.nrows, bits, &mut a) {
                    return Err(keyed_corrupt_err());
                }
                Some(a)
            } else {
                None
            };
            let mut k = 0usize;
            let mut p = 0u32;
            while k < oslice.len() {
                // SAFETY: `vr2` is valid.
                p = unsafe { sift_cunit_row_page_from(v, p, oslice[k]) };
                // SAFETY: `p < vr2.npages`.
                let blk = u64::from(unsafe { *vr2.blocks.add(p as usize) }) << 16;
                // SAFETY: `p + 1 <= vr2.npages`.
                let end = unsafe { *vr2.rowstart.add(p as usize + 1) };
                let mut prev = 0u32;
                while k < oslice.len() && oslice[k] < end {
                    let ord = oslice[k];
                    let off = if let Some(ref a) = all {
                        a[ord as usize] + 1
                    } else {
                        // SAFETY: `vr2.koff_bits` has `vr2.koff_left` readable bytes.
                        unsafe {
                            keyed_get(
                                vr2.koff_bits,
                                vr2.koff_left,
                                u64::from(ord) * u64::from(bits),
                                bits,
                            ) + 1
                        }
                    };
                    if off > MAX_HEAP_TUPLES_PER_PAGE || off <= prev {
                        return Err(keyed_corrupt_err());
                    }
                    dst[k] = blk | u64::from(off);
                    prev = off;
                    k += 1;
                }
            }
            return Ok(());
        }
        let mut k = 0usize;
        let mut bm_off = 0usize;
        for p in 0..vr.npages {
            if k >= oslice.len() {
                break;
            }
            let sl = page_sparse_len_inner(vr, p);
            // SAFETY: `p + 1 <= vr.npages`.
            let r0 = unsafe { *vr.rowstart.add(p as usize) };
            // SAFETY: `p + 1 <= vr.npages`.
            let r1 = unsafe { *vr.rowstart.add(p as usize + 1) };
            if oslice[k] < r1 {
                let blk =
                    u64::from(sb * (SIFT_SB_PAGES as u32) + u32::from(vr.page[p as usize])) << 16;
                while k < oslice.len() && oslice[k] < r1 {
                    let off = if sl == 0 {
                        oslice[k] - r0 + 1
                    } else {
                        // SAFETY: `vr.sparse + bm_off` has `sl` readable bytes.
                        let bm =
                            unsafe { slice::from_raw_parts(vr.sparse.add(bm_off), sl as usize) };
                        sparse_offset(bm, oslice[k] - r0)
                    };
                    dst[k] = blk | u64::from(off);
                    k += 1;
                }
            }
            bm_off += sl as usize;
        }
        Ok(())
    })
}
