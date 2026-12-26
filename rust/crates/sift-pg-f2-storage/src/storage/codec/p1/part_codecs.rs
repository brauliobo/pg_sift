//! Live C-ABI cutover replacing `src/col/granule/part/codecs.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{
    sift_host_check_interrupts, sift_host_colz_available, sift_host_colz_bound, sift_host_limit_get,
};
use crate::f2::storage::abi::base::{CColIn, CColPromo};
use crate::f2::storage::abi::granule::{
    CGranulePartDict, CPartDicts, CStringInfoData, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_ZSTD,
    SIFT_FSST_SIZE, SIFT_PROMO_NONE,
};
use crate::f2::storage::abi::granule_gp::{
    CR3DictEnc, SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD, SIFT_CELL_STR, SIFT_CHINT_AUTO,
    SIFT_GRANULE_ROWS, SIFT_TIER_COLD_L2, host_colz_compress, sift_fsst_encode, sift_fsst_train,
    sift_r3_fsst_put_table_try, sift_r3_mcxt_current, sift_r3_mcxt_switch,
};
use crate::f2::storage::codec::p1::{
    CPartCodecs, SIFT_ZSTD_DICT_MIN_BYTES, SIFT_ZSTD_DICT_SAMPLE_CAP, SIFT_ZSTD_L2_LEVEL,
    sift_r3_p1_cdict_disown, sift_r3_p1_cdict_in, sift_r3_p1_zstd_compress_zdict,
    sift_r3_p1_zstd_train_dict,
};
use crate::f2::storage::common::{err_from_buf, scope_alloc, scope_free};
use crate::f2::storage::granule::enc::{sb_free, sb_init};
use crate::f2::storage::l0::rowbuf::{CRows, SIFT_CHINT_ASTEXT, sift_r3_rb_ctx_delete};

const SIFT_CODEC_SAMPLE_STRS: usize = 2048;
const SIFT_CODEC_SAMPLE_BYTES: u64 = 32768;
const SIFT_CODEC_MIN_BYTES: u64 = 4096;
const SIFT_CODEC_MIN_STRS: u64 = 64;
const SIFT_CODEC_SMALL_BYTES: u64 = 8192;
const SIFT_CODEC_FSST_AVG_MAX: u64 = 64;
const SIFT_CODEC_FSST_MAX_PCT: u64 = 82;
const SIFT_CODEC_FSST_ADOPT_PCT: u64 = 85;
const SIFT_CODEC_ZSTD_MIN_BYTES: u64 = 32768;
const SIFT_CODEC_ZSTD_PROBE: usize = 16384;
const SIFT_CODEC_ZSTD_ADOPT_PCT: u64 = 94;

struct StrSample {
    p: Vec<*const c_char>,
    len: Vec<u32>,
    bytes: u64,
    total_nn: u64,
    total_bytes: u64,
}

#[inline]
fn sampled(col: &CColIn, i: usize, cap: u32) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *col.slen.add(i) }.min(cap)
}

fn take_sample(col: &CColIn, n: usize) -> StrSample {
    let mut total_nn = 0u64;
    let mut total_bytes = 0u64;
    for i in 0..n {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
            total_nn += 1;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            total_bytes += unsafe { *col.slen.add(i) } as u64;
        }
    }
    let stride = (total_nn / SIFT_CODEC_SAMPLE_STRS as u64).max(1);
    let cap = (total_nn as usize).min(SIFT_CODEC_SAMPLE_STRS);
    let mut p = Vec::with_capacity(cap);
    let mut len = Vec::with_capacity(cap);
    let mut bytes = 0u64;
    let mut seen = 0u64;
    for i in 0..n {
        if p.len() >= SIFT_CODEC_SAMPLE_STRS || bytes >= SIFT_CODEC_SAMPLE_BYTES {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
            let s = seen;
            seen += 1;
            if !s.is_multiple_of(stride) {
                continue;
            }
            push_sampled_str(col, i, &mut p, &mut len, &mut bytes);
        }
    }
    StrSample {
        p,
        len,
        bytes,
        total_nn,
        total_bytes,
    }
}

