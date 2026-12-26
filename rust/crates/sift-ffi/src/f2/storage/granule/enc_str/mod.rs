//! Live C-ABI cutover replacing `src/col/granule/enc_str.c`.

pub mod dict;
#[allow(unused_imports)]
pub use dict::*;

use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::codec_policy::SiftCcPolicy;
use crate::f2d_storage_ffi::abi::{CColIn, CPartBuf};
use crate::f2d_storage_ffi::granule_abi::{
    CChunkOpts, CChunkRef, CGranulePartDict, CStringInfoData, SIFT_FRAME_ROWS,
    SIFT_FSST_CHECKPOINT_MAGIC, SIFT_FSST_CHECKPOINT_ROWS, SIFT_FSST_SIZE,
    sift_f2d_gran_part_buf_zero,
};
use crate::f2d_storage_ffi::granule_frame_ffi::sift_rs_frames_put;
use crate::flip3_f2_storage::codec_blob_ffi::sift_rs_cc_encode_strs;
use crate::r3_f2_gp_ffi::granule_abi::{
    CChunkSplice, CChunkSplices, CR3DictEnc, SIFT_CELL_STR, SIFT_CENC_DICT_CODE, SIFT_CENC_FIXED16,
    SIFT_CENC_INTERVAL16, SIFT_CENC_NUM128, SIFT_CENC_STR_BLOCK, SIFT_CENC_STR_FSST,
    SIFT_CENC_STR_INLINE, SIFT_CENC_STR_VIEW, SIFT_CENC_UUID16, SIFT_CHINT_AUTO,
    SIFT_CHINT_INTERVAL, SIFT_CHINT_NUM128, SIFT_CHINT_UUID, SIFT_CHINT_VIEW,
    SIFT_CHUNK_WIDE_STR_MIN, SIFT_DICT_PART_MAX, SIFT_ENC_FRAMED, SIFT_ENC_PART_DICT,
    SIFT_TIER_COLD_L2, col_in_xplen, sift_fsst_encode, sift_fsst_train, sift_r3_alloc_aligned,
    sift_r3_fsst_put_table_try, sift_r3_part_buf_append, sift_r3_sb_char, tier_is_cold,
};
use crate::r3_f2_gp_ffi::granule_enc_ffi::{
    cc_blob_put_impl, cc_policy_tier_impl, chunk_put_unwrapped_impl, put_cc_ints_impl, sb_append,
    sb_append_raw, sb_free, sb_init, sb_pad8,
};
use crate::r3_f2_gp_ffi::{
    MAX_ALLOC_SIZE, err_from_buf, invalid_err, limit_err, scope_alloc, scope_alloc_huge,
    scope_alloc_t, scope_free,
};

const SIFT_FSST_MIN_BYTES: u64 = 4096;
const SIFT_FSST_AVG_MAX: u64 = 64;
const SIFT_FSST_MAX_PERMILLE: u32 = 800;
const SIFT_FSST_RAW_MAX: u64 = ((MAX_ALLOC_SIZE - 1) / 2) as u64;
const SIFT_DICT_MAX: c_int = 65536;
const SIFT_DICT_ENTRY_MAX: u32 = 1024;
const SIFT_DICT_HOT_MAX: usize = 256;
const DICT_TRIAL_DIV: u64 = 8;
const UUID_PROBE_ROWS: c_int = 64;
const UUID_PREFIX_MAX: usize = 8;

#[inline]
pub(crate) fn xp_len(col: &CColIn, i: usize) -> u32 {
    let xp = col_in_xplen(col);
    if xp.is_null() {
        0
    } else {
        // SAFETY: `xplen` has `n` entries when non-null.
        unsafe { *xp.add(i) }
    }
}

#[inline]
unsafe fn slice_of<'a>(p: *const c_char, len: u32) -> &'a [u8] {
    if len == 0 || p.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `p` has `len` readable bytes.
        unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) }
    }
}

