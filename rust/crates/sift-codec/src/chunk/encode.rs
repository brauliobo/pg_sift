//! Auto-selecting cascade encoder for `0xC5` chunks (`src/col/codec/write.c`).

use sift_abi::align::align8;
use sift_host::{Host, SiftError};

use crate::kernels::{
    CcStats, bit_words, bits_of, bytes_for, cc_words, delta_u32, i64_stats_delta, pack32, rows_for,
    sub_base_u32,
};
use crate::policy::{CcMode, CcPolicy};
use crate::{
    CC_ALP_EMAX_F4, CC_ALP_EMAX_F8, CC_HDRLEN, CC_MAGIC, CC_MAXDEPTH, CC_MAXROWS, CC_NHDR,
    CC_VERSION, CCF_OFF32, P10_F4, P10_F8, check_policy_host, f8_from_key, f8_key, fib64,
    put_i64_le, put_u32_le, term_hash,
};

use super::cold::{cc_cold_active, cc_cold_leaf, emit_wrap, wrap_choose_buf};
use super::{CcInfo, CcKind, CcRole, CcTag};

#[derive(Default)]
struct EncScratch {
    z_buf: Vec<u8>,
    tmp_u32: Vec<u32>,
    packed_u32: Vec<u32>,
}

#[inline]
pub(super) fn put_head(out: &mut Vec<u8>, tag: CcTag, aux: u8, f1: u32) {
    let mut h = [0u8; 8];
    h[0] = tag as u8;
    h[1] = aux;
    h[4..8].copy_from_slice(&f1.to_le_bytes());
    out.extend_from_slice(&h);
}

fn emit_const(out: &mut Vec<u8>, v: i64) {
    put_head(out, CcTag::Const, 0, 0);
    put_i64_le(out, v);
}

fn emit_words(out: &mut Vec<u8>, n: u32, w: u32, sc: &mut EncScratch) {
    let nwords = cc_words(n, w);
    if sc.packed_u32.len() < nwords {
        sc.packed_u32.resize(nwords, 0);
    }
    let packed = &mut sc.packed_u32[..nwords];
    packed.fill(0);
    pack32(&sc.tmp_u32, w, rows_for(n), packed);
    let base = out.len();
    let raw_bytes = nwords * 4;
    out.resize(base + align8(raw_bytes), 0);
    for (dst, &word) in out[base..base + raw_bytes]
        .chunks_exact_mut(4)
        .zip(packed.iter())
    {
        dst.copy_from_slice(&word.to_le_bytes());
    }
}

fn emit_forbit(out: &mut Vec<u8>, v: &[i64], base: i64, w: u32, sc: &mut EncScratch) {
    let n = v.len() as u32;
    let need = (rows_for(n) as usize) * 32;
    if sc.tmp_u32.len() < need {
        sc.tmp_u32.resize(need, 0);
    }
    sub_base_u32(v, base, &mut sc.tmp_u32[..v.len()]);
    sc.tmp_u32[v.len()..need].fill(0);
    put_head(out, CcTag::ForBit, w as u8, 0);
    put_i64_le(out, base);
    emit_words(out, n, w, sc);
}

pub(super) fn emit_forbyte(out: &mut Vec<u8>, v: &[i64], base: i64, b: u32) {
    let bw = b as usize;
    let n = v.len();
    let body = align8(n * bw);
    out.reserve(16 + body);
    put_head(out, CcTag::ForByte, b as u8, 0);
    put_i64_le(out, base);
    let start = out.len();
    out.resize(start + body, 0);
    let dst = &mut out[start..start + n * bw];
    let base_u = base as u64;
    match bw {
        1 => {
            for (d, &val) in dst.iter_mut().zip(v.iter()) {
                *d = (val as u64).wrapping_sub(base_u) as u8;
            }
        }
        2 => {
            for (d, &val) in dst.chunks_exact_mut(2).zip(v.iter()) {
                let x = ((val as u64).wrapping_sub(base_u) as u16).to_le_bytes();
                d[0] = x[0];
                d[1] = x[1];
            }
        }
        3 => {
            for (d, &val) in dst.chunks_exact_mut(3).zip(v.iter()) {
                let x = ((val as u64).wrapping_sub(base_u) as u32).to_le_bytes();
                d[0] = x[0];
                d[1] = x[1];
                d[2] = x[2];
            }
        }
        4 => {
            for (d, &val) in dst.chunks_exact_mut(4).zip(v.iter()) {
                d.copy_from_slice(&((val as u64).wrapping_sub(base_u) as u32).to_le_bytes());
            }
        }
        8 => {
            for (d, &val) in dst.chunks_exact_mut(8).zip(v.iter()) {
                d.copy_from_slice(&(val as u64).wrapping_sub(base_u).to_le_bytes());
            }
        }
        _ => {
            for (d, &val) in dst.chunks_exact_mut(bw).zip(v.iter()) {
                let x = (val as u64).wrapping_sub(base_u).to_le_bytes();
                d.copy_from_slice(&x[..bw]);
            }
        }
    }
}

