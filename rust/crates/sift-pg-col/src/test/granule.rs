//! Rust test harnesses replacing `src/col/granule/{framed_chunk_test,point_test}.c`.

use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::format::{SIFT_CC_ALG_ZSTD, SIFT_GRANULE_ROWS};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::host_try;
use crate::host::f2_part::sift_rs_granule_encode;
use crate::host::types::StringInfoDataC;
use crate::{
    host::f2_part::sift_rs_granule_f8, host::f2_part::sift_rs_granule_ints,
    host::f2_part::sift_rs_granule_open, host::f2_part::sift_rs_granule_point_f8,
    host::f2_part::sift_rs_granule_point_ints, host::f2_part::sift_rs_granule_strs_range,
};
use crate::{
    host::f2_part::sift_rs_granule_point_str, host::f2_part::sift_rs_granule_point_str_codes,
    host::f2_part::sift_rs_granule_point_strs, host::f2_part::sift_rs_granule_str_codes_cap,
};
use crate::{host::types::CColIn, host::types::CGranuleDesc};
use crate::{host::types::CGranuleIn, host::types::CGranuleView};
use crate::{pg_prim::sift_cpg_pfree, pg_prim::sift_cpg_strinfo_init};
use sift_pg_core::{
    abi::CSiftStrCell as CStrCell, abi::SiftChunkRef as CChunkRef,
    abi::SiftGranuleDict as CGranuleDict,
};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_POINT_ROWS_MAX;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_TIER_COLD_L2;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_TIER_WARM_L1;
use crate::{common::SIFT_ENC_FRAMED, common::SIFT_ENC_MASK};
const SIFT_CENC_STR_BLOCK: u8 = 22;
const SIFT_CENC_FLOAT_BSS: u8 = 20;
const FROZEN_FXID: u64 = 2;

fn splitmix_next47(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)) >> 17
}

fn cell_same(a: &CStrCell, b: &CStrCell) -> bool {
    if a.isnull != b.isnull {
        return false;
    }
    if a.isnull {
        return true;
    }
    if a.len != b.len {
        return false;
    }
    // SAFETY: `p` is valid for `len` bytes when `!isnull`.
    unsafe {
        core::slice::from_raw_parts(a.p.cast::<u8>(), a.len as usize)
            == core::slice::from_raw_parts(b.p.cast::<u8>(), b.len as usize)
    }
}

struct EncodedGranule {
    raw: Vec<u8>,
    view: CGranuleView,
    bytes: u32,
}

fn encode_and_open(
    col: &CColIn,
    tids: &[u64],
    tier: i32,
    framed: bool,
    compress_alg: i32,
) -> Result<EncodedGranule, SiftError> {
    // SAFETY: POD zero-init for `CGranuleIn`.
    let mut gin: CGranuleIn = unsafe { MaybeUninit::zeroed().assume_init() };
    gin.nrows = tids.len() as c_int;
    gin.ncols = 1;
    gin.tid = tids.as_ptr();
    gin.cols = col;
    gin.min_xid = FROZEN_FXID;
    gin.max_xid = FROZEN_FXID;
    gin.all_frozen = true;
    gin.compress_alg = compress_alg;
    gin.tier = tier;
    gin.framed = framed;
    let mut out = StringInfoDataC {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
    };
    // SAFETY: initializes PG `StringInfo`.
    host_try(|eb| unsafe { sift_cpg_strinfo_init((&raw mut out).cast(), eb) })?;
    let mut desc = MaybeUninit::<CGranuleDesc>::zeroed();
    // SAFETY: encodes granule into `out`.
    let enc_res = host_try(|eb| unsafe {
        sift_rs_granule_encode((&raw mut out).cast(), &gin, desc.as_mut_ptr(), eb)
    });
    if let Err(e) = enc_res {
        // SAFETY: frees `out.data`.
        unsafe { sift_cpg_pfree(out.data.cast()) };
        return Err(e);
    }
    let bytes = out.len as u32;
    // SAFETY: copies encoded granule bytes into Rust `Vec<u8>` and frees PG buffer.
    let raw = unsafe {
        let slice = core::slice::from_raw_parts(out.data.cast::<u8>(), bytes as usize);
        let v = slice.to_vec();
        sift_cpg_pfree(out.data.cast());
        v
    };
    // SAFETY: `desc` was written by `sift_rs_granule_encode`.
    let desc_val = unsafe { desc.assume_init() };
    let mut view = MaybeUninit::<CGranuleView>::zeroed();
    // SAFETY: opens granule view over `raw` (moved into `EncodedGranule` with stable heap address).
    host_try(|eb| unsafe {
        sift_rs_granule_open(
            raw.as_ptr().cast(),
            desc_val.data_len,
            &desc_val,
            view.as_mut_ptr(),
            eb,
        )
    })?;
    // SAFETY: `view` initialized by `sift_rs_granule_open`.
    Ok(EncodedGranule {
        raw,
        view: unsafe { view.assume_init() },
        bytes,
    })
}

