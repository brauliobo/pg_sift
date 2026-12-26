//! SQL test harnesses for `enc` (granule chunk encodings, sparse validity, key-present,
//! FSST symbol table, zstd dict count, and column codec stats).

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_abi::agg::{
    SVEC_BOOL, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128,
    SVEC_STRVIEW, SVEC_UUID,
};
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{
    CColIn, CGranuleDesc, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO,
    SIFT_CHINT_BOOL, SIFT_CHINT_INTERVAL, SIFT_CHINT_NUM64, SIFT_CHINT_NUM128, SIFT_CHINT_UUID,
    SIFT_CHINT_VIEW, pg_free,
};
use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CGranuleIn, CGranuleView, CStrCell, CStringInfoData, SIFT_CENC_DICT_CODE,
    SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_HAS_OVERFLOW, sift_f2d_gran_sb_init,
};
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_open, sift_rs_granule_strs_range,
    sift_rs_granule_tags,
};
use crate::f2d_storage_ffi::granule_put_ffi::sift_rs_granule_encode;
use crate::f2d_storage_ffi::test_sql::common::{enc_label, lcg_rnd};
use crate::f2d_storage_ffi::test_sql::host::{
    F2T_FROZEN_XID, SqlRet, arg_bool, arg_i32, arg_string, check_st, err_param,
};
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_f2_gp_ffi::granule_abi::{CArrayLayout, CSiftVec};
use crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_open;
use crate::r3_f2_gp_ffi::granule_vec_ffi::layout::{
    sift_r3_granule_array_layout_valid, sift_r3_granule_decode_vec,
};

pub(super) use crate::f2::storage::abi::consts::F2T_CC_ALG_LZ4;
pub(super) use crate::f2::storage::abi::consts::F2T_CC_ALG_ZSTD;
use crate::f2::storage::abi::consts::F2T_TIER_HOT_L0;
pub(super) use crate::f2::storage::abi::consts::F2T_TIER_WARM_L1;
const F2T_CHINT_LIST: u8 = 7;

#[allow(unused_imports)]
pub(super) use crate::f2::consts::F2T_VEC_WORDS;
pub(super) use crate::f2::storage::abi::consts::F2T_VEC_LEN;
pub(super) use crate::f2::storage::abi::consts::F2T_VEC_PAD;

#[repr(C)]
pub(crate) struct CStrViewRaw {
    pub len: u32,
    pub prefix: [u8; 4],
    pub tail_or_ptr: u64,
}

const WORDS: [&str; 16] = [
    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "harbor", "india", "juliet",
    "kilo", "lima", "mike", "november", "oscar", "papa",
];

fn wide_int(rs: &mut u64) -> i64 {
    let a = (lcg_rnd(rs) as i64).wrapping_mul(4099);
    a.wrapping_sub((lcg_rnd(rs) << 20) as i64)
}

fn special_f8(r: usize, rs: &mut u64) -> f64 {
    const BITS: [u64; 8] = [
        0x8000_0000_0000_0000,
        0x7FF8_0000_0000_0000,
        0x7FF0_0000_0000_0000,
        0xFFF0_0000_0000_0000,
        1,
        0x000F_FFFF_FFFF_FFFF,
        0x7FEF_FFFF_FFFF_FFFF,
        0x7FF8_0000_0000_0123,
    ];
    let d = 1.0 + ((lcg_rnd(rs) % 1_099_511_627_776) as f64) / 1_099_511_627_776.0;
    if r % 11 == 0 {
        f64::from_bits(BITS[(r / 11) % BITS.len()])
    } else {
        d
    }
}

fn outlier_f8(r: usize, rs: &mut u64) -> f64 {
    let d = 1.0 + ((lcg_rnd(rs) % 1_099_511_627_776) as f64) / 1_099_511_627_776.0;
    let hi = lcg_rnd(rs) << 1;
    let bits = hi ^ lcg_rnd(rs);
    if r % 50 == 7 { f64::from_bits(bits) } else { d }
}

