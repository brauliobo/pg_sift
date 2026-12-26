//! Live C-ABI cutover replacing `src/col/granule/cfilt/str_simd.c`.

use core::ffi::{c_char, c_int};
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_granule::granule_algo::{bitmap_rank_set, fsst_live_decode_cap, invert_bits};
use sift_host::SiftError;

use crate::f2::storage::abi::granule::{
    CChunk, CFsstChunk, CGranuleView, CStrCell, GRANULE_FRAME_ROWS, SIFT_FSST_SLACK,
    sift_fsst_decode_strs,
};
use crate::f2::storage::abi::granule_gp::{
    CCfiltPred, CStrMemo, CStrMemoEnt, SIFT_CENC_STR_BLOCK, SIFT_CENC_STR_FSST,
    SIFT_CENC_STR_INLINE, SIFT_CENC_STR_VIEW, SIFT_COLOP_CONTAINS, SIFT_COLOP_ICONTAINS,
    SIFT_COLOP_NE, SIFT_COLOP_NOTCONTAINS, SIFT_GRANULE_ROWS, SIFT_STR_MEMO_MAX, chunk_zeroed,
    fsst_chunk_zeroed, like_needle_zeroed, sift_cfstr_memo_active, sift_r3_arena_scoped,
    sift_r3_f2_icontains_utf8_try, sift_r3_memo_owns,
};
use crate::f2::storage::common::{
    MAX_ALLOC_SIZE, corrupt_err, err_from_buf, raw_slice, raw_slice_mut, scope_alloc,
    scope_alloc_t, scope_free,
};
use crate::f2::storage::granule::dec::{
    chunk_block_strs_own_impl, chunk_close_impl, chunk_framed, chunk_open_impl,
    chunk_open_str_inline_impl, chunk_open_str_view_impl, chunk_rank_advance_impl, chunk_row_valid,
};
use crate::f2::storage::granule::frame::sift_rs_frame_strs;
use crate::f2::storage::granule::fsst::{
    sift_fsst_chunk_close, sift_rs_fsst_chunk_offsets, sift_rs_fsst_chunk_offsets_for,
    sift_rs_fsst_chunk_open,
};
use crate::shred::{
    SiftLikeNeedle, SiftLikeVerdict, sift_like_dict, sift_like_find, sift_like_needle_borrow,
    sift_like_test,
};
use sift_pg_core::sys::simd::agg_kern::SiftStrView;

#[inline]
pub(crate) fn cfs_invert_impl(bits: *mut u64, n: u32) {
    let nw = (n as usize).div_ceil(64);
    // SAFETY: `bits` holds at least `nw` writable `u64` words.
    invert_bits(unsafe { raw_slice_mut(bits, nw) }, n);
}

#[inline]
fn chunk_is_slab(enc: u16) -> bool {
    matches!(
        enc,
        SIFT_CENC_STR_FSST | SIFT_CENC_STR_BLOCK | SIFT_CENC_STR_INLINE | SIFT_CENC_STR_VIEW
    )
}

unsafe fn memo_keep(
    m: *mut CStrMemo,
    c: &CChunk,
    offs: *mut u32,
    bytes: *mut c_char,
    live: *const u64,
) {
    if !m.is_null() {
        // SAFETY: `m` is valid.
        let mr = unsafe { &mut *m };
        if (mr.n as usize) < SIFT_STR_MEMO_MAX
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            && unsafe { sift_r3_memo_owns(m, offs.cast()) }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            && unsafe { sift_r3_memo_owns(m, bytes.cast()) }
        {
            // SAFETY: `c.view` is valid.
            let rec = unsafe { (*c.view).rec };
            mr.e[mr.n as usize] = CStrMemoEnt {
                rec,
                col: c.idx - 1,
                _pad0: 0,
                offs: offs.cast_const(),
                bytes: bytes.cast_const(),
                live,
            };
            mr.n += 1;
            return;
        }
    }
    // SAFETY: `offs`, `bytes`, and optional `live` were allocated by `scope_alloc`.
    unsafe {
        scope_free(offs.cast());
        scope_free(bytes.cast());
        if !live.is_null() {
            scope_free(live.cast_mut().cast());
        }
    }
}

