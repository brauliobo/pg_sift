//! Submodule `layout` of `granule_vec_ffi`.

use core::cell::Cell;
#[cfg(feature = "testing")]
use sift_pg_base::zero::FromZeros;

use sift_codec::CcChunk;
use sift_granule::granule_algo::{
    array_layout_from_dense_vals, array_layout_from_lengths, array_layout_from_sparse_vals,
    bitmap_popcount_rows, validate_key_present_rows,
};

use super::*;
use crate::c::CAbiHost;
use crate::f2::storage::common::err_from_buf;
use sift_abi::{SiftErrBuf, SiftStatus};
use crate::f2::storage::common::{maxalign, maxalign_u64, range_within, raw_slice, raw_slice_mut};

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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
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
        let p = c.body.cast::<u8>().add(skip as usize);
        let mut lb = [0u8; 4];
        sift_pg_base::guard::copy_opt(p, lb.as_mut_ptr(), 4);
        let len = u32::from_le_bytes(lb);
        if !range_within(8, maxalign_u64(u64::from(len)), u64::from(avail)) {
            return Err(corrupt_err(format!(
                "sift: a codec blob of {len} bytes does not fit its chunk of {avail}"
            )));
        }
        let blob = p.add(8);
        if ((blob as usize) & 7) != 0 {
            return Err(corrupt_err(
                "invalid column chunk: bad header or misaligned blob",
            ));
        }
        let raw = sift_pg_base::guard::opt_slice(blob, len as usize);
        let chunk = CcChunk::open_rows(raw, false, c.nnonnull as u32, &CAbiHost)?;
        chunk.decode(out)
    }
}