fn push_sampled_str(
    col: &CColIn,
    i: usize,
    p: &mut Vec<*const c_char>,
    len: &mut Vec<u32>,
    bytes: &mut u64,
) {
    let sl = sampled(col, i, SIFT_CODEC_SAMPLE_BYTES as u32);
    // SAFETY: `i < n` within `col.s`.
    p.push(unsafe { *col.s.add(i) });
    len.push(sl);
    *bytes += sl as u64;
}

fn take_run(col: &CColIn, n: usize) -> StrSample {
    let cap = n.min(SIFT_CODEC_SAMPLE_STRS);
    let mut p = Vec::with_capacity(cap);
    let mut len = Vec::with_capacity(cap);
    let mut bytes = 0u64;
    for i in 0..n {
        if p.len() >= SIFT_CODEC_SAMPLE_STRS || bytes >= SIFT_CODEC_SAMPLE_BYTES {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
            push_sampled_str(col, i, &mut p, &mut len, &mut bytes);
        }
    }
    StrSample {
        p,
        len,
        bytes,
        total_nn: 0,
        total_bytes: 0,
    }
}

fn coded_bytes(t: *const c_void, sm: &StrSample) -> u64 {
    let longest = sm.len.iter().copied().max().unwrap_or(0) as usize;
    let mut buf = vec![0u8; 2 * longest + 1];
    let mut coded = 0u64;
    for (&sp, &sl) in sm.p.iter().zip(sm.len.iter()) {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        coded += unsafe { sift_fsst_encode(t, sp, sl, buf.as_mut_ptr()) } as u64;
    }
    coded
}

fn block_bytes(sm: &StrSample, tier: c_int, alg: c_int) -> u64 {
    let mut raw = Vec::with_capacity((sm.bytes as usize).max(1));
    for (&sp, &sl) in sm.p.iter().zip(sm.len.iter()) {
        if sl > 0 {
            // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
            let slc = unsafe { core::slice::from_raw_parts(sp.cast::<u8>(), sl as usize) };
            raw.extend_from_slice(slc);
        }
    }
    let algs = [
        if alg > 0 {
            alg
        } else {
            SIFT_CC_ALG_ZSTD as c_int
        },
        if alg == 0 && tier != SIFT_TIER_COLD_L2 {
            SIFT_CC_ALG_LZ4 as c_int
        } else {
            0
        },
    ];
    let mut best = 0usize;
    if alg >= 0 {
        for &a in &algs {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            if a > 0 && unsafe { sift_host_colz_available(a as u8) } {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let cap = unsafe { sift_host_colz_bound(a as u8, raw.len()) };
                let mut out = vec![0u8; cap.max(1)];
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let z = unsafe {
                    host_colz_compress(
                        a,
                        0,
                        raw.as_ptr().cast(),
                        raw.len(),
                        out.as_mut_ptr().cast(),
                        cap,
                    )
                };
                if z > 0 && (best == 0 || z < best) {
                    best = z;
                }
            }
        }
    }
    if best > 0 { best as u64 } else { sm.bytes }
}

fn adopted(adopt: *const CPartDicts, col: c_int, kind: c_int) -> *const CGranulePartDict {
    if adopt.is_null() {
        return ptr::null();
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let a = unsafe { &*adopt };
    for i in 0..a.n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let d = unsafe { &*a.d.add(i) };
        if d.col as c_int == col && d.kind as c_int == kind {
            return ptr::from_ref(d).cast();
        }
    }
    ptr::null()
}

#[inline]
fn fsst_run_ok(coded: u64, block: u64, tier: c_int) -> bool {
    if tier == SIFT_TIER_COLD_L2 {
        coded * 100 <= block * 105
    } else {
        coded * 3 < block * 4
    }
}

