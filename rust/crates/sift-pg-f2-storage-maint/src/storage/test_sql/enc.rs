use crate::f2::storage::abi::base::{
    CColIn, CGranuleDesc, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO,
    SIFT_CHINT_BOOL, SIFT_CHINT_INTERVAL, SIFT_CHINT_NUM64, SIFT_CHINT_NUM128, SIFT_CHINT_UUID,
    SIFT_CHINT_VIEW, pg_free,
};
use crate::f2::storage::abi::consts::F2T_TIER_HOT_L0;
pub(super) use crate::f2::storage::abi::consts::{
    F2T_CC_ALG_LZ4, F2T_CC_ALG_ZSTD, F2T_TIER_WARM_L1,
};
use crate::f2::storage::abi::granule::{
    CChunk, CGranuleIn, CGranuleView, CStrCell, CStringInfoData, SIFT_CENC_DICT_CODE,
    SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_HAS_OVERFLOW, sift_f2d_gran_sb_init,
};
use crate::f2::storage::abi::granule_gp::{CArrayLayout, CSiftVec};
use crate::f2::storage::granule::core::{
    sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_open, sift_rs_granule_strs_range,
    sift_rs_granule_tags,
};
use crate::f2::storage::granule::dec::exports::sift_r3_chunk_open;
use crate::f2::storage::granule::put::sift_rs_granule_encode;
use crate::f2::storage::granule::vec::layout::{
    sift_r3_granule_array_layout_valid, sift_r3_granule_decode_vec,
};
use crate::f2::storage::test_sql::common::{enc_label, lcg_rnd};
use crate::f2::storage::test_sql::host::{
    F2T_FROZEN_XID, SqlRet, arg_bool, arg_i32, arg_string, err_param,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::agg::{
    SVEC_BOOL, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128,
    SVEC_STRVIEW, SVEC_UUID,
};
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_base::zero::FromZeros;
const F2T_CHINT_LIST: u8 = 7;
pub(super) use crate::f2::consts::F2T_VEC_WORDS;
pub(super) use crate::f2::storage::abi::consts::{F2T_VEC_LEN, F2T_VEC_PAD};
#[repr(C)]
pub(crate) struct CStrViewRaw {
    pub len: u32,
    pub prefix: [u8; 4],
    pub tail_or_ptr: u64,
}
const ENCODING_TEST_WORDS: [&str; 16] = [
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
            let word = ENCODING_TEST_WORDS[(lcg_rnd(rs) % 16) as usize];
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
                let word = ENCODING_TEST_WORDS[(lcg_rnd(rs) % 16) as usize];
                let num = (lcg_rnd(rs) % 1000) as u32;
                out.extend_from_slice(format!("{word}{num} ").as_bytes());
            }
        }
        "mixed" => {
            if r % 7 != 0 {
                let id = (lcg_rnd(rs) % 100_000) as u32;
                let word = ENCODING_TEST_WORDS[(lcg_rnd(rs) % 16) as usize];
                out.extend_from_slice(format!("k{id}/{word}").as_bytes());
            }
        }
        _ => return Err(err_param(format!("unknown pattern \"{pat}\""))),
    }
    Ok(out)
}
fn alg_of(name: &str) -> c_int {
    match name {
        "lz4" => F2T_CC_ALG_LZ4 as i32,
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
    }) as i32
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
    let mut gin: CGranuleIn = FromZeros::new_zeroed();
    gin.nrows = n as i32;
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
    crate::guard::call_host(|eb| unsafe { sift_f2d_gran_sb_init(&mut out, eb) })?;
    crate::guard::call_host(|eb| unsafe { sift_rs_granule_encode(&mut out, &gin, &mut desc, eb) })?;
    let raw = unsafe {
        let v =
            sift_pg_base::guard::opt_slice(out.data.cast::<u8>(), out.len.max(0) as usize).to_vec();
        if !out.data.is_null() {
            pg_free(out.data);
        }
        v
    };
    let mut view: CGranuleView = FromZeros::new_zeroed();
    unsafe { sift_rs_granule_open(raw.as_ptr().cast(), desc.data_len, &desc, &mut view) }?;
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
fn vec_row_ok(
    gi: &[i64],
    gf: &[f64],
    gs: &[Vec<u8>],
    isnull: &[bool],
    v: &CSiftVec,
    r: usize,
    row: usize,
) -> bool {
    unsafe {
        let valid = v.all_valid || {
            let vw = sift_pg_base::guard::opt_slice(v.valid, (r >> 6) + 1);
            ((vw[r >> 6] >> (r & 63)) & 1) != 0
        };
        if valid == isnull[row] {
            return false;
        }
        if !valid {
            return true;
        }
        let esz = elem_size(v.vtype);
        let d = v.data.cast::<u8>().byte_add(r * esz);
        match v.vtype as u32 {
            SVEC_BOOL => (*d != 0) == (gi[row] != 0),
            SVEC_I32 => ptr::read_unaligned(d.cast::<i32>()) == gi[row] as i32,
            SVEC_I64 | SVEC_NUM64 => ptr::read_unaligned(d.cast::<i64>()) == gi[row],
            SVEC_F64 => ptr::read_unaligned(d.cast::<u64>()) == gf[row].to_bits(),
            SVEC_UUID => {
                let src = &gs[row];
                let hi = u64::from_be_bytes([
                    src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
                ]);
                let lo = u64::from_be_bytes([
                    src[8], src[9], src[10], src[11], src[12], src[13], src[14], src[15],
                ]);
                let db = sift_pg_base::guard::opt_slice(d, 16);
                let d0 = u64::from_ne_bytes(db[0..8].try_into().unwrap_or([0; 8]));
                let d1 = u64::from_ne_bytes(db[8..16].try_into().unwrap_or([0; 8]));
                d0 == hi && d1 == lo
            }
            SVEC_NUM128 | SVEC_INTERVAL => sift_pg_base::guard::opt_slice(d, 16) == &gs[row][..16],
            SVEC_STRVIEW => {
                let w = &*d.cast::<CStrViewRaw>();
                let bytes = if w.len <= 12 {
                    &sift_pg_base::guard::opt_slice(d, 16)[4..4 + w.len as usize]
                } else {
                    sift_pg_base::guard::opt_slice(w.tail_or_ptr as *const u8, w.len as usize)
                };
                bytes == gs[row].as_slice()
            }
            _ => false,
        }
    }
}
pub(super) fn decode_vec_slice(
    v: &CGranuleView,
    from: usize,
    cnt: usize,
    dst: &mut CSiftVec,
) -> Result<bool, SiftError> {
    let mut exc = ptr::null();
    unsafe { sift_r3_granule_decode_vec(v, 0, from as u16, cnt as u16, dst, &mut exc) }?;
    Ok(!exc.is_null())
}
pub fn sql_f2_enc(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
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
                        "lowcard" => format!("value-{}-of-the-set", (lcg_rnd(&mut rs) % 8) as u32)
                            .into_bytes(),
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
        let mut col: CColIn = FromZeros::new_zeroed();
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
        let mut ck: CChunk = FromZeros::new_zeroed();
        sift_r3_chunk_open(&v, 1, &mut ck)?;
        let mut legacy = true;
        if col.kind == SIFT_CELL_INT as i32 {
            let mut o = vec![0i64; nu];
            let mut on = vec![false; nu];
            sift_rs_granule_ints(&v, 0, o.as_mut_ptr(), on.as_mut_ptr())?;
            for r in 0..nu {
                legacy &= on[r] == isnull[r] && (on[r] || o[r] == gi[r]);
            }
        } else if col.kind == SIFT_CELL_F8 as i32 {
            let mut o = vec![0.0f64; nu];
            let mut on = vec![false; nu];
            sift_rs_granule_f8(&v, 0, o.as_mut_ptr(), on.as_mut_ptr())?;
            for r in 0..nu {
                legacy &= on[r] == isnull[r] && (on[r] || o[r].to_bits() == gf[r].to_bits());
            }
        } else {
            let mut o: Vec<CStrCell> = vec![FromZeros::new_zeroed(); nu];
            sift_rs_granule_strs_range(&v, 0, 0, n, true, o.as_mut_ptr())?;
            for r in 0..nu {
                let eq = o[r].isnull == isnull[r]
                    && (o[r].isnull
                        || (o[r].len as usize == gs[r].len()
                            && sift_pg_base::guard::opt_slice(
                                o[r].p.cast::<u8>(),
                                o[r].len as usize,
                            ) == gs[r].as_slice()));
                legacy &= eq;
            }
        }
        let mut out_tags = vec![0u8; nu];
        let mut ntags = 0;
        sift_rs_granule_tags(&v, 0, out_tags.as_mut_ptr(), &mut ntags)?;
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
                types.push(SVEC_DICT32 as i32);
            }
            let cref_flags = (&*ck.ref_).flags;
            for vt in types {
                let mut dbuf = vec![0u64; (F2T_VEC_LEN * 16 + F2T_VEC_PAD) / 8 + 16];
                let mut vbuf = vec![0u64; F2T_VEC_WORDS + 8];
                let mut dst: CSiftVec = FromZeros::new_zeroed();
                dst.vtype = vt;
                dst.data = dbuf.as_mut_ptr().cast();
                dst.valid = vbuf.as_mut_ptr();
                for from in (0..nu).step_by(F2T_VEC_LEN) {
                    let cnt = F2T_VEC_LEN.min(nu - from);
                    let has_exc = decode_vec_slice(&v, from, cnt, &mut dst)?;
                    vec_ok &= has_exc == (tags && (cref_flags & SIFT_CHUNK_HAS_OVERFLOW) != 0);
                    for r in 0..cnt {
                        if vt as u32 == SVEC_DICT32 {
                            let d = &*dst.dict.cast::<CSiftGranuleDict>();
                            let codes_p: *const u32 = dst.data.cast();
                            let codes = sift_pg_base::guard::opt_slice(codes_p, cnt);
                            let code = codes[r] as usize;
                            let vw = sift_pg_base::guard::opt_slice(dst.valid, (cnt + 63) / 64);
                            let vr = dst.all_valid || ((vw[r >> 6] >> (r & 63)) & 1) != 0;
                            let doff = sift_pg_base::guard::opt_slice(d.off, d.n as usize + 1);
                            let ok = vr == !isnull[from + r]
                                && (!vr || {
                                    let o0 = doff[code] as usize;
                                    let o1 = doff[code + 1] as usize;
                                    o1 - o0 == gs[from + r].len()
                                        && sift_pg_base::guard::opt_slice(
                                            d.bytes.cast::<u8>().byte_add(o0),
                                            o1 - o0,
                                        ) == gs[from + r].as_slice()
                                });
                            vec_ok &= ok;
                        } else {
                            vec_ok &= vec_row_ok(&gi, &gf, &gs, &isnull, &dst, r, from + r);
                        }
                    }
                    if kind == "money" {
                        vec_ok &= dst.scale == 2;
                    }
                }
            }
        } else {
            let mut lay: CArrayLayout = FromZeros::new_zeroed();
            let mut ok = false;
            sift_r3_granule_array_layout_valid(&v, 0, &mut lay, ptr::null_mut(), &mut ok)?;
            vec_ok = ok && lay.n_parents == nu as u32;
            let offsets = sift_pg_base::guard::opt_slice(lay.offsets, nu);
            let lengths = sift_pg_base::guard::opt_slice(lay.lengths, nu);
            let block_elem_off =
                sift_pg_base::guard::opt_slice(lay.block_elem_off, nu.div_ceil(64) + 1);
            let mut total = 0u32;
            for r in 0..nu {
                if !vec_ok {
                    break;
                }
                let want_len = if isnull[r] { 0 } else { gi[r] as u32 };
                vec_ok &= offsets[r] == total && lengths[r] == want_len;
                total += lengths[r];
                vec_ok &= r % 64 != 0 || block_elem_off[r / 64] == offsets[r];
            }
            if vec_ok {
                vec_ok &= lay.n_elems == total && block_elem_off[nu.div_ceil(64)] == total;
            }
        }
        let cref = *ck.ref_;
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
}
pub use crate::storage::test_sql::enc_fsst::*;
