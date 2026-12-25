//! General-purpose wrapper selection (`WRAP`) and cold-tier leaf candidates
//! (`FORBYTE` twin, `DELTA_BYTE`, `BSS`), mirroring `src/col/codec/cold.c` and
//! `wrap_choose*` in `write.c`.

use sift_abi::align::align8;
use sift_host::Host;

use crate::kernels::{CcStats, bytes_for};
use crate::policy::{
    CC_MIN_GAIN, CC_MIN_WRAP, CC_NS_LZ4, CC_NS_ZSTD, CC_RHO_COLD, CC_RHO_HOT, CC_ZSTD_MIN_RAW,
    CC_ZSTD_PCT, CC_ZSTD_SMALL_PCT, CcAlg, CcMode, CcPolicy, CcScan, scan_lz4,
};
use crate::{CC_NHDR, colz_compress_into, pad8, put_i64_le, put_u32_le};

use super::encode::{emit_forbyte, put_head};
use super::{CC_DBYTE_BLOCK, CcRole, CcTag};

const CC_COLD_MIN_ROWS: u32 = 256;
const CC_COLD_GAIN_PCT: u64 = 8;
const CC_COLD_GAIN_L2_PCT: u64 = 3;

pub(crate) struct CcZTry {
    pub(crate) alg: CcAlg,
    pub(crate) buf: Vec<u8>,
}

#[inline]
fn alg_ns(alg: CcAlg) -> f64 {
    if alg == CcAlg::Lz4 {
        CC_NS_LZ4
    } else {
        CC_NS_ZSTD
    }
}

fn wrap_choose_keep_buf<H: Host>(
    pol: CcPolicy,
    host: &H,
    raw: &[u8],
    role: CcRole,
    keep_lz4: bool,
    scratch: &mut Vec<u8>,
) -> (Option<CcZTry>, Option<CcZTry>) {
    let rawlen = raw.len();
    if matches!(pol.mode, CcMode::None) || rawlen < CC_MIN_WRAP {
        return (None, None);
    }
    let mut rho = if role == CcRole::Hot {
        CC_RHO_HOT
    } else {
        CC_RHO_COLD
    };
    let mut algs: [CcAlg; 2] = [CcAlg::None; 2];
    let mut nalg = 0usize;
    match pol.mode {
        CcMode::Layer => {
            algs[0] = pol.alg;
            nalg = 1;
            if role != CcRole::Hot {
                rho = 0.0;
            }
        }
        CcMode::Auto => match pol.alg {
            CcAlg::Auto => {
                algs[0] = CcAlg::Lz4;
                algs[1] = CcAlg::Zstd;
                nalg = 2;
            }
            CcAlg::None => {}
            other => {
                algs[0] = other;
                nalg = 1;
            }
        },
        CcMode::None => {}
    }

    let mut best: Option<CcZTry> = None;
    let mut lz4_kept: Option<CcZTry> = None;
    let mut best_cost = (rawlen as f64) * (1.0 - CC_MIN_GAIN);
    let mut lz4_len = 0usize;

    let mut k = 0usize;
    while k < nalg {
        let alg = algs[k];
        k += 1;
        let level = if matches!(pol.mode, CcMode::Layer) {
            i32::from(pol.level)
        } else {
            0
        };
        if rawlen > 32_768 {
            let mut sample = [0u8; 16_384];
            for q in 0..4usize {
                let off = (((rawlen - 4096) as u64) * (q as u64) / 3) as usize;
                sample[q * 4096..(q + 1) * 4096].copy_from_slice(&raw[off..off + 4096]);
            }
            match colz_compress_into(host, alg, level, &sample, scratch) {
                Some(sl) => {
                    let est = ((sl as f64) / 16_384.0) * (rawlen as f64)
                        + 16.0
                        + rho * (rawlen as f64) * alg_ns(alg);
                    if est >= best_cost {
                        continue;
                    }
                }
                None => continue,
            }
        }

        let clen = colz_compress_into(host, alg, level, raw, scratch).unwrap_or(0);

        if alg == CcAlg::Lz4
            && matches!(pol.mode, CcMode::Auto)
            && role == CcRole::Hot
            && (clen == 0 || clen > rawlen - rawlen / 7)
        {
            nalg = 1;
        }
        let mut cost =
            (align8(clen) as f64) + (CC_NHDR as f64) + rho * (rawlen as f64) * alg_ns(alg);
        if alg == CcAlg::Lz4 {
            lz4_len = clen;
        }
        if alg == CcAlg::Zstd
            && pol.fast_decode
            && lz4_len > 0
            && clen * 100
                > lz4_len
                    * if rawlen >= CC_ZSTD_MIN_RAW {
                        CC_ZSTD_PCT
                    } else {
                        CC_ZSTD_SMALL_PCT
                    }
        {
            cost = best_cost;
        }
        if clen == 0 || cost >= best_cost {
            if keep_lz4 && alg == CcAlg::Lz4 && clen > 0 {
                lz4_kept = Some(CcZTry {
                    alg,
                    buf: scratch[..clen].to_vec(),
                });
            }
            continue;
        }
        if let Some(prev) = best.take()
            && keep_lz4
            && prev.alg == CcAlg::Lz4
        {
            lz4_kept = Some(prev);
        }
        best_cost = cost;
        best = Some(CcZTry {
            alg,
            buf: scratch[..clen].to_vec(),
        });
    }
    (best, lz4_kept)
}