fn fsst_for(
    col: &CColIn,
    n: usize,
    sm: &StrSample,
    tier: c_int,
    alg: c_int,
    adopt: *const CGranulePartDict,
    table: &mut CStringInfoData,
) -> Result<(*mut c_void, u64), SiftError> {
    let t = scope_alloc(SIFT_FSST_SIZE, false)?;
    let mut eb = SiftErrBuf::zeroed();
    if !adopt.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let afsst = unsafe { (*adopt).fsst };
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::copy_nonoverlapping(afsst.cast::<u8>(), t.cast::<u8>(), SIFT_FSST_SIZE) };
        let coded = coded_bytes(t, sm);
        if coded * 100 <= sm.bytes * SIFT_CODEC_FSST_ADOPT_PCT {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let st = unsafe { sift_r3_fsst_put_table_try(table, t, &mut eb) };
            if st != SiftStatus::Ok {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(t) };
                return Err(err_from_buf(st, &eb));
            }
            let est = (table.len as u64) + sm.total_bytes * coded / sm.bytes.max(1);
            return Ok((t, est));
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_fsst_train(
            t,
            sm.p.as_ptr(),
            sm.len.as_ptr(),
            sm.p.len() as c_int,
            ptr::null_mut(),
        );
    }
    let coded = coded_bytes(t, sm);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st = unsafe { sift_r3_fsst_put_table_try(table, t, &mut eb) };
    if st != SiftStatus::Ok {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(t) };
        return Err(err_from_buf(st, &eb));
    }
    let est = (table.len as u64) + sm.total_bytes * coded / sm.bytes.max(1);
    if coded * 100 > sm.bytes * SIFT_CODEC_FSST_MAX_PCT || est >= sm.total_bytes * 88 / 100 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(t) };
        return Ok((ptr::null_mut(), u64::MAX));
    }
    let run = take_run(col, n);
    let pays = fsst_run_ok(coded_bytes(t, &run), block_bytes(&run, tier, alg), tier);
    if pays {
        Ok((t, est))
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(t) };
        Ok((ptr::null_mut(), u64::MAX))
    }
}

fn zstd_probe(col: &CColIn, n: usize, cdict: *const c_void) -> (u64, u64, u64) {
    let mut buf = Vec::with_capacity(SIFT_CODEC_ZSTD_PROBE);
    for i in 0..n {
        if buf.len() >= SIFT_CODEC_ZSTD_PROBE {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if col.isnull.is_null() || !unsafe { *col.isnull.add(i) } {
            let sl = sampled(col, i, SIFT_CODEC_ZSTD_PROBE as u32) as usize;
            if sl > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let sp = unsafe { *col.s.add(i) };
                // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                buf.extend_from_slice(unsafe { core::slice::from_raw_parts(sp.cast::<u8>(), sl) });
            }
        }
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cap = unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, buf.len()) };
    let mut out = vec![0u8; cap.max(1)];
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let with_dict = unsafe {
        sift_r3_p1_zstd_compress_zdict(
            cdict,
            buf.as_ptr().cast(),
            buf.len(),
            out.as_mut_ptr().cast(),
            cap,
        )
    } as u64;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let plain = unsafe {
        host_colz_compress(
            SIFT_CC_ALG_ZSTD as c_int,
            SIFT_ZSTD_L2_LEVEL,
            buf.as_ptr().cast(),
            buf.len(),
            out.as_mut_ptr().cast(),
            cap,
        )
    } as u64;
    (with_dict, plain, buf.len() as u64)
}

