//! Submodule `layout` of `granule_vec_ffi`.

use core::cell::Cell;

use sift_codec::CcChunk;
use sift_granule::granule_algo::{
    array_layout_from_dense_vals, array_layout_from_lengths, array_layout_from_sparse_vals,
    bitmap_popcount_rows, validate_key_present_rows,
};

use super::*;
use crate::c_host::CAbiHost;
use crate::r3_f2_gp_ffi::{maxalign, maxalign_u64, range_within, raw_slice, raw_slice_mut};

// Keep parent module's `chunk_row_valid` import used without touching `mod.rs`.
const _KEEP_CHUNK_ROW_VALID: fn(&CChunk, usize) -> bool = chunk_row_valid;

const LAYOUT_SCRATCH_SHRINK_LEN: usize = 65_536;

thread_local! {
    static LAYOUT_VAL_SCRATCH: Cell<Vec<i64>> = const { Cell::new(Vec::new()) };
}

struct LayoutValScratch(Vec<i64>);

impl LayoutValScratch {
    #[inline]
    fn take(len: usize) -> Self {
        let mut buf = LAYOUT_VAL_SCRATCH.with(Cell::take);
        if buf.len() < len {
            buf.resize(len, 0);
        }
        Self(buf)
    }

    #[inline]
    fn slice_mut(&mut self, len: usize) -> &mut [i64] {
        &mut self.0[..len]
    }
}

impl Drop for LayoutValScratch {
    fn drop(&mut self) {
        let mut buf = core::mem::take(&mut self.0);
        if buf.capacity() > LAYOUT_SCRATCH_SHRINK_LEN {
            buf = Vec::new();
        }
        LAYOUT_VAL_SCRATCH.with(|slot| slot.set(buf));
    }
}

fn decode_list_len_blob(c: &CChunk, nb: usize, out: &mut [i64]) -> Result<(), SiftError> {
    let skip = 8 + maxalign(nb * 4) as u32;
    if u64::from(skip) > u64::from(c.body_len) {
        return Err(corrupt_err(format!(
            "sift: the {} values of a chunk of encoding {} need {} bytes of its {}",
            c.nnonnull, c.enc, skip, c.body_len
        )));
    }
    let avail = c.body_len - skip;
    if avail < 4 {
        return Err(corrupt_err(format!(
            "sift: a codec blob of 0 bytes does not fit its chunk of {avail}"
        )));
    }
    // SAFETY: `skip <= c.body_len` and `avail >= 4`.
    let p = unsafe { c.body.cast::<u8>().add(skip as usize) };
    let mut lb = [0u8; 4];
    // SAFETY: `avail >= 4`.
    unsafe { ptr::copy_nonoverlapping(p, lb.as_mut_ptr(), 4) };
    let len = u32::from_le_bytes(lb);
    if !range_within(8, maxalign_u64(u64::from(len)), u64::from(avail)) {
        return Err(corrupt_err(format!(
            "sift: a codec blob of {len} bytes does not fit its chunk of {avail}"
        )));
    }
    // SAFETY: `8 + len <= avail`.
    let blob = unsafe { p.add(8) };
    if ((blob as usize) & 7) != 0 {
        return Err(corrupt_err(
            "invalid column chunk: bad header or misaligned blob",
        ));
    }
    // SAFETY: `blob` points to `len` readable bytes inside `c.body`.
    let raw = unsafe { slice::from_raw_parts(blob, len as usize) };
    let chunk = CcChunk::open_rows(raw, false, c.nnonnull as u32, &CAbiHost)?;
    chunk.decode(out)
}

fn unwrap_layout_res(res: Result<u32, (usize, i64, u32)>, buf: *mut u32) -> Result<u32, SiftError> {
    match res {
        Ok(total) => Ok(total),
        Err((row, l, prev)) => {
            // SAFETY: `buf` was allocated by `scope_alloc_t`.
            unsafe { scope_free(buf.cast()) };
            Err(corrupt_err(format!(
                "sift: array {row} of a granule has {l} elements after {prev}"
            )))
        }
    }
}