pub(crate) fn wrap_choose_buf<H: Host>(
    pol: CcPolicy,
    host: &H,
    raw: &[u8],
    role: CcRole,
    scratch: &mut Vec<u8>,
) -> Option<CcZTry> {
    wrap_choose_keep_buf(pol, host, raw, role, false, scratch).0
}

pub(crate) fn wrap_choose<H: Host>(
    pol: CcPolicy,
    host: &H,
    raw: &[u8],
    role: CcRole,
) -> Option<CcZTry> {
    let mut scratch = Vec::new();
    wrap_choose_keep_buf(pol, host, raw, role, false, &mut scratch).0
}

pub(crate) fn wrap_choose_scan<H: Host>(
    pol: CcPolicy,
    host: &H,
    raw: &[u8],
    scan: &mut CcScan,
) -> Option<CcZTry> {
    scan.seen = false;
    scan.lz4 = false;
    let mut scratch = Vec::new();
    if !matches!(pol.mode, CcMode::Auto) || pol.alg != CcAlg::Auto {
        return wrap_choose_keep_buf(pol, host, raw, CcRole::Cold, false, &mut scratch).0;
    }
    let (mut best, lz4) = wrap_choose_keep_buf(pol, host, raw, CcRole::Cold, true, &mut scratch);
    if let Some(z) = &best
        && z.alg == CcAlg::Zstd
    {
        scan.seen = true;
        scan.raw = raw.len() as f64;
        scan.z = z.buf.len() as f64;
        scan.l = lz4.as_ref().map_or(raw.len(), |l| l.buf.len()) as f64;
        if let Some(l) = &lz4
            && scan_lz4(z.buf.len(), l.buf.len(), raw.len())
        {
            scan.lz4 = true;
            best = lz4;
        }
    }
    best
}

pub(super) fn emit_wrap(out: &mut Vec<u8>, z: &CcZTry, rawlen: u32) {
    put_head(out, CcTag::Wrap, z.alg as u8, rawlen);
    put_u32_le(out, z.buf.len() as u32);
    put_u32_le(out, 0);
    out.extend_from_slice(&z.buf);
    pad8(out);
}

fn emit_delta_byte_node(v: &[i64], dmin: i64, b: u32) -> Vec<u8> {
    let bw = b as usize;
    let n = v.len();
    let nchk = n.saturating_sub(1) / (CC_DBYTE_BLOCK as usize);
    let hdr_len = 24 + nchk * 8;
    let body_len = align8(n * bw);
    let mut out = Vec::with_capacity(hdr_len + body_len);
    put_head(&mut out, CcTag::DeltaByte, b as u8, 0);
    put_i64_le(&mut out, v[0]);
    put_i64_le(&mut out, dmin);
    let mut i = CC_DBYTE_BLOCK as usize;
    while i < n {
        put_i64_le(&mut out, v[i]);
        i += CC_DBYTE_BLOCK as usize;
    }
    let start = out.len();
    out.resize(start + body_len, 0);
    let dst = &mut out[start..start + n * bw];
    let dm = dmin as u64;
    let mut prev = v[0] as u64;
    match bw {
        1 => {
            for (d, &cur) in dst[1..].iter_mut().zip(&v[1..]) {
                let cu = cur as u64;
                *d = cu.wrapping_sub(prev).wrapping_sub(dm) as u8;
                prev = cu;
            }
        }
        2 => {
            for (d, &cur) in dst[2..].chunks_exact_mut(2).zip(&v[1..]) {
                let cu = cur as u64;
                let x = (cu.wrapping_sub(prev).wrapping_sub(dm) as u16).to_le_bytes();
                d[0] = x[0];
                d[1] = x[1];
                prev = cu;
            }
        }
        3 => {
            for (d, &cur) in dst[3..].chunks_exact_mut(3).zip(&v[1..]) {
                let cu = cur as u64;
                let x = (cu.wrapping_sub(prev).wrapping_sub(dm) as u32).to_le_bytes();
                d[0] = x[0];
                d[1] = x[1];
                d[2] = x[2];
                prev = cu;
            }
        }
        _ => {
            for (d, &cur) in dst[4..].chunks_exact_mut(4).zip(&v[1..]) {
                let cu = cur as u64;
                let x = (cu.wrapping_sub(prev).wrapping_sub(dm) as u32).to_le_bytes();
                d.copy_from_slice(&x);
                prev = cu;
            }
        }
    }
    out
}

#[inline]
fn scatter_bss_planes<const B: usize>(v: &[i64], base_u: u64, planes: &mut [u8]) {
    let n = v.len();
    let mut chunks = planes.chunks_exact_mut(n);
    let ps: [&mut [u8]; B] = core::array::from_fn(|_| chunks.next().unwrap_or(&mut []));
    for (i, &val) in v.iter().enumerate() {
        let bytes = (val as u64).wrapping_sub(base_u).to_le_bytes();
        for p in 0..B {
            ps[p][i] = bytes[p];
        }
    }
}

