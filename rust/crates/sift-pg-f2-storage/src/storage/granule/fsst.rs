use crate::f2::storage::abi::granule::{
    CChunk, CFsstChunk, COLUMN_PADDING_BYTES, SIFT_DICT_KIND_FSST, SIFT_ENC_PART_DICT, SIFT_FSST_CHECKPOINT_MAGIC,
    SIFT_FSST_CHECKPOINT_ROWS, SIFT_FSST_SIZE, SIFT_FSST_SLACK, maxalign64, sift_f2d_gran_cc_decode_range_try,
    sift_f2d_gran_cc_decode_try, sift_f2d_scope_free, sift_fsst_decode_strs, sift_fsst_read_table,
};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::granule::ScopeSlice;
use crate::f2::storage::granule::codes::sift_granule_part_dict;
use crate::f2::storage::granule::dec::chunks::cc_blob_open_impl;
use crate::storage::granule::StringSlots;
use core::ffi::c_int;

use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use sift_pg_base::zero::FromZeros;
#[cfg(feature = "testing")]
pub static SIFT_TEST_FSST_LEN_DECODED: AtomicU64 = AtomicU64::new(0);
#[inline]
fn bump_fsst_len_decoded(delta: u64) {
    #[cfg(feature = "testing")]
    {
        SIFT_TEST_FSST_LEN_DECODED.fetch_add(delta, Ordering::Relaxed);
    }
    #[cfg(not(feature = "testing"))]
    let _ = delta;
}
fn chunk_open_impl(c: &CChunk, f: &mut CFsstChunk) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let body = crate::f2::storage::granule::chunk_body_bytes(c);
        let (avail, mut at) = (body.len() as u64, 0u64);
        *f = FromZeros::new_zeroed();
        let enc = crate::storage::granule::dec::chunk_ref_enc(c);
        if (enc & SIFT_ENC_PART_DICT) != 0 {
            let pd = sift_granule_part_dict(c.view, c.idx - 1, SIFT_DICT_KIND_FSST as i32);
            if pd.is_null() {
                return Ok(false);
            }
            f.t = (&*pd).fsst;
        } else {
            let own = crate::f2::storage::common::scope_alloc(SIFT_FSST_SIZE, false)?
                .leak()
                .as_mut_ptr()
                .cast::<core::ffi::c_void>();
            f.own = own;
            f.t = own.cast_const();
            let consumed = sift_fsst_read_table(own.cast(), body.as_ptr(), c.body_len);
            if consumed == 0 {
                return Ok(false);
            }
            at = u64::from(consumed);
        }
        if avail.saturating_sub(at) < 16 {
            return Ok(false);
        }
        let hdr = &body[at as usize..];
        let raw_bytes = u32::from_ne_bytes(hdr[0..4].try_into().unwrap());
        let coded_bytes = u32::from_ne_bytes(hdr[4..8].try_into().unwrap());
        let whole_raw = u32::from_ne_bytes(hdr[8..12].try_into().unwrap());
        let whole = 8 + maxalign64(u64::from(whole_raw));
        at += 8;
        if whole > avail - at
            || u64::from(coded_bytes) >= avail - at - whole
            || u64::from(coded_bytes) > u64::from(raw_bytes) * 2
        {
            return Ok(false);
        }
        f.lens = core::ptr::from_mut(cc_blob_open_impl(&body[at as usize..], c.nnonnull as u32, None)?.keep()).cast();
        f.coded = body[(at + whole) as usize..].as_ptr();
        f.coded_bytes = coded_bytes;
        f.raw_bytes = raw_bytes;
        let cat = at + whole + maxalign64(u64::from(coded_bytes) + 1);
        let count = (c.nnonnull as u32).div_ceil(SIFT_FSST_CHECKPOINT_ROWS);
        if count > 1 && cat + maxalign64(u64::from(count) * 4) == avail {
            let ck_bytes = &body[cat as usize..];
            if !(ck_bytes.as_ptr() as usize).is_multiple_of(4) || cat + u64::from(count) * 4 > avail {
                return Err(corrupt_err("sift: the string checkpoints of a chunk are damaged"));
            }
            let idx_ptr = ck_bytes.as_ptr().cast::<u32>();
            let idx = sift_pg_base::guard::opt_slice(idx_ptr, count as usize);
            if idx[0] != SIFT_FSST_CHECKPOINT_MAGIC {
                return Err(corrupt_err("sift: the string checkpoints of a chunk are damaged"));
            }
            let mut prev = 0u32;
            for &ck in &idx[1..] {
                if ck < prev || ck > f.coded_bytes {
                    return Err(corrupt_err("sift: a string checkpoint is past the end of its chunk"));
                }
                prev = ck;
            }
            f.checkpoint = idx_ptr;
        }
        Ok(true)
    }
}
pub fn sift_rs_fsst_chunk_open(c: &CChunk, f: &mut CFsstChunk) -> Result<bool, sift_host::SiftError> {
    unsafe {
        match chunk_open_impl(c, f) {
            Ok(true) => Ok(true),
            other => {
                sift_fsst_chunk_close(f);
                other
            }
        }
    }
}
pub unsafe extern "C" fn sift_fsst_chunk_close(f: *mut CFsstChunk) {
    unsafe {
        if f.is_null() {
            return;
        }
        let fr = &mut *f;
        if !fr.lens.is_null() {
            (crate::host::bindings().runtime.sift_cc_close)(fr.lens.cast());
            fr.lens = ptr::null_mut();
        }
        sift_f2d_scope_free(fr.own);
        fr.own = ptr::null_mut();
        sift_f2d_scope_free(fr.clen.cast());
        fr.clen = ptr::null_mut();
        sift_f2d_scope_free(fr.off.cast());
        fr.off = ptr::null_mut();
    }
}
pub fn sift_rs_fsst_chunk_offsets(fr: &mut CFsstChunk, nn: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        if fr.all_offsets {
            return Ok(());
        }
        let n = nn as usize;
        ensure_fsst_clen_off(fr, n)?;
        sift_pg_base::host_result!(sift_f2d_gran_cc_decode_try(fr.lens.cast(), fr.clen))?;
        bump_fsst_len_decoded(u64::from(nn));
        let off_sl = sift_pg_base::guard::opt_slice_mut(fr.off, n + 1);
        off_sl[0] = 0;
        for (k, &cl) in sift_pg_base::guard::opt_slice(fr.clen, n).iter().enumerate() {
            let cur = off_sl[k];
            if cl < 0 || (cl as u64) > u64::from(fr.coded_bytes - cur) {
                return Err(corrupt_err("sift: a coded string is past the end of its chunk"));
            }
            off_sl[k + 1] = cur + (cl as u32);
        }
        if off_sl[n] != fr.coded_bytes {
            return Err(corrupt_err("sift: the coded string lengths do not match their chunk"));
        }
        fr.all_offsets = true;
        Ok(())
    }
}
fn ensure_fsst_clen_off(fr: &mut CFsstChunk, n: usize) -> Result<(), sift_host::SiftError> {
    if fr.clen.is_null() {
        fr.clen = {
            crate::f2::storage::common::scope_alloc_t::<i64>(n + COLUMN_PADDING_BYTES / 8, false)?
                .leak()
                .as_mut_ptr()
                .cast::<i64>()
        };
    }
    if fr.off.is_null() {
        fr.off = crate::f2::storage::common::scope_alloc_t::<u32>(n + 1, false)?.leak().as_mut_ptr().cast::<u32>();
    }
    Ok(())
}
fn open_fsst_chunk<'a>(c: &CChunk, f: &'a mut CFsstChunk) -> Result<&'a mut CFsstChunk, sift_host::SiftError> {
    let ok = sift_rs_fsst_chunk_open(c, f)?;
    if !ok {
        return Err(corrupt_err("sift: the symbol table of a string chunk is damaged"));
    }
    Ok(f)
}
pub(crate) fn sift_rs_fsst_chunk_offsets_for(
    fr: &mut CFsstChunk,
    nn: u32,
    probe: Option<&[u64]>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if fr.all_offsets || nn == 0 {
            return Ok(());
        }
        let Some(probe) = probe else {
            return sift_rs_fsst_chunk_offsets(fr, nn);
        };
        if fr.checkpoint.is_null() {
            return sift_rs_fsst_chunk_offsets(fr, nn);
        }
        let nframes = nn.div_ceil(SIFT_FSST_CHECKPOINT_ROWS);
        let words = nn.div_ceil(64);
        if nframes > 64 {
            return sift_rs_fsst_chunk_offsets(fr, nn);
        }
        let (mut need, mut touched) = (0u64, 0u32);
        for fr_idx in 0..nframes {
            let w0 = fr_idx * (SIFT_FSST_CHECKPOINT_ROWS / 64);
            let w1 = (w0 + (SIFT_FSST_CHECKPOINT_ROWS / 64)).min(words);
            let mut any = 0u64;
            for w in w0..w1 {
                any |= probe[w as usize];
            }
            if any != 0 && ((fr.frame_ready >> fr_idx) & 1) == 0 {
                need |= 1u64 << fr_idx;
                touched += 1;
            }
        }
        if need == 0 {
            return Ok(());
        }
        if touched * 2 >= nframes {
            return sift_rs_fsst_chunk_offsets(fr, nn);
        }
        let n = nn as usize;
        ensure_fsst_clen_off(fr, n)?;
        let checkpoints = sift_pg_base::guard::opt_slice(fr.checkpoint, nframes as usize);
        let clen_sl = sift_pg_base::guard::opt_slice_mut(fr.clen, n);
        let off_sl = sift_pg_base::guard::opt_slice_mut(fr.off, n + 1);
        let mut bits = need;
        while bits != 0 {
            let fr_idx = bits.trailing_zeros();
            bits &= bits - 1;
            let base = fr_idx * SIFT_FSST_CHECKPOINT_ROWS;
            let cnt = SIFT_FSST_CHECKPOINT_ROWS.min(nn - base);
            let end_off = checkpoints.get((fr_idx + 1) as usize).copied().unwrap_or(fr.coded_bytes);
            sift_pg_base::host_result!(sift_f2d_gran_cc_decode_range_try(
                fr.lens.cast(),
                base,
                cnt,
                clen_sl[base as usize..].as_mut_ptr()
            ))?;
            bump_fsst_len_decoded(u64::from(cnt));
            off_sl[base as usize] = if fr_idx == 0 { 0 } else { checkpoints[fr_idx as usize] };
            for j in 0..cnt {
                let k = (base + j) as usize;
                let (cl, cur) = (clen_sl[k], off_sl[k]);
                if cl < 0 || (cl as u64) > u64::from(fr.coded_bytes - cur) {
                    return Err(corrupt_err("sift: a coded string is past the end of its chunk"));
                }
                off_sl[k + 1] = cur + (cl as u32);
            }
            if off_sl[(base + cnt) as usize] != end_off {
                return Err(corrupt_err("sift: the coded string lengths do not match their checkpoint"));
            }
            fr.frame_ready |= 1u64 << fr_idx;
        }
        Ok(())
    }
}
fn checkpoint_offsets(f: &CFsstChunk, base: u32, n: u32, off: &mut [u32]) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut len = [0i64; SIFT_FSST_CHECKPOINT_ROWS as usize];
        let frame = base / SIFT_FSST_CHECKPOINT_ROWS;
        off[0] = if frame == 0 {
            0
        } else {
            sift_pg_base::guard::some_slice(f.checkpoint, frame as usize + 1).unwrap()[frame as usize]
        };
        sift_pg_base::host_result!(sift_f2d_gran_cc_decode_range_try(f.lens.cast(), base, n, len.as_mut_ptr()))?;
        bump_fsst_len_decoded(u64::from(n));
        for j in 0..(n as usize) {
            if len[j] < 0 || (len[j] as u64) > u64::from(f.coded_bytes - off[j]) {
                return Err(corrupt_err("sift: a coded string is past the end of its chunk"));
            }
            off[j + 1] = off[j] + (len[j] as u32);
        }
        Ok(())
    }
}
fn selected_offsets(
    f: &mut CFsstChunk,
    nn: u32,
    idx: &[u32],
    start: &mut [u32],
    len: &mut [u32],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for &id in idx {
            if id >= nn {
                return Err(corrupt_err(format!("sift: string {id} is read of a chunk that holds {nn}")));
            }
        }
        if f.checkpoint.is_null() {
            sift_rs_fsst_chunk_offsets(f, nn)?;
            let off_sl = sift_pg_base::guard::opt_slice(f.off, nn as usize + 1);
            let clen_sl = sift_pg_base::guard::opt_slice(f.clen, nn as usize);
            for (i, &id) in idx.iter().enumerate() {
                start[i] = off_sl[id as usize];
                len[i] = clen_sl[id as usize] as u32;
            }
            return Ok(());
        }
        let mut i = 0usize;
        let mut off = [0u32; (SIFT_FSST_CHECKPOINT_ROWS as usize) + 1];
        for grp in idx.chunk_by(|a, b| a / SIFT_FSST_CHECKPOINT_ROWS == b / SIFT_FSST_CHECKPOINT_ROWS) {
            let base = (grp[0] / SIFT_FSST_CHECKPOINT_ROWS) * SIFT_FSST_CHECKPOINT_ROWS;
            let top = grp.iter().copied().max().unwrap_or(grp[0]);
            checkpoint_offsets(f, base, top - base + 1, &mut off)?;
            for &ix in grp {
                let rel = (ix - base) as usize;
                start[i] = off[rel];
                len[i] = off[rel + 1] - off[rel];
                i += 1;
            }
        }
        Ok(())
    }
}
pub(crate) fn sift_rs_fsst_chunk_select(
    cr: &CChunk,
    idx_slice: &[u32],
    mut out: StringSlots<'_>,
) -> Result<ScopeSlice<u8>, sift_host::SiftError> {
    unsafe {
        let cnt = idx_slice.len();
        let mut f = <CFsstChunk as FromZeros>::new_zeroed();
        let fr = open_fsst_chunk(cr, &mut f)?;
        let res = (|| -> Result<ScopeSlice<u8>, sift_host::SiftError> {
            let len_slice = &mut vec![0u32; cnt];
            let mut start = vec![0u32; cnt];
            selected_offsets(fr, cr.nnonnull as u32, idx_slice, &mut start, len_slice)?;
            let mut cap = 0u64;
            for &l in len_slice.iter() {
                cap += u64::from(l) * 8;
            }
            cap = cap.min(u64::from(fr.raw_bytes)) + SIFT_FSST_SLACK;
            let mut bytes = ScopeSlice::<u8>::zeroed(cap as usize)?;
            let coded = sift_pg_base::guard::some_slice(fr.coded, fr.coded_bytes as usize).unwrap_or(&[]);
            let mut at = 0u64;
            for i in 0..cnt {
                let stored = [0u32, len_slice[i]];
                let mut decoded = [0u32; 2];
                if !sift_fsst_decode_strs(
                    fr.t.cast(),
                    coded[start[i] as usize..].as_ptr(),
                    stored.as_ptr(),
                    1,
                    bytes[at as usize..].as_mut_ptr(),
                    cap - at,
                    decoded.as_mut_ptr(),
                ) {
                    return Err(corrupt_err("sift: a coded string does not decode"));
                }
                out.put(i, &bytes[at as usize..][..decoded[1] as usize]);
                at += u64::from(decoded[1]);
            }
            Ok(bytes)
        })();
        sift_fsst_chunk_close(fr);
        res
    }
}
/// The decoded bytes belong to the current context; null when the range is empty.
pub fn sift_rs_fsst_chunk_range<'a>(
    cr: &CChunk,
    k0: c_int,
    k1: c_int,
    mut out: StringSlots<'_>,
) -> Result<Option<&'a mut [u8]>, sift_host::SiftError> {
    unsafe {
        let n = k1 - k0;
        if n <= 0 {
            return Ok(None);
        }
        if k0 < 0 || k1 > cr.nnonnull {
            return Err(corrupt_err(format!(
                "sift: strings [{k0}, {k1}) are read of a chunk that holds {}",
                cr.nnonnull
            )));
        }
        let mut f = <CFsstChunk as FromZeros>::new_zeroed();
        let fr = open_fsst_chunk(cr, &mut f)?;
        let res = (|| -> Result<Option<&'a mut [u8]>, sift_host::SiftError> {
            let cnt = n as usize;
            let idx: Vec<u32> = ((k0 as u32)..(k1 as u32)).collect();
            let mut start = vec![0u32; cnt];
            let mut off = vec![0u32; cnt + 1];
            let mut outoff = vec![0u32; cnt + 1];
            let mut len_slice = vec![0u32; cnt];
            selected_offsets(fr, cr.nnonnull as u32, &idx, &mut start, &mut len_slice)?;
            off[0] = 0;
            for k in 0..cnt {
                if u64::from(start[0]) + u64::from(off[k]) != u64::from(start[k]) {
                    return Err(corrupt_err("sift: the string checkpoints of a chunk do not follow its coded lengths"));
                }
                off[k + 1] = off[k] + len_slice[k];
            }
            if u64::from(start[0]) + u64::from(off[cnt]) > u64::from(fr.coded_bytes) {
                return Err(corrupt_err("sift: a coded string is past the end of its chunk"));
            }
            let cap = (u64::from(off[cnt]) * 8).min(u64::from(fr.raw_bytes)) + SIFT_FSST_SLACK;
            let mut bytes = ScopeSlice::<u8>::zeroed(cap as usize)?;
            let coded = sift_pg_base::guard::some_slice(fr.coded, fr.coded_bytes as usize).unwrap_or(&[]);
            if !sift_fsst_decode_strs(
                fr.t.cast(),
                coded[start[0] as usize..].as_ptr(),
                off.as_ptr(),
                cnt as u32,
                bytes.as_mut_ptr(),
                cap,
                outoff.as_mut_ptr(),
            ) {
                return Err(corrupt_err("sift: a coded string does not decode"));
            }
            for k in 0..cnt {
                out.put(k, &bytes[outoff[k] as usize..outoff[k + 1] as usize]);
            }
            Ok(Some(bytes.leak()))
        })();
        sift_fsst_chunk_close(fr);
        res
    }
}