pub(super) fn fsst_gen(pat: &str, r: usize, rs: &mut u64) -> Result<Vec<u8>, SiftError> {
    let mut out = Vec::new();
    match pat {
        "empty" => {}
        "onebyte" => out.push((r % 256) as u8),
        "tag" => {
            out.extend_from_slice(format!("tag-{:05}", (lcg_rnd(rs) % 50_000) as u32).as_bytes())
        }
        "url" => {
            let word = WORDS[(lcg_rnd(rs) % 16) as usize];
            let dir = (lcg_rnd(rs) % 500) as u32;
            let id = (lcg_rnd(rs) % 100_000) as u32;
            out.extend_from_slice(format!("https://example.com/{word}/{dir}?id={id}").as_bytes());
        }
        "utf8" => {
            let n = (lcg_rnd(rs) % 100_000) as u32;
            out.extend_from_slice(
                b"\xC3\xA9t\xC3\xA9-\xE6\x97\xA5\xE6\x9C\xAC\xE8\xAA\x9E-\xC3\xB1and\xC3\xBA-",
            );
            out.extend_from_slice(n.to_string().as_bytes());
            out.extend_from_slice(b"-\xE2\x82\xAC");
        }
        "binary" => {
            let n = 1 + (lcg_rnd(rs) % 40) as usize;
            for _ in 0..n {
                out.push(lcg_rnd(rs) as u8);
            }
        }
        "multikb" => {
            let n = 2000 + (lcg_rnd(rs) % 4000) as usize;
            while out.len() + 24 < n {
                let word = WORDS[(lcg_rnd(rs) % 16) as usize];
                let num = (lcg_rnd(rs) % 1000) as u32;
                out.extend_from_slice(format!("{word}{num} ").as_bytes());
            }
        }
        "mixed" => {
            if r % 7 != 0 {
                let id = (lcg_rnd(rs) % 100_000) as u32;
                let word = WORDS[(lcg_rnd(rs) % 16) as usize];
                out.extend_from_slice(format!("k{id}/{word}").as_bytes());
            }
        }
        _ => return Err(err_param(format!("unknown pattern \"{pat}\""))),
    }
    Ok(out)
}

fn alg_of(name: &str) -> c_int {
    match name {
        "lz4" => F2T_CC_ALG_LZ4,
        "zstd" => F2T_CC_ALG_ZSTD,
        "none" => -1,
        _ => 0,
    }
}

fn vec_type_for(kind: &str, narrow: bool) -> c_int {
    (match kind {
        "num64" | "money" => SVEC_NUM64,
        "bool" => SVEC_BOOL,
        "f8" => SVEC_F64,
        "uuid" => SVEC_UUID,
        "num128" => SVEC_NUM128,
        "interval" => SVEC_INTERVAL,
        "str" | "view" => SVEC_STRVIEW,
        _ => {
            if narrow {
                SVEC_I32
            } else {
                SVEC_I64
            }
        }
    }) as c_int
}

fn elem_size(t: c_int) -> usize {
    match t as u32 {
        SVEC_BOOL => 1,
        SVEC_I32 | SVEC_DICT32 => 4,
        SVEC_I64 | SVEC_NUM64 | SVEC_F64 => 8,
        _ => 16,
    }
}

