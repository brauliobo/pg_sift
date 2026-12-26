//! SQL test harnesses for `enc` (granule chunk encodings, sparse validity, key-present,
//! FSST symbol table, zstd dict count, and column codec stats).

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_abi::agg::SVEC_I64;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_host::SiftError;

use crate::codec::{
    SiftFsst, sift_fsst_decode, sift_fsst_decode_strs, sift_fsst_encode, sift_fsst_read_table,
    sift_fsst_train,
};
use crate::f2d_storage_ffi::abi::{CColIn, SIFT_CELL_INT, SIFT_CHINT_AUTO, pg_free};
use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CChunkRef, SIFT_CHUNK_ALL_VALID, SIFT_DICT_KIND_ZSTD, SIFT_ENC_MASK, SIFT_FSST_SLACK,
};
use crate::f2d_storage_ffi::granule_core_ffi::{sift_rs_granule_ints, sift_rs_granule_tags};
use crate::f2d_storage_ffi::test_sql::common::{
    CPlanSnap, enc_label, granule_chunk_refs, open_part_granule_rs, part_dicts_rs, part_open_rs,
    plan_cache_get_rs,
};
use crate::f2d_storage_ffi::test_sql::host::{
    LOCK_ACCESS_SHARE, RelGuard, SqlRet, arg_bool, arg_i32, arg_opt_bool, arg_string, check_st,
    d_i32, d_i64, datum_text, err_param, srf_begin, srf_put,
};
use crate::r3_col_ffi::compress::{sift_colz_available, sift_colz_bound, sift_colz_compress};
use crate::r3_f2_gp_ffi::granule_abi::CSiftVec;
use crate::r3_f2_gp_ffi::granule_dec_ffi::exports::{
    sift_r3_chunk_open, sift_r3_chunk_validity_len, sift_r3_granule_nonnull_rows,
};
use crate::r3_f2_gp_ffi::granule_vec_ffi::layout::sift_r3_granule_decode_key_present;

use crate::f2::storage::abi::consts::F2T_CC_ALG_LZ4;
use crate::f2::storage::abi::consts::F2T_CC_ALG_ZSTD;
use crate::f2::storage::abi::consts::F2T_TIER_WARM_L1;
const F2T_CHINT_KEY_PRESENT: u8 = 8;
const F2T_CHUNK_ALL_NULL: u16 = 1 << 1;
const F2T_ENC_NULL_SPARSE: u16 = 0x0100;
const F2T_ENC_NONNULL_SPARSE: u16 = 0x0400;
const F2T_ENC_KEY_ALL_PRESENT: u16 = 0x0800;
const F2T_ENC_KEY_ALL_ABSENT: u16 = 0x1000;
const F2T_ENC_KEY_EQ_VALID: u16 = 0x2000;
const F2T_ENC_KEY_HAS_MASK: u16 = 0x4000;
const F2T_KP_ARRAY16: u8 = 1;
const F2T_KP_NEG_ARRAY16: u8 = 2;
const F2T_COLTAG_STRING: u8 = 1;
const F2T_COLTAG_JNULL: u8 = 7;
const F2T_COLTAG_ROOTKEY: u8 = 9;
const F2T_FSST_ESCAPE: u8 = 255;

#[allow(unused_imports)]
use crate::f2::consts::F2T_VEC_WORDS;
use crate::f2::storage::abi::consts::F2T_VEC_LEN;
use crate::f2::storage::abi::consts::F2T_VEC_PAD;

#[repr(C)]
struct CKeyPresentHdr {
    mode: u8,
}

unsafe extern "C" {
    static mut sift_test_fsst_len_decoded: u64;
}

use super::enc::*;

fn validity_label(r: &CChunkRef) -> &'static str {
    if (r.flags & F2T_CHUNK_ALL_NULL) != 0 {
        "ALL_NULL"
    } else if (r.flags & SIFT_CHUNK_ALL_VALID) != 0 {
        "ALL_VALID"
    } else if (r.enc & F2T_ENC_NONNULL_SPARSE) != 0 {
        "NONNULL_SPARSE"
    } else if (r.enc & F2T_ENC_NULL_SPARSE) != 0 {
        "NULL_SPARSE"
    } else {
        "BITMAP"
    }
}

