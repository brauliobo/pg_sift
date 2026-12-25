//! Submodule `dict` of `granule_enc_str_ffi`.

use sift_granule::granule_algo::{
    assign_dict_row_codes, count_nonnull_under_limit, dict_lookup_exact, str_total_bytes,
};

use super::*;
use crate::r3_f2_gp_ffi::{raw_slice, raw_slice_mut};

fn str_total(col: &CColIn, n: c_int) -> u64 {
    if col.kind != SIFT_CELL_STR as i32 || col.slen.is_null() || n <= 0 {
        return 0;
    }
    let nu = n as usize;
    // SAFETY: `col.slen` and optional `col.isnull` hold `nu` entries.
    let (slens, isnull) = unsafe {
        (
            raw_slice(col.slen, nu),
            if col.isnull.is_null() {
                None
            } else {
                Some(raw_slice(col.isnull, nu))
            },
        )
    };
    str_total_bytes(slens, isnull)
}

pub(crate) fn chunk_str_wide_impl(col: &CColIn, n: c_int) -> bool {
    str_total(col, n) >= SIFT_CHUNK_WIDE_STR_MIN
}

pub(crate) fn chunk_put_inline_impl(
    s: &mut CStringInfoData,
    sp: *mut CChunkSplices,
    col: &CColIn,
    n: c_int,
    rf: &mut CChunkRef,
) -> Result<(), SiftError> {
    put_inline(s, sp, col.s, col.slen, col.isnull, n)?;
    rf.enc |= SIFT_CENC_STR_INLINE;
    Ok(())
}

#[inline]
unsafe fn splice_add(s: &CStringInfoData, sp: *mut CChunkSplices, p: *const c_char, len: u32) {
    // SAFETY: caller ensures `sp` has room for another `CChunkSplice`.
    unsafe {
        let idx = (*sp).n as usize;
        *(*sp).v.add(idx) = CChunkSplice {
            at: s.len as u32,
            len,
            p,
        };
        (*sp).n += 1;
        (*sp).bytes += len as u64;
    }
}

pub(crate) fn chunk_bytes_impl(
    s: &mut CStringInfoData,
    sp: *mut CChunkSplices,
    p: *const c_char,
    len: u32,
) -> Result<(), SiftError> {
    if sp.is_null() {
        sb_append_raw(s, p.cast::<u8>(), len as usize)
    } else {
        // SAFETY: `sp` is valid.
        unsafe { splice_add(s, sp, p, len) };
        Ok(())
    }
}

pub(crate) fn chunk_pad8_impl(
    s: &mut CStringInfoData,
    sp: *mut CChunkSplices,
) -> Result<(), SiftError> {
    if sp.is_null() {
        sb_pad8(s)
    } else {
        // SAFETY: `sp` is valid.
        let total = (s.len as u64).wrapping_add(unsafe { (*sp).bytes });
        let pad = (total.wrapping_neg() & 7) as u32;
        if pad > 0 {
            // SAFETY: `sp` is valid.
            unsafe { splice_add(s, sp, ptr::null(), pad) };
        }
        Ok(())
    }
}