fn framed_case_failures(
    is_str: bool,
    n: usize,
    fv: &[f64],
    strs: &[String],
    nl: &[bool],
    v: &CGranuleView,
) -> Result<c_int, SiftError> {
    let mut failures = 0;
    let mut wn = vec![false; n];
    let mut wf = vec![0.0f64; n];
    let mut ws = vec![
        CStrCell {
            p: ptr::null(),
            len: 0,
            isnull: true,
        };
        n
    ];
    if is_str {
        // SAFETY: reads all string cells from `v`.
        host_try(|eb| unsafe {
            sift_rs_granule_strs_range(v, 0, 0, n as c_int, true, ws.as_mut_ptr(), eb)
        })?;
        for r in 0..n {
            if ws[r].isnull != nl[r] {
                failures += 1;
            } else if !nl[r] {
                // SAFETY: `ws[r].p` holds `ws[r].len` bytes.
                let got = unsafe {
                    core::slice::from_raw_parts(ws[r].p.cast::<u8>(), ws[r].len as usize)
                };
                if got != strs[r].as_bytes() {
                    failures += 1;
                }
            }
        }
    } else {
        // SAFETY: reads all f8 cells from `v`.
        host_try(|eb| unsafe { sift_rs_granule_f8(v, 0, wf.as_mut_ptr(), wn.as_mut_ptr(), eb) })?;
        for r in 0..n {
            if wn[r] != nl[r] || (!nl[r] && wf[r].to_bits() != fv[r].to_bits()) {
                failures += 1;
            }
        }
    }
    for round in 0..12usize {
        let mut rows = [0u16; SIFT_POINT_ROWS_MAX];
        let mut m = 0usize;
        let mut r = if round % 4 == 0 { 0 } else { (round * 37) % n };
        let step = 1 + if round % 3 == 0 {
            1
        } else {
            (round * 97) % 1500
        };
        while r < n && m < SIFT_POINT_ROWS_MAX {
            rows[m] = r as u16;
            m += 1;
            r += step;
        }
        if is_str {
            let mut po = vec![
                CStrCell {
                    p: ptr::null(),
                    len: 0,
                    isnull: true,
                };
                m
            ];
            let from = rows[0] as usize;
            let to = (from + 257).min(n);
            let mut slice = vec![
                CStrCell {
                    p: ptr::null(),
                    len: 0,
                    isnull: true,
                };
                to - from
            ];
            // SAFETY: decodes string range and point rows.
            host_try(|eb| unsafe {
                sift_rs_granule_strs_range(
                    v,
                    0,
                    from as c_int,
                    to as c_int,
                    false,
                    slice.as_mut_ptr(),
                    eb,
                )
            })?;
            for j in from..to {
                if !cell_same(&slice[j - from], &ws[j]) {
                    failures += 1;
                }
            }
            // SAFETY: decodes point string cells.
            host_try(|eb| unsafe {
                sift_rs_granule_point_strs(v, 0, rows.as_ptr(), m as u16, po.as_mut_ptr(), eb)
            })?;
            for j in 0..m {
                if !cell_same(&po[j], &ws[rows[j] as usize]) {
                    failures += 1;
                }
            }
            for j in 0..m.min(4) {
                let mut p = ptr::null();
                let mut len = 0u32;
                let mut valid = false;
                // SAFETY: decodes single point string cell.
                host_try(|eb| unsafe {
                    sift_rs_granule_point_str(v, 0, rows[j], &mut p, &mut len, &mut valid, eb)
                })?;
                let one = CStrCell {
                    p,
                    len,
                    isnull: !valid,
                };
                if !cell_same(&one, &ws[rows[j] as usize]) {
                    failures += 1;
                }
            }
        } else {
            let mut po = vec![0.0f64; m];
            let mut pn = vec![false; m];
            // SAFETY: decodes point f8 cells.
            host_try(|eb| unsafe {
                sift_rs_granule_point_f8(
                    v,
                    0,
                    rows.as_ptr(),
                    m as u16,
                    po.as_mut_ptr(),
                    pn.as_mut_ptr(),
                    eb,
                )
            })?;
            for j in 0..m {
                let ri = rows[j] as usize;
                if pn[j] != wn[ri] || (!pn[j] && po[j].to_bits() != wf[ri].to_bits()) {
                    failures += 1;
                }
            }
        }
    }
    Ok(failures)
}

