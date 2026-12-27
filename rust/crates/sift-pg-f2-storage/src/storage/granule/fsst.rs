//! Live C-ABI cutover for `src/col/granule/dec_fsst.c`.

use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use core::{ptr, slice};
use sift_pg_base::host_result;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::granule::{
    CChunk, CFsstChunk, COLUMN_PADDING_BYTES, SIFT_DICT_KIND_FSST, SIFT_ENC_PART_DICT,
    SIFT_FSST_CHECKPOINT_MAGIC, SIFT_FSST_CHECKPOINT_ROWS, SIFT_FSST_SIZE, SIFT_FSST_SLACK,
    maxalign64, sift_cc_close, sift_f2d_gran_cc_blob_open_try, sift_f2d_gran_cc_decode_range_try,
    sift_f2d_gran_cc_decode_try, sift_f2d_scope_alloc, sift_f2d_scope_free, sift_fsst_decode_strs,
    sift_fsst_read_table,
};
use crate::f2::storage::common::{corrupt_err, err_from_buf, oom_err};
use crate::f2::storage::granule::codes::sift_granule_part_dict;
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_fsst_len_decoded: AtomicU64 = AtomicU64::new(0);

#[inline]
fn bump_fsst_len_decoded(delta: u64) {
    #[cfg(feature = "testing")]
    {
        sift_test_fsst_len_decoded.fetch_add(delta, Ordering::Relaxed);
    }
    #[cfg(not(feature = "testing"))]
    let _ = delta;
}

fn chunk_open_impl(c: &CChunk, f: &mut CFsstChunk) -> Result<bool, sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let body = c.body.cast::<u8>();
        let avail = u64::from(c.body_len);
        let mut at = 0u64;

        *f = CFsstChunk {
            t: ptr::null(),
            own: ptr::null_mut(),
            lens: ptr::null_mut(),
            coded: ptr::null(),
            coded_bytes: 0,
            raw_bytes: 0,
            clen: ptr::null_mut(),
            off: ptr::null_mut(),
            checkpoint: ptr::null(),
            frame_ready: 0,
            all_offsets: false,
            _pad: [0; 7],
        };

        let enc = (*c.ref_).enc;
        if (enc & SIFT_ENC_PART_DICT) != 0 {
            let pd = sift_granule_part_dict(c.view, c.idx - 1, SIFT_DICT_KIND_FSST as i32);
            if pd.is_null() {
                return Ok(false);
            }
            f.t = (*pd).fsst;
        } else {
            let mut eb = SiftErrBuf::zeroed();
            let own = sift_f2d_scope_alloc(SIFT_FSST_SIZE, false, &mut eb);
            if own.is_null() {
                return Err(err_from_buf(SiftStatus::ErrOom, &eb));
            }
            f.own = own;
            f.t = own.cast_const();
            let consumed = sift_fsst_read_table(own, body, c.body_len);
            if consumed == 0 {
                return Ok(false);
            }
            at = u64::from(consumed);
        }

        if avail.saturating_sub(at) < 16 {
            return Ok(false);
        }
        let (raw_bytes, coded_bytes, whole_raw) = {
            let p = body.add(at as usize);
            (
                ptr::read_unaligned(p.cast::<u32>()),
                ptr::read_unaligned(p.add(4).cast::<u32>()),
                ptr::read_unaligned(p.add(8).cast::<u32>()),
            )
        };
        let whole = 8 + maxalign64(u64::from(whole_raw));
        at += 8;
        if whole > avail - at
            || u64::from(coded_bytes) >= avail - at - whole
            || u64::from(coded_bytes) > u64::from(raw_bytes) * 2
        {
            return Ok(false);
        }

        host_result!(sift_f2d_gran_cc_blob_open_try(
            body.add(at as usize).cast::<c_char>(),
            (avail - at) as u32,
            c.nnonnull as u32,
            &mut f.lens
        ))?;
        f.coded = body.add((at + whole) as usize);
        f.coded_bytes = coded_bytes;
        f.raw_bytes = raw_bytes;

        let cat = at + whole + maxalign64(u64::from(coded_bytes) + 1);
        let count = (c.nnonnull as u32).div_ceil(SIFT_FSST_CHECKPOINT_ROWS);
        if count > 1 && cat + maxalign64(u64::from(count) * 4) == avail {
            let ptr_addr = (body as usize) + (cat as usize);
            if (ptr_addr & 3) != 0 || cat + u64::from(count) * 4 > avail {
                return Err(corrupt_err(
                    "sift: the string checkpoints of a chunk are damaged",
                ));
            }
            let idx_ptr = body.add(cat as usize).cast::<u32>();
            let idx = slice::from_raw_parts(idx_ptr, count as usize);
            if idx[0] != SIFT_FSST_CHECKPOINT_MAGIC {
                return Err(corrupt_err(
                    "sift: the string checkpoints of a chunk are damaged",
                ));
            }
            let mut prev = 0u32;
            for &ck in &idx[1..] {
                if ck < prev || ck > f.coded_bytes {
                    return Err(corrupt_err(
                        "sift: a string checkpoint is past the end of its chunk",
                    ));
                }
                prev = ck;
            }
            f.checkpoint = idx_ptr;
        }
        Ok(true)
    }
}

