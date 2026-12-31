use super::frame::{Frames, sift_rs_frame_strs};
use crate::f2::storage::abi::granule::{
    CChunk, CFsstChunk, CGranuleView, CStrCell, GRANULE_FRAME_ROWS, SIFT_FSST_SLACK, sift_fsst_decode_strs,
};
use crate::f2::storage::abi::granule_gp::{
    CCfiltPred, CStrMemo, CStrMemoEnt, SIFT_CENC_STR_BLOCK, SIFT_CENC_STR_FSST, SIFT_CENC_STR_INLINE,
    SIFT_CENC_STR_VIEW, SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTCONTAINS,
    SIFT_GRANULE_ROWS, SIFT_STR_MEMO_MAX, chunk_zeroed, fsst_chunk_zeroed, sift_cfstr_memo_active,
    sift_r3_arena_scoped, sift_r3_f2_icontains_utf8_try, sift_r3_memo_owns,
};
use crate::f2::storage::common::{
    MAX_ALLOC_SIZE, corrupt_err, raw_slice, raw_slice_mut, scope_alloc, scope_alloc_t, scope_free,
};
use crate::f2::storage::granule::dec::{
    chunk_block_strs_own_impl, chunk_close_impl, chunk_framed, chunk_open_impl, chunk_open_str_inline_impl,
    chunk_open_str_view_impl, chunk_rank_advance_impl, chunk_row_valid,
};
use crate::f2::storage::granule::fsst::{
    sift_fsst_chunk_close, sift_rs_fsst_chunk_offsets, sift_rs_fsst_chunk_offsets_for, sift_rs_fsst_chunk_open,
};
use crate::shred::{SiftLikeNeedle, SiftLikeVerdict};
use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_granule::granule_algo::{bitmap_rank_set, fsst_live_decode_cap, invert_bits};
use sift_host::SiftError;
#[inline]
fn chunk_is_slab(enc: u16) -> bool {
    matches!(enc, SIFT_CENC_STR_FSST | SIFT_CENC_STR_BLOCK | SIFT_CENC_STR_INLINE | SIFT_CENC_STR_VIEW)
}
unsafe fn memo_keep(m: *mut CStrMemo, c: &CChunk, offs: *mut u32, bytes: *mut c_char, live: *const u64) {
    unsafe {
        if !m.is_null() {
            let mr = &mut *m;
            if (mr.n as usize) < SIFT_STR_MEMO_MAX
                && sift_r3_memo_owns(m, offs.cast())
                && sift_r3_memo_owns(m, bytes.cast())
            {
                let rec = (&*c.view).rec;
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
        scope_free(offs);
        scope_free(bytes);
        if !live.is_null() {
            scope_free(live.cast_mut());
        }
    }
}
#[inline]
fn memo_has(e: &CStrMemoEnt, rank: c_int, nnonnull: usize) -> bool {
    if e.live.is_null() {
        return true;
    }
    let words = nnonnull.div_ceil(64);
    bitmap_rank_set(Some(unsafe { raw_slice(e.live, words) }), rank as usize)
}
fn memo_fill(e: &CStrMemoEnt, c: &CChunk, rows: Option<&[u16]>, out: &mut [CStrCell]) -> bool {
    unsafe {
        let nn = c.nnonnull as usize;
        let offs_s = raw_slice(e.offs, nn + 1);
        let (mut word, mut rank) = (0, 0);
        for (j, dst) in out.iter_mut().enumerate() {
            let row = match rows {
                Some(rs) => i32::from(rs[j]),
                None => j as i32,
            };
            if !chunk_row_valid(c, row as usize) {
                *dst = CStrCell { p: ptr::null(), len: 0, isnull: true };
            } else {
                let k = chunk_rank_advance_impl(c, &mut word, &mut rank, row);
                if !memo_has(e, k, nn) {
                    return false;
                }
                let ku = k as usize;
                let o0 = offs_s[ku];
                let o1 = offs_s[ku + 1];
                *dst = CStrCell { p: e.bytes.add(o0 as usize), len: o1 - o0, isnull: false };
            }
        }
        true
    }
}
fn memo_strs_in_impl(
    m: &CStrMemo,
    v: &CGranuleView,
    col: c_int,
    rows: Option<&[u16]>,
    out: &mut [CStrCell],
) -> Result<bool, SiftError> {
    let mut c = chunk_zeroed();
    let (mut opened, mut found) = (false, false);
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
        found = memo_fill(e, &c, rows, out);
    }
    if opened {
        chunk_close_impl(&mut c);
    }
    Ok(found)
}
struct StrOp<'a> {
    op: c_int,
    collid: u32,
    utf8_ic: bool,
    worker: bool,
    unsure: bool,
    lit: &'a [u8],
    nd: SiftLikeNeedle,
}
enum StrSrc<'a> {
    Offsets(&'a [u32], &'a [u8]),
    Views(&'a [[u8; 16]], &'a [u8]),
}
impl<'a> StrSrc<'a> {
    unsafe fn offsets(offs: *const u32, bytes: *const u8, n: usize) -> Self {
        unsafe {
            let offsets = raw_slice(offs, n + 1);
            Self::Offsets(offsets, raw_slice(bytes, offsets[n] as usize))
        }
    }
    fn row(&self, k: usize) -> &[u8] {
        match self {
            Self::Offsets(offs, bytes) => &bytes[offs[k] as usize..offs[k + 1] as usize],
            Self::Views(views, heap) => {
                let row = &views[k];
                let len = u32::from_ne_bytes(row[..4].try_into().unwrap()) as usize;
                if len <= 12 {
                    &row[4..4 + len]
                } else {
                    let start = u64::from_ne_bytes(row[8..].try_into().unwrap()) as usize;
                    &heap[start..start + len]
                }
            }
        }
    }
}
unsafe fn row_hit(o: &mut StrOp<'_>, row: &[u8]) -> Result<bool, SiftError> {
    unsafe {
        if o.op == SIFT_COL_CMP_NE as i32 {
            return Ok(row != o.lit);
        }
        let s = row.as_ptr();
        let len = row.len() as u32;
        if o.utf8_ic {
            let lv = o.nd.test(row);
            if lv != SiftLikeVerdict::Maybe {
                return Ok(lv == SiftLikeVerdict::Yes);
            }
            if o.worker {
                o.unsure = true;
                return Ok(false);
            }
            let mut hit = false;
            sift_pg_base::host_result!(sift_r3_f2_icontains_utf8_try(o.collid, &o.nd, s.cast(), len, &mut hit))?;
            return Ok(hit);
        }
        let found = o.nd.find(row).is_some();
        Ok(found == (o.op != (SIFT_COL_CMP_NOTCONTAINS as i32)))
    }
}
unsafe fn src_bits(
    o: &mut StrOp<'_>,
    src: &StrSrc<'_>,
    nn: u32,
    live: Option<&[u64]>,
    dense: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        dense.fill(0);
        if let Some(live) = live {
            for (w, (dst, &word)) in dense.iter_mut().zip(live).enumerate() {
                let mut bits = word;
                while bits != 0 {
                    let tz = bits.trailing_zeros();
                    let k = ((w as u32) << 6) + tz;
                    if row_hit(o, src.row(k as usize))? {
                        *dst |= 1u64 << (k & 63);
                    }
                    bits &= bits - 1;
                }
            }
        } else if let StrSrc::Offsets(offs, bytes) = src
            && o.op != (SIFT_COL_CMP_NE as i32)
        {
            let mut maybe = [0u64; SIFT_GRANULE_ROWS.div_ceil(64) + 8];
            o.nd.dict(offs, bytes, dense, o.utf8_ic.then_some(&mut maybe[..dense.len()]));
            if o.utf8_ic {
                for (w, (dst, &mw)) in dense.iter_mut().zip(&maybe).enumerate() {
                    let mut bits = mw;
                    while bits != 0 {
                        let tz = bits.trailing_zeros();
                        let k = ((w as u32) << 6) + tz;
                        if o.worker {
                            o.unsure = true;
                            return Ok(());
                        }
                        let row = src.row(k as usize);
                        let hit = sift_pg_base::guard::host_out(false, |output, eb| {
                            sift_r3_f2_icontains_utf8_try(
                                o.collid,
                                &o.nd,
                                row.as_ptr().cast(),
                                row.len() as u32,
                                output,
                                eb,
                            )
                        })?;
                        if hit {
                            *dst |= 1u64 << (k & 63);
                        }
                        bits &= bits - 1;
                    }
                }
            }
            if o.op == (SIFT_COL_CMP_NOTCONTAINS as i32) {
                invert_bits(dense, nn);
            }
        } else {
            for (w, dst) in dense.iter_mut().enumerate() {
                let first = (w as u32) << 6;
                for bit in 0..(nn - first).min(64) {
                    if row_hit(o, src.row((first + bit) as usize))? {
                        *dst |= 1u64 << bit;
                    }
                }
            }
        }
        Ok(())
    }
}
unsafe fn fsst_live(
    m: *mut CStrMemo,
    o: &mut StrOp<'_>,
    c: &CChunk,
    f: &CFsstChunk,
    live: &[u64],
    dense: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        let nn = c.nnonnull as u32;
        let words = (nn as usize).div_ceil(64);
        let outoff = scope_alloc_t::<u32>(nn as usize + 1, false)?;
        let kept = match scope_alloc_t::<u64>(words.max(1), false) {
            Ok(p) => p,
            Err(e) => {
                scope_free(outoff);
                return Err(e);
            }
        };
        let cap = {
            if words > 0 {
                sift_pg_base::guard::copy_opt(live.as_ptr(), kept, words);
            }
            let clen_s = raw_slice(f.clen, nn as usize);
            fsst_live_decode_cap(live, clen_s, f.raw_bytes as u64, SIFT_FSST_SLACK)
        };
        if cap > MAX_ALLOC_SIZE as u64 {
            scope_free(outoff);
            scope_free(kept);
            return Err(corrupt_err(format!("sift: the live strings of a chunk decode past {MAX_ALLOC_SIZE} bytes")));
        }
        let out = match scope_alloc(cap as usize, false) {
            Ok(p) => p.cast::<u8>(),
            Err(e) => {
                scope_free(outoff);
                scope_free(kept);
                return Err(e);
            }
        };
        dense.fill(0);
        let offsets = raw_slice_mut(outoff.cast::<MaybeUninit<u32>>(), nn as usize + 1);
        let (mut at, mut next) = (0u64, 0u32);
        let res: Result<(), SiftError> = (|| {
            for (w, mut bits) in live.iter().copied().enumerate() {
                while bits != 0 {
                    let k = ((w as u32) << 6) + bits.trailing_zeros();
                    offsets[next as usize..=k as usize].fill(MaybeUninit::new(at as u32));
                    next = k + 1;
                    let mut decoded = [0u32; 2];
                    let ok = sift_fsst_decode_strs(
                        f.t.cast(),
                        f.coded,
                        f.off.add(k as usize),
                        1,
                        out.add(at as usize),
                        cap - at,
                        decoded.as_mut_ptr(),
                    );
                    if !ok {
                        return Err(corrupt_err("sift: a coded string does not decode"));
                    }
                    if row_hit(o, raw_slice(out.add(at as usize), decoded[1] as usize))? {
                        dense[w] |= 1u64 << (k & 63);
                    }
                    at += decoded[1] as u64;
                    bits &= bits - 1;
                }
            }
            offsets[next as usize..].fill(MaybeUninit::new(at as u32));
            Ok(())
        })();
        if let Err(e) = res {
            scope_free(outoff);
            scope_free(kept);
            scope_free(out);
            return Err(e);
        }
        memo_keep(m, c, outoff, out.cast::<c_char>(), kept.cast_const());
        Ok(())
    }
}
unsafe fn fsst_bits(
    m: *mut CStrMemo,
    o: &mut StrOp<'_>,
    c: &CChunk,
    dense_live: Option<&[u64]>,
    dense: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        let nn = c.nnonnull as u32;
        let mut f = fsst_chunk_zeroed();
        let mut ok = false;
        sift_pg_base::host_result!(sift_rs_fsst_chunk_open(c, &mut f, &mut ok))?;
        if !ok {
            return Err(corrupt_err("sift: the symbol table of a string chunk is damaged"));
        }
        let res: Result<(), SiftError> = (|| {
            if let Some(live) = dense_live {
                sift_rs_fsst_chunk_offsets_for(&mut f, nn, live.as_ptr())?;
                fsst_live(m, o, c, &f, live, dense)
            } else {
                sift_rs_fsst_chunk_offsets(&mut f, nn)?;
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
                        scope_free(outoff);
                        return Err(e);
                    }
                };
                let dec_ok = sift_fsst_decode_strs(f.t.cast(), f.coded, f.off, nn, out, cap, outoff);
                if !dec_ok {
                    scope_free(outoff);
                    scope_free(out);
                    return Err(corrupt_err("sift: a coded string does not decode"));
                }
                let src = StrSrc::offsets(outoff, out, nn as usize);
                let sb_res = src_bits(o, &src, nn, None, dense);
                if let Err(e) = sb_res {
                    scope_free(outoff);
                    scope_free(out);
                    return Err(e);
                }
                memo_keep(m, c, outoff, out.cast::<c_char>(), ptr::null());
                Ok(())
            }
        })();
        sift_fsst_chunk_close(&mut f);
        res
    }
}
unsafe fn framed_live(o: &mut StrOp<'_>, frames: Frames<'_>, live: &[u64], dense: &mut [u64]) -> Result<(), SiftError> {
    unsafe {
        const FRAME_WORDS: usize = GRANULE_FRAME_ROWS as usize / 64;
        const { assert!(GRANULE_FRAME_ROWS % 64 == 0) };
        for (frame, (input, output)) in live.chunks(FRAME_WORDS).zip(dense.chunks_mut(FRAME_WORDS)).enumerate() {
            output.fill(0);
            if input.iter().any(|&word| word != 0) {
                let (offs, bytes, cnt) = sift_rs_frame_strs(frames, frame as u32)?;
                let src = StrSrc::offsets(offs, bytes.cast(), cnt as usize);
                let r = src_bits(o, &src, cnt as u32, Some(input), output);
                scope_free(offs);
                scope_free(bytes);
                r?;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn cfstr_bits_live_in_impl(
    m: *mut CStrMemo,
    cp: &CCfiltPred,
    c: &CChunk,
    dense_live: *const u64,
    live_nn: u32,
    dense: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let pr = &*cp.pred;
        let v = &*pr.vals;
        let nn = c.nnonnull as u32;
        if !chunk_is_slab(c.enc) || nn == 0 {
            return Ok(false);
        }
        if !matches!(
            pr.op as u32,
            SIFT_COL_CMP_NE | SIFT_COL_CMP_CONTAINS | SIFT_COL_CMP_NOTCONTAINS | SIFT_COL_CMP_ICONTAINS
        ) {
            return Ok(false);
        }
        let lit = core::ptr::with_exposed_provenance::<c_char>(v.v_bits as usize);
        let litlen = v.len;
        let mut o = StrOp {
            op: pr.op,
            collid: pr.collid,
            utf8_ic: cp.utf8_ic,
            worker: sift_r3_arena_scoped(),
            unsure: false,
            lit: raw_slice(lit.cast(), litlen as usize),
            nd: SiftLikeNeedle::zero(),
        };
        if pr.op != (SIFT_COL_CMP_NE as i32) {
            o.nd = SiftLikeNeedle::from_raw(lit.cast::<u8>(), litlen, pr.op == (SIFT_COL_CMP_ICONTAINS as i32));
        }
        let words = (nn as usize).div_ceil(64);
        let live = (!dense_live.is_null() && (live_nn as u64) * 8 < nn as u64).then(|| raw_slice(dense_live, words));
        raw_slice_mut(dense.cast::<MaybeUninit<u64>>(), words).fill(MaybeUninit::new(0));
        let dense = raw_slice_mut(dense, words);
        match c.enc {
            SIFT_CENC_STR_INLINE => {
                let (offs, bytes) = chunk_open_str_inline_impl(c)?;
                let src = StrSrc::offsets(offs, bytes.cast(), nn as usize);
                src_bits(&mut o, &src, nn, live, dense)?;
            }
            SIFT_CENC_STR_VIEW => {
                let (views, heap) = chunk_open_str_view_impl(c)?;
                let src = StrSrc::Views(
                    raw_slice(views.cast(), nn as usize),
                    raw_slice(heap.cast(), c.body_len as usize - nn as usize * 16),
                );
                src_bits(&mut o, &src, nn, live, dense)?;
            }
            SIFT_CENC_STR_BLOCK => {
                if let Some(mask) = live
                    && chunk_framed(c)
                {
                    framed_live(&mut o, Frames::open(c), mask, dense)?;
                } else {
                    let mut offs = ptr::null_mut();
                    let mut bytes = ptr::null_mut();
                    chunk_block_strs_own_impl(c, &mut offs, &mut bytes)?;
                    let src = StrSrc::offsets(offs, bytes.cast(), nn as usize);
                    let r = src_bits(&mut o, &src, nn, live, dense);
                    if let Err(e) = r {
                        scope_free(offs);
                        scope_free(bytes);
                        return Err(e);
                    }
                    memo_keep(m, c, offs, bytes, ptr::null());
                }
            }
            _ => {
                fsst_bits(m, &mut o, c, live, dense)?;
            }
        }
        Ok(!o.unsure)
    }
}
#[derive(Debug)]
pub struct SiftR3CfstrMemoStrsInArgs {
    pub m: *const CStrMemo,
    pub v: *const CGranuleView,
    pub col: c_int,
    pub rows: *const u16,
    pub nrows: u16,
    pub out: *mut CStrCell,
    pub found_out: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_cfstr_memo_strs_in(
    SiftR3CfstrMemoStrsInArgs { m, v, col, rows, nrows, out, found_out, err }: SiftR3CfstrMemoStrsInArgs,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let n = usize::from(nrows);
            let rows = (!rows.is_null()).then(|| raw_slice(rows, n));
            let found = memo_strs_in_impl(&*m, &*v, col, rows, raw_slice_mut(out, n))?;
            *found_out = found;
            Ok(())
        })
    }
}
#[derive(Debug)]
pub struct SiftR3CfstrBitsLiveInArgs {
    pub m: *mut CStrMemo,
    pub cp: *const CCfiltPred,
    pub c: *const CChunk,
    pub dense_live: *const u64,
    pub live_nn: u32,
    pub dense: *mut u64,
    pub handled_out: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_cfstr_bits_live_in(
    SiftR3CfstrBitsLiveInArgs { m, cp, c, dense_live, live_nn, dense, handled_out, err }: SiftR3CfstrBitsLiveInArgs,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let handled = cfstr_bits_live_in_impl(m, &*cp, &*c, dense_live, live_nn, dense)?;
            *handled_out = handled;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_cfstr_bits_live(
    cp: *const CCfiltPred,
    c: *const CChunk,
    dense_live: *const u64,
    live_nn: u32,
    dense: *mut u64,
    handled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let m = sift_cfstr_memo_active();
        sift_r3_cfstr_bits_live_in(SiftR3CfstrBitsLiveInArgs { m, cp, c, dense_live, live_nn, dense, handled_out, err })
    }
}