/// Rust test harness for `sift_test_f2_framed_chunks`.
///
/// # Safety
/// Output pointers and `err` must be valid.
pub unsafe extern "C" fn sift_rs_test_f2_framed_chunks(
    is_str: bool,
    n_in: c_int,
    seed: c_int,
    is_framed_out: *mut c_int,
    abytes_out: *mut u32,
    bbytes_out: *mut u32,
    failures_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if n_in < 1 || (n_in as usize) > SIFT_GRANULE_ROWS {
            return Err(SiftError::InvalidParam {
                msg: format!("rows must be 1 to {SIFT_GRANULE_ROWS}"),
            });
        }
        let n = n_in as usize;
        let mut rs = seed as u64;
        let family = seed % 4;
        let mut failures = 0;
        let mut is_framed = 0;
        let mut abytes = 0u32;
        let mut bbytes = 0u32;
        for nulls in 0..2 {
            let mut tids = Vec::with_capacity(n);
            let mut fv = vec![0.0f64; n];
            let mut strs = vec![String::new(); n];
            let mut sv = vec![ptr::null::<c_char>(); n];
            let mut sl = vec![0u32; n];
            let mut nl = vec![false; n];
            for r in 0..n {
                tids.push((((r / 100) as u64) << 16) | ((r % 100 + 1) as u64));
                nl[r] = nulls != 0 && r % 7 == 3;
                if nl[r] {
                    continue;
                }
                if is_str {
                    let tail = if family % 2 == 0 {
                        "a-longer-tail-of-text"
                    } else {
                        "t"
                    };
                    strs[r] = format!("row-{}-{r}-{tail}", splitmix_next47(&mut rs));
                    sv[r] = strs[r].as_ptr().cast();
                    sl[r] = strs[r].len() as u32;
                } else {
                    let x = (splitmix_next47(&mut rs) % 1_000_000_007) as f64;
                    fv[r] = match family {
                        0 => x / 1e9 + (r as f64).sin() * 1e-3,
                        1 => x / 7.0,
                        2 => (r as f64).sin() * 1e6,
                        _ => 1.0 + x * 1e-12,
                    };
                }
            }
            // SAFETY: zero-init `CColIn`.
            let mut col: CColIn = unsafe { MaybeUninit::zeroed().assume_init() };
            col.kind = if is_str {
                SIFT_CELL_STR as i32
            } else {
                SIFT_CELL_F8 as i32
            };
            col.f = fv.as_ptr();
            col.s = sv.as_ptr();
            col.slen = sl.as_ptr();
            col.isnull = nl.as_ptr();
            let plain = encode_and_open(
                &col,
                &tids,
                SIFT_TIER_COLD_L2,
                false,
                i32::from(SIFT_CC_ALG_ZSTD),
            )?;
            let framed = encode_and_open(
                &col,
                &tids,
                SIFT_TIER_COLD_L2,
                true,
                i32::from(SIFT_CC_ALG_ZSTD),
            )?;
            abytes = plain.bytes;
            bbytes = framed.bytes;
            failures += framed_case_failures(is_str, n, &fv, &strs, &nl, &plain.view)?;
            failures += framed_case_failures(is_str, n, &fv, &strs, &nl, &framed.view)?;
            // SAFETY: `chunks[1]` sits immediately after `CGranuleHeader` (flexible array member).
            let (f_enc, p_enc) = unsafe {
                let f_ref = *framed.view.hdr.add(1).cast::<CChunkRef>().add(1);
                let p_ref = *plain.view.hdr.add(1).cast::<CChunkRef>().add(1);
                (f_ref.enc, p_ref.enc)
            };
            let _ = (&plain.raw, &framed.raw);
            if (f_enc & SIFT_ENC_FRAMED) != 0 {
                is_framed += 1;
            }
            let raw_enc = u16::from(if is_str {
                SIFT_CENC_STR_BLOCK
            } else {
                SIFT_CENC_FLOAT_BSS
            });
            if (f_enc & (SIFT_ENC_FRAMED | SIFT_ENC_MASK)) == raw_enc {
                failures += 1;
            }
            if (p_enc & SIFT_ENC_FRAMED) != 0 {
                failures += 1;
            }
        }
        // SAFETY: output pointers are valid.
        unsafe {
            *is_framed_out = is_framed;
            *abytes_out = abytes;
            *bbytes_out = bbytes;
            *failures_out = failures;
        }
        Ok(())
    })
}