/// # Safety
/// Called via granule trampoline for `sift_fsst_chunk_open`.
pub unsafe extern "C" fn sift_rs_fsst_chunk_open(
    c: *const CChunk,
    f: *mut CFsstChunk,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let (cr, fr) = (&*c, &mut *f);
            let ok = chunk_open_impl(cr, fr)?;
            if !ok && !fr.own.is_null() {
                sift_f2d_scope_free(fr.own);
                fr.own = ptr::null_mut();
            }
            *ok_out = ok;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// # Safety
/// `f` points to an opened `SiftFsstChunk`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_chunk_close(f: *mut CFsstChunk) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if f.is_null() {
            return;
        }
        let fr = &mut *f;
        if !fr.lens.is_null() {
            sift_cc_close(fr.lens);
        }

        sift_f2d_scope_free(fr.own);
        sift_f2d_scope_free(fr.clen.cast::<c_void>());
        sift_f2d_scope_free(fr.off.cast::<c_void>());
    }
}

/// # Safety
/// Called via granule trampoline for `sift_fsst_chunk_offsets`.
pub unsafe fn sift_rs_fsst_chunk_offsets(
    f: *mut CFsstChunk,
    nn: u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let fr = &mut *f;
        if fr.all_offsets {
            return Ok(());
        }
        let n = nn as usize;
        ensure_fsst_clen_off(fr, n)?;
        let mut deb = SiftErrBuf::zeroed();
        let dst = sift_f2d_gran_cc_decode_try(fr.lens, fr.clen, &mut deb);
        if dst != SiftStatus::Ok {
            return Err(err_from_buf(dst, &deb));
        }
        bump_fsst_len_decoded(u64::from(nn));
        *fr.off = 0;
        for (k, &cl) in sift_pg_base::guard::opt_slice(fr.clen, n)
            .iter()
            .enumerate()
        {
            let cur = *fr.off.add(k);
            if cl < 0 || (cl as u64) > u64::from(fr.coded_bytes - cur) {
                return Err(corrupt_err(
                    "sift: a coded string is past the end of its chunk",
                ));
            }
            *fr.off.add(k + 1) = cur + (cl as u32);
        }
        if *fr.off.add(n) != fr.coded_bytes {
            return Err(corrupt_err(
                "sift: the coded string lengths do not match their chunk",
            ));
        }
        fr.all_offsets = true;
        Ok(())
    }
}