fn unwrap_layout_res(res: Result<u32, (usize, i64, u32)>, buf: *mut u32) -> Result<u32, SiftError> {
    match res {
        Ok(total) => Ok(total),
        Err((row, l, prev)) => {
            // SAFETY: `buf` was allocated by `scope_alloc_t`.
            unsafe { scope_free(buf) };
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let hdr = &*v.hdr;
        let n = i32::from(hdr.nrows);
        let nu = n as usize;
        let nwords = nu.div_ceil(64);
        let nb = nwords + 1;
        if col < 0 || col + 1 >= i32::from(hdr.nchunks) {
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
            let flags = (*c.ref_).flags;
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
            let offsets = buf.add(len_cnt);
            let blocks = offsets.add(off_cnt);

            let mut acc = 0u32;
            if (flags & SIFT_CHUNK_ALL_NULL) != 0 {
                sift_pg_base::guard::opt_slice_mut(buf, total_u32)
                    .fill(sift_pg_base::zero::FromZeros::new_zeroed());
            } else {
                let res = {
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
            sift_pg_base::guard::copy_opt(c.body.cast::<u8>().add(4), hdr_nelems.as_mut_ptr(), 4);
            let stored_nelems = u32::from_ne_bytes(hdr_nelems);
            let (stored_blocks, got_blocks) = (
                sift_pg_base::guard::opt_slice(c.body.cast::<u8>().add(8), nb * 4),
                sift_pg_base::guard::opt_slice(blocks.cast::<u8>(), nb * 4),
            );
            if stored_nelems != acc || stored_blocks != got_blocks {
                scope_free(buf);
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        *(cur as *mut CGranVecCursor) = sift_pg_base::zero::FromZeros::new_zeroed();
        cur.cx = sift_r3_mcxt_current().cast();
        let gv = crate::f2::storage::abi::GranuleViewRef::from_ref(v);
        let Some(rf) = (col >= 0)
            .then(|| gv.chunk_ref((col + 1) as usize))
            .flatten()
        else {
            return Err(corrupt_err(format!(
                "sift: column {col} is not in the granule"
            )));
        };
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
}

pub(super) fn vec_cursor_key_present_impl(
    cur: &mut CGranVecCursor,
    row_off: u16,
    nrows: u16,
    out_mask: *mut u64,
) -> Result<c_int, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if cur.keyp_const != 0 {
            return Ok(if cur.keyp_const == 1 {
                SIFT_MASK_ALL_ZERO
            } else {
                SIFT_MASK_ALL_ONE as i32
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
        let enc = (*c.ref_).enc;
        if (enc & SIFT_ENC_KEY_EQ_VALID) != 0 {
            validity_slice(c, i32::from(row_off), i32::from(nrows), out_mask);
        } else {
            let kp = &*chunk_keyp(c);
            let payload = (kp as *const CKeyPresentHdr).add(1);
            if kp.mode == SIFT_KP_BITMAP {
                bits_slice(
                    payload.cast::<u8>(),
                    ((c.nrows + 7) >> 3) as u32,
                    i32::from(row_off),
                    i32::from(nrows),
                    out_mask,
                );
            } else {
                let rows = payload.cast::<u16>();
                let mut lo = if cur.keyp_idx > 0 && *rows.add(cur.keyp_idx as usize - 1) >= row_off
                {
                    0
                } else {
                    cur.keyp_idx
                };
                let hi = kp.count as u32;
                sift_pg_base::guard::opt_slice_mut(out_mask, SIFT_VEC_WORDS)
                    .fill(sift_pg_base::zero::FromZeros::new_zeroed());
                if kp.mode != SIFT_KP_ARRAY16 {
                    sift_pg_base::guard::opt_slice_mut(
                        out_mask.cast::<u8>(),
                        ((nrows >> 6) as usize) * 8,
                    )
                    .fill(0xFF);
                    if (nrows & 63) != 0 {
                        *out_mask.add((nrows >> 6) as usize) = (1u64 << (nrows & 63)) - 1;
                    }
                }
                lo += sift_pg_base::guard::opt_slice(
                    rows.add(lo as usize),
                    hi.saturating_sub(lo) as usize,
                )
                .partition_point(|&r| r < row_off) as u32;
                let end = row_off as u32 + nrows as u32;
                let row_sl = sift_pg_base::guard::opt_slice(rows, kp.count as usize);
                for &r in row_sl[lo as usize..]
                    .iter()
                    .take_while(|&&r| u32::from(r) < end)
                {
                    let d = (r - row_off) as usize;
                    *out_mask.add(d >> 6) ^= 1u64 << (d & 63);
                    lo += 1;
                }
                cur.keyp_idx = lo;
            }
        }
        let mut hits = 0u32;
        for w in 0..SIFT_VEC_WORDS {
            hits += (*out_mask.add(w)).count_ones();
        }
        Ok(if hits == 0 {
            SIFT_MASK_ALL_ZERO
        } else if hits == nrows as u32 {
            SIFT_MASK_ALL_ONE as i32
        } else {
            SIFT_MASK_BITS as i32
        })
    }
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// `cur` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_vec_cursor_close(cur: *mut CGranVecCursor) {
    if !cur.is_null() {
        // SAFETY: caller passes a valid `SiftGranVecCursor`.
        vec_cursor_close_impl(unsafe { &mut *cur });
    }
}

/// # Safety
/// `v`, `dict_sv`, `out` must be valid per the C-ABI contract.
pub unsafe fn sift_granule_dict_materialize_range(
    v: *mut CSiftVec,
    mut lo: u32,
    mut hi: u32,
    n: u32,
    dict_sv: *const SiftStrView,
    out: *mut SiftStrView,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let vr = &mut *v;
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
                let cd = (*codes.add(eu)) as usize;
                *out.add(eu) = *dict_sv.add(cd);
            } else {
                *(out.add(eu)) = Default::default();
            }
        }
        vr.vtype = SVEC_STRVIEW as i32;
        vr.data = out.cast();
        vr.dict = ptr::null();
        hi - lo
    }
}

/// # Safety
/// `lay`, `mask`, `runs` must be valid per the C-ABI contract.
pub unsafe fn sift_array_layout_runs(
    lay: *const CArrayLayout,
    mask: *const u64,
    off: c_int,
    n: c_int,
    runs: *mut [u32; 2],
    max_runs: c_int,
) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let lay = &*lay;
        if max_runs <= 0 || n <= 0 || lay.n_elems == 0 {
            return 0;
        }
        let mut nruns: c_int = 0;
        let nw = (n + 63) / 64;
        for w in 0..nw {
            let mut bits = if !mask.is_null() {
                *mask.add(w as usize)
            } else {
                u64::MAX
            };
            if w * 64 + 64 > n {
                bits &= (1u64 << (n - w * 64)) - 1;
            }
            while bits != 0 {
                let r = (off + w * 64 + bits.trailing_zeros() as i32) as usize;
                bits &= bits - 1;
                let (lo, hi) = (*lay.offsets.add(r), *lay.offsets.add(r + 1));
                if lo == hi {
                    continue;
                }
                if nruns > 0 && (*runs.add((nruns - 1) as usize))[1] == lo {
                    (*runs.add((nruns - 1) as usize))[1] = hi;
                } else if nruns < max_runs {
                    *runs.add(nruns as usize) = [lo, hi];
                    nruns += 1;
                } else {
                    (*runs.add((nruns - 1) as usize))[1] = hi;
                }
            }
        }
        nruns
    }
}

/// # Safety
/// `v`, `cur`, `err` must be valid per the C-ABI contract.
pub unsafe fn sift_r3_vec_cursor_open(
    v: *const CGranuleView,
    col: c_int,
    vtype: c_int,
    cur: *mut CGranVecCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || vec_cursor_open_impl(&*v, col, vtype, &mut *cur);
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// # Safety
/// `cur`, `dst`, `exc_out`, `err` must be valid per the C-ABI contract.
pub unsafe fn sift_r3_vec_cursor_decode(
    cur: *mut CGranVecCursor,
    row_off: u32,
    nrows: u16,
    dst: *mut CSiftVec,
    exc_out: *mut *const CVariantExcStream,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || vec_cursor_decode_impl(&mut *cur, row_off, nrows, &mut *dst, exc_out);
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// # Safety
/// `v`, `dst`, `exc_out` must be valid per the C-ABI contract.
pub unsafe fn sift_r3_granule_decode_vec(
    v: *const CGranuleView,
    col: c_int,
    row_off: u16,
    nrows: u16,
    dst: *mut CSiftVec,
    exc_out: *mut *const CVariantExcStream,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe { granule_decode_vec_impl(&*v, col, row_off, nrows, &mut *dst, exc_out) }
}

/// # Safety
/// `dict`, `cx`, `out`, `err` must be valid per the C-ABI contract.
pub unsafe fn sift_r3_granule_dict_views(
    dict: *const CGranuleDict,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut *mut SiftStrView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let d = &*dict;
            let bytes = (d.n.max(1) as usize) * 16 + SIFT_VEC_PAD;
            let mut eb = SiftErrBuf::default();
            let sv = crate::c::sift_host_alloc(
                cx.cast(),
                ptr::null_mut(),
                bytes,
                SIFT_VEC_ALIGN,
                false,
                &mut eb,
            )
            .cast::<SiftStrView>();
            if sv.is_null() {
                return Err(err_from_buf(
                    crate::f2::storage::common::status_from_eb(&eb, SiftStatus::ErrOom),
                    &eb,
                ));
            }
            for i in 0..d.n as usize {
                let (o0, o1) = (*d.off.add(i), *d.off.add(i + 1));
                *sv.add(i) = vstr_make(d.bytes.add(o0 as usize), o1 - o0);
            }
            *out = sv;
            Ok(())
        })
    }
}

/// # Safety
/// `v`, `out`, `doc_valid`, `ok_out` must be valid per the C-ABI contract.
pub unsafe fn sift_r3_granule_array_layout_valid(
    v: *const CGranuleView,
    col: c_int,
    out: *mut CArrayLayout,
    doc_valid: *mut u64,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ok = granule_array_layout_valid_impl(&*v, col, &mut *out, doc_valid)?;
        *ok_out = ok;
        Ok(())
    }
}