fn dict_enc_adopt_impl(
    col: &CColIn,
    n: c_int,
    ad: *const CGranulePartDict,
) -> Result<*mut CR3DictEnc, SiftError> {
    if col.kind != SIFT_CELL_STR as i32
        || col.hint != SIFT_CHINT_AUTO
        || col.s.is_null()
        || ad.is_null()
    {
        return Ok(ptr::null_mut());
    }
    // SAFETY: `ad` is non-null.
    let ad = unsafe { &*ad };
    if ad.n == 0 {
        return Ok(ptr::null_mut());
    }
    let nu = n.max(0) as usize;
    let row_codes = scope_alloc_t::<u32>(nu.max(1), false)?;
    // SAFETY: `ad.off` holds `ad.n + 1` offsets into `ad.bytes`; `col` arrays and `row_codes` hold `nu` entries.
    let ok_all = unsafe {
        let off_s = raw_slice(ad.off, ad.n as usize + 1);
        let bytes_s = raw_slice(ad.bytes.cast::<u8>(), off_s[ad.n as usize] as usize);
        let s_arr = raw_slice(col.s, nu);
        let slen_arr = raw_slice(col.slen, nu);
        let nu_opt = if col.isnull.is_null() {
            None
        } else {
            Some(raw_slice(col.isnull, nu))
        };
        let rc_s = raw_slice_mut(row_codes, nu);
        let mut all_ok = true;
        for i in 0..nu {
            if nu_opt.is_some_and(|nv| nv[i]) {
                rc_s[i] = 0;
                continue;
            }
            let needle = slice_of(s_arr[i], slen_arr[i]);
            if let Some(code) = dict_lookup_exact(bytes_s, off_s, ad.n, needle) {
                rc_s[i] = code;
            } else {
                all_ok = false;
                break;
            }
        }
        all_ok
    };
    if !ok_all {
        // SAFETY: `row_codes` was allocated by `scope_alloc_t`.
        unsafe { scope_free(row_codes.cast()) };
        return Ok(ptr::null_mut());
    }
    let d = scope_alloc_t::<CR3DictEnc>(1, true)?;
    let dp = scope_alloc_t::<*const c_char>(ad.n as usize, false)?;
    let dlen = scope_alloc_t::<u32>(ad.n as usize, false)?;
    for j in 0..ad.n as usize {
        // SAFETY: `j < ad.n`.
        unsafe {
            let o0 = *ad.off.add(j);
            let o1 = *ad.off.add(j + 1);
            *dp.add(j) = ad.bytes.add(o0 as usize);
            *dlen.add(j) = o1 - o0;
        }
    }
    // SAFETY: `d` is valid.
    unsafe {
        (*d).n = ad.n;
        (*d).p = dp;
        (*d).len = dlen;
        (*d).row_codes = row_codes;
        (*d).nrows = n;
    }
    Ok(d)
}

fn dict_enc_build_impl(col: &CColIn, n: c_int) -> Result<*mut CR3DictEnc, SiftError> {
    if col.kind != SIFT_CELL_STR as i32 || col.hint != SIFT_CHINT_AUTO {
        return Ok(ptr::null_mut());
    }
    let nu = n.max(0) as usize;
    // SAFETY: `col.slen` and optional `col.isnull` hold `nu` entries.
    let (slens, isnull_opt) = unsafe {
        (
            raw_slice(col.slen, nu),
            if col.isnull.is_null() {
                None
            } else {
                Some(raw_slice(col.isnull, nu))
            },
        )
    };
    let Some(nn_u) = count_nonnull_under_limit(slens, isnull_opt, SIFT_DICT_ENTRY_MAX) else {
        return Ok(ptr::null_mut());
    };
    let nn = nn_u as c_int;
    let maxnd = sift_part_dict_max(nn as u64) as c_int;
    if maxnd == 0 {
        return Ok(ptr::null_mut());
    }
    let target = ((nn as u64).min(2 * SIFT_DICT_PART_MAX) * 2) as usize;
    let mut cap = 16usize;
    while cap < target {
        cap *= 2;
    }
    let mut code = vec![0u32; nn as usize];
    let mut first = vec![0i32; maxnd as usize + 1];
    let mut slot = vec![0i32; cap];
    let nd = dict_codes(
        col.s, col.slen, col.isnull, n, &mut code, &mut first, &mut slot, maxnd,
    );
    drop(slot);
    if nd <= 0 {
        return Ok(ptr::null_mut());
    }
    let ndu = nd as usize;
    let mut order: Vec<usize> = (0..ndu).collect();
    order.sort_by(|&a, &b| {
        let fa = first[a] as usize;
        let fb = first[b] as usize;
        // SAFETY: `fa, fb < n`.
        let sa = unsafe { slice_of(*col.s.add(fa), *col.slen.add(fa)) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sb = unsafe { slice_of(*col.s.add(fb), *col.slen.add(fb)) };
        sa.cmp(sb)
    });
    let d = scope_alloc_t::<CR3DictEnc>(1, true)?;
    let dp = scope_alloc_t::<*const c_char>(ndu, false)?;
    let dlen = scope_alloc_t::<u32>(ndu, false)?;
    let mut rank = vec![0u32; ndu];
    for (i, &ord) in order.iter().enumerate() {
        let row = first[ord] as usize;
        // SAFETY: `row < n`, `i < ndu`.
        unsafe {
            *dp.add(i) = *col.s.add(row);
            *dlen.add(i) = *col.slen.add(row);
        }
        rank[ord] = i as u32;
    }
    let row_codes = scope_alloc_t::<u32>(nu.max(1), false)?;
    // SAFETY: `row_codes` holds `nu` writable `u32`s.
    let rc_s = unsafe { raw_slice_mut(row_codes, nu) };
    assign_dict_row_codes(isnull_opt, &code, &rank, rc_s);
    // SAFETY: `d` is valid.
    unsafe {
        (*d).n = nd as u32;
        (*d).p = dp;
        (*d).len = dlen;
        (*d).row_codes = row_codes;
        (*d).nrows = n;
    }
    Ok(d)
}

fn chunk_put_spliced_impl(
    body: &mut CPartBuf,
    col: &CColIn,
    n: c_int,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    let mut s = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    let mut splices = vec![
        CChunkSplice {
            at: 0,
            len: 0,
            p: ptr::null(),
        };
        2 * n.max(0) as usize + 2
    ];
    let mut sp = CChunkSplices {
        v: splices.as_mut_ptr(),
        n: 0,
        _pad: 0,
        bytes: 0,
    };
    let r = (|| {
        sb_init(&mut s)?;
        chunk_put_unwrapped_impl(&mut s, &mut sp, col, n, rf, opt)?;
        if sp.bytes > (u32::MAX as u64) - (s.len as u64) {
            return Err(limit_err(
                format!(
                    "sift: a chunk of {} bytes exceeds 4 GiB",
                    sp.bytes + s.len as u64
                ),
                "Keep fewer or smaller values per row.",
            ));
        }
        let mut at: u32 = 0;
        for &entry in splices.iter().take(sp.n as usize) {
            let chunk_len = (entry.at - at) as u64;
            if chunk_len > 0 {
                crate::guard::host_try(|eb| {
                    // SAFETY: `s.data + at` has `chunk_len` bytes.
                    unsafe {
                        sift_r3_part_buf_append(body, s.data.add(at as usize).cast(), chunk_len, eb)
                    }
                })?;
            }
            if !entry.p.is_null() {
                if entry.len > 0 {
                    crate::guard::host_try(|eb| {
                        // SAFETY: `entry.p` has `entry.len` bytes.
                        unsafe {
                            sift_r3_part_buf_append(body, entry.p.cast(), entry.len as u64, eb)
                        }
                    })?;
                }
            } else if entry.len > 0 {
                crate::guard::host_try(|eb| {
                    // SAFETY: `sift_f2d_gran_part_buf_zero` is arena-safe and never longjmps.
                    unsafe { sift_f2d_gran_part_buf_zero(body, entry.len as u64, eb) }
                })?;
            }
            at = entry.at;
        }
        let rem = (s.len as u32 - at) as u64;
        if rem > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: `s.data + at` has `rem` bytes.
                unsafe { sift_r3_part_buf_append(body, s.data.add(at as usize).cast(), rem, eb) }
            })?;
        }
        Ok(())
    })();
    sb_free(&mut s);
    r
}