fn ensure_fsst_clen_off(fr: &mut CFsstChunk, n: usize) -> Result<(), sift_host::SiftError> {
    if fr.clen.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: allocates `clen` in current scope.
        let p = unsafe { sift_f2d_scope_alloc((n + COLUMN_PADDING_BYTES / 8) * 8, false, &mut eb) };
        if p.is_null() {
            return Err(err_from_buf(SiftStatus::ErrOom, &eb));
        }
        fr.clen = p.cast::<i64>();
    }
    if fr.off.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: allocates `off` in current scope.
        let p = unsafe { sift_f2d_scope_alloc((n + 1) * 4, false, &mut eb) };
        if p.is_null() {
            return Err(err_from_buf(SiftStatus::ErrOom, &eb));
        }
        fr.off = p.cast::<u32>();
    }
    Ok(())
}

unsafe fn open_fsst_chunk(
    c: *const CChunk,
    f: &mut core::mem::MaybeUninit<CFsstChunk>,
) -> Result<&mut CFsstChunk, sift_host::SiftError> {
    let ok = sift_pg_base::guard::host_out(false, |output, eb| {
        // SAFETY: opens FSST chunk.
        unsafe { sift_rs_fsst_chunk_open(c, f.as_mut_ptr(), output, eb) }
    })?;
    if !ok {
        return Err(corrupt_err(
            "sift: the symbol table of a string chunk is damaged",
        ));
    }
    // SAFETY: `f` is initialized by `sift_rs_fsst_chunk_open`.
    Ok(unsafe { f.assume_init_mut() })
}

/// # Safety
/// Called via granule trampoline for `sift_fsst_chunk_offsets_for`.
pub(crate) unsafe fn sift_rs_fsst_chunk_offsets_for(
    f: *mut CFsstChunk,
    nn: u32,
    probe: *const u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let fr = &mut *f;
        if fr.all_offsets || nn == 0 {
            return Ok(());
        }
        if fr.checkpoint.is_null() || probe.is_null() {
            sift_rs_fsst_chunk_offsets(f, nn)?;
            return Ok(());
        }
        let nframes = nn.div_ceil(SIFT_FSST_CHECKPOINT_ROWS);
        let words = nn.div_ceil(64);
        if nframes > 64 {
            sift_rs_fsst_chunk_offsets(f, nn)?;
            return Ok(());
        }
        let mut need = 0u64;
        let mut touched = 0u32;
        for fr_idx in 0..nframes {
            let w0 = fr_idx * (SIFT_FSST_CHECKPOINT_ROWS / 64);
            let w1 = (w0 + (SIFT_FSST_CHECKPOINT_ROWS / 64)).min(words);
            let mut any = 0u64;
            for w in w0..w1 {
                any |= *probe.add(w as usize);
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
            sift_rs_fsst_chunk_offsets(f, nn)?;
            return Ok(());
        }
        let n = nn as usize;
        ensure_fsst_clen_off(fr, n)?;
        let mut bits = need;
        while bits != 0 {
            let fr_idx = bits.trailing_zeros();
            bits &= bits - 1;
            let base = fr_idx * SIFT_FSST_CHECKPOINT_ROWS;
            let cnt = SIFT_FSST_CHECKPOINT_ROWS.min(nn - base);
            let end_off = if fr_idx + 1 < nframes {
                *fr.checkpoint.add((fr_idx + 1) as usize)
            } else {
                fr.coded_bytes
            };
            let mut deb = SiftErrBuf::zeroed();
            let dst = sift_f2d_gran_cc_decode_range_try(
                fr.lens,
                base,
                cnt,
                fr.clen.add(base as usize),
                &mut deb,
            );
            if dst != SiftStatus::Ok {
                return Err(err_from_buf(dst, &deb));
            }
            bump_fsst_len_decoded(u64::from(cnt));
            let base_off = if fr_idx == 0 {
                0
            } else {
                *fr.checkpoint.add(fr_idx as usize)
            };
            *fr.off.add(base as usize) = base_off;
            for j in 0..cnt {
                let k = (base + j) as usize;
                let (cl, cur) = (*fr.clen.add(k), *fr.off.add(k));
                if cl < 0 || (cl as u64) > u64::from(fr.coded_bytes - cur) {
                    return Err(corrupt_err(
                        "sift: a coded string is past the end of its chunk",
                    ));
                }
                *fr.off.add(k + 1) = cur + (cl as u32);
            }
            if *fr.off.add((base + cnt) as usize) != end_off {
                return Err(corrupt_err(
                    "sift: the coded string lengths do not match their checkpoint",
                ));
            }
            fr.frame_ready |= 1u64 << fr_idx;
        }
        Ok(())
    }
}