fn emit_delta(out: &mut Vec<u8>, v: &[i64], st: &CcStats, w: u32, sc: &mut EncScratch) {
    let n = v.len() as u32;
    let need = (rows_for(n) as usize) * 32;
    if sc.tmp_u32.len() < need {
        sc.tmp_u32.resize(need, 0);
    }
    delta_u32(v, st.dmin, &mut sc.tmp_u32[..v.len()]);
    sc.tmp_u32[v.len()..need].fill(0);
    put_head(out, CcTag::Delta, w as u8, 0);
    put_i64_le(out, v[0]);
    put_i64_le(out, st.dmin);
    let mut i = 1024usize;
    while i < v.len() {
        put_i64_le(out, v[i]);
        i += 1024;
    }
    emit_words(out, n, w, sc);
}

#[inline]
fn alp_digit(kind: CcKind, key: i64, e: usize) -> Option<i64> {
    if kind == CcKind::F8 {
        let x = f8_from_key(key);
        if !x.is_finite() {
            return None;
        }
        let t = x * P10_F8[e];
        if t.abs() >= 4_503_599_627_370_496.0 {
            return None;
        }
        let d = t.round_ties_even() as i64;
        let back = (d as f64) / P10_F8[e];
        (f8_key(back) == key).then_some(d)
    } else {
        let xd = f8_from_key(key);
        let x = xd as f32;
        if !xd.is_finite() || f64::from(x) != xd {
            return None;
        }
        let t = x * P10_F4[e];
        if t.abs() >= 16_777_216.0_f32 {
            return None;
        }
        let d = t.round_ties_even() as i64;
        let back = ((d as i32) as f32) / P10_F4[e];
        (f8_key(f64::from(back)) == key).then_some(d)
    }
}