pub(super) fn array_layout_from_lengths_impl(
    len: *const i64,
    isnull: *const bool,
    n: u32,
    out: &mut CArrayLayout,
) -> Result<(), SiftError> {
    let nu = n as usize;
    let len_cnt = nu.max(1);
    let off_cnt = nu + 1;
    let nblocks = nu.div_ceil(64) + 1;
    let buf = scope_alloc_t::<u32>(len_cnt + off_cnt + nblocks, false)?;
    // SAFETY: `buf` holds `len_cnt + off_cnt + nblocks` `u32`s; `len` and `isnull` hold `nu` entries.
    let (offsets, blocks, res) = unsafe {
        let offsets = buf.add(len_cnt);
        let blocks = offsets.add(off_cnt);
        let res = array_layout_from_lengths(
            raw_slice(len, nu),
            raw_slice(isnull, nu),
            raw_slice_mut(buf, len_cnt),
            raw_slice_mut(offsets, off_cnt),
            raw_slice_mut(blocks, nblocks),
        );
        (offsets, blocks, res)
    };
    let acc = unwrap_layout_res(res, buf)?;
    *out = CArrayLayout {
        n_parents: n,
        n_elems: acc,
        block_elem_off: blocks.cast_const(),
        lengths: buf.cast_const(),
        offsets: offsets.cast_const(),
    };
    Ok(())
}