fn cc_encode_strs_to_sb(
    out: &mut CStringInfoData,
    off: *const u32,
    bytes: *const c_char,
    n: u32,
    pol: &SiftCcPolicy,
    cdict: *const c_void,
) -> Result<bool, SiftError> {
    let mut used_dict = false;
    let mut ptr_out: *mut u8 = ptr::null_mut();
    let mut len_out: usize = 0;
    let mut cap_out: usize = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_cc_encode_strs` is a pure Rust FFI function.
    let st = unsafe {
        sift_rs_cc_encode_strs(
            off,
            bytes,
            n,
            pol,
            ptr::null_mut(),
            cdict,
            &mut used_dict,
            &mut ptr_out,
            &mut len_out,
            &mut cap_out,
            &mut eb,
        )
    };
    // SAFETY: appends encoded string buffer and frees `ptr_out`.
    unsafe {
        crate::r3_f2_gp_ffi::granule_enc_ffi::finish_cc_encode_buf(
            out, st, ptr_out, len_out, cap_out, &eb,
        )?;
    }
    Ok(used_dict)
}

pub(crate) fn dict_codes(
    p: *const *const c_char,
    len: *const u32,
    isnull: *const bool,
    n: c_int,
    code: &mut [u32],
    first: &mut [c_int],
    slot: &mut [c_int],
    maxnd: c_int,
) -> c_int {
    let cap = slot.len();
    slot.fill(-1);
    let mut nd: c_int = 0;
    let mut k = 0usize;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !isnull.is_null() && unsafe { *isnull.add(i) } {
            continue;
        }
        // SAFETY: `p` and `len` have `n` entries.
        let pi = unsafe { *p.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let li = unsafe { *len.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let si = unsafe { slice_of(pi, li) };
        // SAFETY: `sift_host_hash_bytes` never longjmps.
        let h =
            unsafe { crate::c_host::sift_host_hash_bytes(pi.cast::<u8>(), li as usize) } as usize;
        let mut at = h & (cap - 1);
        while slot[at] >= 0 {
            let f = first[slot[at] as usize] as usize;
            // SAFETY: `f < n`.
            let pf = unsafe { *p.add(f) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let lf = unsafe { *len.add(f) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if lf == li && unsafe { slice_of(pf, lf) } == si {
                break;
            }
            at = (at + 1) & (cap - 1);
        }
        if slot[at] < 0 {
            if nd >= maxnd {
                return -1;
            }
            first[nd as usize] = i as c_int;
            slot[at] = nd;
            nd += 1;
        }
        code[k] = slot[at] as u32;
        k += 1;
    }
    nd
}

pub(crate) fn put_dict(
    s: &mut CStringInfoData,
    p: *const *const c_char,
    len: *const u32,
    code: &[u32],
    first: &[c_int],
    nd: c_int,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    let ndu = nd as usize;
    let mut order: Vec<usize> = (0..ndu).collect();
    order.sort_by(|&a, &b| {
        let fa = first[a] as usize;
        let fb = first[b] as usize;
        // SAFETY: `fa, fb < n`.
        let sa = unsafe { slice_of(*p.add(fa), *len.add(fa)) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sb = unsafe { slice_of(*p.add(fb), *len.add(fb)) };
        sa.cmp(sb)
    });
    let mut rank = vec![0usize; ndu];
    for (d, &ord) in order.iter().enumerate() {
        rank[ord] = d;
    }
    let mut off = vec![0u32; ndu + 1];
    let mut bytes = crate::r3_f2_gp_ffi::granule_enc_ffi::sb_zeroed();
    let mut blob = crate::r3_f2_gp_ffi::granule_enc_ffi::sb_zeroed();
    let mut c = vec![0i64; nn as usize];
    let res = (|| {
        sb_init(&mut bytes)?;
        sb_init(&mut blob)?;
        for (d, &ord) in order.iter().enumerate() {
            let f = first[ord] as usize;
            // SAFETY: `f < n`.
            let sp = unsafe { *p.add(f) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let sl = unsafe { *len.add(f) } as usize;
            sb_append_raw(&mut bytes, sp.cast::<u8>(), sl)?;
            off[d + 1] = bytes.len as u32;
        }
        let mut pol = SiftCcPolicy {
            mode: 0,
            alg: 0,
            level: 0,
            explicit_encs: 0,
            encs: 0,
            fast_decode: 0,
        };
        cc_policy_tier_impl(&mut pol, opt.tier, opt.alg);
        let _ = cc_encode_strs_to_sb(
            &mut blob,
            off.as_ptr(),
            bytes.data,
            nd as u32,
            &pol,
            ptr::null(),
        )?;
        let hdr: [u32; 2] = [nd as u32, 0];
        sb_append_raw(s, hdr.as_ptr().cast::<u8>(), 8)?;
        let _ = cc_blob_put_impl(s, &blob)?;
        for i in 0..nn as usize {
            c[i] = rank[code[i] as usize] as i64;
        }
        let _ = put_cc_ints_impl(s, c.as_ptr(), nn, opt)?;
        Ok(())
    })();
    sb_free(&mut bytes);
    sb_free(&mut blob);
    res
}

pub(crate) fn put_inline(
    s: &mut CStringInfoData,
    sp: *mut CChunkSplices,
    p: *const *const c_char,
    len: *const u32,
    isnull: *const bool,
    n: c_int,
) -> Result<(), SiftError> {
    let mut off: u32 = 0;
    sb_append(s, &off.to_ne_bytes())?;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if isnull.is_null() || !unsafe { *isnull.add(i) } {
            // SAFETY: `len` has `n` entries.
            off = off.wrapping_add(unsafe { *len.add(i) });
            sb_append(s, &off.to_ne_bytes())?;
        }
    }
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if isnull.is_null() || !unsafe { *isnull.add(i) } {
            // SAFETY: `p` and `len` have `n` entries.
            chunk_bytes_impl(s, sp, unsafe { *p.add(i) }, unsafe { *len.add(i) })?;
        }
    }
    chunk_pad8_impl(s, sp)
}

#[repr(C)]
struct BlockFrames {
    off: *const u32,
    bytes: *const c_char,
    pol: *const SiftCcPolicy,
}

unsafe extern "C" fn put_block_frame_cb(
    frame: *mut CStringInfoData,
    first: c_int,
    cnt: c_int,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to `BlockFrames` on caller stack.
    let bf = unsafe { &*arg.cast::<BlockFrames>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let base_off = unsafe { *bf.off.add(first as usize) };
    let mut off = vec![0u32; cnt as usize + 1];
    for (i, slot) in off.iter_mut().enumerate() {
        // SAFETY: `first + i <= nn`.
        *slot = unsafe { *bf.off.add(first as usize + i) } - base_off;
    }
    let mut blob = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    if sb_init(&mut blob).is_ok() {
        // SAFETY: `bf.pol` and `bf.bytes + base_off` are valid.
        if cc_encode_strs_to_sb(
            &mut blob,
            off.as_ptr(),
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { bf.bytes.add(base_off as usize) },
            cnt as u32,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*bf.pol },
            ptr::null(),
        )
        .is_ok()
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let _ = cc_blob_put_impl(unsafe { &mut *frame }, &blob);
        }
    }
    sb_free(&mut blob);
}

pub(crate) fn put_block(
    s: &mut CStringInfoData,
    p: *const *const c_char,
    len: *const u32,
    isnull: *const bool,
    n: c_int,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<u16, SiftError> {
    let mut off = vec![0u32; nn as usize + 1];
    let mut total: u64 = 0;
    let mut k = 0usize;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if isnull.is_null() || !unsafe { *isnull.add(i) } {
            // SAFETY: `len` has `n` entries.
            total += unsafe { *len.add(i) } as u64;
            k += 1;
            off[k] = total as u32;
        }
    }
    let max_ok = if opt.framed {
        total <= u32::MAX as u64
    } else {
        total < MAX_ALLOC_SIZE as u64
    };
    if !max_ok {
        return Err(invalid_err(format!("string block has {total} bytes")));
    }
    let alloc_sz = (total as usize).max(1);
    let bytes = if opt.framed && total >= MAX_ALLOC_SIZE as u64 {
        scope_alloc_huge(alloc_sz)?.cast::<c_char>()
    } else {
        scope_alloc(alloc_sz, false)?.cast::<c_char>()
    };
    let mut k2 = 0usize;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if isnull.is_null() || !unsafe { *isnull.add(i) } {
            // SAFETY: `p[i]` has `len[i]` bytes and `off[k2] + len[i] <= total`.
            let sl = unsafe { *len.add(i) } as usize;
            if sl > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    ptr::copy_nonoverlapping(
                        (*p.add(i)).cast::<u8>(),
                        bytes.cast::<u8>().add(off[k2] as usize),
                        sl,
                    );
                }
            }
            k2 += 1;
        }
    }
    let mut pol = SiftCcPolicy {
        mode: 0,
        alg: 0,
        level: 0,
        explicit_encs: 0,
        encs: 0,
        fast_decode: 0,
    };
    cc_policy_tier_impl(&mut pol, opt.tier, opt.alg);

    let res: Result<u16, SiftError> = (|| {
        if opt.framed {
            let mut bf = BlockFrames {
                off: off.as_ptr(),
                bytes: bytes.cast_const(),
                pol: &pol,
            };
            crate::guard::host_try(|eb| {
                // SAFETY: `sift_rs_frames_put` calls `put_block_frame_cb`.
                unsafe {
                    sift_rs_frames_put(
                        s,
                        nn,
                        put_block_frame_cb,
                        (&mut bf as *mut BlockFrames).cast(),
                        eb,
                    )
                }
            })?;
            return Ok(SIFT_ENC_FRAMED);
        }
        let mut blob = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        sb_init(&mut blob)?;
        let mut mods: u16 = 0;
        let r2: Result<u16, SiftError> = (|| {
            let _ = cc_encode_strs_to_sb(
                &mut blob,
                off.as_ptr(),
                bytes.cast_const(),
                nn as u32,
                &pol,
                ptr::null(),
            )?;
            if !opt.cdict.is_null() {
                let mut zblob = CStringInfoData {
                    data: ptr::null_mut(),
                    len: 0,
                    maxlen: 0,
                    cursor: 0,
                    pad: 0,
                };
                sb_init(&mut zblob)?;
                let zr = cc_encode_strs_to_sb(
                    &mut zblob,
                    off.as_ptr(),
                    bytes.cast_const(),
                    nn as u32,
                    &pol,
                    opt.cdict,
                );
                match zr {
                    Ok(used) if used && zblob.len < blob.len => {
                        sb_free(&mut blob);
                        blob = zblob;
                        mods = SIFT_ENC_PART_DICT;
                    }
                    Ok(_) => sb_free(&mut zblob),
                    Err(e) => {
                        sb_free(&mut zblob);
                        return Err(e);
                    }
                }
            }
            if opt.framed_large && nn >= (SIFT_FRAME_ROWS * 2) as c_int && total >= 16384 {
                let mut framed = CStringInfoData {
                    data: ptr::null_mut(),
                    len: 0,
                    maxlen: 0,
                    cursor: 0,
                    pad: 0,
                };
                sb_init(&mut framed)?;
                let mut bf = BlockFrames {
                    off: off.as_ptr(),
                    bytes: bytes.cast_const(),
                    pol: &pol,
                };
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: `sift_rs_frames_put` calls `put_block_frame_cb`.
                let st = unsafe {
                    sift_rs_frames_put(
                        &mut framed,
                        nn,
                        put_block_frame_cb,
                        (&mut bf as *mut BlockFrames).cast(),
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    sb_free(&mut framed);
                    return Err(err_from_buf(st, &eb));
                }
                if (framed.len as u64) * 100 <= ((blob.len as u64) + 8) * 115 {
                    let ar = sb_append_raw(s, framed.data.cast::<u8>(), framed.len as usize);
                    sb_free(&mut framed);
                    ar?;
                    return Ok(SIFT_ENC_FRAMED);
                }
                sb_free(&mut framed);
            }
            let _ = cc_blob_put_impl(s, &blob)?;
            Ok(mods)
        })();
        sb_free(&mut blob);
        r2
    })();

    // SAFETY: `bytes` was allocated by `scope_alloc` or `scope_alloc_huge`.
    unsafe { scope_free(bytes.cast()) };
    res
}

fn put_fsst_payload(
    s: &mut CStringInfoData,
    hdr: [u32; 2],
    coded: &[i64],
    enc: *const u8,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    sb_append_raw(s, hdr.as_ptr().cast::<u8>(), 8)?;
    let _ = put_cc_ints_impl(s, coded.as_ptr(), nn, opt)?;
    sb_append_raw(s, enc, hdr[1] as usize)?;
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_r3_sb_char` is arena-safe and never longjmps.
        unsafe { sift_r3_sb_char(s, 0, eb) }
    })?;
    sb_pad8(s)?;
    if (nn as u32) > SIFT_FSST_CHECKPOINT_ROWS {
        let magic = SIFT_FSST_CHECKPOINT_MAGIC;
        sb_append(s, &magic.to_ne_bytes())?;
        let mut at: u32 = 0;
        for (k, &cl) in coded.iter().enumerate().take(nn as usize) {
            if k > 0 && (k as u32).is_multiple_of(SIFT_FSST_CHECKPOINT_ROWS) {
                sb_append(s, &at.to_ne_bytes())?;
            }
            at = at.wrapping_add(cl as u32);
        }
        sb_pad8(s)?;
    }
    Ok(())
}