fn alp_build<H: Host>(
    pol: CcPolicy,
    kind: CcKind,
    host: &H,
    keys: &[i64],
    depth: u32,
    role: CcRole,
    sc: &mut EncScratch,
) -> Option<Vec<u8>> {
    let n = keys.len();
    let emax = if kind == CcKind::F8 {
        CC_ALP_EMAX_F8
    } else {
        CC_ALP_EMAX_F4
    };
    let step = if n > 64 { n / 64 } else { 1 };
    let mut nsample = 0u32;
    let mut i = 0;
    while i < n {
        nsample += 1;
        i += step;
    }
    let mut best_ok = 0u32;
    let mut best_e = 0usize;
    for e in 0..=emax {
        let mut cnt = 0u32;
        let mut idx = 0;
        while idx < n {
            if alp_digit(kind, keys[idx], e).is_some() {
                cnt += 1;
            }
            idx += step;
        }
        if cnt > best_ok {
            best_ok = cnt;
            best_e = e;
            if best_ok == nsample {
                break;
            }
        }
    }
    if u64::from(best_ok) * 10 < u64::from(nsample) * 9 {
        return None;
    }

    let mut dig = vec![0i64; n];
    let mut pos = Vec::new();
    let mut ekeys = Vec::new();
    let mut firstok = n;
    let mut dmin = 0i64;
    let mut dmax = 0i64;
    for (idx, &k) in keys.iter().enumerate() {
        if let Some(d) = alp_digit(kind, k, best_e) {
            dig[idx] = d;
            if firstok == n {
                firstok = idx;
                dmin = d;
                dmax = d;
            } else {
                dmin = dmin.min(d);
                dmax = dmax.max(d);
            }
        } else {
            if firstok != n {
                dig[idx] = dig[idx - 1];
            }
            pos.push(idx as i64);
            ekeys.push(k);
        }
    }
    if firstok == n {
        return None;
    }
    if firstok > 0 {
        let fill = dig[firstok];
        dig[..firstok].fill(fill);
    }
    let nexc = pos.len();
    if (dmax as u64).wrapping_sub(dmin as u64) > u64::from(u32::MAX) || nexc > n / 4 {
        return None;
    }
    let mut cd = Vec::new();
    let mut cp = Vec::new();
    enc_node_with_stats(
        pol,
        CcKind::Int,
        host,
        &mut cd,
        &dig,
        None,
        depth - 1,
        role,
        sc,
    );
    if nexc > 0 {
        enc_node_with_stats(
            pol,
            CcKind::Int,
            host,
            &mut cp,
            &pos,
            None,
            depth - 1,
            CcRole::Cold,
            sc,
        );
    }
    let mut cand = Vec::with_capacity(32 + cd.len() + cp.len() + nexc * 8);
    put_head(&mut cand, CcTag::Alp, best_e as u8, nexc as u32);
    put_u32_le(&mut cand, cd.len() as u32);
    put_u32_le(&mut cand, cp.len() as u32);
    put_i64_le(&mut cand, dmin);
    put_i64_le(&mut cand, dmax);
    cand.extend_from_slice(&cd);
    cand.extend_from_slice(&cp);
    for &ek in &ekeys {
        put_i64_le(&mut cand, ek);
    }
    Some(cand)
}

fn put_pair(tag: CcTag, count: u32, a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut cand = Vec::with_capacity(CC_NHDR + a.len() + b.len());
    put_head(&mut cand, tag, 0, count);
    put_u32_le(&mut cand, a.len() as u32);
    put_u32_le(&mut cand, b.len() as u32);
    cand.extend_from_slice(a);
    cand.extend_from_slice(b);
    cand
}

fn rle_build<H: Host>(
    pol: CcPolicy,
    host: &H,
    v: &[i64],
    nruns: u32,
    depth: u32,
    role: CcRole,
    sc: &mut EncScratch,
) -> Vec<u8> {
    let mut rv = Vec::with_capacity(nruns as usize);
    let mut rl = Vec::with_capacity(nruns as usize);
    for (i, &val) in v.iter().enumerate() {
        if i > 0 && val == v[i - 1] {
            if let Some(last) = rl.last_mut() {
                *last += 1;
            }
        } else {
            rv.push(val);
            rl.push(1i64);
        }
    }
    let mut cv = Vec::new();
    let mut cl = Vec::new();
    enc_node_with_stats(
        pol,
        CcKind::Int,
        host,
        &mut cv,
        &rv,
        None,
        depth - 1,
        role,
        sc,
    );
    enc_node_with_stats(
        pol,
        CcKind::Int,
        host,
        &mut cl,
        &rl,
        None,
        depth - 1,
        role,
        sc,
    );
    put_pair(CcTag::Rle, rv.len() as u32, &cv, &cl)
}