/// # Safety
/// `len`, `isnull`, `out`, `err` must be valid per the C-ABI contract.
pub unsafe fn sift_r3_array_layout_from_lengths(
    len: *const i64,
    isnull: *const bool,
    n: u32,
    out: *mut CArrayLayout,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || array_layout_from_lengths_impl(len, isnull, n, &mut *out);
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// # Safety
/// `v`, `cur`, `err` must be valid per the C-ABI contract.
pub unsafe fn sift_r3_vec_cursor_open_key_present(
    v: *const CGranuleView,
    col: c_int,
    cur: *mut CGranVecCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || vec_cursor_open_key_present_impl(&*v, col, &mut *cur);
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// # Safety
/// `cur`, `out_mask`, `st_out`, `err` must be valid per the C-ABI contract.
pub unsafe fn sift_r3_vec_cursor_key_present(
    cur: *mut CGranVecCursor,
    row_off: u16,
    nrows: u16,
    out_mask: *mut u64,
    st_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            // SAFETY: `cur` is valid and properly aligned per caller contract.
            let st = vec_cursor_key_present_impl(&mut *cur, row_off, nrows, out_mask)?;
            // SAFETY: `st_out` is valid and within bounds per caller contract.
            *st_out = st;
            Ok(())
        })
    }
}

/// # Safety
/// `v`, `out_mask`, `st_out` must be valid per the C-ABI contract.
#[cfg(feature = "testing")]
pub unsafe fn sift_r3_granule_decode_key_present(
    v: &CGranuleView,
    col: c_int,
    row_off: u16,
    nrows: u16,
    out_mask: *mut u64,
    st_out: &mut c_int,
) -> Result<(), SiftError> {
    // SAFETY: zeroed cursor initialized below.
    let mut cur: CGranVecCursor = FromZeros::new_zeroed();
    vec_cursor_open_key_present_impl(&*v, col, &mut cur)?;
    let r = vec_cursor_key_present_impl(&mut cur, row_off, nrows, out_mask);
    vec_cursor_close_impl(&mut cur);
    let st = r?;
    *st_out = st;
    Ok(())
}