pub fn sql_f2_sparse(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let n = arg_i32(fcinfo, 0)?;
    let nvalid = arg_i32(fcinfo, 1)?;
    if n < 1 || n as usize > SIFT_GRANULE_ROWS || nvalid < 0 || nvalid > n {
        return Err(err_param(format!(
            "rows must be 1 to {SIFT_GRANULE_ROWS} and values at most the rows"
        )));
    }
    let nu = n as usize;
    let nv = nvalid as usize;
    let order = shuffled_rows(nu, 99);
    let mut vals = vec![0i64; nu];
    let mut isnull = vec![true; nu];
    for &idx in &order[..nv] {
        isnull[idx] = false;
        vals[idx] = 1_000_000 + idx as i64;
    }
    // SAFETY: `CColIn` is POD.
    let mut col: CColIn = unsafe { zeroed() };
    col.kind = SIFT_CELL_INT as i32;
    col.i = vals.as_ptr();
    col.isnull = isnull.as_ptr();
    let (_raw, _desc, v) = encode_and_open_one(&col, nu, -1, F2T_TIER_WARM_L1)?;
    // SAFETY: chunk[1] immediately follows `CGranuleHeader + CChunkRef`.
    let cref = unsafe {
        ptr::read_unaligned(
            v.hdr
                .cast::<u8>()
                .add(
                    core::mem::size_of::<crate::f2d_storage_ffi::granule_abi::CGranuleHeader>()
                        + core::mem::size_of::<CChunkRef>(),
                )
                .cast::<CChunkRef>(),
        )
    };
    let mut eb = SiftErrBuf::zeroed();
    let mut o = vec![0i64; nu];
    let mut on = vec![false; nu];
    // SAFETY: `sift_rs_granule_ints` returns `SiftStatus`.
    check_st(
        unsafe { sift_rs_granule_ints(&v, 0, o.as_mut_ptr(), on.as_mut_ptr(), &mut eb) },
        &eb,
    )?;
    let ints_ok = (0..nu).all(|r| on[r] == isnull[r] && (on[r] || o[r] == vals[r]));

    let mut rows = vec![0u16; nu + 1];
    let mut cnt = 0u16;
    // SAFETY: `sift_r3_granule_nonnull_rows` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_r3_granule_nonnull_rows(&v, 0, rows.as_mut_ptr(), n as u16, &mut cnt, &mut eb)
        },
        &eb,
    )?;
    let mut rows_ok = usize::from(cnt) == nv;
    for i in 0..usize::from(cnt) {
        rows_ok &= !isnull[rows[i] as usize] && (i == 0 || rows[i] > rows[i - 1]);
    }
    let mut cap_ok = true;
    if nv > 0 {
        let mut cnt2 = 0u16;
        // SAFETY: `sift_r3_granule_nonnull_rows` returns `SiftStatus`.
        check_st(
            unsafe {
                sift_r3_granule_nonnull_rows(
                    &v,
                    0,
                    rows.as_mut_ptr(),
                    (nv - 1) as u16,
                    &mut cnt2,
                    &mut eb,
                )
            },
            &eb,
        )?;
        cap_ok = usize::from(cnt2) == nv;
    }

    let mut dbuf = vec![0i64; F2T_VEC_LEN + F2T_VEC_PAD];
    let mut vbuf = vec![0u64; F2T_VEC_WORDS + 8];
    // SAFETY: `CSiftVec` is POD.
    let mut dst: CSiftVec = unsafe { zeroed() };
    dst.vtype = SVEC_I64 as c_int;
    dst.data = dbuf.as_mut_ptr().cast();
    dst.valid = vbuf.as_mut_ptr();
    let mut vec_ok = true;
    let mut from = 0usize;
    while from < nu {
        let c = F2T_VEC_LEN.min(nu - from);
        let _ = decode_vec_slice(&v, from, c, &mut dst)?;
        for r in 0..c {
            let valid = dst.all_valid || ((vbuf[r >> 6] >> (r & 63)) & 1) != 0;
            vec_ok &= valid == !isnull[from + r] && (isnull[from + r] || dbuf[r] == vals[from + r]);
        }
        from += F2T_VEC_LEN;
    }
    let mut vlen = 0u32;
    // SAFETY: `sift_r3_chunk_validity_len` returns `SiftStatus`.
    check_st(
        unsafe { sift_r3_chunk_validity_len(&cref, n, &mut vlen, &mut eb) },
        &eb,
    )?;
    SqlRet::text(&format!(
        "validity={} validity_bytes={vlen} chunk_bytes={} nonnull={} ints={} rows={} cap={} vec={}",
        validity_label(&cref),
        cref.len,
        cref.nnonnull,
        if ints_ok { "ok" } else { "BAD" },
        if rows_ok { "ok" } else { "BAD" },
        if cap_ok { "ok" } else { "BAD" },
        if vec_ok { "ok" } else { "BAD" },
    ))
}