pub(super) fn granule_array_layout_valid_impl(
    v: &CGranuleView,
    col: c_int,
    out: &mut CArrayLayout,
    doc_valid: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: `v.hdr` is valid for an opened granule view.
    let hdr = unsafe { &*v.hdr };
    let n = hdr.nrows as c_int;
    let nu = n as usize;
    let nwords = nu.div_ceil(64);
    let nb = nwords + 1;
    if col < 0 || col + 1 >= hdr.nchunks as c_int {
        return Err(invalid_err(format!(
            "sift: column {col} is not in the granule"
        )));
    }
    let mut c = chunk_zeroed();
    chunk_open_impl(v, col + 1, &mut c)?;
    let res: Result<bool, SiftError> = (|| {
        if c.enc != SIFT_CENC_LIST_LEN && c.enc != SIFT_CENC_ALL_NULL {
            return Ok(false);
        }
        // SAFETY: `c.ref_` is valid for an opened chunk.
        let flags = unsafe { (*c.ref_).flags };
        if (flags & SIFT_CHUNK_ELEMS) != 0 || c.nrows != n {
            return Err(corrupt_err(format!(
                "sift: the lengths of the arrays of column {col} count {} rows of a granule of {n}",
                c.nrows
            )));
        }
        if c.enc == SIFT_CENC_ALL_NULL {
            let zeros = scope_alloc_t::<u32>((nu + 1).max(nb), true)?;
            *out = CArrayLayout {
                n_parents: n as u32,
                n_elems: 0,
                block_elem_off: zeros.cast_const(),
                lengths: zeros.cast_const(),
                offsets: zeros.cast_const(),
            };
            return Ok(true);
        }

        let nn = c.nnonnull as usize;
        let mut scratch = LayoutValScratch::take(nn);
        let vals = scratch.slice_mut(nn);
        decode_list_len_blob(&c, nb, vals)?;

        let len_cnt = nu.max(1);
        let off_cnt = nu + 1;
        let total_u32 = len_cnt + off_cnt + nb;
        let buf = scope_alloc_t::<u32>(total_u32, false)?;
        let lengths = buf;
        // SAFETY: contiguous layout buffer holds `len_cnt + off_cnt + nb` `u32`s.
        let offsets = unsafe { buf.add(len_cnt) };
        // SAFETY: contiguous layout buffer holds `len_cnt + off_cnt + nb` `u32`s.
        let blocks = unsafe { offsets.add(off_cnt) };

        let mut acc = 0u32;
        if (flags & SIFT_CHUNK_ALL_NULL) != 0 {
            // SAFETY: `buf` holds `total_u32` writable `u32`s.
            unsafe { ptr::write_bytes(buf, 0, total_u32) };
        } else {
            // SAFETY: `doc_valid` (if non-null) holds `nwords` words; layout buffers hold `len_cnt`/`off_cnt`/`nb`; `c.validity` (if non-null) holds `nwords * 8` bytes.
            let res = unsafe {
                let dv = if doc_valid.is_null() {
                    None
                } else {
                    Some(raw_slice_mut(doc_valid, nwords))
                };
                let (ls, os, bs) = (
                    raw_slice_mut(lengths, len_cnt),
                    raw_slice_mut(offsets, off_cnt),
                    raw_slice_mut(blocks, nb),
                );
                if c.validity.is_null() {
                    array_layout_from_dense_vals(vals, nu, dv, ls, os, bs)
                } else {
                    array_layout_from_sparse_vals(
                        vals,
                        raw_slice(c.validity, nwords * 8),
                        nu,
                        dv,
                        ls,
                        os,
                        bs,
                    )
                }
            };
            acc = unwrap_layout_res(res, buf)?;
        }

        let mut hdr_nelems = [0u8; 4];
        // SAFETY: `decode_list_len_blob` verified `c.body_len >= 8 + maxalign(nb * 4)`.
        unsafe { ptr::copy_nonoverlapping(c.body.cast::<u8>().add(4), hdr_nelems.as_mut_ptr(), 4) };
        let stored_nelems = u32::from_ne_bytes(hdr_nelems);
        // SAFETY: `c.body_len >= 8 + nb * 4` and `blocks` holds `nb` `u32`s.
        let stored_blocks = unsafe { slice::from_raw_parts(c.body.cast::<u8>().add(8), nb * 4) };
        // SAFETY: `blocks` holds `nb` `u32`s.
        let got_blocks = unsafe { slice::from_raw_parts(blocks.cast::<u8>(), nb * 4) };
        if stored_nelems != acc || stored_blocks != got_blocks {
            // SAFETY: `buf` was allocated by `scope_alloc_t`.
            unsafe { scope_free(buf.cast()) };
            return Err(corrupt_err(format!(
                "sift: the lengths of the arrays of column {col} sum to {acc} elements, their header says another layout"
            )));
        }
        *out = CArrayLayout {
            n_parents: n as u32,
            n_elems: acc,
            block_elem_off: blocks.cast_const(),
            lengths: lengths.cast_const(),
            offsets: offsets.cast_const(),
        };
        Ok(true)
    })();
    chunk_close_impl(&mut c);
    res
}

fn bitmap_rows(bm: *const u8, nrows: c_int) -> u32 {
    let nr = nrows.max(0) as usize;
    let bytes = nr.div_ceil(64) * 8;
    // SAFETY: stored bitmap is padded to 8-byte words covering `nr` bits.
    bitmap_popcount_rows(unsafe { raw_slice(bm, bytes) }, nr)
}

pub(crate) fn key_present_check_impl(h: &CKeyPresentHdr, nrows: c_int) -> Result<(), SiftError> {
    // SAFETY: payload immediately follows `CKeyPresentHdr`.
    let payload = unsafe { (h as *const CKeyPresentHdr).add(1) };
    let named = if h.mode == SIFT_KP_BITMAP {
        bitmap_rows(payload.cast::<u8>(), nrows)
    } else {
        // SAFETY: `payload` holds `h.count` `u16` row indices.
        let rows = unsafe { raw_slice(payload.cast::<u16>(), h.count as usize) };
        if let Err(i) = validate_key_present_rows(rows, nrows.max(0) as usize) {
            return Err(corrupt_err(format!(
                "sift: row {i} of a key of a chunk of {nrows} rows is out of order or past its rows"
            )));
        }
        h.count as u32
    };
    let expect = if h.mode == SIFT_KP_NEG_ARRAY16 {
        (nrows as u32).wrapping_sub(named)
    } else {
        named
    };
    if expect != h.npresent {
        return Err(corrupt_err(format!(
            "sift: a key is on {} of the {nrows} rows of a chunk, its rows name {named}",
            h.npresent
        )));
    }
    Ok(())
}