// ---- Non-throwing direct C exports ----

#[unsafe(no_mangle)]
pub extern "C" fn sift_part_dict_max(nn: u64) -> u32 {
    if nn < 64 {
        0
    } else {
        (nn * 35 / 100).min(SIFT_DICT_PART_MAX) as u32
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_find(d: *const CR3DictEnc, s: *const c_char, len: u32) -> u32 {
    // SAFETY: caller passes a valid `SiftDictEnc` and `len`-byte string.
    dict_find_impl(unsafe { &*d }, s, len)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_payload(col: *const CColIn, n: c_int) -> u64 {
    // SAFETY: caller passes a valid `SiftColIn` for `n` rows.
    let c = unsafe { &*col };
    let mut total = str_total(c, n);
    for i in 0..n as usize {
        total += xp_len(c, i) as u64;
    }
    total
}

// ---- Throwing entrypoints (invoked via thin C trampolines in r3_granule_pg.c) ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_put_str(
    s: *mut CStringInfoData,
    col: *const CColIn,
    n: c_int,
    nn: c_int,
    rf: *mut CChunkRef,
    opt: *const CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        chunk_put_str_impl(
            unsafe { &mut *s },
            unsafe { &*col },
            n,
            nn,
            unsafe { &mut *rf },
            unsafe { &*opt },
        )
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_dict_enc_adopt(
    col: *const CColIn,
    n: c_int,
    ad: *const CGranulePartDict,
    out: *mut *mut CR3DictEnc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let d = dict_enc_adopt_impl(unsafe { &*col }, n, ad)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = d };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_dict_enc_build(
    col: *const CColIn,
    n: c_int,
    out: *mut *mut CR3DictEnc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let d = dict_enc_build_impl(unsafe { &*col }, n)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = d };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_dict_code(
    d: *const CR3DictEnc,
    s: *const c_char,
    len: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let code = dict_code_impl(unsafe { &*d }, s, len)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = code };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_put_inline(
    s: *mut CStringInfoData,
    sp: *mut CChunkSplices,
    col: *const CColIn,
    n: c_int,
    rf: *mut CChunkRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        chunk_put_inline_impl(unsafe { &mut *s }, sp, unsafe { &*col }, n, unsafe {
            &mut *rf
        })
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_bytes(
    s: *mut CStringInfoData,
    sp: *mut CChunkSplices,
    p: *const c_char,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        chunk_bytes_impl(unsafe { &mut *s }, sp, p, len)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_pad8(
    s: *mut CStringInfoData,
    sp: *mut CChunkSplices,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        chunk_pad8_impl(unsafe { &mut *s }, sp)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_put_spliced(
    body: *mut CPartBuf,
    col: *const CColIn,
    n: c_int,
    rf: *mut CChunkRef,
    opt: *const CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        chunk_put_spliced_impl(
            unsafe { &mut *body },
            unsafe { &*col },
            n,
            unsafe { &mut *rf },
            unsafe { &*opt },
        )
    })
}

pub(crate) fn dict_find_impl(d: &CR3DictEnc, s: *const c_char, len: u32) -> u32 {
    // SAFETY: `s` has `len` readable bytes.
    let needle = unsafe { slice_of(s, len) };
    let mut lo = 0u32;
    let mut hi = d.n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < d.n`.
        let cand = unsafe { slice_of(*d.p.add(mid as usize), *d.len.add(mid as usize)) };
        match cand.cmp(needle) {
            Ordering::Equal => return mid,
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
        }
    }
    u32::MAX
}

pub(crate) fn dict_code_impl(d: &CR3DictEnc, s: *const c_char, len: u32) -> Result<u32, SiftError> {
    let code = dict_find_impl(d, s, len);
    if code == u32::MAX {
        return Err(invalid_err(
            "a string of a column is in the dictionary of its part",
        ));
    }
    Ok(code)
}

pub(crate) fn chunk_put_str_impl(
    s: &mut CStringInfoData,
    col: &CColIn,
    n: c_int,
    nn: c_int,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    let cold = tier_is_cold(opt.tier);
    let mut fixed = matches!(
        col.hint,
        SIFT_CHINT_UUID | SIFT_CHINT_NUM128 | SIFT_CHINT_INTERVAL
    );
    for i in 0..n as usize {
        if !fixed {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let is_null = !col.isnull.is_null() && unsafe { *col.isnull.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        fixed = is_null || unsafe { *col.slen.add(i) } == 16;
    }
    if !fixed && col.hint == SIFT_CHINT_VIEW {
        put_view(s, col.s, col.slen, col.isnull, n, nn)?;
        rf.enc |= SIFT_CENC_STR_VIEW;
        return Ok(());
    }
    if !opt.dict.is_null() && !fixed {
        // SAFETY: `opt.dict` points to a valid `SiftDictEnc`.
        let dict = unsafe { &*opt.dict.cast::<CR3DictEnc>() };
        let mut c = vec![0i64; nn as usize];
        let mut k = 0usize;
        for i in 0..n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
                let cd = if !col.dcode.is_null() {
                    // SAFETY: `col.dcode` has `n` entries.
                    unsafe { *col.dcode.add(i) }
                } else {
                    // SAFETY: `col.s` and `col.slen` have `n` entries.
                    dict_code_impl(dict, unsafe { *col.s.add(i) }, unsafe { *col.slen.add(i) })?
                };
                c[k] = cd as i64;
                k += 1;
            }
        }
        let _ = put_cc_ints_impl(s, c.as_ptr(), nn, opt)?;
        rf.enc |= SIFT_CENC_DICT_CODE | SIFT_ENC_PART_DICT;
        return Ok(());
    }
    if nn >= 8 {
        let mut code = vec![0u32; nn as usize];
        let (nd, first) = if cold {
            let maxnd = if fixed {
                (nn / 4).min(SIFT_DICT_MAX)
            } else {
                (nn * 35 / 100).min(SIFT_DICT_MAX)
            };
            let mut cap = 16usize;
            while cap < (nn as usize) * 2 {
                cap *= 2;
            }
            let mut first = vec![0i32; maxnd.max(0) as usize + 1];
            let mut slot = vec![0i32; cap];
            let nd = if maxnd > 0 {
                dict_codes(
                    col.s, col.slen, col.isnull, n, &mut code, &mut first, &mut slot, maxnd,
                )
            } else {
                -1
            };
            (nd, first)
        } else {
            let maxnd = (nn / 2).min(SIFT_DICT_HOT_MAX as c_int);
            let mut first = vec![0i32; maxnd.max(0) as usize + 1];
            let mut slot_hot = [0i32; 2 * SIFT_DICT_HOT_MAX];
            let nd = if fixed || maxnd == 0 {
                -1
            } else {
                dict_codes(
                    col.s,
                    col.slen,
                    col.isnull,
                    n,
                    &mut code,
                    &mut first,
                    &mut slot_hot,
                    maxnd,
                )
            };
            (nd, first)
        };
        if nd > 0 {
            let mut block_wins = false;
            let mut mods: u16 = 0;
            if cold && (nd as u64) * DICT_TRIAL_DIV > (nn as u64) {
                let mut dict_sb = crate::r3_f2_gp_ffi::granule_enc_ffi::sb_zeroed();
                let mut block_sb = crate::r3_f2_gp_ffi::granule_enc_ffi::sb_zeroed();
                let r = (|| {
                    sb_init(&mut dict_sb)?;
                    sb_init(&mut block_sb)?;
                    put_dict(&mut dict_sb, col.s, col.slen, &code, &first, nd, nn, opt)?;
                    mods = put_block(&mut block_sb, col.s, col.slen, col.isnull, n, nn, opt)?;
                    block_wins = (block_sb.len as u64) * 100 < (dict_sb.len as u64) * 95;
                    if block_wins {
                        sb_append_raw(s, block_sb.data.cast::<u8>(), block_sb.len as usize)
                    } else {
                        sb_append_raw(s, dict_sb.data.cast::<u8>(), dict_sb.len as usize)
                    }
                })();
                sb_free(&mut dict_sb);
                sb_free(&mut block_sb);
                r?;
            } else {
                put_dict(s, col.s, col.slen, &code, &first, nd, nn, opt)?;
            }
            rf.enc |= if block_wins {
                SIFT_CENC_STR_BLOCK | mods
            } else {
                SIFT_CENC_DICT_CODE
            };
            return Ok(());
        }
    }
    if !opt.fsst.is_null()
        && !fixed
        && nn > 0
        && (opt.tier == SIFT_TIER_COLD_L2 || opt.framed || opt.framed_large)
    {
        let mut part = crate::r3_f2_gp_ffi::granule_enc_ffi::sb_zeroed();
        let mut block = crate::r3_f2_gp_ffi::granule_enc_ffi::sb_zeroed();
        let r = (|| -> Result<bool, SiftError> {
            sb_init(&mut part)?;
            sb_init(&mut block)?;
            if put_part_fsst(&mut part, col, n, nn, opt)? {
                let mods = put_block(&mut block, col.s, col.slen, col.isnull, n, nn, opt)?;
                if fsst_beats_block(
                    part.len as usize,
                    block.len as usize,
                    opt.tier,
                    (mods & SIFT_ENC_FRAMED) != 0,
                ) {
                    sb_append_raw(s, part.data.cast::<u8>(), part.len as usize)?;
                    rf.enc |= SIFT_CENC_STR_FSST | SIFT_ENC_PART_DICT;
                } else {
                    sb_append_raw(s, block.data.cast::<u8>(), block.len as usize)?;
                    rf.enc |= SIFT_CENC_STR_BLOCK | mods;
                }
                return Ok(true);
            }
            Ok(false)
        })();
        sb_free(&mut part);
        sb_free(&mut block);
        if r? {
            return Ok(());
        }
    } else if !opt.fsst.is_null() && !fixed && nn > 0 && put_part_fsst(s, col, n, nn, opt)? {
        rf.enc |= SIFT_CENC_STR_FSST | SIFT_ENC_PART_DICT;
        return Ok(());
    }
    if fixed {
        if cold && (col.hint != SIFT_CHINT_UUID || uuid_clustered(col, n)) {
            put_halves(s, col.s, col.isnull, n, nn, opt)?;
            rf.enc |= SIFT_CENC_FIXED16;
        } else {
            for i in 0..n as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
                    // SAFETY: fixed-16 column strings have 16 bytes.
                    sb_append_raw(s, unsafe { *col.s.add(i) }.cast::<u8>(), 16)?;
                }
            }
            rf.enc |= fixed16_enc(col.hint);
        }
    } else if cold {
        rf.enc |= put_cold_strs(s, col, n, nn, opt)?;
    } else {
        chunk_put_inline_impl(s, ptr::null_mut(), col, n, rf)?;
    }
    Ok(())
}
