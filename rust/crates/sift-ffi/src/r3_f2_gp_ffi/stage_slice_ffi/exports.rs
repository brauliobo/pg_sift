//! Submodule `exports` of `stage_slice_ffi`, delegating core algorithms to safe
//! `sift_f2_l0::stage_slice`.

use sift_f2_l0::stage_slice::{
    stage_del_hash_fill, stage_del_hash_probe, stage_del_hash_size, stage_find_split_perm,
};

use super::*;

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_del_hash_find(
    dh: *const CStageDelHash,
    tid: u64,
) -> *const CPendDelRec {
    // SAFETY: `dh` is null-checked via `as_ref`; `slots` holds `mask + 1` entries.
    let Some(dh) = (unsafe { dh.as_ref() }) else {
        return ptr::null();
    };
    // SAFETY: `dh.slots` holds `dh.mask + 1` entries.
    let slots = unsafe { raw_slice(dh.slots, dh.mask + 1) };
    let found = stage_del_hash_probe(slots, dh.mask, tid, |idx| {
        // SAFETY: `idx` came from a valid 1-based slot index into `dh.ended`.
        unsafe { (*dh.ended.add(idx)).tid }
    });
    match found {
        // SAFETY: `idx` is in bounds of `dh.ended`.
        Some(idx) => unsafe { dh.ended.add(idx) },
        None => ptr::null(),
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_find_split_perm(
    rb: *const CRowBuf,
    perm: *const c_int,
    lo: c_int,
    hi: c_int,
    bound: *const u8,
) -> c_int {
    // SAFETY: `rb`, `perm`, and `bound` are valid for `[0..rb.n]` and `SIFT_BOUND_BYTES`.
    unsafe {
        let Some(rb_ref) = rb.as_ref() else {
            return lo;
        };
        if bound.is_null() {
            return lo;
        }
        let keys = raw_slice(rb_ref.keys, rb_ref.n.max(0) as usize);
        let perm_s = raw_slice(perm, hi.max(0) as usize);
        let b_s = raw_slice(bound, SIFT_BOUND_BYTES);
        let mut b_arr = [0u8; SIFT_BOUND_BYTES];
        b_arr.copy_from_slice(b_s);
        stage_find_split_perm(keys, perm_s, lo.max(0) as usize, hi.max(0) as usize, &b_arr) as c_int
    }
}

// ---- Throwing entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_append_slice_perm(
    rb: *const CRowBuf,
    perm: *const c_int,
    lo: c_int,
    hi: c_int,
    dels: *const CStageDel,
    ndels: c_int,
    out: *mut CStringInfoData,
    raw_len_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller provides valid `rb`, `out`, and `raw_len_out`.
        let l = append_slice_perm_impl(unsafe { &*rb }, perm, lo, hi, dels, ndels, unsafe {
            &mut *out
        })?;
        // SAFETY: `raw_len_out` is valid and writable.
        unsafe { *raw_len_out = l };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_encode_slice(
    rb: *const CRowBuf,
    lo: c_int,
    hi: c_int,
    dels: *const CStageDel,
    ndels: c_int,
    out: *mut CStringInfoData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `out` and `rb` are valid C-ABI pointers.
        unsafe {
            let out_ref = &mut *out;
            sift_host_stringinfo_reset((out_ref as *mut CStringInfoData).cast());
            let _ = append_slice_perm_impl(&*rb, ptr::null(), lo, hi, dels, ndels, out_ref)?;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_measure_slice(
    rb: *const CRowBuf,
    out_len: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `rb` is valid.
        let rb = unsafe { &*rb };
        if rb.n == 0 {
            // SAFETY: `out_len` is writable.
            unsafe { *out_len = 0 };
            return Ok(());
        }
        let mut out = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        sb_init(&mut out)?;
        let r = append_slice_perm_impl(rb, ptr::null(), 0, rb.n, ptr::null(), 0, &mut out);
        let len = out.len as usize;
        sb_free(&mut out);
        r?;
        // SAFETY: `out_len` is writable.
        unsafe { *out_len = len };
        Ok(())
    })
}

fn buffile_write_raw(out: *mut c_void, data: *const u8, len: usize) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_host_buffile_write` wraps `BufFileWrite` in `SIFT_HOST_TRY`.
        unsafe { crate::c_host::sift_host_buffile_write(out.cast(), data, len, eb) }
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_stream_begin(
    out: *mut c_void,
    fileno: *mut c_int,
    offset: *mut i64,
    written_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let shdr = CStageSliceHdr {
            magic: STAGE_SLICE_MAGIC,
            nchunks: 0,
            nrows: 0,
            ndels: 0,
        };
        // SAFETY: progress hook takes a scalar bool.
        unsafe { sift_r3_stage_progress_spill(true) };
        crate::guard::host_try(|eb| {
            // SAFETY: `out`, `fileno`, `offset` are caller-validated.
            unsafe { sift_r3_stage_buffile_tell(out, fileno, offset, eb) }
        })?;
        let sz = core::mem::size_of::<CStageSliceHdr>();
        buffile_write_raw(out, (&shdr as *const CStageSliceHdr).cast(), sz)?;
        // SAFETY: `written_out` is writable.
        unsafe { *written_out = sz };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_stream_chunk(
    rb: *const CRowBuf,
    dels: *const CStageDel,
    ndels: c_int,
    out: *mut c_void,
    written_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `rb` is valid and `dels` holds `ndels` entries.
        let (rb_ref, del_s) = unsafe { (&*rb, raw_slice(dels, ndels.max(0) as usize)) };
        if rb_ref.n == 0 {
            // SAFETY: `written_out` is writable.
            unsafe { *written_out = 0 };
            return Ok(());
        }
        let mut raw = Vec::new();
        let mut comp_tmp = Vec::new();
        let mut payload = Vec::new();
        let hdr = encode_chunk(
            rb_ref,
            None,
            0,
            rb_ref.n.max(0) as usize,
            0,
            del_s,
            &mut raw,
            &mut comp_tmp,
            &mut payload,
        );
        let hsz = core::mem::size_of::<CStageChunkHdr>();
        buffile_write_raw(out, (&hdr as *const CStageChunkHdr).cast(), hsz)?;
        buffile_write_raw(out, payload.as_ptr(), payload.len())?;
        // SAFETY: `written_out` is writable.
        unsafe { *written_out = hsz + payload.len() };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_stream_end(
    out: *mut c_void,
    written_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let sentinel = CStageChunkHdr::default();
        let sz = core::mem::size_of::<CStageChunkHdr>();
        buffile_write_raw(out, (&sentinel as *const CStageChunkHdr).cast(), sz)?;
        // SAFETY: progress hook takes a scalar bool and `written_out` is writable.
        unsafe {
            sift_r3_stage_progress_spill(false);
            *written_out = sz;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_del_hash_build(
    ended: *const CPendDelRec,
    nended: c_int,
    out: *mut CStageDelHash,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let n = nended.max(0) as usize;
        let size = stage_del_hash_size(n);
        let slots_ptr = scope_alloc(size * 4, true)?.cast::<u32>();
        // SAFETY: `slots_ptr` holds `size` zeroed `u32` entries; `ended` holds `n` records.
        let (slots, recs) = unsafe { (raw_slice_mut(slots_ptr, size), raw_slice(ended, n)) };
        stage_del_hash_fill(slots, recs.len(), |i| recs[i].tid);
        // SAFETY: `out` is valid and writable.
        unsafe {
            *out = CStageDelHash {
                ended,
                slots: slots_ptr,
                mask: size - 1,
            };
        }
        Ok(())
    })
}