pub(super) fn vec_cursor_open_key_present_impl(
    v: &CGranuleView,
    col: c_int,
    cur: &mut CGranVecCursor,
) -> Result<(), SiftError> {
    // SAFETY: Destination buffer is valid and writable for the byte length.
    unsafe { ptr::write_bytes(cur as *mut CGranVecCursor, 0, 1) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
    cur.cx = unsafe { sift_r3_mcxt_current() };
    // SAFETY: `v.hdr` is valid and properly aligned per caller contract.
    let hdr = unsafe { &*v.hdr };
    if col < 0 || col + 1 >= hdr.nchunks as c_int {
        return Err(corrupt_err(format!(
            "sift: column {col} is not in the granule"
        )));
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `view_hdr_chunks`.
    let rf = unsafe { &*view_hdr_chunks(v).add((col + 1) as usize) };
    if (rf.enc & SIFT_ENC_KEY_ANY) == 0 {
        return Err(invalid_err(format!(
            "sift: column {col} of the granule keeps no rows of a key"
        )));
    }
    cur.chunk.view = v as *const CGranuleView;
    cur.chunk.ref_ = rf;
    cur.chunk.idx = col + 1;
    if (rf.enc & SIFT_ENC_KEY_ALL_ABSENT) != 0 {
        cur.keyp_const = 1;
    } else if (rf.enc & SIFT_ENC_KEY_ALL_PRESENT) != 0 {
        cur.keyp_const = 2;
    } else {
        chunk_open_impl(v, col + 1, &mut cur.chunk)?;
        cur.open = true;
    }
    Ok(())
}

pub(super) fn vec_cursor_key_present_impl(
    cur: &mut CGranVecCursor,
    row_off: u16,
    nrows: u16,
    out_mask: *mut u64,
) -> Result<c_int, SiftError> {
    if cur.keyp_const != 0 {
        return Ok(if cur.keyp_const == 1 {
            SIFT_MASK_ALL_ZERO
        } else {
            SIFT_MASK_ALL_ONE
        });
    }
    let c = &cur.chunk;
    if (nrows as usize) > SIFT_VEC_LEN || (row_off as u32) + (nrows as u32) > c.nrows as u32 {
        return Err(corrupt_err(format!(
            "sift: rows {}..{} of column {} are not in its chunk of {} rows",
            row_off,
            row_off as u32 + nrows as u32,
            c.idx - 1,
            c.nrows
        )));
    }
    // SAFETY: `c.ref_` is valid and non-null per caller contract.
    let enc = unsafe { (*c.ref_).enc };
    if (enc & SIFT_ENC_KEY_EQ_VALID) != 0 {
        validity_slice(c, row_off as c_int, nrows as c_int, out_mask);
    } else {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `chunk_keyp`.
        let kp = unsafe { &*chunk_keyp(c) };
        // SAFETY: `const` is valid and within bounds per caller contract.
        let payload = unsafe { (kp as *const CKeyPresentHdr).add(1) };
        if kp.mode == SIFT_KP_BITMAP {
            bits_slice(
                payload.cast::<u8>(),
                ((c.nrows + 7) >> 3) as u32,
                row_off as c_int,
                nrows as c_int,
                out_mask,
            );
        } else {
            let rows = payload.cast::<u16>();
            let mut lo = if cur.keyp_idx > 0
                // SAFETY: `rows.add` is valid and within bounds per caller contract.
                && unsafe { *rows.add(cur.keyp_idx as usize - 1) } >= row_off
            {
                0
            } else {
                cur.keyp_idx
            };
            let mut hi = kp.count as u32;
            // SAFETY: Destination buffer is valid and writable for the byte length.
            unsafe { ptr::write_bytes(out_mask, 0, SIFT_VEC_WORDS) };
            if kp.mode != SIFT_KP_ARRAY16 {
                // SAFETY: Destination buffer is valid and writable for the byte length.
                unsafe {
                    ptr::write_bytes(out_mask.cast::<u8>(), 0xFF, ((nrows >> 6) as usize) * 8);
                    if (nrows & 63) != 0 {
                        *out_mask.add((nrows >> 6) as usize) = (1u64 << (nrows & 63)) - 1;
                    }
                }
            }
            while lo < hi {
                let m = lo + (hi - lo) / 2;
                // SAFETY: `rows.add` is valid and within bounds per caller contract.
                if unsafe { *rows.add(m as usize) } < row_off {
                    lo = m + 1;
                } else {
                    hi = m;
                }
            }
            let end = row_off as u32 + nrows as u32;
            // SAFETY: `rows.add` is valid and within bounds per caller contract.
            while lo < kp.count as u32 && (unsafe { *rows.add(lo as usize) } as u32) < end {
                // SAFETY: `rows.add` is valid and within bounds per caller contract.
                let d = (unsafe { *rows.add(lo as usize) } - row_off) as usize;
                // SAFETY: `out_mask.add` is valid and within bounds per caller contract.
                unsafe { *out_mask.add(d >> 6) ^= 1u64 << (d & 63) };
                lo += 1;
            }
            cur.keyp_idx = lo;
        }
    }
    let mut hits = 0u32;
    for w in 0..SIFT_VEC_WORDS {
        // SAFETY: `out_mask.add` is valid and within bounds per caller contract.
        hits += unsafe { *out_mask.add(w) }.count_ones();
    }
    Ok(if hits == 0 {
        SIFT_MASK_ALL_ZERO
    } else if hits == nrows as u32 {
        SIFT_MASK_ALL_ONE
    } else {
        SIFT_MASK_BITS
    })
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// `cur` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vec_cursor_close(cur: *mut CGranVecCursor) {
    if !cur.is_null() {
        // SAFETY: caller passes a valid `SiftGranVecCursor`.
        vec_cursor_close_impl(unsafe { &mut *cur });
    }
}

/// # Safety
/// `v`, `dict_sv`, `out` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_dict_materialize_range(
    v: *mut CSiftVec,
    mut lo: u32,
    mut hi: u32,
    n: u32,
    dict_sv: *const SiftStrView,
    out: *mut SiftStrView,
) -> u32 {
    // SAFETY: caller passes valid vector and output array.
    let vr = unsafe { &mut *v };
    if vr.vtype != (SVEC_DICT32 as i32) || vr.dict.is_null() {
        return 0;
    }
    if hi > n {
        hi = n;
    }
    if lo > hi {
        lo = hi;
    }
    let codes = vr.data.cast::<u32>();
    let valid = if vr.all_valid {
        ptr::null()
    } else {
        vr.valid.cast_const()
    };
    for e in lo..hi {
        let eu = e as usize;
        if valid.is_null() || word_bit(valid, eu) {
            // SAFETY: `codes[eu]` is a valid dictionary index.
            let cd = unsafe { *codes.add(eu) } as usize;
            // SAFETY: `out.add` is valid and within bounds per caller contract.
            unsafe { *out.add(eu) = *dict_sv.add(cd) };
        } else {
            // SAFETY: Destination buffer is valid and writable for the byte length.
            unsafe { ptr::write_bytes(out.add(eu), 0, 1) };
        }
    }
    vr.vtype = SVEC_STRVIEW as i32;
    vr.data = out.cast();
    vr.dict = ptr::null();
    hi - lo
}

/// # Safety
/// `lay`, `mask`, `runs` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_array_layout_runs(
    lay: *const CArrayLayout,
    mask: *const u64,
    off: c_int,
    n: c_int,
    runs: *mut [u32; 2],
    max_runs: c_int,
) -> c_int {
    // SAFETY: caller passes valid layout and runs buffer.
    let lay = unsafe { &*lay };
    if max_runs <= 0 || n <= 0 || lay.n_elems == 0 {
        return 0;
    }
    let mut nruns: c_int = 0;
    let nw = (n + 63) / 64;
    for w in 0..nw {
        let mut bits = if !mask.is_null() {
            // SAFETY: `mask.add` is valid and within bounds per caller contract.
            unsafe { *mask.add(w as usize) }
        } else {
            u64::MAX
        };
        if w * 64 + 64 > n {
            bits &= (1u64 << (n - w * 64)) - 1;
        }
        while bits != 0 {
            let r = (off + w * 64 + bits.trailing_zeros() as c_int) as usize;
            bits &= bits - 1;
            // SAFETY: `lay.offsets.add` is valid and within bounds per caller contract.
            let lo = unsafe { *lay.offsets.add(r) };
            // SAFETY: `lay.offsets.add` is valid and within bounds per caller contract.
            let hi = unsafe { *lay.offsets.add(r + 1) };
            if lo == hi {
                continue;
            }
            // SAFETY: `runs.add` is valid and within bounds per caller contract.
            if nruns > 0 && unsafe { (*runs.add((nruns - 1) as usize))[1] } == lo {
                // SAFETY: `runs.add` is valid and within bounds per caller contract.
                unsafe { (*runs.add((nruns - 1) as usize))[1] = hi };
            } else if nruns < max_runs {
                // SAFETY: `runs.add` is valid and within bounds per caller contract.
                unsafe { *runs.add(nruns as usize) = [lo, hi] };
                nruns += 1;
            } else {
                // SAFETY: `runs.add` is valid and within bounds per caller contract.
                unsafe { (*runs.add((nruns - 1) as usize))[1] = hi };
            }
        }
    }
    nruns
}