pub(crate) fn put_fsst(
    s: &mut CStringInfoData,
    col: &CColIn,
    n: c_int,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<bool, SiftError> {
    let mut p = vec![ptr::null::<c_char>(); nn as usize];
    let mut len = vec![0u32; nn as usize];
    let mut raw: u64 = 0;
    let mut k = 0usize;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
            // SAFETY: `col.s` and `col.slen` have `n` entries.
            let sp = unsafe { *col.s.add(i) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let sl = unsafe { *col.slen.add(i) };
            p[k] = sp;
            len[k] = sl;
            raw += sl as u64;
            k += 1;
        }
    }
    if raw < SIFT_FSST_MIN_BYTES || raw >= SIFT_FSST_AVG_MAX * (nn as u64) {
        return Ok(false);
    }
    let t = scope_alloc(SIFT_FSST_SIZE, false)?;
    let mut permille = 0u32;
    // SAFETY: `t` has `SIFT_FSST_SIZE` bytes; `sift_fsst_train` never longjmps.
    unsafe { sift_fsst_train(t, p.as_ptr(), len.as_ptr(), nn, &mut permille) };
    if permille > SIFT_FSST_MAX_PERMILLE {
        // SAFETY: `t` was allocated by `scope_alloc`.
        unsafe { scope_free(t) };
        return Ok(false);
    }
    let enc = match scope_alloc(2 * raw as usize + 1, false) {
        Ok(e) => e.cast::<u8>(),
        Err(e) => {
            // SAFETY: `t` was allocated by `scope_alloc`.
            unsafe { scope_free(t) };
            return Err(e);
        }
    };
    let mut coded = vec![0i64; nn as usize];
    let mut total: u32 = 0;
    for idx in 0..nn as usize {
        // SAFETY: `enc` has `2 * raw + 1` bytes.
        let cl = unsafe { sift_fsst_encode(t, p[idx], len[idx], enc.add(total as usize)) };
        coded[idx] = cl as i64;
        total += cl;
    }
    let r = (|| {
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_r3_fsst_put_table_try` is arena-safe and never longjmps.
            unsafe { sift_r3_fsst_put_table_try(s, t, eb) }
        })?;
        put_fsst_payload(s, [raw as u32, total], &coded, enc, nn, opt)
    })();
    // SAFETY: `enc` and `t` were allocated by `scope_alloc`.
    unsafe {
        scope_free(enc.cast());
        scope_free(t);
    }
    r?;
    Ok(true)
}

#[inline]
pub(crate) fn fsst_beats_block(
    fsst_len: usize,
    block_len: usize,
    tier: c_int,
    block_framed: bool,
) -> bool {
    if tier == SIFT_TIER_COLD_L2 {
        if block_framed {
            (fsst_len as u64) * 100 <= (block_len as u64) * 105
        } else {
            fsst_len <= block_len
        }
    } else {
        block_len * 4 > fsst_len * 3
    }
}

pub(crate) fn put_cold_strs(
    s: &mut CStringInfoData,
    col: &CColIn,
    n: c_int,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<u16, SiftError> {
    let mut block = crate::r3_f2_gp_ffi::granule_enc_ffi::sb_zeroed();
    let mut fsst = crate::r3_f2_gp_ffi::granule_enc_ffi::sb_zeroed();
    let r = (|| {
        sb_init(&mut block)?;
        sb_init(&mut fsst)?;
        let mods = put_block(&mut block, col.s, col.slen, col.isnull, n, nn, opt)?;
        let use_fsst = opt.alg >= 0
            && put_fsst(&mut fsst, col, n, nn, opt)?
            && fsst_beats_block(
                fsst.len as usize,
                block.len as usize,
                opt.tier,
                (mods & SIFT_ENC_FRAMED) != 0,
            );
        if use_fsst {
            sb_append_raw(s, fsst.data.cast::<u8>(), fsst.len as usize)?;
            Ok(SIFT_CENC_STR_FSST)
        } else {
            sb_append_raw(s, block.data.cast::<u8>(), block.len as usize)?;
            Ok(SIFT_CENC_STR_BLOCK | mods)
        }
    })();
    sb_free(&mut block);
    sb_free(&mut fsst);
    r
}

pub(crate) fn put_part_fsst(
    s: &mut CStringInfoData,
    col: &CColIn,
    n: c_int,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<bool, SiftError> {
    let mut raw: u64 = 0;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
            // SAFETY: `col.slen` has `n` entries.
            raw += unsafe { *col.slen.add(i) } as u64;
        }
    }
    if raw > SIFT_FSST_RAW_MAX {
        return Ok(false);
    }
    let mut coded = vec![0i64; nn as usize];
    let enc = scope_alloc(2 * raw as usize + 1, false)?.cast::<u8>();
    let mut total: u32 = 0;
    let mut k = 0usize;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
            // SAFETY: `opt.fsst` is non-null; `enc` has `2 * raw + 1` bytes.
            let cl = unsafe {
                sift_fsst_encode(
                    opt.fsst,
                    *col.s.add(i),
                    *col.slen.add(i),
                    enc.add(total as usize),
                )
            };
            coded[k] = cl as i64;
            total += cl;
            k += 1;
        }
    }
    let pays = (total as u64) * 100 <= raw * 92;
    let r = if pays {
        put_fsst_payload(s, [raw as u32, total], &coded, enc, nn, opt)
    } else {
        Ok(())
    };
    // SAFETY: `enc` was allocated by `scope_alloc`.
    unsafe { scope_free(enc.cast()) };
    r?;
    Ok(pays)
}

pub(crate) fn put_view(
    s: &mut CStringInfoData,
    p: *const *const c_char,
    len: *const u32,
    isnull: *const bool,
    n: c_int,
    nn: c_int,
) -> Result<(), SiftError> {
    let vbytes = (nn as usize) * 16;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_alloc_aligned` is arena-safe and never longjmps.
    let views = unsafe { sift_r3_alloc_aligned(vbytes.max(16), 16, &mut eb) }.cast::<u8>();
    if views.is_null() {
        return Err(err_from_buf(
            crate::r3_f2_gp_ffi::status_from_eb(&eb, SiftStatus::ErrOom),
            &eb,
        ));
    }
    // SAFETY: `views` has `vbytes` bytes.
    unsafe { ptr::write_bytes(views, 0, vbytes) };
    let mut heap = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    let r = (|| {
        sb_init(&mut heap)?;
        let mut k = 0usize;
        for i in 0..n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !isnull.is_null() && unsafe { *isnull.add(i) } {
                continue;
            }
            // SAFETY: `p` and `len` have `n` entries.
            let sp = unsafe { *p.add(i) }.cast::<u8>();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let sl = unsafe { *len.add(i) };
            // SAFETY: `k < nn`.
            let dst = unsafe { views.add(k * 16) };
            k += 1;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(sl.to_ne_bytes().as_ptr(), dst, 4);
                let pfx = (sl as usize).min(4);
                if pfx > 0 {
                    ptr::copy_nonoverlapping(sp, dst.add(4), pfx);
                }
                if sl <= 12 {
                    if sl > 4 {
                        ptr::copy_nonoverlapping(sp.add(4), dst.add(8), (sl - 4) as usize);
                    }
                } else {
                    let off = heap.len as u64;
                    ptr::copy_nonoverlapping(off.to_ne_bytes().as_ptr(), dst.add(8), 8);
                    sb_append_raw(&mut heap, sp, sl as usize)?;
                }
            }
        }
        sb_append_raw(s, views, vbytes)?;
        sb_append_raw(s, heap.data.cast::<u8>(), heap.len as usize)?;
        sb_pad8(s)
    })();
    sb_free(&mut heap);
    // SAFETY: `views` was allocated by `sift_r3_alloc_aligned`.
    unsafe { scope_free(views.cast()) };
    r
}