fn checkpoint_offsets(
    f: &CFsstChunk,
    base: u32,
    n: u32,
    off: &mut [u32],
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut len = [0i64; SIFT_FSST_CHECKPOINT_ROWS as usize];
        let frame = base / SIFT_FSST_CHECKPOINT_ROWS;
        off[0] = if frame == 0 {
            0
        } else {
            *f.checkpoint.add(frame as usize)
        };
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_f2d_gran_cc_decode_range_try(f.lens, base, n, len.as_mut_ptr(), &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        bump_fsst_len_decoded(u64::from(n));
        for j in 0..(n as usize) {
            if len[j] < 0 || (len[j] as u64) > u64::from(f.coded_bytes - off[j]) {
                return Err(corrupt_err(
                    "sift: a coded string is past the end of its chunk",
                ));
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
    for &id in idx {
        if id >= nn {
            return Err(corrupt_err(format!(
                "sift: string {id} is read of a chunk that holds {nn}"
            )));
        }
    }
    if f.checkpoint.is_null() {
        unsafe { sift_rs_fsst_chunk_offsets(f, nn) }?;
        for (i, &id) in idx.iter().enumerate() {
            // SAFETY: `id < nn` verified above.
            start[i] = unsafe { *f.off.add(id as usize) };
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            len[i] = unsafe { *f.clen.add(id as usize) as u32 };
        }
        return Ok(());
    }
    let mut i = 0usize;
    let mut off = [0u32; (SIFT_FSST_CHECKPOINT_ROWS as usize) + 1];
    while i < idx.len() {
        let base = (idx[i] / SIFT_FSST_CHECKPOINT_ROWS) * SIFT_FSST_CHECKPOINT_ROWS;
        let mut top = idx[i];
        let mut end = i + 1;
        while end < idx.len() && idx[end] >= base && idx[end] < base + SIFT_FSST_CHECKPOINT_ROWS {
            top = top.max(idx[end]);
            end += 1;
        }
        checkpoint_offsets(f, base, top - base + 1, &mut off)?;
        while i < end {
            let rel = (idx[i] - base) as usize;
            start[i] = off[rel];
            len[i] = off[rel + 1] - off[rel];
            i += 1;
        }
    }
    Ok(())
}

/// # Safety
/// Called via granule trampoline for `sift_fsst_chunk_select`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_fsst_chunk_select(
    c: *const CChunk,
    idx: *const u32,
    n: c_int,
    out: *mut *const c_char,
    len: *mut u32,
    own: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cnt = n.max(0) as usize;
        let cr = &*c;
        let mut f = core::mem::MaybeUninit::<CFsstChunk>::zeroed();
        let fr = open_fsst_chunk(c, &mut f)?;
        let res = (|| -> Result<(), sift_host::SiftError> {
            let idx_slice = if cnt == 0 {
                &[]
            } else {
                slice::from_raw_parts(idx, cnt)
            };
            let len_slice = if cnt == 0 {
                &mut []
            } else {
                slice::from_raw_parts_mut(len, cnt)
            };
            let mut start = vec![0u32; cnt];
            selected_offsets(fr, cr.nnonnull as u32, idx_slice, &mut start, len_slice)?;
            let mut cap = 0u64;
            for &l in len_slice.iter() {
                cap += u64::from(l) * 8;
            }
            cap = cap.min(u64::from(fr.raw_bytes)) + SIFT_FSST_SLACK;
            let mut aeb = SiftErrBuf::zeroed();
            let bytes = sift_f2d_scope_alloc(cap as usize, false, &mut aeb).cast::<u8>();
            if bytes.is_null() {
                return Err(oom_err());
            }
            let mut at = 0u64;
            for i in 0..cnt {
                let stored = [0u32, len_slice[i]];
                let mut decoded = [0u32; 2];
                if !sift_fsst_decode_strs(
                    fr.t,
                    fr.coded.add(start[i] as usize),
                    stored.as_ptr(),
                    1,
                    bytes.add(at as usize),
                    cap - at,
                    decoded.as_mut_ptr(),
                ) {
                    return Err(corrupt_err("sift: a coded string does not decode"));
                }
                *out.add(i) = bytes.add(at as usize).cast::<c_char>();
                len_slice[i] = decoded[1];
                at += u64::from(decoded[1]);
            }
            if !own.is_null() {
                *own = bytes.cast::<c_void>();
            }
            Ok(())
        })();
        sift_fsst_chunk_close(fr);
        res
    }
}

/// # Safety
/// Called via granule trampoline for `sift_fsst_chunk_range`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_fsst_chunk_range(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut *const c_char,
    len: *mut u32,
    own: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n = k1 - k0;
        if n <= 0 {
            return Ok(());
        }
        let cr = &*c;
        if k0 < 0 || k1 > cr.nnonnull {
            return Err(corrupt_err(format!(
                "sift: strings [{k0}, {k1}) are read of a chunk that holds {}",
                cr.nnonnull
            )));
        }
        let mut f = core::mem::MaybeUninit::<CFsstChunk>::zeroed();
        let fr = open_fsst_chunk(c, &mut f)?;
        let res = (|| -> Result<(), sift_host::SiftError> {
            let cnt = n as usize;
            let idx: Vec<u32> = ((k0 as u32)..(k1 as u32)).collect();
            let mut start = vec![0u32; cnt];
            let mut off = vec![0u32; cnt + 1];
            let mut outoff = vec![0u32; cnt + 1];
            let len_slice = slice::from_raw_parts_mut(len, cnt);
            selected_offsets(fr, cr.nnonnull as u32, &idx, &mut start, len_slice)?;
            off[0] = 0;
            for k in 0..cnt {
                if u64::from(start[0]) + u64::from(off[k]) != u64::from(start[k]) {
                    return Err(corrupt_err(
                        "sift: the string checkpoints of a chunk do not follow its coded lengths",
                    ));
                }
                off[k + 1] = off[k] + len_slice[k];
            }
            if u64::from(start[0]) + u64::from(off[cnt]) > u64::from(fr.coded_bytes) {
                return Err(corrupt_err(
                    "sift: a coded string is past the end of its chunk",
                ));
            }
            let cap = (u64::from(off[cnt]) * 8).min(u64::from(fr.raw_bytes)) + SIFT_FSST_SLACK;
            let mut aeb = SiftErrBuf::zeroed();
            let bytes = sift_f2d_scope_alloc(cap as usize, false, &mut aeb).cast::<u8>();
            if bytes.is_null() {
                return Err(oom_err());
            }
            if !sift_fsst_decode_strs(
                fr.t,
                fr.coded.add(start[0] as usize),
                off.as_ptr(),
                cnt as u32,
                bytes,
                cap,
                outoff.as_mut_ptr(),
            ) {
                return Err(corrupt_err("sift: a coded string does not decode"));
            }
            for k in 0..cnt {
                *out.add(k) = bytes.add(outoff[k] as usize).cast::<c_char>();
                len_slice[k] = outoff[k + 1] - outoff[k];
            }
            if !own.is_null() {
                *own = bytes.cast::<c_void>();
            }
            Ok(())
        })();
        sift_fsst_chunk_close(fr);
        res
    }
}