// ---- Throwing entrypoints (invoked via thin C trampolines in r3_granule_pg.c) ----

/// # Safety
/// `v`, `cur`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_vec_cursor_open(
    v: *const CGranuleView,
    col: c_int,
    vtype: c_int,
    cur: *mut CGranVecCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `v` is valid and properly aligned per caller contract.
        vec_cursor_open_impl(unsafe { &*v }, col, vtype, unsafe { &mut *cur })
    })
}

/// # Safety
/// `cur`, `dst`, `exc_out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_vec_cursor_decode(
    cur: *mut CGranVecCursor,
    row_off: u32,
    nrows: u16,
    dst: *mut CSiftVec,
    exc_out: *mut *const CVariantExcStream,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `cur` is valid and properly aligned per caller contract.
        vec_cursor_decode_impl(
            unsafe { &mut *cur },
            row_off,
            nrows,
            unsafe { &mut *dst },
            exc_out,
        )
    })
}

/// # Safety
/// `v`, `dst`, `exc_out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_granule_decode_vec(
    v: *const CGranuleView,
    col: c_int,
    row_off: u16,
    nrows: u16,
    dst: *mut CSiftVec,
    exc_out: *mut *const CVariantExcStream,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        granule_decode_vec_impl(
            // SAFETY: `v` is valid and properly aligned per caller contract.
            unsafe { &*v },
            col,
            row_off,
            nrows,
            // SAFETY: `dst` is valid and properly aligned per caller contract.
            unsafe { &mut *dst },
            exc_out,
        )
    })
}