fn zstd_for(
    cx: *mut c_void,
    col: &CColIn,
    n: usize,
    sm: &StrSample,
    fsst_est: u64,
    adopt: *const CGranulePartDict,
) -> Result<(*mut c_void, *mut u8, u32), SiftError> {
    // SAFETY: reads `zstd_dict_bytes` limit via `sift_host_limit_get`.
    let zlim = unsafe { sift_host_limit_get(c"zstd_dict_bytes".as_ptr(), 16_384) } as u64;
    let mut dict_cap =
        zlim.min((SIFT_ZSTD_DICT_MIN_BYTES as u64).max(sm.total_bytes / 16)) as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !adopt.is_null() && (unsafe { (*adopt).n } as u64) <= zlim {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        dict_cap = dict_cap.max(unsafe { (*adopt).n } as usize);
    }
    let dict = scope_alloc(dict_cap.max(1), false)?.cast::<u8>();
    let mut zlen = 0usize;
    if !adopt.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let an = unsafe { (*adopt).n } as usize;
        let copy_n = an.min(dict_cap);
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::copy_nonoverlapping((*adopt).bytes.cast::<u8>(), dict, copy_n) };
        if copy_n == an {
            zlen = an;
        }
    }
    if zlen == 0 {
        let mut buf = Vec::new();
        let mut sizes = Vec::with_capacity(SIFT_CODEC_SAMPLE_STRS);
        let stride = (sm.total_nn / SIFT_CODEC_SAMPLE_STRS as u64).max(1);
        let mut seen = 0u64;
        for i in 0..n {
            if sizes.len() >= SIFT_CODEC_SAMPLE_STRS || buf.len() >= SIFT_ZSTD_DICT_SAMPLE_CAP {
                break;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if (col.isnull.is_null() || !unsafe { *col.isnull.add(i) })
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                && unsafe { *col.slen.add(i) } > 0
            {
                let s = seen;
                seen += 1;
                if s.is_multiple_of(stride) {
                    let take = sampled(col, i, SIFT_ZSTD_DICT_SAMPLE_CAP as u32) as usize;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let sp = unsafe { *col.s.add(i) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    buf.extend_from_slice(unsafe {
                        core::slice::from_raw_parts(sp.cast::<u8>(), take)
                    });
                    sizes.push(take);
                }
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        zlen = unsafe {
            sift_r3_p1_zstd_train_dict(
                dict,
                dict_cap,
                buf.as_ptr().cast(),
                sizes.as_ptr(),
                sizes.len() as u32,
            )
        };
    }
    if zlen < SIFT_ZSTD_DICT_MIN_BYTES {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(dict.cast()) };
        return Ok((ptr::null_mut(), ptr::null_mut(), 0));
    }
    let mut cb: *mut c_void = ptr::null_mut();
    let mut cdict: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st = unsafe { sift_r3_p1_cdict_in(cx, dict.cast(), zlen, &mut cb, &mut cdict, &mut eb) };
    if st != SiftStatus::Ok {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(dict.cast()) };
        return Err(err_from_buf(st, &eb));
    }
    if cdict.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(dict.cast()) };
        return Ok((ptr::null_mut(), ptr::null_mut(), 0));
    }
    let (with_dict, plain, probe_raw) = zstd_probe(col, n, cdict);
    let est_dict = (zlen as u64) + sm.total_bytes * with_dict / probe_raw.max(1);
    let est_plain = sm.total_bytes * plain / probe_raw.max(1);
    let keep = with_dict > 0
        && plain > 0
        && if !adopt.is_null() {
            with_dict * 100 <= plain * SIFT_CODEC_ZSTD_ADOPT_PCT
        } else {
            est_dict * 100 <= est_plain * 92
                && (fsst_est == u64::MAX || est_dict * 100 < fsst_est * 90)
        };
    if keep {
        return Ok((cdict, dict, zlen as u32));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_p1_cdict_disown(cb, cdict);
        scope_free(dict.cast());
    }
    Ok((ptr::null_mut(), ptr::null_mut(), 0))
}