fn distinct_sorted(v: &[i64], st: &CcStats, limit: usize) -> Option<(Vec<i64>, Vec<i64>)> {
    let n = v.len();
    // Monotonic input (no signed delta wrap): distinct count is exact `st.nruns`.
    if st.range <= (i64::MAX as u64) && (st.dmin >= 0 || st.dmax <= 0) {
        let d = st.nruns as usize;
        if d > limit {
            return None;
        }
        let mut out = Vec::with_capacity(d);
        let mut codes = Vec::with_capacity(n);
        if st.dmin >= 0 {
            let mut prev = v[0];
            out.push(prev);
            let mut cid = 0i64;
            codes.push(0);
            for &val in &v[1..] {
                if val != prev {
                    prev = val;
                    cid += 1;
                    out.push(val);
                }
                codes.push(cid);
            }
        } else {
            let mut prev = v[0];
            out.push(prev);
            let mut cid = (d - 1) as i64;
            codes.push(cid);
            for &val in &v[1..] {
                if val != prev {
                    prev = val;
                    cid -= 1;
                    out.push(val);
                }
                codes.push(cid);
            }
            out.reverse();
        }
        return Some((out, codes));
    }

    // Small value range: direct-indexed table (zero hashing, zero sorting).
    if st.range <= 4096 {
        let rlen = (st.range as usize) + 1;
        let mn = st.min as u64;
        let mut seen = vec![0u16; rlen];
        let mut d = 0usize;
        for &val in v {
            let idx = (val as u64).wrapping_sub(mn) as usize;
            if seen[idx] == 0 {
                d += 1;
                if d > limit {
                    return None;
                }
                seen[idx] = 1;
            }
        }
        let mut out = Vec::with_capacity(d);
        let mut rank = 0u16;
        for (off, slot) in seen.iter_mut().enumerate() {
            if *slot != 0 {
                *slot = rank;
                rank += 1;
                out.push(mn.wrapping_add(off as u64) as i64);
            }
        }
        let mut codes = Vec::with_capacity(n);
        for &val in v {
            let idx = (val as u64).wrapping_sub(mn) as usize;
            codes.push(i64::from(seen[idx]));
        }
        return Some((out, codes));
    }

    const EMPTY: u32 = u32::MAX;
    // Estimate initial table size from up to 64 evenly-spaced samples to avoid rehashes.
    let mut cap = 64usize;
    if limit >= 64 && n >= 128 {
        let step = n / 64;
        let mut s_tab = [0i64; 128];
        let mut s_used = [false; 128];
        let mut s_cnt = 0usize;
        let mut i = 0usize;
        while i < n {
            let val = v[i];
            let mut k = ((fib64(val as u64) >> 32) as usize) & 127;
            while s_used[k] && s_tab[k] != val {
                k = (k + 1) & 127;
            }
            if !s_used[k] {
                s_used[k] = true;
                s_tab[k] = val;
                s_cnt += 1;
            }
            i += step;
        }
        if s_cnt >= 48 {
            cap = (limit * 2 + 2).next_power_of_two();
        } else if s_cnt >= 24 {
            cap = (limit * 2 + 2).next_power_of_two().min(1024);
        }
    }
    let mut mask = cap - 1;
    let mut tab = vec![(0i64, EMPTY); cap];
    let mut pairs: Vec<(i64, u32)> = Vec::with_capacity(limit.min(cap / 2));
    let mut codes_u16 = Vec::with_capacity(n);

    for &val in v {
        let mut k = ((fib64(val as u64) >> 32) as usize) & mask;
        loop {
            let (tv, tid) = tab[k];
            if tid == EMPTY {
                if pairs.len() == limit {
                    return None;
                }
                let next_id = pairs.len() as u32;
                pairs.push((val, next_id));
                if pairs.len() * 2 >= cap {
                    cap <<= 2;
                    mask = cap - 1;
                    tab = vec![(0i64, EMPTY); cap];
                    for &(pv, pid) in &pairs {
                        let mut j = ((fib64(pv as u64) >> 32) as usize) & mask;
                        while tab[j].1 != EMPTY {
                            j = (j + 1) & mask;
                        }
                        tab[j] = (pv, pid);
                    }
                } else {
                    tab[k] = (val, next_id);
                }
                codes_u16.push(next_id as u16);
                break;
            }
            if tv == val {
                codes_u16.push(tid as u16);
                break;
            }
            k = (k + 1) & mask;
        }
    }

    pairs.sort_unstable_by_key(|&(val, _)| val);
    let d = pairs.len();
    let mut out = Vec::with_capacity(d);
    let mut rank = vec![0i64; d];
    for (new_rank, &(val, orig_id)) in pairs.iter().enumerate() {
        out.push(val);
        rank[orig_id as usize] = new_rank as i64;
    }
    let codes = codes_u16
        .into_iter()
        .map(|c| rank[usize::from(c)])
        .collect();
    Some((out, codes))
}