pub(super) fn encode_and_open_one(
    col: &CColIn,
    n: usize,
    alg: c_int,
    tier: c_int,
) -> Result<(Vec<u8>, CGranuleDesc, CGranuleView), SiftError> {
    let tid: Vec<u64> = (0..n)
        .map(|r| (((r / 100) as u64) << 16) | ((r % 100 + 1) as u64))
        .collect();
    // SAFETY: `CGranuleIn` is POD.
    let mut gin: CGranuleIn = unsafe { zeroed() };
    gin.nrows = n as c_int;
    gin.ncols = 1;
    gin.compress_alg = alg;
    gin.tier = tier;
    gin.tid = tid.as_ptr();
    gin.cols = col;
    gin.all_frozen = true;
    gin.min_xid = u64::from(F2T_FROZEN_XID);
    gin.max_xid = u64::from(F2T_FROZEN_XID);

    let mut out = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    let mut desc = CGranuleDesc::default();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2d_gran_sb_init` initializes `out` with an initial PG buffer (`maxlen > 0`).
    check_st(unsafe { sift_f2d_gran_sb_init(&mut out, &mut eb) }, &eb)?;
    // SAFETY: `sift_rs_granule_encode` returns `SiftStatus`.
    let st = unsafe { sift_rs_granule_encode(&mut out, &gin, &mut desc, &mut eb) };
    check_st(st, &eb)?;
    // SAFETY: copy encoded granule bytes into owned Rust `Vec` and free PG buffer.
    let raw = unsafe {
        let v = slice::from_raw_parts(out.data.cast::<u8>(), out.len as usize).to_vec();
        if !out.data.is_null() {
            pg_free(out.data.cast());
        }
        v
    };
    // SAFETY: `CGranuleView` is POD.
    let mut view: CGranuleView = unsafe { zeroed() };
    let st2 = unsafe {
        // SAFETY: `sift_rs_granule_open` returns `SiftStatus`.
        sift_rs_granule_open(
            raw.as_ptr().cast(),
            desc.data_len,
            &desc,
            &mut view,
            &mut eb,
        )
    };
    check_st(st2, &eb)?;
    Ok((raw, desc, view))
}

pub(super) fn shuffled_rows(rows: usize, mut seed: u64) -> Vec<usize> {
    let mut o: Vec<usize> = (0..rows).collect();
    for i in (1..rows).rev() {
        let j = (lcg_rnd(&mut seed) % (i as u64 + 1)) as usize;
        o.swap(i, j);
    }
    o
}

#[allow(clippy::too_many_arguments)]
fn vec_row_ok(
    gi: &[i64],
    gf: &[f64],
    gs: &[Vec<u8>],
    isnull: &[bool],
    v: &CSiftVec,
    r: usize,
    row: usize,
) -> bool {
    let valid = v.all_valid
        || unsafe {
            // SAFETY: `r >> 6` is within `F2T_VEC_WORDS`.
            ((*v.valid.add(r >> 6) >> (r & 63)) & 1) != 0
        };
    if valid == isnull[row] {
        return false;
    }
    if !valid {
        return true;
    }
    // SAFETY: `v.data` holds `r` elements of `elem_size(v.vtype)`.
    let d = unsafe { v.data.cast::<u8>().add(r * elem_size(v.vtype)) };
    match v.vtype as u32 {
        SVEC_BOOL => unsafe { (*d != 0) == (gi[row] != 0) },
        SVEC_I32 => unsafe { ptr::read_unaligned(d.cast::<i32>()) == gi[row] as i32 },
        SVEC_I64 | SVEC_NUM64 => unsafe { ptr::read_unaligned(d.cast::<i64>()) == gi[row] },
        SVEC_F64 => unsafe { ptr::read_unaligned(d.cast::<u64>()) == gf[row].to_bits() },
        SVEC_UUID => unsafe {
            let src = &gs[row];
            let hi = u64::from_be_bytes([
                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
            ]);
            let lo = u64::from_be_bytes([
                src[8], src[9], src[10], src[11], src[12], src[13], src[14], src[15],
            ]);
            let d0 = ptr::read_unaligned(d.cast::<u64>());
            let d1 = ptr::read_unaligned(d.add(8).cast::<u64>());
            d0 == hi && d1 == lo
        },
        SVEC_NUM128 | SVEC_INTERVAL => unsafe { slice::from_raw_parts(d, 16) == &gs[row][..16] },
        SVEC_STRVIEW => unsafe {
            let w = &*d.cast::<CStrViewRaw>();
            let bytes = if w.len <= 12 {
                slice::from_raw_parts(d.add(4), w.len as usize)
            } else {
                slice::from_raw_parts(w.tail_or_ptr as *const u8, w.len as usize)
            };
            bytes == gs[row].as_slice()
        },
        _ => false,
    }
}

pub(super) fn decode_vec_slice(
    v: &CGranuleView,
    from: usize,
    cnt: usize,
    dst: &mut CSiftVec,
) -> Result<bool, SiftError> {
    let mut exc = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_granule_decode_vec` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_r3_granule_decode_vec(v, 0, from as u16, cnt as u16, dst, &mut exc, &mut eb)
        },
        &eb,
    )?;
    Ok(!exc.is_null())
}