#[inline]
fn memo_has(e: &CStrMemoEnt, rank: c_int, nnonnull: usize) -> bool {
    if e.live.is_null() {
        return true;
    }
    let words = nnonnull.div_ceil(64);
    // SAFETY: `e.live` covers `nnonnull` ranks.
    bitmap_rank_set(Some(unsafe { raw_slice(e.live, words) }), rank as usize)
}

fn memo_fill(
    e: &CStrMemoEnt,
    c: &CChunk,
    rows: *const u16,
    nrows: u16,
    out: *mut CStrCell,
) -> bool {
    let nr = nrows as usize;
    let nn = c.nnonnull as usize;
    // SAFETY: `rows` (when non-null) and `out` hold `nr` entries; `e.offs` holds `nn + 1` entries.
    let (rows_opt, out_s, offs_s) = unsafe {
        (
            if rows.is_null() {
                None
            } else {
                Some(raw_slice(rows, nr))
            },
            raw_slice_mut(out, nr),
            raw_slice(e.offs, nn + 1),
        )
    };
    let mut word = 0;
    let mut rank = 0;
    for (j, dst) in out_s.iter_mut().enumerate() {
        let row = match rows_opt {
            Some(rs) => rs[j] as c_int,
            None => j as c_int,
        };
        if !chunk_row_valid(c, row as usize) {
            *dst = CStrCell {
                p: ptr::null(),
                len: 0,
                isnull: true,
            };
        } else {
            let k = chunk_rank_advance_impl(c, &mut word, &mut rank, row);
            if !memo_has(e, k, nn) {
                return false;
            }
            let ku = k as usize;
            let o0 = offs_s[ku];
            let o1 = offs_s[ku + 1];
            *dst = CStrCell {
                // SAFETY: `o0 <= o1` within `e.bytes`.
                p: unsafe { e.bytes.add(o0 as usize) },
                len: o1 - o0,
                isnull: false,
            };
        }
    }
    true
}

fn memo_strs_in_impl(
    m: &CStrMemo,
    v: &CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut CStrCell,
) -> Result<bool, SiftError> {
    let mut c = chunk_zeroed();
    let mut opened = false;
    let mut found = false;
    let mut i = m.n;
    while i > 0 && !found {
        i -= 1;
        let e = &m.e[i as usize];
        if e.rec != v.rec || e.col != col {
            continue;
        }
        if !opened {
            chunk_open_impl(v, col + 1, &mut c)?;
            opened = true;
        }
        found = memo_fill(e, &c, rows, nrows, out);
    }
    if opened {
        chunk_close_impl(&mut c);
    }
    Ok(found)
}

struct StrOp {
    op: c_int,
    collid: u32,
    utf8_ic: bool,
    worker: bool,
    unsure: bool,
    lit: *const c_char,
    litlen: u32,
    nd: SiftLikeNeedle,
}

struct StrSrc {
    offs: *const u32,
    bytes: *const u8,
    views: *const c_char,
    heap: *const c_char,
}