fn dict_build<H: Host>(
    pol: CcPolicy,
    host: &H,
    v: &[i64],
    st: &CcStats,
    depth: u32,
    role: CcRole,
    sc: &mut EncScratch,
) -> Option<Vec<u8>> {
    let rbits = bits_of(st.range);
    if rbits <= 1 {
        return None;
    }
    let bits_cap = if rbits > 16 {
        65_536
    } else {
        1usize << (rbits - 1)
    };
    let limit = (v.len() / 2).min(65_536).min(bits_cap);
    if limit < 2 {
        return None;
    }
    let (dv, codes) = distinct_sorted(v, st, limit)?;
    if bits_of((dv.len() - 1) as u64) >= rbits {
        return None;
    }
    let mut cd = Vec::new();
    let mut cc = Vec::new();
    enc_node_with_stats(
        pol,
        CcKind::Int,
        host,
        &mut cd,
        &dv,
        None,
        depth - 1,
        CcRole::Cold,
        sc,
    );
    enc_node_with_stats(
        pol,
        CcKind::Int,
        host,
        &mut cc,
        &codes,
        None,
        depth - 1,
        role,
        sc,
    );
    Some(put_pair(CcTag::Dict, dv.len() as u32, &cd, &cc))
}

#[inline]
fn binary_gcd(mut a: u64, mut b: u64) -> u64 {
    if a == 0 {
        return b;
    }
    if b == 0 {
        return a;
    }
    let shift = (a | b).trailing_zeros();
    a >>= a.trailing_zeros();
    loop {
        b >>= b.trailing_zeros();
        if a > b {
            core::mem::swap(&mut a, &mut b);
        }
        b -= a;
        if b == 0 {
            return a << shift;
        }
    }
}

fn offsets_gcd(v: &[i64], min: i64) -> u64 {
    let mut g = 0u64;
    let mn = min as u64;
    for &val in v {
        let a = (val as u64).wrapping_sub(mn);
        if a == 0 || a == g {
            continue;
        }
        g = binary_gcd(a, g);
        if g == 1 {
            break;
        }
    }
    g
}

fn scale_build<H: Host>(
    pol: CcPolicy,
    host: &H,
    v: &[i64],
    st: &CcStats,
    depth: u32,
    role: CcRole,
    sc: &mut EncScratch,
) -> Option<Vec<u8>> {
    let g = offsets_gcd(v, st.min);
    if g < 2 || g > (i64::MAX as u64) {
        return None;
    }
    let mn = st.min as u64;
    let q: Vec<i64> = if g.is_power_of_two() {
        let sh = g.trailing_zeros();
        v.iter()
            .map(|&val| ((val as u64).wrapping_sub(mn) >> sh) as i64)
            .collect()
    } else {
        v.iter()
            .map(|&val| ((val as u64).wrapping_sub(mn) / g) as i64)
            .collect()
    };
    let mut child = Vec::new();
    enc_node_with_stats(
        pol,
        CcKind::Int,
        host,
        &mut child,
        &q,
        None,
        depth - 1,
        role,
        sc,
    );
    let mut cand = Vec::with_capacity(24 + child.len());
    put_head(&mut cand, CcTag::Scale, 0, child.len() as u32);
    put_i64_le(&mut cand, st.min);
    put_i64_le(&mut cand, g as i64);
    cand.extend_from_slice(&child);
    Some(cand)
}

#[allow(clippy::too_many_arguments)]
fn emit_leaf<H: Host>(
    pol: CcPolicy,
    host: &H,
    out: &mut Vec<u8>,
    v: &[i64],
    st: &CcStats,
    tag: CcTag,
    w: u32,
    role: CcRole,
    sc: &mut EncScratch,
) -> CcTag {
    let start = out.len();
    match tag {
        CcTag::Delta => emit_delta(out, v, st, w, sc),
        CcTag::ForBit => emit_forbit(out, v, st.min, w, sc),
        _ => emit_forbyte(out, v, st.min, w),
    }
    if cc_cold_active(pol, role) {
        return cc_cold_leaf(pol, host, out, start, v, st, tag, w, role, &mut sc.z_buf);
    }
    let rawlen = (out.len() - start) as u32;
    if let Some(z) = wrap_choose_buf(pol, host, &out[start..], role, &mut sc.z_buf) {
        out.truncate(start);
        emit_wrap(out, &z, rawlen);
    }
    tag
}