fn part_codecs_train_impl(
    rows: &CRows,
    tier: c_int,
    dicts: *const *const CR3DictEnc,
    promos: *const CColPromo,
    adopt: *const CPartDicts,
) -> Result<*mut CPartCodecs, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_current() };
    // SAFETY: creates part codecs memory context.
    let cx = unsafe { super::wire::rb_ctx_create_named(old, c"sift part codecs")? };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(cx);
    }
    let res: Result<*mut CPartCodecs, SiftError> = (|| {
        let nc = (rows.ncols as usize).max(1);
        // SAFETY: allocates zeroed `CPartCodecs` in `cx`.
        let pc_ptr: *mut CPartCodecs =
            unsafe { crate::f2::storage::l0::ops::stage::rb_alloc_typed(cx, 1, true)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pc = unsafe { &mut *pc_ptr };
        pc.cx = cx;
        pc.ncols = rows.ncols;
        pc.fsst = scope_alloc(nc * core::mem::size_of::<*mut c_void>(), true)?.cast();
        pc.cdict = scope_alloc(nc * core::mem::size_of::<*mut c_void>(), true)?.cast();
        pc.raw = scope_alloc(nc * core::mem::size_of::<*mut u8>(), true)?.cast();
        pc.rawlen = scope_alloc(nc * 4, true)?.cast();
        let ng = (rows.nrows as usize).div_ceil(SIFT_GRANULE_ROWS);
        for c in 0..rows.ncols as usize {
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let col = unsafe { &*rows.cols.add(c) };
            let n = if col.group1 > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let pcol = unsafe { &*rows.cols.add((col.group1 - 1) as usize) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *pcol.eoff.add(rows.nrows as usize) as usize }
            } else {
                rows.nrows as usize
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let has_dict = !dicts.is_null() && !unsafe { *dicts.add(c) }.is_null();
            let has_promo =
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                !promos.is_null() && unsafe { (*promos.add(c)).kind } != SIFT_PROMO_NONE;
            if col.kind != SIFT_CELL_STR as i32
                || col.s.is_null()
                || has_dict
                || has_promo
                || (col.hint & !SIFT_CHINT_ASTEXT) != SIFT_CHINT_AUTO
            {
                continue;
            }
            let sm = take_sample(col, n);
            if (ng < 2 && sm.total_bytes < SIFT_CODEC_SMALL_BYTES)
                || sm.total_bytes < SIFT_CODEC_MIN_BYTES
                || sm.total_nn < SIFT_CODEC_MIN_STRS
            {
                continue;
            }
            let mut table = CStringInfoData {
                data: ptr::null_mut(),
                len: 0,
                maxlen: 0,
                cursor: 0,
                pad: 0,
            };
            sb_init(&mut table)?;
            let mut fsst_est = u64::MAX;
            let t = if sm.total_bytes < SIFT_CODEC_FSST_AVG_MAX * sm.total_nn {
                let (tp, est) = fsst_for(
                    col,
                    n,
                    &sm,
                    tier,
                    rows.compress_alg,
                    adopted(adopt, c as c_int, SIFT_DICT_KIND_FSST as i32),
                    &mut table,
                )?;
                fsst_est = est;
                tp
            } else {
                ptr::null_mut()
            };
            if !t.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *pc.fsst.add(c) = t;
                    *pc.raw.add(c) = table.data.cast::<u8>();
                    *pc.rawlen.add(c) = table.len as u32;
                }
            } else {
                sb_free(&mut table);
            }
            if tier == SIFT_TIER_COLD_L2
                && rows.ncol_ids == 0
                && rows.compress_alg >= 0
                && rows.compress_alg != SIFT_CC_ALG_LZ4 as c_int
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                && unsafe { sift_host_colz_available(SIFT_CC_ALG_ZSTD) }
                && ng >= 2
                && sm.total_bytes >= SIFT_CODEC_ZSTD_MIN_BYTES
            {
                let (cdict, raw, rawlen) = zstd_for(
                    cx,
                    col,
                    n,
                    &sm,
                    fsst_est,
                    adopted(adopt, c as c_int, SIFT_DICT_KIND_ZSTD as i32),
                )?;
                if !cdict.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        *pc.fsst.add(c) = ptr::null_mut();
                        *pc.cdict.add(c) = cdict;
                        *pc.raw.add(c) = raw;
                        *pc.rawlen.add(c) = rawlen;
                    }
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !unsafe { (*pc.raw.add(c)).is_null() } {
                pc.nentries += 1;
            }
        }
        Ok(pc_ptr)
    })();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(old);
    }
    if res.is_err() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_rb_ctx_delete(cx) };
    }
    res
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_part_codecs_free(pc: *mut CPartCodecs) {
    if !pc.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_rb_ctx_delete((*pc).cx) };
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_codecs_train(
    rows: *const CRows,
    tier: c_int,
    dicts: *const *const CR3DictEnc,
    promos: *const CColPromo,
    adopt: *const CPartDicts,
    out: *mut *mut CPartCodecs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pc = part_codecs_train_impl(unsafe { &*rows }, tier, dicts, promos, adopt)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = pc };
        Ok(())
    })
}