fn emit_bss_node(v: &[i64], base: i64, b: u32) -> Vec<u8> {
    let bw = b as usize;
    let n = v.len();
    let body = align8(n * bw);
    let mut out = Vec::with_capacity(16 + body);
    put_head(&mut out, CcTag::Bss, b as u8, 0);
    put_i64_le(&mut out, base);
    let base_off = out.len();
    out.resize(base_off + body, 0);
    let base_u = base as u64;
    let planes = &mut out[base_off..base_off + n * bw];
    match bw {
        2 => scatter_bss_planes::<2>(v, base_u, planes),
        3 => scatter_bss_planes::<3>(v, base_u, planes),
        4 => scatter_bss_planes::<4>(v, base_u, planes),
        8 => scatter_bss_planes::<8>(v, base_u, planes),
        _ => {
            for (i, &val) in v.iter().enumerate() {
                let x = (val as u64).wrapping_sub(base_u);
                for p in 0..bw {
                    planes[p * n + i] = (x >> (8 * p)) as u8;
                }
            }
        }
    }
    out
}

#[inline]
pub(super) fn cc_cold_active(pol: CcPolicy, role: CcRole) -> bool {
    matches!(pol.mode, CcMode::Layer) || role == CcRole::Cold
}

#[inline]
fn cold_new_nodes(pol: CcPolicy, n: u32) -> bool {
    matches!(pol.mode, CcMode::Layer)
        && pol.alg == CcAlg::Zstd
        && !pol.explicit_encs
        && n >= CC_COLD_MIN_ROWS
}

struct ColdPick {
    node: Vec<u8>,
    z: Option<CcZTry>,
    size: usize,
    tag: CcTag,
}

#[allow(clippy::too_many_arguments)]
fn cold_pick_offer<H: Host>(
    pk: &mut ColdPick,
    pol: CcPolicy,
    host: &H,
    role: CcRole,
    cand: Vec<u8>,
    tag: CcTag,
    gain_pct: u64,
    need_wrapped: bool,
    scratch: &mut Vec<u8>,
) {
    let z = wrap_choose_keep_buf(pol, host, &cand, role, false, scratch).0;
    let sz = match &z {
        Some(zt) => CC_NHDR + align8(zt.buf.len()),
        None => cand.len(),
    };
    let take = (z.is_some() || !need_wrapped)
        && if gain_pct != 0 {
            (sz as u64) * 100 <= (pk.size as u64) * (100 - gain_pct)
        } else {
            sz < pk.size
        };
    if take {
        pk.node = cand;
        pk.z = z;
        pk.size = sz;
        pk.tag = tag;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cc_cold_leaf<H: Host>(
    pol: CcPolicy,
    host: &H,
    out: &mut Vec<u8>,
    start: usize,
    v: &[i64],
    st: &CcStats,
    tag: CcTag,
    w: u32,
    role: CcRole,
    scratch: &mut Vec<u8>,
) -> CcTag {
    let n = v.len() as u32;
    let more = cold_new_nodes(pol, n);
    let b = bytes_for(st.range);
    let gain = if pol.fast_decode {
        CC_COLD_GAIN_PCT
    } else {
        CC_COLD_GAIN_L2_PCT
    };

    let init_node = out[start..].to_vec();
    let init_z = wrap_choose_keep_buf(pol, host, &init_node, role, false, scratch).0;
    let init_sz = match &init_z {
        Some(zt) => CC_NHDR + align8(zt.buf.len()),
        None => init_node.len(),
    };
    let mut pk = ColdPick {
        node: init_node,
        z: init_z,
        size: init_sz,
        tag,
    };

    if tag == CcTag::ForBit && (w <= 16 || (more && st.range <= u64::from(u32::MAX))) {
        let mut cand = Vec::new();
        emit_forbyte(&mut cand, v, st.min, b);
        cold_pick_offer(
            &mut pk,
            pol,
            host,
            role,
            cand,
            CcTag::ForByte,
            if w <= 16 { 0 } else { gain },
            false,
            scratch,
        );
    }
    if more {
        if st.drange <= u64::from(u32::MAX) {
            let cand = emit_delta_byte_node(v, st.dmin, bytes_for(st.drange));
            cold_pick_offer(
                &mut pk,
                pol,
                host,
                role,
                cand,
                CcTag::DeltaByte,
                gain,
                true,
                scratch,
            );
        }
        if b >= 2 {
            let cand = emit_bss_node(v, st.min, b);
            cold_pick_offer(
                &mut pk,
                pol,
                host,
                role,
                cand,
                CcTag::Bss,
                gain,
                true,
                scratch,
            );
        }
    }
    out.truncate(start);
    if let Some(z) = &pk.z {
        emit_wrap(out, z, pk.node.len() as u32);
    } else {
        out.extend_from_slice(&pk.node);
    }
    pk.tag
}