#[inline]
fn offer_candidate(best_size: &mut usize, best_node: &mut Option<Vec<u8>>, cand: Vec<u8>) {
    if cand.len() < *best_size {
        *best_size = cand.len();
        *best_node = Some(cand);
    }
}

pub(crate) fn enc_node<H: Host>(
    pol: CcPolicy,
    kind: CcKind,
    host: &H,
    out: &mut Vec<u8>,
    v: &[i64],
    depth: u32,
    role: CcRole,
) -> CcTag {
    let mut sc = EncScratch::default();
    enc_node_with_stats(pol, kind, host, out, v, None, depth, role, &mut sc)
}

#[allow(clippy::too_many_arguments)]
fn enc_node_with_stats<H: Host>(
    pol: CcPolicy,
    kind: CcKind,
    host: &H,
    out: &mut Vec<u8>,
    v: &[i64],
    pre_st: Option<CcStats>,
    depth: u32,
    role: CcRole,
    sc: &mut EncScratch,
) -> CcTag {
    let n = v.len() as u32;
    if n == 0 {
        emit_const(out, 0);
        return CcTag::Const;
    }
    let st = pre_st.unwrap_or_else(|| i64_stats_delta(v));
    if st.same {
        emit_const(out, v[0]);
        return CcTag::Const;
    }
    if matches!(pol.mode, CcMode::None) {
        let b = bytes_for(st.range);
        let b_nat = if b > 4 {
            8
        } else if b > 2 {
            4
        } else {
            b
        };
        emit_forbyte(out, v, st.min, b_nat);
        return CcTag::ForByte;
    }

    let mut tag = CcTag::ForByte;
    let mut w = bytes_for(st.range);
    let mut best_size = CC_NHDR + align8((n as usize) * (w as usize));

    if st.range <= u64::from(u32::MAX) && pol.enc_allowed(CcTag::ForBit) {
        let bits = bits_of(st.range);
        let sz = CC_NHDR + align8(4 * cc_words(n, bits));
        if sz <= best_size || (w == 3 && bits <= 24 && sz <= best_size + best_size / 64) {
            best_size = sz;
            tag = CcTag::ForBit;
            w = bits;
        }
    }
    if n >= 2 && st.drange <= u64::from(u32::MAX) && pol.enc_allowed(CcTag::Delta) {
        let bits = bits_of(st.drange);
        let sz = CC_NHDR + 8 + 8 * (((n - 1) / 1024) as usize) + align8(4 * cc_words(n, bits));
        if sz < best_size {
            best_size = sz;
            tag = CcTag::Delta;
            w = bits;
        }
    }

    let mut best_node: Option<Vec<u8>> = None;

    if depth > 0 && n >= 8 {
        if best_size > 3 * CC_NHDR
            && pol.enc_allowed(CcTag::Rle)
            && u64::from(st.nruns) * 2 <= u64::from(n)
        {
            let cand = rle_build(pol, host, v, st.nruns, depth, role, sc);
            offer_candidate(&mut best_size, &mut best_node, cand);
        }
        if best_size > 3 * CC_NHDR
            && pol.enc_allowed(CcTag::Dict)
            && let Some(cand) = dict_build(pol, host, v, &st, depth, role, sc)
        {
            offer_candidate(&mut best_size, &mut best_node, cand);
        }
        if best_size > 2 * CC_NHDR + 16
            && kind != CcKind::Int
            && pol.enc_allowed(CcTag::Alp)
            && let Some(cand) = alp_build(pol, kind, host, v, depth, role, sc)
        {
            offer_candidate(&mut best_size, &mut best_node, cand);
        }
        if best_size > CC_NHDR + 24
            && pol.enc_allowed(CcTag::Scale)
            && let Some(cand) = scale_build(pol, host, v, &st, depth, role, sc)
        {
            offer_candidate(&mut best_size, &mut best_node, cand);
        }
    }

    if let Some(node) = best_node {
        let chosen = CcTag::from_u8(node[0]).unwrap_or(tag);
        out.extend_from_slice(&node);
        return chosen;
    }
    emit_leaf(pol, host, out, v, &st, tag, w, role, sc)
}