fn row_hit(o: &mut StrOp, s: *const c_char, len: u32) -> Result<bool, SiftError> {
    if o.op == (SIFT_COLOP_NE as i32) {
        if len != o.litlen {
            return Ok(true);
        }
        if len == 0 {
            return Ok(false);
        }
        // SAFETY: `s` and `o.lit` have `len` readable bytes.
        let a = unsafe { slice::from_raw_parts(s.cast::<u8>(), len as usize) };
        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
        let b = unsafe { slice::from_raw_parts(o.lit.cast::<u8>(), len as usize) };
        return Ok(a != b);
    }
    if o.utf8_ic {
        // SAFETY: `sift_like_test` is a pure Rust FFI function.
        let lv = unsafe { sift_like_test(&o.nd, s.cast::<u8>(), len) };
        if lv != SiftLikeVerdict::Maybe {
            return Ok(lv == SiftLikeVerdict::Yes);
        }
        if o.worker {
            o.unsure = true;
            return Ok(false);
        }
        let mut hit = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_r3_f2_icontains_utf8_try` wraps PG collation lookup in `SIFT_HOST_TRY`.
        let st =
            unsafe { sift_r3_f2_icontains_utf8_try(o.collid, &o.nd, s, len, &mut hit, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        return Ok(hit);
    }
    // SAFETY: `sift_like_find` is a pure Rust FFI function.
    let found = unsafe { sift_like_find(&o.nd, s.cast::<u8>(), len as usize) } >= 0;
    Ok(found == (o.op != (SIFT_COLOP_NOTCONTAINS as i32)))
}

fn src_hit(o: &mut StrOp, src: &StrSrc, k: u32) -> Result<bool, SiftError> {
    if !src.offs.is_null() {
        // SAFETY: `k < nn`.
        let (o0, o1) = unsafe { (*src.offs.add(k as usize), *src.offs.add(k as usize + 1)) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { src.bytes.add(o0 as usize).cast::<c_char>() };
        return row_hit(o, p, o1 - o0);
    }
    // SAFETY: `src.views` has `nn` `SiftStrView` entries.
    let at = unsafe {
        src.views
            .add((k as usize) * core::mem::size_of::<SiftStrView>())
    };
    let mut raw = [0u8; 16];
    // SAFETY: `SiftStrView` is 16 bytes.
    unsafe { ptr::copy_nonoverlapping(at.cast::<u8>(), raw.as_mut_ptr(), 16) };
    let vlen = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let voff = u64::from_ne_bytes([
        raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
    ]);
    let p = if vlen <= 12 {
        // SAFETY: prefix starts at offset 4.
        unsafe { at.add(4) }
    } else {
        // SAFETY: validated by `chunk_open_str_view_impl`.
        unsafe { src.heap.add(voff as usize) }
    };
    row_hit(o, p, vlen)
}

fn src_bits(
    o: &mut StrOp,
    src: &StrSrc,
    nn: u32,
    dense_live: *const u64,
    dense: *mut u64,
) -> Result<(), SiftError> {
    let nw = (nn as usize).div_ceil(64);
    // SAFETY: `dense` has at least `nw` words.
    unsafe { ptr::write_bytes(dense, 0, nw) };
    if !dense_live.is_null() {
        for w in 0..nw {
            // SAFETY: `dense_live` has `nw` words.
            let mut bits = unsafe { *dense_live.add(w) };
            while bits != 0 {
                let tz = bits.trailing_zeros();
                let k = ((w as u32) << 6) + tz;
                if src_hit(o, src, k)? {
                    // SAFETY: `w < nw`.
                    unsafe { *dense.add(w) |= 1u64 << (k & 63) };
                }
                bits &= bits - 1;
            }
        }
    } else if !src.offs.is_null() && o.op != (SIFT_COLOP_NE as i32) {
        let mut maybe = [0u64; SIFT_GRANULE_ROWS.div_ceil(64) + 8];
        let mb = if o.utf8_ic {
            maybe.as_mut_ptr()
        } else {
            ptr::null_mut()
        };
        // SAFETY: `sift_like_dict` is a pure Rust FFI function.
        unsafe { sift_like_dict(&o.nd, nn, src.offs, src.bytes, dense, mb) };
        if !mb.is_null() {
            for (w, &mw) in maybe.iter().enumerate().take(nw) {
                let mut bits = mw;
                while bits != 0 {
                    let tz = bits.trailing_zeros();
                    let k = ((w as u32) << 6) + tz;
                    if o.worker {
                        o.unsure = true;
                        return Ok(());
                    }
                    // SAFETY: `k < nn`.
                    let (o0, o1) =
                        unsafe { (*src.offs.add(k as usize), *src.offs.add(k as usize + 1)) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let s = unsafe { src.bytes.add(o0 as usize).cast::<c_char>() };
                    let mut hit = false;
                    crate::guard::host_try(|eb| {
                        // SAFETY: `sift_r3_f2_icontains_utf8_try` wraps PG collation lookup in `SIFT_HOST_TRY`.
                        unsafe {
                            sift_r3_f2_icontains_utf8_try(o.collid, &o.nd, s, o1 - o0, &mut hit, eb)
                        }
                    })?;
                    if hit {
                        // SAFETY: `w < nw`.
                        unsafe { *dense.add(w) |= 1u64 << (k & 63) };
                    }
                    bits &= bits - 1;
                }
            }
        }
        if o.op == (SIFT_COLOP_NOTCONTAINS as i32) {
            cfs_invert_impl(dense, nn);
        }
    } else {
        for k in 0..nn {
            if src_hit(o, src, k)? {
                // SAFETY: `(k >> 6) < nw`.
                unsafe { *dense.add((k >> 6) as usize) |= 1u64 << (k & 63) };
            }
        }
    }
    Ok(())
}

fn fsst_live(
    m: *mut CStrMemo,
    o: &mut StrOp,
    c: &CChunk,
    f: &CFsstChunk,
    live: *const u64,
    dense: *mut u64,
) -> Result<(), SiftError> {
    let nn = c.nnonnull as u32;
    let words = (nn as usize).div_ceil(64);
    let outoff = scope_alloc_t::<u32>(nn as usize + 1, false)?;
    let kept = match scope_alloc_t::<u64>(words.max(1), false) {
        Ok(p) => p,
        Err(e) => {
            // SAFETY: `outoff` was allocated by `scope_alloc_t`.
            unsafe { scope_free(outoff.cast()) };
            return Err(e);
        }
    };
    // SAFETY: `live` and `kept` hold `words` `u64`s; `f.clen` holds `nn` entries.
    let cap = unsafe {
        let live_s = raw_slice(live, words);
        if words > 0 {
            ptr::copy_nonoverlapping(live, kept, words);
        }
        let clen_s = raw_slice(f.clen, nn as usize);
        fsst_live_decode_cap(live_s, clen_s, f.raw_bytes as u64, SIFT_FSST_SLACK)
    };
    if cap > MAX_ALLOC_SIZE as u64 {
        // SAFETY: `outoff` and `kept` were allocated by `scope_alloc_t`.
        unsafe {
            scope_free(outoff.cast());
            scope_free(kept.cast());
        }
        return Err(corrupt_err(format!(
            "sift: the live strings of a chunk decode past {MAX_ALLOC_SIZE} bytes"
        )));
    }
    let out = match scope_alloc(cap as usize, false) {
        Ok(p) => p.cast::<u8>(),
        Err(e) => {
            // SAFETY: `outoff` and `kept` were allocated by `scope_alloc_t`.
            unsafe {
                scope_free(outoff.cast());
                scope_free(kept.cast());
            }
            return Err(e);
        }
    };
    // SAFETY: `dense` has `words` u64s.
    unsafe { ptr::write_bytes(dense, 0, words) };
    let mut at: u64 = 0;
    let mut next: u32 = 0;
    let res: Result<(), SiftError> = (|| {
        for w in 0..words {
            // SAFETY: `live` has `words` words.
            let mut bits = unsafe { *live.add(w) };
            while bits != 0 {
                let k = ((w as u32) << 6) + bits.trailing_zeros();
                while next <= k {
                    // SAFETY: `next <= nn`.
                    unsafe { *outoff.add(next as usize) = at as u32 };
                    next += 1;
                }
                let mut decoded = [0u32; 2];
                // SAFETY: `f.t`, `f.coded`, `f.off + k`, and `out + at` are valid.
                let ok = unsafe {
                    sift_fsst_decode_strs(
                        f.t,
                        f.coded,
                        f.off.add(k as usize),
                        1,
                        out.add(at as usize),
                        cap - at,
                        decoded.as_mut_ptr(),
                    )
                };
                if !ok {
                    return Err(corrupt_err("sift: a coded string does not decode"));
                }
                // SAFETY: `out + at` has `decoded[1]` decoded bytes.
                if row_hit(
                    o,
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { out.add(at as usize).cast::<c_char>() },
                    decoded[1],
                )? {
                    // SAFETY: `w < words`.
                    unsafe { *dense.add(w) |= 1u64 << (k & 63) };
                }
                at += decoded[1] as u64;
                bits &= bits - 1;
            }
        }
        while next <= nn {
            // SAFETY: `next <= nn`.
            unsafe { *outoff.add(next as usize) = at as u32 };
            next += 1;
        }
        Ok(())
    })();
    if let Err(e) = res {
        // SAFETY: allocated above.
        unsafe {
            scope_free(outoff.cast());
            scope_free(kept.cast());
            scope_free(out.cast());
        }
        return Err(e);
    }
    // SAFETY: transfers ownership to `m` or frees.
    unsafe { memo_keep(m, c, outoff, out.cast::<c_char>(), kept.cast_const()) };
    Ok(())
}

fn fsst_bits(
    m: *mut CStrMemo,
    o: &mut StrOp,
    c: &CChunk,
    dense_live: *const u64,
    dense: *mut u64,
) -> Result<(), SiftError> {
    let nn = c.nnonnull as u32;
    let mut f = fsst_chunk_zeroed();
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_fsst_chunk_open` is a pure Rust FFI function.
    let st = unsafe { sift_rs_fsst_chunk_open(c, &mut f, &mut ok, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !ok {
        return Err(corrupt_err(
            "sift: the symbol table of a string chunk is damaged",
        ));
    }
    let res: Result<(), SiftError> = (|| {
        if !dense_live.is_null() {
            // SAFETY: `f` is open and `dense_live` covers `nn` bits.
            let st2 = unsafe { sift_rs_fsst_chunk_offsets_for(&mut f, nn, dense_live, &mut eb) };
            if st2 != SiftStatus::Ok {
                return Err(err_from_buf(st2, &eb));
            }
            fsst_live(m, o, c, &f, dense_live, dense)
        } else {
            // SAFETY: `f` is open.
            let st2 = unsafe { sift_rs_fsst_chunk_offsets(&mut f, nn, &mut eb) };
            if st2 != SiftStatus::Ok {
                return Err(err_from_buf(st2, &eb));
            }
            let cap = (f.raw_bytes as u64).min(8 * (f.coded_bytes as u64)) + SIFT_FSST_SLACK;
            if cap > MAX_ALLOC_SIZE as u64 {
                return Err(corrupt_err(format!(
                    "sift: the strings of a chunk decode past {MAX_ALLOC_SIZE} bytes"
                )));
            }
            let outoff = scope_alloc_t::<u32>(nn as usize + 1, false)?;
            let out = match scope_alloc(cap as usize, false) {
                Ok(p) => p.cast::<u8>(),
                Err(e) => {
                    // SAFETY: `outoff` was allocated by `scope_alloc_t`.
                    unsafe { scope_free(outoff.cast()) };
                    return Err(e);
                }
            };
            // SAFETY: `f` is open and buffers match `cap` and `nn + 1`.
            let dec_ok =
                unsafe { sift_fsst_decode_strs(f.t, f.coded, f.off, nn, out, cap, outoff) };
            if !dec_ok {
                // SAFETY: buffers allocated above.
                unsafe {
                    scope_free(outoff.cast());
                    scope_free(out.cast());
                }
                return Err(corrupt_err("sift: a coded string does not decode"));
            }
            let src = StrSrc {
                offs: outoff.cast_const(),
                bytes: out.cast_const(),
                views: ptr::null(),
                heap: ptr::null(),
            };
            let sb_res = src_bits(o, &src, nn, ptr::null(), dense);
            if let Err(e) = sb_res {
                // SAFETY: buffers allocated above.
                unsafe {
                    scope_free(outoff.cast());
                    scope_free(out.cast());
                }
                return Err(e);
            }
            // SAFETY: transfers ownership to `m` or frees.
            unsafe { memo_keep(m, c, outoff, out.cast::<c_char>(), ptr::null()) };
            Ok(())
        }
    })();
    // SAFETY: `f` was opened by `sift_rs_fsst_chunk_open`.
    unsafe { sift_fsst_chunk_close(&mut f) };
    res
}

fn framed_live(
    o: &mut StrOp,
    c: &CChunk,
    live: *const u64,
    dense: *mut u64,
) -> Result<(), SiftError> {
    let nn = c.nnonnull as u32;
    let mut k = 0u32;
    while k < nn {
        let word = (k >> 6) as usize;
        let next = ((k + GRANULE_FRAME_ROWS).min(nn) as usize).div_ceil(64);
        let mut any = 0u64;
        for w in word..next {
            // SAFETY: `dense` and `live` have `ceil(nn / 64)` words.
            unsafe {
                *dense.add(w) = 0;
                any |= *live.add(w);
            }
        }
        if any != 0 {
            let mut offs: *mut u32 = ptr::null_mut();
            let mut bytes: *mut c_char = ptr::null_mut();
            let mut cnt: c_int = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: `sift_rs_frame_strs` is a pure Rust FFI function.
                unsafe {
                    sift_rs_frame_strs(
                        c,
                        k / GRANULE_FRAME_ROWS,
                        &mut offs,
                        &mut bytes,
                        &mut cnt,
                        eb,
                    )
                }
            })?;
            let src = StrSrc {
                offs: offs.cast_const(),
                bytes: bytes.cast::<u8>().cast_const(),
                views: ptr::null(),
                heap: ptr::null(),
            };
            // SAFETY: `live + word` and `dense + word` cover frame `k / GRANULE_FRAME_ROWS`.
            let r = src_bits(o, &src, cnt as u32, unsafe { live.add(word) }, unsafe {
                dense.add(word)
            });
            // SAFETY: `offs` and `bytes` were allocated by `sift_rs_frame_strs`.
            unsafe {
                scope_free(offs.cast());
                scope_free(bytes.cast());
            }
            r?;
        }
        k += GRANULE_FRAME_ROWS;
    }
    Ok(())
}

pub(crate) fn cfstr_bits_live_in_impl(
    m: *mut CStrMemo,
    cp: &CCfiltPred,
    c: &CChunk,
    dense_live: *const u64,
    live_nn: u32,
    dense: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: `cp.pred` and `cp.pred.vals` are valid.
    let pr = unsafe { &*cp.pred };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let v = unsafe { &*pr.vals };
    let nn = c.nnonnull as u32;
    if !chunk_is_slab(c.enc) || nn == 0 {
        return Ok(false);
    }
    if !matches!(
        pr.op as u32,
        SIFT_COLOP_NE | SIFT_COLOP_CONTAINS | SIFT_COLOP_NOTCONTAINS | SIFT_COLOP_ICONTAINS
    ) {
        return Ok(false);
    }
    let lit = v.v_bits as usize as *const c_char;
    let litlen = v.len;
    let mut o = StrOp {
        op: pr.op,
        collid: pr.collid,
        utf8_ic: cp.utf8_ic,
        // SAFETY: `sift_r3_arena_scoped` reads a thread-local pointer.
        worker: unsafe { sift_r3_arena_scoped() },
        unsure: false,
        lit,
        litlen,
        nd: like_needle_zeroed(),
    };
    if pr.op != (SIFT_COLOP_NE as i32) {
        // SAFETY: `sift_like_needle_borrow` is a pure Rust FFI function.
        unsafe {
            sift_like_needle_borrow(
                &mut o.nd,
                lit.cast::<u8>(),
                litlen,
                pr.op == (SIFT_COLOP_ICONTAINS as i32),
            );
        }
    }
    let live = if !dense_live.is_null() && (live_nn as u64) * 8 < nn as u64 {
        dense_live
    } else {
        ptr::null()
    };
    match c.enc {
        SIFT_CENC_STR_INLINE => {
            let (offs, bytes) = chunk_open_str_inline_impl(c)?;
            let src = StrSrc {
                offs,
                bytes: bytes.cast::<u8>(),
                views: ptr::null(),
                heap: ptr::null(),
            };
            src_bits(&mut o, &src, nn, live, dense)?;
        }
        SIFT_CENC_STR_VIEW => {
            let (views, heap) = chunk_open_str_view_impl(c)?;
            let src = StrSrc {
                offs: ptr::null(),
                bytes: ptr::null(),
                views,
                heap,
            };
            src_bits(&mut o, &src, nn, live, dense)?;
        }
        SIFT_CENC_STR_BLOCK => {
            if !live.is_null() && chunk_framed(c) {
                framed_live(&mut o, c, live, dense)?;
            } else {
                let mut offs: *mut u32 = ptr::null_mut();
                let mut bytes: *mut c_char = ptr::null_mut();
                chunk_block_strs_own_impl(c, &mut offs, &mut bytes)?;
                let src = StrSrc {
                    offs: offs.cast_const(),
                    bytes: bytes.cast::<u8>().cast_const(),
                    views: ptr::null(),
                    heap: ptr::null(),
                };
                let r = src_bits(&mut o, &src, nn, live, dense);
                if let Err(e) = r {
                    // SAFETY: `offs` and `bytes` were allocated by `chunk_block_strs_own_impl`.
                    unsafe {
                        scope_free(offs.cast());
                        scope_free(bytes.cast());
                    }
                    return Err(e);
                }
                // SAFETY: transfers ownership to `m` or frees.
                unsafe { memo_keep(m, c, offs, bytes, ptr::null()) };
            }
        }
        _ => {
            fsst_bits(m, &mut o, c, live, dense)?;
        }
    }
    Ok(!o.unsure)
}

// ---- Throwing entrypoints (invoked via thin C trampolines in r3_granule_pg.c) ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_cfstr_memo_strs_in(
    m: *const CStrMemo,
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut CStrCell,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let found = memo_strs_in_impl(unsafe { &*m }, unsafe { &*v }, col, rows, nrows, out)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *found_out = found };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_cfstr_bits_live_in(
    m: *mut CStrMemo,
    cp: *const CCfiltPred,
    c: *const CChunk,
    dense_live: *const u64,
    live_nn: u32,
    dense: *mut u64,
    handled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let handled = cfstr_bits_live_in_impl(
            m,
            unsafe { &*cp },
            unsafe { &*c },
            dense_live,
            live_nn,
            dense,
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *handled_out = handled };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_cfstr_bits_live(
    cp: *const CCfiltPred,
    c: *const CChunk,
    dense_live: *const u64,
    live_nn: u32,
    dense: *mut u64,
    handled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sift_cfstr_memo_active` returns the current backend memo or null.
    let m = unsafe { sift_cfstr_memo_active() };
    // SAFETY: delegates to `sift_r3_cfstr_bits_live_in`.
    unsafe { sift_r3_cfstr_bits_live_in(m, cp, c, dense_live, live_nn, dense, handled_out, err) }
}
