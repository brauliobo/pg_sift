use crate::c::CAbiHost;
use crate::core::chunk::{bitmap_count, decode_chunk_i64_inner, decode_strs_inner};
use crate::core::{
    COLK_MAGIC, COLK_TABFIRST, COLU_MAGIC, SIFT_COL_DICT_MAX_ENTRY, SIFT_COLC_KINDS,
    SIFT_COLC_NULLS, SIFT_COLC_OVF, SIFT_COLC_TAGS, SIFT_COLENC_CC, SIFT_COLENC_CONST,
    SIFT_COLENC_FOR, SIFT_COLENC_ISTR, SIFT_COLENC_PACK, SIFT_COLENC_STRS, SIFT_COLZ_OVERFLOW,
    SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SCAN_INLINE, SiftCChunkC, SiftCValsC, SiftCZoneC,
    SiftColBatchC, bit_test, codec_paylen, codec_valid, str_prefix, tags_bytes, words_of,
};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::table::col::dict::{SiftCDictC, cdict_len, sift_cdict_find};
use crate::table::col::dict_ser::{
    SiftCcPolicyC, SiftCcScanSumC, load_cenc_scan_hook, policy_from_c,
};
use crate::table::host_helpers::{si_append, si_len, si_pad};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::col::{
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_VAR, SIFT_COLTAG_MAX, SIFT_COLTAG_UNSURE,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::{CcKind, CcPolicy, CcScan, CcScanSum, encode_chunk, encode_strs};
use sift_f1_store::chunk_enc::{
    ChunkZoneSummary, istr_zone_slice, pad_vec, put_bitmap_slice, put_codec_payload,
    put_tags_slice, zone_jnull, zone_keys_slice,
};
use sift_host::SiftError;

#[inline]
fn zone_to_c(s: ChunkZoneSummary) -> SiftCZoneC {
    SiftCZoneC {
        nvals: s.nvals,
        nnull: s.nnull,
        flags: s.flags,
        min: s.min,
        max: s.max,
        sum_i: s.sum_i,
        sum_f: s.sum_f,
        set: s.set,
        ..SiftCZoneC::default()
    }
}

fn zone_keys_inner(
    key: &[i64],
    nulls: *const u64,
    ovf: *const u64,
    n: u32,
    store: u8,
) -> SiftCZoneC {
    let nw = words_of(n);
    let nulls_s = (!nulls.is_null()).then(|| unsafe { crate::guard::opt_slice(nulls, nw) });
    let ovf_s = (!ovf.is_null()).then(|| unsafe { crate::guard::opt_slice(ovf, nw) });
    zone_to_c(zone_keys_slice(key, nulls_s, ovf_s, n, store))
}
pub unsafe fn sift_cchunk_zone_keys(
    key: &[i64],
    nulls: *const u64,
    ovf: *const u64,
    n: u32,
    store: u32,
    z: *mut SiftCZoneC,
) {
    unsafe {
        if z.is_null() {
            return;
        }
        *z = zone_keys_inner(key, nulls, ovf, n, store as u8);
    }
}
fn istr_zone(nulls: *const u64, ovf: *const u64, n: u32, off: &[u32], bytes: &[u8]) -> SiftCZoneC {
    let nw = words_of(n);
    let nulls_s = (!nulls.is_null()).then(|| unsafe { crate::guard::opt_slice(nulls, nw) });
    let ovf_s = (!ovf.is_null()).then(|| unsafe { crate::guard::opt_slice(ovf, nw) });
    zone_to_c(istr_zone_slice(nulls_s, ovf_s, n, off, bytes, str_prefix))
}
pub unsafe extern "C" fn sift_rs_cchunk_zone(
    c: *const SiftCChunkC,
    store: u32,
    z: *mut SiftCZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if c.is_null() || z.is_null() {
                return Ok(());
            }
            let cr = &*c;
            let mut out = if cr.enc == SIFT_COLENC_ISTR {
                let (off, bytes) = decode_strs_inner(cr)?;
                istr_zone(cr.nulls, cr.ovf, cr.n, &off, &bytes)
            } else {
                if cr.enc == SIFT_COLENC_CC {
                    let pl = crate::guard::opt_slice(cr.payload, cr.paylen as usize);
                    let _cc = sift_codec::CcChunk::open_rows(pl, true, cr.n, &CAbiHost)?;
                }
                let mut keys = vec![0i64; cr.n as usize];
                decode_chunk_i64_inner(cr, &mut keys)?;
                zone_keys_inner(&keys, cr.nulls, cr.ovf, cr.n, store as u8)
            };
            out.flags |= zone_jnull(u32::from(cr.kmask));
            *z = out;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
fn codec_choose(span: u64, n: u32) -> (u8, u8) {
    let w = if span == 0 {
        0u8
    } else {
        (64 - span.leading_zeros()) as u8
    };
    let fw = if w <= 8 {
        8
    } else if w <= 16 {
        16
    } else if w <= 32 {
        32
    } else {
        64
    };
    if w == 0 {
        (SIFT_COLENC_CONST, 0)
    } else if codec_valid(SIFT_COLENC_PACK, w)
        && codec_paylen(SIFT_COLENC_PACK, w, n) < codec_paylen(SIFT_COLENC_FOR, fw, n)
    {
        (SIFT_COLENC_PACK, w)
    } else {
        (SIFT_COLENC_FOR, fw)
    }
}
fn put_bitmap(out: &mut Vec<u8>, bits: *const u64, n: u32) {
    let bits_s = (!bits.is_null()).then(|| unsafe { crate::guard::opt_slice(bits, words_of(n)) });
    put_bitmap_slice(out, bits_s, n);
}
fn put_tags(out: &mut Vec<u8>, vals: &SiftCValsC) {
    unsafe {
        let nov = bitmap_count(vals.ovf, vals.n);
        let nw = words_of(vals.n);
        let ovf = (!vals.ovf.is_null()).then(|| crate::guard::opt_slice(vals.ovf, nw));
        let otag =
            (!vals.otag.is_null()).then(|| crate::guard::opt_slice(vals.otag, vals.n as usize));
        put_tags_slice(out, ovf, otag, tags_bytes(nov));
    }
}
fn kinds_mask(vals: &SiftCValsC) -> u32 {
    unsafe {
        if vals.otag.is_null() || vals.n == 0 {
            return 0;
        }
        let otag = crate::guard::opt_slice(vals.otag, vals.n as usize);
        let mut mask = 0u32;
        for (i, &t) in otag.iter().enumerate() {
            if !(bit_test(vals.ovf, i as u32)) {
                mask |= 1u32 << t;
            }
        }
        mask & !(1u32 | (1u32 << SIFT_COLTAG_UNSURE))
    }
}
fn put_kinds(out: &mut Vec<u8>, vals: &SiftCValsC, mask: u32) {
    unsafe {
        out.extend_from_slice(&u64::from(mask).to_le_bytes());
        let nw = words_of(vals.n);
        let mut bits = vec![0u64; nw];
        let otag = crate::guard::opt_slice(vals.otag, vals.n as usize);
        for tag in 1..=SIFT_COLTAG_MAX {
            if ((mask >> tag) & 1) == 0 {
                continue;
            }
            bits.fill(0);
            for (i, &t) in otag.iter().enumerate() {
                if t == tag && !(bit_test(vals.ovf, i as u32)) {
                    bits[i / 64] |= 1u64 << (i % 64);
                }
            }
            for &w in &bits {
                out.extend_from_slice(&w.to_le_bytes());
            }
        }
    }
}
fn chunk_flags(z: &SiftCZoneC, tags: bool, kmask: u32) -> u8 {
    let ovf = (z.flags & SIFT_COLZ_OVERFLOW) != 0;
    (if z.nnull > 0 { SIFT_COLC_NULLS } else { 0 })
        | (if ovf { SIFT_COLC_OVF } else { 0 })
        | (if ovf && tags { SIFT_COLC_TAGS } else { 0 })
        | (if kmask != 0 { SIFT_COLC_KINDS } else { 0 })
}
#[allow(clippy::too_many_arguments)]
fn chunk_emit_header(
    out: &mut Vec<u8>,
    enc: u8,
    bits: u8,
    flags: u8,
    n: u32,
    base: i64,
    vals: &SiftCValsC,
    kmask: u32,
) {
    let mut head = [enc, bits, flags, 0, 0, 0, 0, 0];
    head[4..8].copy_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&head);
    out.extend_from_slice(&base.to_le_bytes());
    if (flags & SIFT_COLC_NULLS) != 0 {
        put_bitmap(out, vals.nulls, n);
    }
    if (flags & SIFT_COLC_OVF) != 0 {
        put_bitmap(out, vals.ovf, n);
    }
    if (flags & SIFT_COLC_TAGS) != 0 {
        put_tags(out, vals);
    }
    if (flags & SIFT_COLC_KINDS) != 0 {
        put_kinds(out, vals, kmask);
    }
}
fn chunk_encode_vec(
    out: &mut Vec<u8>,
    store: u8,
    vals: &SiftCValsC,
    key: &[i64],
    pol: Option<CcPolicy>,
    tags: bool,
) -> Result<SiftCZoneC, SiftError> {
    unsafe {
        let n = vals.n;
        let kmask = if tags { kinds_mask(vals) } else { 0 };
        let mut z = zone_keys_inner(key, vals.nulls, vals.ovf, n, store);
        z.flags |= zone_jnull(kmask);
        let flags = chunk_flags(&z, tags, kmask);
        let span = (z.max as u64).wrapping_sub(z.min as u64);
        let (mut enc, mut bits) = codec_choose(span, n);
        if pol.is_some() && enc != SIFT_COLENC_CONST {
            enc = SIFT_COLENC_CC;
            bits = 0;
        }
        if store == SIFT_COLS_VAR {
            enc = SIFT_COLENC_STRS;
            bits = 0;
        }
        let base = if enc == SIFT_COLENC_CC || enc == SIFT_COLENC_STRS {
            0
        } else {
            z.min
        };
        chunk_emit_header(out, enc, bits, flags, n, base, vals, kmask);
        if enc == SIFT_COLENC_STRS {
            let eff_pol = pol.unwrap_or_else(CcPolicy::auto);
            let (voff, vb) = if n == 0 || vals.voff.is_null() {
                (&[0u32][..], &[][..])
            } else {
                let vo = crate::guard::opt_slice(vals.voff, (n as usize) + 1);
                let vlen = vo[n as usize] as usize;
                let bytes = opt_slice(vals.vb.cast::<u8>(), vlen);
                (vo, bytes)
            };
            encode_strs(out, voff, vb, &eff_pol, None, &CAbiHost)?;
        } else if enc == SIFT_COLENC_CC {
            let kind = if store == SIFT_COLS_F4 {
                CcKind::F4
            } else if store == SIFT_COLS_F8 {
                CcKind::F8
            } else {
                CcKind::Int
            };
            let nulls_opt = if vals.nulls.is_null() {
                None
            } else {
                Some(crate::guard::opt_slice(vals.nulls, words_of(n)))
            };
            let eff_pol = pol.unwrap_or_else(CcPolicy::auto);
            let _ = encode_chunk(
                out,
                kind,
                &key[..n as usize],
                nulls_opt,
                &eff_pol,
                &CAbiHost,
            )?;
        } else if enc != SIFT_COLENC_CONST {
            let mut u = vec![0u64; (n as usize).max(1)];
            for i in 0..(n as usize) {
                u[i] = if bit_test(vals.nulls, i as u32) {
                    0
                } else {
                    (key[i] as u64).wrapping_sub(z.min as u64)
                };
            }
            put_codec_payload(out, enc, bits, &u, n);
        }
        pad_vec(out, 8);
        Ok(z)
    }
}
fn chunk_encode_istr_vec(
    out: &mut Vec<u8>,
    v: &SiftCValsC,
    bd: &SiftCDictC,
    pol: Option<CcPolicy>,
    tags: bool,
    scan: &mut CcScan,
) -> Result<SiftCZoneC, SiftError> {
    unsafe {
        let n = v.n as usize;
        let kmask = if tags { kinds_mask(v) } else { 0 };
        let mut off = Vec::with_capacity(n + 1);
        let mut bytes = Vec::new();
        off.push(0u32);
        let vkeys = opt_slice(v.key, n);
        let bd_off = opt_slice(bd.off, (bd.n as usize) + 1);
        for (i, &k) in vkeys.iter().enumerate() {
            if !bit_test(v.nulls, i as u32) {
                let code = k as u32 as usize;
                let s0 = bd_off[code] as usize;
                let s1 = bd_off[code + 1] as usize;
                if s1 > s0 {
                    bytes.extend_from_slice(opt_slice(bd.bytes.add(s0), s1 - s0));
                }
            }
            off.push(bytes.len() as u32);
        }
        let mut z = istr_zone(v.nulls, v.ovf, v.n, &off, &bytes);
        z.flags |= zone_jnull(kmask);
        chunk_emit_header(
            out,
            SIFT_COLENC_ISTR,
            0,
            chunk_flags(&z, tags, kmask),
            v.n,
            0,
            v,
            kmask,
        );
        let eff_pol = pol.unwrap_or_else(CcPolicy::auto);
        let mut pre = Vec::with_capacity(n);
        for i in 0..n {
            let s0 = off[i] as usize;
            let s1 = off[i + 1] as usize;
            pre.push(str_prefix(&bytes[s0..s1]));
        }
        let nulls_opt = if v.nulls.is_null() {
            None
        } else {
            Some(crate::guard::opt_slice(v.nulls, words_of(v.n)))
        };
        let mut pb = Vec::new();
        let _ = encode_chunk(&mut pb, CcKind::Int, &pre, nulls_opt, &eff_pol, &CAbiHost)?;
        out.extend_from_slice(&(pb.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&pb);
        encode_strs(out, &off, &bytes, &eff_pol, Some(scan), &CAbiHost)?;
        pad_vec(out, 8);
        Ok(z)
    }
}
pub unsafe extern "C" fn sift_cbatch_str_inline(
    b: *const SiftColBatchC,
    col: c_int,
    seg: *mut SiftCDictC,
    maxbytes: usize,
) -> bool {
    unsafe {
        if b.is_null() || seg.is_null() || col < 0 {
            return false;
        }
        let br = &*b;
        let ncols = (&*br.schema).ncols.max(0) as usize;
        let cv = &opt_slice(br.col, ncols)[col as usize];
        if cv.n == 0 {
            return false;
        }
        let bd = &*opt_slice(br.dict, ncols)[col as usize];
        for c in 0..bd.n {
            if cdict_len(bd, c) > SIFT_COL_DICT_MAX_ENTRY {
                return true;
            }
        }
        let segr = &*seg;
        if segr.nbytes + bd.nbytes <= maxbytes {
            return false;
        }
        let bd_off = opt_slice(bd.off, (bd.n as usize) + 1);
        let mut add = 0usize;
        for c in 0..bd.n {
            let len = cdict_len(bd, c);
            let s = bd.bytes.add(bd_off[c as usize] as usize).cast::<c_char>();
            if sift_cdict_find(seg, s, len) < 0 {
                add += len as usize;
            }
        }
        segr.nbytes + add > maxbytes
    }
}
fn put_packed_vec(out: &mut Vec<u8>, v: &[u32], bits: u32) {
    if v.is_empty() || bits == 0 {
        return;
    }
    let total = ((v.len() as u64) * u64::from(bits)).div_ceil(8) as usize;
    out.reserve(total);
    let (mut acc, mut nb) = (0u64, 0u32);
    for &val in v {
        acc |= u64::from(val) << nb;
        nb += bits;
        if nb >= 32 {
            out.extend_from_slice(&(acc as u32).to_le_bytes());
            acc >>= 32;
            nb -= 32;
        }
    }
    while nb > 0 {
        out.push((acc & 0xFF) as u8);
        acc >>= 8;
        nb = nb.saturating_sub(8);
    }
}
fn unit_put_directory(out: &mut Vec<u8>, keys: &[u64], sb: u32) {
    let nrows = keys.len() as u32;
    let mut pagemask = [0u64; SIFT_PAGEMASK_WORDS];
    let mut rowstart = Vec::with_capacity(SIFT_SB_PAGES + 1);
    let mut maxoff = Vec::with_capacity(SIFT_SB_PAGES);
    let (mut sparse, mut r) = (Vec::new(), 0usize);
    for run in keys.chunk_by(|a, b| (a >> 16) == (b >> 16)) {
        let blk = (run[0] >> 16) as u32;
        let page = (blk - sb * (SIFT_SB_PAGES as u32)) as usize;
        let mo = (run[run.len() - 1] & 0xFFFF) as u32;
        pagemask[page / 64] |= 1u64 << (page % 64);
        rowstart.push(r as u32);
        maxoff.push(mo as u16);
        if mo != run.len() as u32 {
            let at = sparse.len();
            sparse.resize(at + mo.div_ceil(8) as usize, 0);
            for &key in run {
                let bit = ((key & 0xFFFF) as usize) - 1;
                sparse[at + bit / 8] |= 1u8 << (bit % 8);
            }
        }
        r += run.len();
    }
    let np = maxoff.len() as u32;
    rowstart.push(nrows);
    out.extend_from_slice(&COLU_MAGIC.to_le_bytes());
    out.extend_from_slice(&nrows.to_le_bytes());
    out.extend_from_slice(&np.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for &w in &pagemask {
        out.extend_from_slice(&w.to_le_bytes());
    }
    for &rs in &rowstart {
        out.extend_from_slice(&rs.to_le_bytes());
    }
    for &mo in &maxoff {
        out.extend_from_slice(&mo.to_le_bytes());
    }
    out.extend_from_slice(&sparse);
    pad_vec(out, 4);
}
#[inline]
fn bits_for(v: u32) -> u32 {
    if v == 0 { 0 } else { 32 - v.leading_zeros() }
}
fn unit_put_directory_keyed(out: &mut Vec<u8>, keys: &[u64], body: Option<&mut Vec<u8>>) {
    let (nrows, mut delta, mut cnt) = (keys.len(), Vec::new(), Vec::new());
    let mut off = Vec::with_capacity(nrows);
    let (mut blk0, mut prev) = (0u32, 0u32);
    for run in keys.chunk_by(|a, b| (a >> 16) == (b >> 16)) {
        let blk = (run[0] >> 16) as u32;
        for &key in run {
            off.push(((key & 0xFFFF) as u32) - 1);
        }
        if cnt.is_empty() {
            blk0 = blk;
        } else {
            delta.push(blk - prev - 1);
        }
        cnt.push((run.len() - 1) as u32);
        prev = blk;
    }
    let np = cnt.len() as u32;
    let mx0 = delta.iter().copied().fold(0u32, |a, x| a | x);
    let mx1 = cnt.iter().copied().fold(0u32, |a, x| a | x);
    let mx2 = off.iter().copied().fold(0u32, |a, x| a | x);
    let w0 = bits_for(mx0);
    let w1 = bits_for(mx1);
    let w2 = bits_for(mx2);
    let tabfirst = body.is_some();
    let widths = w0 | (w1 << 8) | (w2 << 16) | (if tabfirst { COLK_TABFIRST } else { 0 });
    out.extend_from_slice(&COLK_MAGIC.to_le_bytes());
    out.extend_from_slice(&(nrows as u32).to_le_bytes());
    out.extend_from_slice(&np.to_le_bytes());
    out.extend_from_slice(&widths.to_le_bytes());
    out.extend_from_slice(&blk0.to_le_bytes());
    out.extend_from_slice(&prev.to_le_bytes());
    let dst = match body {
        Some(b) => b,
        None => out,
    };
    put_packed_vec(dst, &delta, w0);
    put_packed_vec(dst, &cnt, w1);
    put_packed_vec(dst, &off, w2);
    pad_vec(dst, 4);
}
pub unsafe extern "C" fn sift_rs_cunit_encode(
    b: *const SiftColBatchC,
    dictmap: *const *mut u32,
    inl: *const bool,
    pol: *const SiftCcPolicyC,
    tags: bool,
    tabfirst: bool,
    absent: *const bool,
    out: *mut sift_abi::handles::StringInfoData,
    start: *mut usize,
    zones: *mut SiftCZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if b.is_null() || out.is_null() || start.is_null() {
                return Err(SiftError::invalid("sift_rs_cunit_encode: null pointer"));
            }
            let br = &*b;
            let sr = &*br.schema;
            let ncols = sr.ncols.max(0) as usize;
            let bkeys = opt_slice(br.keys, br.nrows as usize);
            let (mut buf, mut body) = (Vec::new(), Vec::new());
            if br.keyed {
                unit_put_directory_keyed(
                    &mut buf,
                    bkeys,
                    if tabfirst { Some(&mut body) } else { None },
                );
            } else {
                unit_put_directory(&mut buf, bkeys, br.sb);
            }
            let tab = buf.len();
            buf.resize(tab + 2 * ncols * size_of::<u32>(), 0);
            if br.keyed && tabfirst {
                buf.extend_from_slice(&body);
            }
            let cols = opt_slice(sr.cols, ncols);
            let bcols = opt_slice(br.col, ncols);
            let bdicts = opt_slice(br.dict, ncols);
            let absent_sl = opt_slice(absent, ncols);
            let inl_sl = opt_slice(inl, ncols);
            let dmap_sl = opt_slice(dictmap, ncols);
            let zones_sl = opt_slice_mut(zones, ncols);
            let mut mapped = Vec::new();
            for (col, col_def) in cols.iter().enumerate() {
                let v = &bcols[col];
                let is_absent = !absent_sl.is_empty() && absent_sl[col];
                if is_absent {
                    if !zones_sl.is_empty() {
                        zones_sl[col] = SiftCZoneC {
                            nvals: v.n,
                            nnull: v.n,
                            ..SiftCZoneC::default()
                        };
                    }
                    continue;
                }
                let inline_str = !inl_sl.is_empty() && inl_sl[col] && v.n > 0;
                let dmap = if !dmap_sl.is_empty() && !inline_str {
                    dmap_sl[col]
                } else {
                    ptr::null_mut()
                };
                let vkeys = opt_slice(v.key, v.n as usize);
                let key_slice: &[i64] = if !dmap.is_null() {
                    let dm_len = (&*bdicts[col]).n as usize;
                    let dm_sl = opt_slice(dmap, dm_len);
                    mapped.clear();
                    mapped.resize(v.n as usize, 0);
                    for i in 0..(v.n as usize) {
                        let is_null = bit_test(v.nulls, i as u32);
                        mapped[i] = if is_null {
                            0
                        } else {
                            i64::from(dm_sl[vkeys[i] as usize])
                        };
                    }
                    &mapped
                } else {
                    vkeys
                };
                pad_vec(&mut buf, 8);
                let off = buf.len() as u32;
                let col_pol = if !pol.is_null() {
                    Some(policy_from_c(pol.add(col)))
                } else {
                    None
                };
                let zone = if inline_str {
                    let bd = &*bdicts[col];
                    let mut scan = CcScan::default();
                    let z = chunk_encode_istr_vec(&mut buf, v, bd, col_pol, tags, &mut scan)?;
                    let hook_opt = load_cenc_scan_hook();
                    if scan.seen
                        && let Some(hook) = hook_opt
                    {
                        let mut chosen = CcScanSum::default();
                        let mut kept = CcScanSum::default();
                        if scan.lz4 {
                            chosen.add(&scan);
                        } else {
                            kept.add(&scan);
                        }
                        let c_chosen = SiftCcScanSumC {
                            n: chosen.n,
                            raw: chosen.raw,
                            z: chosen.z,
                            l: chosen.l,
                        };
                        let c_kept = SiftCcScanSumC {
                            n: kept.n,
                            raw: kept.raw,
                            z: kept.z,
                            l: kept.l,
                        };
                        hook(col as i32, SIFT_SCAN_INLINE, &c_chosen, &c_kept);
                    }
                    z
                } else {
                    chunk_encode_vec(&mut buf, col_def.store, v, key_slice, col_pol, tags)?
                };
                let clen = (buf.len() as u32) - off;
                let o_pos = tab + col * size_of::<u32>();
                let l_pos = tab + (ncols + col) * size_of::<u32>();
                buf[o_pos..o_pos + 4].copy_from_slice(&off.to_le_bytes());
                buf[l_pos..l_pos + 4].copy_from_slice(&clen.to_le_bytes());
                if !zones_sl.is_empty() {
                    zones_sl[col] = zone;
                }
            }
            si_pad(out.cast(), 0, 8);
            let s_off = si_len(out.cast()).max(0) as usize;
            *start = s_off;
            let st = si_append(out, &buf);
            if !st.is_ok() {
                return Err(SiftError::oom(
                    "failed to append encoded unit to StringInfo",
                    String::new(),
                ));
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