fn point_case_failures(
    kind: i32,
    pattern: i32,
    n: usize,
    nulls: bool,
    rs: &mut u64,
) -> Result<c_int, SiftError> {
    let mut iv = vec![0i64; n];
    let mut fv = vec![0.0f64; n];
    let mut strs = vec![String::new(); n];
    let mut sv = vec![ptr::null::<c_char>(); n];
    let mut sl = vec![0u32; n];
    let mut nl = vec![false; n];
    let mut tids = Vec::with_capacity(n);
    for r in 0..n {
        let x: i64 = match pattern {
            0 => 7,
            1 => (r * 3) as i64,
            2 => (splitmix_next47(rs) % 6) as i64,
            _ => (splitmix_next47(rs) % 1_000_003) as i64,
        };
        tids.push((((r / 100) as u64) << 16) | ((r % 100 + 1) as u64));
        nl[r] = nulls && r % 5 == 2;
        if !nl[r] {
            iv[r] = x;
            fv[r] = (x as f64) / 8.0;
            if kind == 2 {
                let tail = if pattern == 3 {
                    "padding-of-some-length"
                } else {
                    "p"
                };
                strs[r] = format!("v{x}-{tail}");
                sv[r] = strs[r].as_ptr().cast();
                sl[r] = strs[r].len() as u32;
            }
        }
    }
    // SAFETY: zero-init `CColIn`.
    let mut col: CColIn = unsafe { MaybeUninit::zeroed().assume_init() };
    col.kind = match kind {
        0 => SIFT_CELL_INT as i32,
        1 => SIFT_CELL_F8 as i32,
        _ => SIFT_CELL_STR as i32,
    };
    col.i = iv.as_ptr();
    col.f = fv.as_ptr();
    col.s = sv.as_ptr();
    col.slen = sl.as_ptr();
    col.isnull = nl.as_ptr();
    let enc = encode_and_open(&col, &tids, SIFT_TIER_WARM_L1, false, 0)?;
    let v = &enc.view;
    let mut failures = 0;
    for round in 0..20 {
        let m = 1 + (splitmix_next47(rs) as usize % n.min(SIFT_POINT_ROWS_MAX));
        let stride = 1 + (splitmix_next47(rs) as usize % if round % 2 == 0 { 3 } else { 400 });
        let mut rows = Vec::with_capacity(m);
        let mut r = (splitmix_next47(rs) % 7) as usize;
        while r < n && rows.len() < m {
            rows.push(r as u16);
            r += 1 + (splitmix_next47(rs) as usize % stride);
        }
        let k = rows.len();
        let mut sn = vec![false; m];
        let mut fn_arr = vec![false; n];
        if kind == 0 || kind == 1 {
            fn cmp_points<T: Copy + Default>(
                rows: &[u16],
                n: usize,
                sn: &mut [bool],
                fn_arr: &mut [bool],
                point_fn: impl FnOnce(*mut T, *mut bool) -> Result<(), SiftError>,
                full_fn: impl FnOnce(*mut T, *mut bool) -> Result<(), SiftError>,
                eq: impl Fn(T, T) -> bool,
            ) -> Result<i32, SiftError> {
                let (mut so, mut fo) =
                    (vec![T::default(); rows.len().max(1)], vec![T::default(); n]);
                point_fn(so.as_mut_ptr(), sn.as_mut_ptr())?;
                full_fn(fo.as_mut_ptr(), fn_arr.as_mut_ptr())?;
                let mut fail = 0i32;
                for (j, &r) in rows.iter().enumerate() {
                    if sn[j] != fn_arr[r as usize] || (!sn[j] && !eq(so[j], fo[r as usize])) {
                        fail += 1;
                    }
                }
                Ok(fail)
            }
            failures += if kind == 1 {
                let p = |so, sp| {
                    host_try(|eb| unsafe {
                        sift_rs_granule_point_f8(v, 0, rows.as_ptr(), k as u16, so, sp, eb)
                    })
                };
                let f = |fo, fp| host_try(|eb| unsafe { sift_rs_granule_f8(v, 0, fo, fp, eb) });
                cmp_points::<f64>(&rows, n, &mut sn, &mut fn_arr, p, f, |a, b| {
                    a.to_bits() == b.to_bits()
                })?
            } else {
                let p = |so, sp| {
                    host_try(|eb| unsafe {
                        sift_rs_granule_point_ints(v, 0, rows.as_ptr(), k as u16, so, sp, eb)
                    })
                };
                let f = |fo, fp| host_try(|eb| unsafe { sift_rs_granule_ints(v, 0, fo, fp, eb) });
                cmp_points::<i64>(&rows, n, &mut sn, &mut fn_arr, p, f, |a, b| a == b)?
            };
        } else {
            let empty = CStrCell {
                p: ptr::null(),
                len: 0,
                isnull: true,
            };
            let mut so = vec![empty; k.max(1)];
            let mut fo = vec![empty; n];
            // SAFETY: decodes point and full str column.
            host_try(|eb| unsafe {
                sift_rs_granule_point_strs(v, 0, rows.as_ptr(), k as u16, so.as_mut_ptr(), eb)
            })?;
            host_try(|eb| unsafe {
                sift_rs_granule_strs_range(v, 0, 0, n as c_int, true, fo.as_mut_ptr(), eb)
            })?;
            for j in 0..k {
                if !cell_same(&so[j], &fo[rows[j] as usize]) {
                    failures += 1;
                }
            }
            let mut pc = vec![0u32; k.max(1)];
            let mut fc = vec![0u32; n];
            let mut pn = vec![false; k.max(1)];
            let mut fd = MaybeUninit::<CGranuleDict>::zeroed();
            let mut pd = MaybeUninit::<CGranuleDict>::zeroed();
            let mut fcoded = false;
            let mut pcoded = false;
            // SAFETY: decodes full and point string codes.
            host_try(|eb| unsafe {
                sift_rs_granule_str_codes_cap(
                    v,
                    0,
                    fc.as_mut_ptr(),
                    u32::MAX,
                    fn_arr.as_mut_ptr(),
                    fd.as_mut_ptr(),
                    &mut fcoded,
                    eb,
                )
            })?;
            host_try(|eb| unsafe {
                sift_rs_granule_point_str_codes(
                    v,
                    0,
                    rows.as_ptr(),
                    k as u16,
                    pc.as_mut_ptr(),
                    pn.as_mut_ptr(),
                    pd.as_mut_ptr(),
                    &mut pcoded,
                    eb,
                )
            })?;
            if !fcoded {
                if pcoded {
                    failures += 1;
                }
            } else if !pcoded {
                failures += 1;
            } else {
                // SAFETY: both dicts initialized when `fcoded && pcoded`.
                let (fd_v, pd_v) = unsafe { (fd.assume_init(), pd.assume_init()) };
                if pd_v.n != fd_v.n {
                    failures += 1;
                }
                for j in 0..k {
                    let ri = rows[j] as usize;
                    if pn[j] != fn_arr[ri] || pc[j] != fc[ri] {
                        failures += 1;
                    }
                }
            }
        }
    }
    let _ = &enc.raw;
    Ok(failures)
}

/// Rust test harness for `sift_test_s55_granule_point`.
///
/// # Safety
/// `failures_out` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_test_granule_point(
    n_in: c_int,
    seed: c_int,
    failures_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if n_in < 1 || (n_in as usize) > SIFT_GRANULE_ROWS {
            return Err(SiftError::InvalidParam {
                msg: format!("rows must be 1 to {SIFT_GRANULE_ROWS}"),
            });
        }
        let n = n_in as usize;
        let mut rs = seed as u64;
        let mut failures = 0;
        for kind in 0..3 {
            for pattern in 0..4 {
                for nulls in [false, true] {
                    failures += point_case_failures(kind, pattern, n, nulls, &mut rs)?;
                }
            }
        }
        // SAFETY: `failures_out` is writable.
        unsafe { *failures_out = failures };
        Ok(())
    })
}