/// Encodes `keys` into a self-describing `0xC5` chunk blob appended to `out`
/// (`sift_cc_encode`).
pub fn encode_chunk<H: Host>(
    out: &mut Vec<u8>,
    kind: CcKind,
    keys: &[i64],
    nulls: Option<&[u64]>,
    pol: &CcPolicy,
    host: &H,
) -> Result<CcInfo, SiftError> {
    check_policy_host(*pol, host)?;
    let n = u32::try_from(keys.len()).map_err(|_| {
        SiftError::limit(
            format!("too many rows for one column chunk: {}", keys.len()),
            "Split rows across multiple granules.",
        )
    })?;
    if n > CC_MAXROWS {
        return Err(SiftError::limit(
            format!("too many rows for one column chunk: {n}"),
            "Split rows across multiple granules.",
        ));
    }
    let nw = bit_words(n);
    if let Some(nb) = nulls
        && nb.len() < nw
    {
        return Err(SiftError::InvalidParam {
            msg: "null bitmap shorter than row count".to_owned(),
        });
    }

    let has_nulls = nulls.is_some_and(|nb| {
        let full = (n as usize) / 64;
        let rem = (n as usize) & 63;
        nb[..full].iter().any(|&w| w != 0) || (rem != 0 && (nb[full] & ((1u64 << rem) - 1)) != 0)
    });

    let mut owned_v: Vec<i64>;
    let (v_slice, pre_st, mn, mx, nnull): (&[i64], Option<CcStats>, i64, i64, u32) =
        if let Some(nb) = nulls.filter(|_| has_nulls) {
            owned_v = vec![0i64; keys.len()];
            let mut mn = 0i64;
            let mut mx = 0i64;
            let mut prev = 0i64;
            let mut nnull = 0u32;
            let mut any = false;
            for (i, &key) in keys.iter().enumerate() {
                if ((nb[i >> 6] >> (i & 63)) & 1) != 0 {
                    nnull += 1;
                    owned_v[i] = prev;
                    continue;
                }
                if !any {
                    mn = key;
                    mx = key;
                    any = true;
                    owned_v[..i].fill(key);
                } else {
                    mn = mn.min(key);
                    mx = mx.max(key);
                }
                owned_v[i] = key;
                prev = key;
            }
            if !any {
                owned_v.fill(0);
            }
            (&owned_v, None, mn, mx, nnull)
        } else if keys.is_empty() {
            (keys, None, 0, 0, 0)
        } else {
            let st = i64_stats_delta(keys);
            (keys, Some(st), st.min, st.max, 0)
        };

    let mut flags = 0u8;
    if (mx as u64).wrapping_sub(mn as u64) <= u64::from(u32::MAX) {
        flags |= CCF_OFF32;
    }

    let hdr_start = out.len();
    let mut hdr = [0u8; CC_HDRLEN];
    hdr[0] = CC_MAGIC;
    hdr[1] = CC_VERSION;
    hdr[2] = kind as u8;
    hdr[3] = flags;
    hdr[4..8].copy_from_slice(&n.to_le_bytes());
    hdr[8..16].copy_from_slice(&mn.to_le_bytes());
    hdr[16..24].copy_from_slice(&mx.to_le_bytes());
    out.extend_from_slice(&hdr);

    let body_start = out.len();
    let mut sc = EncScratch::default();
    let inner = enc_node_with_stats(
        *pol,
        kind,
        host,
        out,
        v_slice,
        pre_st,
        CC_MAXDEPTH - 1,
        CcRole::Hot,
        &mut sc,
    );

    let check = term_hash(&out[hdr_start..]);
    put_u32_le(out, check);
    put_u32_le(out, 0);

    Ok(CcInfo {
        n,
        min: mn,
        max: mx,
        nnull,
        tag: out[body_start],
        inner: inner as u8,
        bytes: (out.len() - hdr_start) as u32,
    })
}