pub fn sql_f2_enc(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let kind = arg_string(fcinfo, 0)?;
    let pat = arg_string(fcinfo, 1)?;
    let n = arg_i32(fcinfo, 2)?;
    let nulls = arg_bool(fcinfo, 3)?;
    let tags = arg_bool(fcinfo, 4)?;
    let alg = alg_of(&arg_string(fcinfo, 5)?);
    let tier = if arg_string(fcinfo, 6)? == "hot" {
        F2T_TIER_HOT_L0
    } else {
        F2T_TIER_WARM_L1
    };
    if n < 1 || n as usize > SIFT_GRANULE_ROWS {
        return Err(err_param(format!("rows must be 1 to {SIFT_GRANULE_ROWS}")));
    }
    let nu = n as usize;
    let mut rs = 12345u64;
    let mut gi = vec![0i64; nu];
    let mut gf = vec![0.0f64; nu];
    let mut gs: Vec<Vec<u8>> = Vec::new();
    let mut isnull = vec![false; nu];
    let mut tag = vec![0u8; nu];

    let is_str_kind = matches!(
        kind.as_str(),
        "str" | "view" | "uuid" | "num128" | "interval"
    );
    if kind == "f8" {
        for r in 0..nu {
            gf[r] = match pat.as_str() {
                "outliers" => outlier_f8(r, &mut rs),
                "wideexp" => {
                    let m = 1.0 + ((lcg_rnd(&mut rs) % 1_048_576) as f64) / 1_048_576.0;
                    m * 2.0f64.powi(((r % 40) as i32) * 8 - 160)
                }
                "noisy" => (r as f64) * 0.1 + ((lcg_rnd(&mut rs) % 1_000_003) as f64) * 1e-9,
                "narrow" => {
                    1.0 + ((lcg_rnd(&mut rs) % 1_099_511_627_776) as f64) / 1_099_511_627_776.0
                }
                "special" => special_f8(r, &mut rs),
                "const" => 2.5,
                "decimal" => ((lcg_rnd(&mut rs) % 100_000) as i64 as f64) / 100.0,
                "exceptions" => {
                    if r % 20 == 7 {
                        1.0 / 3.0
                    } else {
                        ((lcg_rnd(&mut rs) % 100_000) as i64 as f64) / 100.0
                    }
                }
                _ => (lcg_rnd(&mut rs) as i64 as f64) / 7.0,
            };
        }
    } else if is_str_kind {
        gs.reserve(nu);
        for r in 0..nu {
            let b = if kind != "str" && kind != "view" {
                (0..16).map(|_| lcg_rnd(&mut rs) as u8).collect()
            } else {
                match pat.as_str() {
                    "lowcard" => {
                        format!("value-{}-of-the-set", (lcg_rnd(&mut rs) % 8) as u32).into_bytes()
                    }
                    "short" => format!("s{}", (lcg_rnd(&mut rs) % 100_000) as u32).into_bytes(),
                    "mixed" => {
                        if r % 3 == 0 {
                            format!("k{r}").into_bytes()
                        } else {
                            format!(
                                "a-long-string-of-{r}-characters-{}",
                                lcg_rnd(&mut rs) as u32
                            )
                            .into_bytes()
                        }
                    }
                    "unique" | "allnull" => {
                        format!("unique-{r}-{:x}", lcg_rnd(&mut rs)).into_bytes()
                    }
                    _ => fsst_gen(&pat, r, &mut rs)?,
                }
            };
            gs.push(b);
        }
    } else {
        for r in 0..nu {
            gi[r] = match pat.as_str() {
                "const" => 42,
                "seq" => 1000 + r as i64,
                "sorted" => (r as i64) * 3 + (lcg_rnd(&mut rs) % 3) as i64,
                "runs" => (((r / 50) % 7) as i64) * 1_000_003,
                "wide" => wide_int(&mut rs),
                "bool" => (lcg_rnd(&mut rs) % 2) as i64,
                "list" => (lcg_rnd(&mut rs) % 6) as i64,
                "money" => (lcg_rnd(&mut rs) % 1_000_000) as i64 - 500_000,
                _ => (lcg_rnd(&mut rs) % 100) as i64,
            };
        }
    }
    for r in 0..nu {
        isnull[r] = nulls && (r % 5 == 2 || pat == "allnull");
        tag[r] = if tags && r % 11 == 3 {
            (1 + r % 7) as u8
        } else {
            0
        };
        isnull[r] |= tag[r] != 0;
        if isnull[r] {
            gi[r] = 0;
            gf[r] = 0.0;
        }
    }

    let sp: Vec<*const c_char> = gs.iter().map(|b| b.as_ptr().cast()).collect();
    let slen: Vec<u32> = gs.iter().map(|b| b.len() as u32).collect();
    // SAFETY: `CColIn` is POD.
    let mut col: CColIn = unsafe { zeroed() };
    col.kind = if kind == "f8" {
        SIFT_CELL_F8 as i32
    } else if is_str_kind {
        SIFT_CELL_STR as i32
    } else {
        SIFT_CELL_INT as i32
    };
    col.i = gi.as_ptr();
    col.f = gf.as_ptr();
    col.s = if is_str_kind {
        sp.as_ptr()
    } else {
        ptr::null()
    };
    col.slen = if is_str_kind {
        slen.as_ptr()
    } else {
        ptr::null()
    };
    col.isnull = isnull.as_ptr();
    col.tag = if tags { tag.as_ptr() } else { ptr::null() };
    col.hint = match kind.as_str() {
        "money" => SIFT_CHINT_NUM64,
        "bool" => SIFT_CHINT_BOOL,
        "list" => F2T_CHINT_LIST,
        "view" => SIFT_CHINT_VIEW,
        "uuid" => SIFT_CHINT_UUID,
        "num128" => SIFT_CHINT_NUM128,
        "interval" => SIFT_CHINT_INTERVAL,
        _ => SIFT_CHINT_AUTO,
    };
    col.scale = 2;

    let (_raw, _desc, v) = encode_and_open_one(&col, nu, alg, tier)?;
    // SAFETY: `CChunk` is POD.
    let mut ck: CChunk = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_chunk_open` returns `SiftStatus`.
    check_st(unsafe { sift_r3_chunk_open(&v, 1, &mut ck, &mut eb) }, &eb)?;

    let mut legacy = true;
    if col.kind == SIFT_CELL_INT as i32 {
        let mut o = vec![0i64; nu];
        let mut on = vec![false; nu];
        // SAFETY: `sift_rs_granule_ints` returns `SiftStatus`.
        check_st(
            unsafe { sift_rs_granule_ints(&v, 0, o.as_mut_ptr(), on.as_mut_ptr(), &mut eb) },
            &eb,
        )?;
        for r in 0..nu {
            legacy &= on[r] == isnull[r] && (on[r] || o[r] == gi[r]);
        }
    } else if col.kind == SIFT_CELL_F8 as i32 {
        let mut o = vec![0.0f64; nu];
        let mut on = vec![false; nu];
        // SAFETY: `sift_rs_granule_f8` returns `SiftStatus`.
        check_st(
            unsafe { sift_rs_granule_f8(&v, 0, o.as_mut_ptr(), on.as_mut_ptr(), &mut eb) },
            &eb,
        )?;
        for r in 0..nu {
            legacy &= on[r] == isnull[r] && (on[r] || o[r].to_bits() == gf[r].to_bits());
        }
    } else {
        // SAFETY: `CStrCell` is POD.
        let mut o: Vec<CStrCell> = vec![unsafe { zeroed() }; nu];
        // SAFETY: `sift_rs_granule_strs_range` returns `SiftStatus`.
        check_st(
            unsafe { sift_rs_granule_strs_range(&v, 0, 0, n, true, o.as_mut_ptr(), &mut eb) },
            &eb,
        )?;
        for r in 0..nu {
            let eq = o[r].isnull == isnull[r]
                && (o[r].isnull
                    || (o[r].len as usize == gs[r].len()
                        && unsafe {
                            // SAFETY: `o[r].p` has `o[r].len` valid bytes.
                            slice::from_raw_parts(o[r].p.cast::<u8>(), o[r].len as usize)
                                == gs[r].as_slice()
                        }));
            legacy &= eq;
        }
    }

    let mut out_tags = vec![0u8; nu];
    let mut ntags = 0;
    // SAFETY: `sift_rs_granule_tags` returns `SiftStatus`.
    check_st(
        unsafe { sift_rs_granule_tags(&v, 0, out_tags.as_mut_ptr(), &mut ntags, &mut eb) },
        &eb,
    )?;
    let mut tags_ok = true;
    for r in 0..nu {
        tags_ok &= out_tags[r] == if tags { tag[r] } else { 0 };
    }

    let narrow = col.kind == SIFT_CELL_INT as i32
        && !matches!(kind.as_str(), "list" | "money" | "bool")
        && gi.iter().all(|&x| x == i64::from(x as i32));

    let mut vec_ok = true;
    if kind != "list" {
        let mut types = vec![vec_type_for(&kind, narrow)];
        if ck.enc == SIFT_CENC_DICT_CODE {
            types.push(SVEC_DICT32 as c_int);
        }
        // SAFETY: `ck.ref_` is valid from `sift_r3_chunk_open`.
        let cref_flags = unsafe { (*ck.ref_).flags };
        for vt in types {
            let mut dbuf = vec![0u64; (F2T_VEC_LEN * 16 + F2T_VEC_PAD) / 8 + 16];
            let mut vbuf = vec![0u64; F2T_VEC_WORDS + 8];
            // SAFETY: `CSiftVec` is POD.
            let mut dst: CSiftVec = unsafe { zeroed() };
            dst.vtype = vt;
            dst.data = dbuf.as_mut_ptr().cast();
            dst.valid = vbuf.as_mut_ptr();
            let mut from = 0usize;
            while from < nu {
                let cnt = F2T_VEC_LEN.min(nu - from);
                let has_exc = decode_vec_slice(&v, from, cnt, &mut dst)?;
                vec_ok &= has_exc == (tags && (cref_flags & SIFT_CHUNK_HAS_OVERFLOW) != 0);
                for r in 0..cnt {
                    if vt as u32 == SVEC_DICT32 {
                        // SAFETY: `dst.dict` is a valid `CSiftGranuleDict` and `dst.data` holds `u32` codes.
                        unsafe {
                            let d = &*dst.dict.cast::<CSiftGranuleDict>();
                            let code = *dst.data.cast::<u32>().add(r) as usize;
                            let vr =
                                dst.all_valid || ((*dst.valid.add(r >> 6) >> (r & 63)) & 1) != 0;
                            let ok = vr == !isnull[from + r]
                                && (!vr || {
                                    let o0 = *d.off.add(code) as usize;
                                    let o1 = *d.off.add(code + 1) as usize;
                                    o1 - o0 == gs[from + r].len()
                                        && slice::from_raw_parts(
                                            d.bytes.cast::<u8>().add(o0),
                                            o1 - o0,
                                        ) == gs[from + r].as_slice()
                                });
                            vec_ok &= ok;
                        }
                    } else {
                        vec_ok &= vec_row_ok(&gi, &gf, &gs, &isnull, &dst, r, from + r);
                    }
                }
                if kind == "money" {
                    vec_ok &= dst.scale == 2;
                }
                from += F2T_VEC_LEN;
            }
        }
    } else {
        // SAFETY: `CArrayLayout` is POD.
        let mut lay: CArrayLayout = unsafe { zeroed() };
        let mut ok = false;
        // SAFETY: `sift_r3_granule_array_layout_valid` returns `SiftStatus`.
        check_st(
            unsafe {
                sift_r3_granule_array_layout_valid(
                    &v,
                    0,
                    &mut lay,
                    ptr::null_mut(),
                    &mut ok,
                    &mut eb,
                )
            },
            &eb,
        )?;
        vec_ok = ok && lay.n_parents == nu as u32;
        let mut total = 0u32;
        for r in 0..nu {
            if !vec_ok {
                break;
            }
            // SAFETY: `lay.offsets`, `lay.lengths`, `lay.block_elem_off` are valid for `nu`.
            unsafe {
                let want_len = if isnull[r] { 0 } else { gi[r] as u32 };
                vec_ok &= *lay.offsets.add(r) == total && *lay.lengths.add(r) == want_len;
                total += *lay.lengths.add(r);
                vec_ok &= r % 64 != 0 || *lay.block_elem_off.add(r / 64) == *lay.offsets.add(r);
            }
        }
        if vec_ok {
            // SAFETY: `block_elem_off[(nu + 63) / 64]` is valid.
            vec_ok &=
                lay.n_elems == total && unsafe { *lay.block_elem_off.add((nu + 63) / 64) == total };
        }
    }

    // SAFETY: `ck.ref_` is valid.
    let cref = unsafe { *ck.ref_ };
    SqlRet::text(&format!(
        "enc={} bytes={} wrapped={} legacy={} vec={} tags={}",
        enc_label(cref.enc),
        cref.len,
        if (cref.flags & SIFT_CHUNK_COMPRESSED) != 0 {
            "t"
        } else {
            "f"
        },
        if legacy { "ok" } else { "BAD" },
        if vec_ok { "ok" } else { "BAD" },
        if tags_ok { "ok" } else { "BAD" }
    ))
}

pub use super::enc_extra::*;