/// # Safety
/// `dict`, `cx`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_granule_dict_views(
    dict: *const CGranuleDict,
    cx: *mut c_void,
    out: *mut *mut SiftStrView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `dict` is valid and properly aligned per caller contract.
        let d = unsafe { &*dict };
        let bytes = (d.n.max(1) as usize) * 16 + SIFT_VEC_PAD;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY` with aligned allocation.
        let sv = unsafe {
            crate::c_host::sift_host_alloc(
                cx.cast(),
                ptr::null_mut(),
                bytes,
                SIFT_VEC_ALIGN,
                false,
                &mut eb,
            )
        }
        .cast::<SiftStrView>();
        if sv.is_null() {
            return Err(err_from_buf(
                crate::r3_f2_gp_ffi::status_from_eb(&eb, SiftStatus::ErrOom),
                &eb,
            ));
        }
        for i in 0..d.n as usize {
            // SAFETY: `d.off.add` is valid and within bounds per caller contract.
            let (o0, o1) = unsafe { (*d.off.add(i), *d.off.add(i + 1)) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `vstr_make`.
            unsafe { *sv.add(i) = vstr_make(d.bytes.add(o0 as usize), o1 - o0) };
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = sv };
        Ok(())
    })
}

/// # Safety
/// `v`, `out`, `doc_valid`, `ok_out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_granule_array_layout_valid(
    v: *const CGranuleView,
    col: c_int,
    out: *mut CArrayLayout,
    doc_valid: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ok = granule_array_layout_valid_impl(
            // SAFETY: `v` is valid and properly aligned per caller contract.
            unsafe { &*v },
            col,
            // SAFETY: `out` is valid and properly aligned per caller contract.
            unsafe { &mut *out },
            doc_valid,
        )?;
        // SAFETY: `ok_out` is valid and within bounds per caller contract.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// # Safety
/// `len`, `isnull`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_array_layout_from_lengths(
    len: *const i64,
    isnull: *const bool,
    n: u32,
    out: *mut CArrayLayout,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `out` is valid and properly aligned per caller contract.
        array_layout_from_lengths_impl(len, isnull, n, unsafe { &mut *out })
    })
}