#[inline]
pub(crate) fn fixed16_enc(hint: u8) -> u16 {
    match hint {
        SIFT_CHINT_UUID => SIFT_CENC_UUID16,
        SIFT_CHINT_NUM128 => SIFT_CENC_NUM128,
        _ => SIFT_CENC_INTERVAL16,
    }
}

pub(crate) fn put_halves(
    s: &mut CStringInfoData,
    p: *const *const c_char,
    isnull: *const bool,
    n: c_int,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    let mut lane = vec![0i64; nn as usize];
    for h in 0..2usize {
        let mut k = 0usize;
        for i in 0..n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if isnull.is_null() || !unsafe { *isnull.add(i) } {
                let mut b = [0u8; 8];
                // SAFETY: caller verified every non-null string has length 16.
                unsafe {
                    ptr::copy_nonoverlapping(
                        (*p.add(i)).cast::<u8>().add(8 * h),
                        b.as_mut_ptr(),
                        8,
                    );
                }
                lane[k] = i64::from_ne_bytes(b);
                k += 1;
            }
        }
        let _ = put_cc_ints_impl(s, lane.as_ptr(), nn, opt)?;
    }
    Ok(())
}

pub(crate) fn uuid_clustered(col: &CColIn, n: c_int) -> bool {
    let mut seen = [0u32; UUID_PREFIX_MAX];
    let mut ns = 0usize;
    let mut probed = 0;
    let step = (n / UUID_PROBE_ROWS).max(1);
    let mut i = 0;
    while i < n && probed < UUID_PROBE_ROWS {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !col.isnull.is_null() && unsafe { *col.isnull.add(i as usize) } {
            i += step;
            continue;
        }
        probed += 1;
        let mut tb = [0u8; 4];
        // SAFETY: fixed-16 column strings have 16 bytes.
        unsafe {
            ptr::copy_nonoverlapping((*col.s.add(i as usize)).cast::<u8>(), tb.as_mut_ptr(), 4)
        };
        let top = u32::from_ne_bytes(tb);
        let mut k = 0;
        while k < ns && seen[k] != top {
            k += 1;
        }
        if k == ns {
            if ns == UUID_PREFIX_MAX {
                return false;
            }
            seen[ns] = top;
            ns += 1;
        }
        i += step;
    }
    probed > 0
}