fn key_label(r: &CChunkRef, keyp: *const c_void) -> &'static str {
    if (r.enc & F2T_ENC_KEY_ALL_ABSENT) != 0 {
        return "ALL_ABSENT";
    }
    if (r.enc & F2T_ENC_KEY_ALL_PRESENT) != 0 {
        return "ALL_PRESENT";
    }
    if (r.enc & F2T_ENC_KEY_EQ_VALID) != 0 {
        return "EQ_VALID";
    }
    if (r.enc & F2T_ENC_KEY_HAS_MASK) == 0 || keyp.is_null() {
        return "NONE";
    }
    // SAFETY: `keyp` points to `SiftKeyPresentHdr`.
    let mode = unsafe { (*keyp.cast::<CKeyPresentHdr>()).mode };
    match mode {
        F2T_KP_ARRAY16 => "MASK_ARRAY16",
        F2T_KP_NEG_ARRAY16 => "MASK_NEG_ARRAY16",
        _ => "MASK_BITMAP",
    }
}

pub fn sql_f2_key(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let n = arg_i32(fcinfo, 0)?;
    let nvalid = arg_i32(fcinfo, 1)?;
    let njnull = arg_i32(fcinfo, 2)?;
    let novf = arg_i32(fcinfo, 3)?;
    let nroot = arg_i32(fcinfo, 4)?;
    let presence_only = arg_bool(fcinfo, 5)?;
    if n < 1
        || n as usize > SIFT_GRANULE_ROWS
        || nvalid < 0
        || njnull < 0
        || novf < 0
        || nroot < 0
        || nvalid + njnull + novf + nroot > n
    {
        return Err(err_param(format!(
            "rows must be 1 to {SIFT_GRANULE_ROWS} and the rows that have the key at most the rows"
        )));
    }
    let nu = n as usize;
    let order = shuffled_rows(nu, 7);
    let mut vals = vec![0i64; nu];
    let mut isnull = vec![true; nu];
    let mut present = vec![false; nu];
    let mut tag = vec![0u8; nu];
    let total_k = (nvalid + njnull + novf + nroot) as usize;
    for k in 0..total_k {
        let r = order[k];
        present[r] = true;
        if k < nvalid as usize {
            isnull[r] = false;
            vals[r] = 500 + r as i64;
        } else if k < (nvalid + njnull) as usize {
            tag[r] = F2T_COLTAG_JNULL;
        } else if k < (nvalid + njnull + novf) as usize {
            tag[r] = F2T_COLTAG_STRING;
        } else {
            tag[r] = F2T_COLTAG_ROOTKEY;
        }
    }
    if presence_only {
        tag.fill(0);
        for r in 0..nu {
            isnull[r] = !present[r];
            vals[r] = 0;
        }
    }
    // SAFETY: `CColIn` is POD.
    let mut col: CColIn = unsafe { zeroed() };
    col.kind = SIFT_CELL_INT as i32;
    col.i = vals.as_ptr();
    col.isnull = isnull.as_ptr();
    col.tag = if presence_only {
        ptr::null()
    } else {
        tag.as_ptr()
    };
    col._pad1 = 1; // `key_leaf = true` at byte offset 65 of `SiftColIn`.
    col.hint = if presence_only {
        F2T_CHINT_KEY_PRESENT
    } else {
        SIFT_CHINT_AUTO
    };
    let (_raw, _desc, v) = encode_and_open_one(&col, nu, -1, F2T_TIER_WARM_L1)?;
    // SAFETY: `CChunk` is POD.
    let mut ck: CChunk = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_chunk_open` returns `SiftStatus`.
    check_st(unsafe { sift_r3_chunk_open(&v, 1, &mut ck, &mut eb) }, &eb)?;
    // SAFETY: `ck.ref_` is valid; `ck._f56` is the `keyp` pointer inside `SiftChunk`.
    let cref = unsafe { *ck.ref_ };
    let keyp = ck._f56.cast_const();
    let label = key_label(&cref, keyp);
    let npresent = present.iter().filter(|&&b| b).count();

    let mut decode_ok = true;
    let mut states = [0i32; 3];
    let mut from = 0usize;
    while from < nu {
        let cnt = 2000usize.min(nu - from);
        let mut mask = [0u64; F2T_VEC_WORDS];
        let mut st_out: c_int = 0;
        // SAFETY: `sift_r3_granule_decode_key_present` returns `SiftStatus`.
        check_st(
            unsafe {
                sift_r3_granule_decode_key_present(
                    &v,
                    0,
                    from as u16,
                    cnt as u16,
                    mask.as_mut_ptr(),
                    &mut st_out,
                    &mut eb,
                )
            },
            &eb,
        )?;
        let exp = present[from..from + cnt].iter().filter(|&&b| b).count();
        states[st_out as usize] += 1;
        decode_ok &= (st_out == 0) == (exp == 0) && (st_out == 1) == (exp == cnt);
        if st_out == 2 {
            for r in 0..cnt {
                decode_ok &= (((mask[r >> 6] >> (r & 63)) & 1) != 0) == present[from + r];
            }
        }
        from += 2000;
    }
    let mut tags_ok = true;
    if !presence_only {
        let mut out_tags = vec![0u8; nu];
        let mut ntags = 0;
        // SAFETY: `sift_rs_granule_tags` returns `SiftStatus`.
        check_st(
            unsafe { sift_rs_granule_tags(&v, 0, out_tags.as_mut_ptr(), &mut ntags, &mut eb) },
            &eb,
        )?;
        tags_ok = (0..nu).all(|r| out_tags[r] == tag[r]);
    }
    let key_bytes = if keyp.is_null() {
        0u32
    } else {
        (ck.body as usize).saturating_sub(keyp as usize) as u32
    };
    SqlRet::text(&format!(
        "key={label} enc={} chunk_bytes={} key_bytes={key_bytes} present={npresent} decode={} tags={} slices(zero,one,bits)={},{},{}",
        enc_label(cref.enc),
        cref.len,
        if decode_ok { "ok" } else { "BAD" },
        if tags_ok { "ok" } else { "BAD" },
        states[0],
        states[1],
        states[2],
    ))
}

pub fn sql_f2_fsst(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let pat = arg_string(fcinfo, 0)?;
    let n = arg_i32(fcinfo, 1)?;
    let detail = arg_opt_bool(fcinfo, 2)?.unwrap_or(false);
    if !(1..=100_000).contains(&n) {
        return Err(err_param("strings must be 1 to 100000"));
    }
    let nu = n as usize;
    let mut rs = 777u64;
    let mut raw = 0u64;
    let mut strs: Vec<Vec<u8>> = Vec::with_capacity(nu);
    let mut cat = Vec::new();
    for r in 0..nu {
        let b = fsst_gen(&pat, r, &mut rs)?;
        raw += b.len() as u64;
        cat.extend_from_slice(&b);
        strs.push(b);
    }
    let ptrs: Vec<*const c_char> = strs.iter().map(|b| b.as_ptr().cast()).collect();
    let lens: Vec<u32> = strs.iter().map(|b| b.len() as u32).collect();
    // SAFETY: `SiftFsst` is POD.
    let mut t: Box<SiftFsst> = Box::new(unsafe { zeroed() });
    let mut t2: Box<SiftFsst> = Box::new(unsafe { zeroed() });
    let mut permille = 0u32;
    // SAFETY: `sift_fsst_train` is pure Rust.
    unsafe {
        sift_fsst_train(
            &mut *t,
            ptrs.as_ptr(),
            lens.as_ptr(),
            nu as u32,
            &mut permille,
        )
    };

    let mut enc = vec![0u8; (2 * raw as usize) + 2];
    let mut one = vec![0u8; 8 * 2 * 8192 + SIFT_FSST_SLACK as usize];
    let mut off = vec![0u32; nu + 1];
    let mut coded = 0u32;
    let mut alone = true;
    for r in 0..nu {
        // SAFETY: `sift_fsst_encode` / `sift_fsst_decode` are pure Rust.
        let l = unsafe {
            sift_fsst_encode(
                &*t,
                strs[r].as_ptr().cast(),
                lens[r],
                enc.as_mut_ptr().add(off[r] as usize),
            )
        };
        off[r + 1] = off[r] + l;
        coded += l;
        let dec = unsafe {
            sift_fsst_decode(&*t, enc.as_ptr().add(off[r] as usize), l, one.as_mut_ptr())
        };
        alone &= dec == lens[r] && &one[..lens[r] as usize] == strs[r].as_slice();
    }
    enc[coded as usize] = 0;

    let mut out = vec![0u8; raw as usize + SIFT_FSST_SLACK as usize];
    let mut outoff = vec![0u32; nu + 1];
    // SAFETY: `sift_fsst_decode_strs` is pure Rust.
    let mut run = unsafe {
        sift_fsst_decode_strs(
            &*t,
            enc.as_ptr(),
            off.as_ptr(),
            nu as u32,
            out.as_mut_ptr(),
            out.len() as u64,
            outoff.as_mut_ptr(),
        )
    };
    if run {
        for r in 0..nu {
            let o0 = outoff[r] as usize;
            let o1 = outoff[r + 1] as usize;
            run &= o1 - o0 == lens[r] as usize && &out[o0..o1] == strs[r].as_slice();
        }
    }

    // Serialize FSST table (matching `sift_fsst_put_table` in `src/col/fsst.h`: u32 nsym + lens + syms, 8-byte padded).
    let mut tbl = Vec::new();
    let nsym = t.nsym;
    tbl.extend_from_slice(&nsym.to_le_bytes());
    for i in 0..nsym as usize {
        tbl.push(t.len[i]);
    }
    for i in 0..nsym as usize {
        let len_i = t.len[i] as usize;
        tbl.extend_from_slice(&t.sym[i][..len_i]);
    }
    while tbl.len() % 8 != 0 {
        tbl.push(0);
    }

    // SAFETY: `sift_fsst_read_table` is pure Rust.
    let read_n = unsafe { sift_fsst_read_table(&mut *t2, tbl.as_ptr(), tbl.len() as u32) };
    let mut stored = tbl.len() % 8 == 0 && read_n == tbl.len() as u32 && t2.nsym == t.nsym;
    if stored {
        for r in 0..nu {
            let mut again = vec![0u8; 2 * lens[r] as usize + 1];
            // SAFETY: `sift_fsst_encode` is pure Rust.
            let l = unsafe {
                sift_fsst_encode(&*t2, strs[r].as_ptr().cast(), lens[r], again.as_mut_ptr())
            };
            let o0 = off[r] as usize;
            let o1 = off[r + 1] as usize;
            stored &= l as usize == o1 - o0 && &again[..l as usize] == &enc[o0..o1];
        }
    }

    let mut zbytes = [0usize; 3];
    if raw > 0 {
        for a in [F2T_CC_ALG_LZ4, F2T_CC_ALG_ZSTD] {
            if sift_colz_available(a) {
                let cap = sift_colz_bound(a, raw as usize);
                let mut z = vec![0u8; cap];
                // SAFETY: `sift_colz_compress` is safe over `cat` and `z`.
                zbytes[a as usize] = unsafe {
                    sift_colz_compress(
                        a,
                        0,
                        cat.as_ptr().cast(),
                        raw as usize,
                        z.as_mut_ptr().cast(),
                        cap,
                    )
                };
            }
        }
    }
    let vs_lz4 = if zbytes[F2T_CC_ALG_LZ4 as usize] > 0 {
        if (coded as usize) < zbytes[F2T_CC_ALG_LZ4 as usize] {
            "fsst"
        } else {
            "lz4"
        }
    } else {
        "n/a"
    };
    let cut = [F2T_FSST_ESCAPE, 0u8];
    let cutoff = [0u32, 1u32];
    let mut o2 = [0u32; 2];
    let mut o = [0u8; 32];
    // SAFETY: `sift_fsst_decode_strs` / `sift_fsst_decode` reject truncated escape.
    stored &= !unsafe {
        sift_fsst_decode_strs(
            &*t,
            cut.as_ptr(),
            cutoff.as_ptr(),
            1,
            o.as_mut_ptr(),
            32,
            o2.as_mut_ptr(),
        )
    } && unsafe { sift_fsst_decode(&*t, cut.as_ptr(), 1, o.as_mut_ptr()) } == u32::MAX;

    let extra = if detail {
        format!(
            " raw={raw} coded={coded} lz4={} zstd={} sample_permille={permille}",
            zbytes[F2T_CC_ALG_LZ4 as usize], zbytes[F2T_CC_ALG_ZSTD as usize]
        )
    } else {
        String::new()
    };
    SqlRet::text(&format!(
        "alone={} run={} stored={} symbols={} smaller_than_raw={} smaller_than_lz4={vs_lz4}{extra}",
        if alone { "ok" } else { "BAD" },
        if run { "ok" } else { "BAD" },
        if stored { "ok" } else { "BAD" },
        t.nsym,
        if u64::from(coded) < raw { "t" } else { "f" },
    ))
}

pub fn sql_f2_fsst_len_decoded(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    // SAFETY: backend-local test counter.
    let val = unsafe {
        let v = sift_test_fsst_len_decoded as i64;
        if reset {
            sift_test_fsst_len_decoded = 0;
        }
        v
    };
    Ok(SqlRet::i64(val))
}

pub fn sql_f2_zstd_dict_count(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    // SAFETY: `plan_cache_get_rs` returns a valid `SiftPlanSnapshot`.
    let plan = unsafe { &*plan_cache_get_rs(rel.raw())?.cast::<CPlanSnap>() };
    let mut cnt = 0i32;
    for i in 0..plan.npartitions as usize {
        // SAFETY: `plan.partitions` and `plan.partlists` have `npartitions` entries.
        let (part_id, plist) =
            unsafe { ((*plan.partitions.add(i)).part_id, &*plan.partlists.add(i)) };
        for j in 0..plist.nparts as usize {
            // SAFETY: `plist.parts` has `plist.nparts` entries.
            let d = unsafe { &*plist.parts.add(j) };
            let part = part_open_rs(rel.raw(), d.header_blk, d.part_gen, part_id as u32)?;
            let dicts = part_dicts_rs(rel.raw(), part)?;
            if !dicts.is_null() {
                // SAFETY: `dicts` has `n` entries in `d`.
                let ds = unsafe { slice::from_raw_parts((*dicts).d, (*dicts).n as usize) };
                for dd in ds {
                    if c_int::from(dd.kind) == SIFT_DICT_KIND_ZSTD {
                        cnt += 1;
                    }
                }
            }
        }
    }
    Ok(SqlRet::i32(cnt))
}

pub fn sql_f2_col_codec_stats(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let rsi = srf_begin(fcinfo)?;
    // SAFETY: `plan_cache_get_rs` returns a valid `SiftPlanSnapshot`.
    let plan = unsafe { &*plan_cache_get_rs(rel.raw())?.cast::<CPlanSnap>() };

    let mut chunks = [[0i32; 32]; 64];
    let mut bytes = [[0i64; 32]; 64];
    let mut nrows = [[0i64; 32]; 64];
    let mut nchunks = 0usize;

    for i in 0..plan.npartitions as usize {
        // SAFETY: `plan.partitions` and `plan.partlists` have `npartitions` entries.
        let (part_id, plist) =
            unsafe { ((*plan.partitions.add(i)).part_id, &*plan.partlists.add(i)) };
        for j in 0..plist.nparts as usize {
            // SAFETY: `plist.parts` has `plist.nparts` entries.
            let d = unsafe { &*plist.parts.add(j) };
            let part = part_open_rs(rel.raw(), d.header_blk, d.part_gen, part_id as u32)?;
            // SAFETY: `part` is a valid opened `CSiftPart`.
            let ng = unsafe { (*part).hdr.ngranules };
            for g in 0..ng {
                let (rec, gd, v) = open_part_granule_rs(rel.raw(), part, g)?;
                let crefs = granule_chunk_refs(&v, 64);
                nchunks = nchunks.max(crefs.len());
                for (c, cr) in crefs.iter().enumerate() {
                    let e = (cr.enc & SIFT_ENC_MASK & 31) as usize;
                    chunks[c][e] += 1;
                    bytes[c][e] += i64::from(cr.len);
                    nrows[c][e] += i64::from(gd.nrows);
                }
                // SAFETY: `rec` was allocated by `sift_r3_part_read_granule_cols`.
                unsafe { pg_free(rec.cast()) };
            }
        }
    }

    for c in 0..nchunks {
        for e in 0..32 {
            if chunks[c][e] > 0 {
                let vals = [
                    d_i32(c as i32 - 1),
                    datum_text(enc_label(e as u16))?,
                    d_i32(chunks[c][e]),
                    d_i64(bytes[c][e]),
                    d_i64(nrows[c][e]),
                ];
                srf_put(rsi, &vals, &[false; 5])?;
            }
        }
    }
    Ok(SqlRet::Void)
}