/// # Safety
/// `h`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_key_present_check(
    h: *const CKeyPresentHdr,
    nrows: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `h` is valid and properly aligned per caller contract.
    crate::ffi_guard!(err, { key_present_check_impl(unsafe { &*h }, nrows) })
}

/// # Safety
/// `v`, `cur`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_vec_cursor_open_key_present(
    v: *const CGranuleView,
    col: c_int,
    cur: *mut CGranVecCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `v` is valid and properly aligned per caller contract.
        vec_cursor_open_key_present_impl(unsafe { &*v }, col, unsafe { &mut *cur })
    })
}

/// # Safety
/// `cur`, `out_mask`, `st_out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_vec_cursor_key_present(
    cur: *mut CGranVecCursor,
    row_off: u16,
    nrows: u16,
    out_mask: *mut u64,
    st_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `cur` is valid and properly aligned per caller contract.
        let st = vec_cursor_key_present_impl(unsafe { &mut *cur }, row_off, nrows, out_mask)?;
        // SAFETY: `st_out` is valid and within bounds per caller contract.
        unsafe { *st_out = st };
        Ok(())
    })
}

/// # Safety
/// `v`, `out_mask`, `st_out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_granule_decode_key_present(
    v: *const CGranuleView,
    col: c_int,
    row_off: u16,
    nrows: u16,
    out_mask: *mut u64,
    st_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: zeroed cursor initialized below.
        let mut cur: CGranVecCursor = unsafe { core::mem::zeroed() };
        // SAFETY: `v` is valid and properly aligned per caller contract.
        vec_cursor_open_key_present_impl(unsafe { &*v }, col, &mut cur)?;
        let r = vec_cursor_key_present_impl(&mut cur, row_off, nrows, out_mask);
        vec_cursor_close_impl(&mut cur);
        let st = r?;
        // SAFETY: `st_out` is valid and within bounds per caller contract.
        unsafe { *st_out = st };
        Ok(())
    })
}
