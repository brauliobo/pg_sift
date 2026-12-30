//! Format 1 global-order chunk encoders (`plain`, `compact`, `compact_group`, `seek`, `pos`).

use sift_abi::align::pad8;
use sift_codec::{CcKind, CcPolicy, encode_chunk};
use sift_host::Host;

use crate::gorder_seek::{
    GordChunkEncoded, SIFT_CGORD_SUB, addr_codes_slice, encode_pos_chunk, encode_seek_chunk,
};
use crate::gquant_enc::encode_gq_sh_to_vec;

pub const SIFT_CGORD_GAPS_FLAG: u32 = 1;
pub const SIFT_CGORD_COMPACT_FLAG: u32 = 2;
pub const SIFT_CGORD_TIES_FLAG: u32 = 4;
pub const SIFT_CGORD_RUNS_SHIFT_BITS: u32 = 16;
pub const SIFT_GQ_QUANT_DIV: u32 = 4;
pub const SIFT_CGORD_POS_MAX_GAP_DEFAULT: i64 = 1024;
const SIFT_CGORD_TIE_RUN: u32 = 8;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct OrdEnt {
    pub group: i64,
    pub key: i64,
    pub code: u64,
}

#[inline]
pub const fn cpoint_tid_code(key: u64) -> u64 {
    ((key >> 16) << 9) | (key & 0xFFFF)
}

fn encode_int_cc<H: Host>(out: &mut Vec<u8>, vals: &[i64], pol: CcPolicy, host: &H) {
    let _ = encode_chunk(out, CcKind::Int, vals, None, &pol, host);
}

fn encode_addr_chunk<H: Host>(
    body: &mut Vec<u8>,
    d: &mut GordChunkEncoded,
    kv: &[i64],
    av: &[i64],
    runs: bool,
    pol: CcPolicy,
    host: &H,
) {
    let m = kv.len();
    let mut dv = vec![0i64; m];
    let ob = addr_codes_slice(av, &mut dv);
    let mut one = Vec::new();
    encode_int_cc(&mut one, &dv, pol, host);
    d.pad = ob << 8;
    d.alen = one.len() as u32;

    if runs {
        let mut fv = Vec::with_capacity(m);
        let mut gv = Vec::with_capacity(m);
        let mut ascend = true;
        for i in 0..m {
            if i == 0 || kv[i] != kv[i - 1] {
                fv.push(dv[i]);
            } else if dv[i] > dv[i - 1] {
                gv.push(dv[i] - dv[i - 1] - 1);
            } else {
                ascend = false;
                break;
            }
        }
        if ascend && fv.len() < m {
            let mut first = Vec::new();
            let mut gaps = Vec::new();
            encode_int_cc(&mut first, &fv, pol, host);
            encode_int_cc(&mut gaps, &gv, pol, host);
            let f_padded = (first.len() + 7) & !7;
            if 8 + f_padded + gaps.len() < one.len() {
                let k0 = body.len();
                body.extend_from_slice(&(first.len() as u32).to_le_bytes());
                body.extend_from_slice(&(fv.len() as u32).to_le_bytes());
                body.extend_from_slice(&first);
                pad8(body);
                body.extend_from_slice(&gaps);
                d.pad |= SIFT_CGORD_GAPS_FLAG;
                d.alen = (body.len() - k0) as u32;
                return;
            }
        }
    }
    body.extend_from_slice(&one);
}

fn encode_compact_chunk<H: Host>(
    body: &mut Vec<u8>,
    d: &mut GordChunkEncoded,
    kv: &[i64],
    av: &[i64],
    pol: CcPolicy,
    host: &H,
) {
    let m = kv.len();
    let tgt = if m > 1 {
        (kv[m - 1] as u64).wrapping_sub(kv[0] as u64)
            / ((m - 1) as u64)
            / u64::from(SIFT_GQ_QUANT_DIV)
    } else {
        0
    };
    let sh = if tgt >= 2 {
        63 - tgt.leading_zeros()
    } else {
        0
    };
    let k0 = body.len();
    encode_gq_sh_to_vec(body, kv, sh);
    d.klen = (body.len() - k0) as u32;
    pad8(body);
    encode_addr_chunk(body, d, kv, av, false, pol, host);
    d.pad |= SIFT_CGORD_COMPACT_FLAG;
    pad8(body);
}

pub fn encode_plain_chunk<H: Host>(
    body: &mut Vec<u8>,
    d: &mut GordChunkEncoded,
    kv: &[i64],
    av: &[i64],
    dense: bool,
    pol: CcPolicy,
    host: &H,
) {
    let k0 = body.len();
    encode_int_cc(body, kv, pol, host);
    d.klen = (body.len() - k0) as u32;
    pad8(body);
    let a0 = body.len();
    if dense {
        encode_addr_chunk(body, d, kv, av, true, pol, host);
    } else {
        encode_int_cc(body, av, pol, host);
        d.alen = (body.len() - a0) as u32;
    }
    pad8(body);
}

pub fn seek_upgrade(
    pb: &mut Vec<u8>,
    d: &mut GordChunkEncoded,
    kv: &[i64],
    av: &[i64],
    dense: bool,
    seek_pct: i64,
) {
    if !dense || kv.len() < SIFT_CGORD_SUB || seek_pct <= 0 {
        return;
    }
    let mut sb = Vec::new();
    let (sd, ok) = encode_seek_chunk(&mut sb, kv, av);
    if ok && (sb.len() as u64) * 100 <= (pb.len() as u64) * (seek_pct as u64) {
        *d = sd;
        *pb = sb;
    }
}

pub fn longest_run(kv: &[i64], e: Option<&[OrdEnt]>) -> u32 {
    let mut best = 0u32;
    let mut run = 0u32;
    for i in 0..kv.len() {
        let same_grp = match e {
            Some(es) => i > 0 && es[i].group == es[i - 1].group,
            None => true,
        };
        run = if i > 0 && kv[i] == kv[i - 1] && same_grp {
            run + 1
        } else {
            1
        };
        best = best.max(run);
    }
    best
}

fn encode_compact_group_chunk<H: Host>(
    body: &mut Vec<u8>,
    d: &mut GordChunkEncoded,
    e: &[OrdEnt],
    kv: &[i64],
    av: &[i64],
    pol: CcPolicy,
    host: &H,
) -> bool {
    let m = kv.len();
    let mut gapsum = 0u64;
    let mut ngap = 0u64;
    let mut nan = 0usize;
    for i in 1..m {
        if e[i].group == e[i - 1].group {
            gapsum = gapsum.wrapping_add((kv[i] as u64).wrapping_sub(kv[i - 1] as u64));
            ngap += 1;
        } else {
            nan += 1;
            if nan > 255 {
                return false;
            }
        }
    }
    let sh = if ngap > 0 && gapsum / ngap / u64::from(SIFT_GQ_QUANT_DIV) >= 2 {
        63 - (gapsum / ngap / u64::from(SIFT_GQ_QUANT_DIV)).leading_zeros()
    } else {
        0
    };
    let mut tv = vec![0i64; m];
    tv[0] = kv[0];
    let mut pos = [0u16; 255];
    let mut anc = [0i64; 255];
    let mut off = 0u64;
    let mut offa = 0u64;
    let mut a = 0usize;
    nan = 0;
    for i in 1..m {
        if e[i].group == e[i - 1].group {
            off = offa.wrapping_add((kv[i] as u64).wrapping_sub(kv[a] as u64));
        } else {
            a = i;
            off = ((off >> sh) + 1) << sh;
            offa = off;
            pos[nan] = i as u16;
            anc[nan] = kv[i];
            nan += 1;
        }
        if off >= (1u64 << 62) || off < offa {
            return false;
        }
        tv[i] = (kv[0] as u64).wrapping_add(off) as i64;
    }
    let k0 = body.len();
    encode_gq_sh_to_vec(body, &tv, sh);
    d.klen = (body.len() - k0) as u32;
    pad8(body);
    encode_addr_chunk(body, d, kv, av, false, pol, host);
    d.pad |= SIFT_CGORD_COMPACT_FLAG | ((nan as u32) << SIFT_CGORD_RUNS_SHIFT_BITS);
    pad8(body);
    if nan > 0 {
        for &p in &pos[..nan] {
            body.extend_from_slice(&p.to_le_bytes());
        }
        pad8(body);
        for &ak in &anc[..nan] {
            body.extend_from_slice(&ak.to_le_bytes());
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub fn compact_smaller<H: Host>(
    body: &mut Vec<u8>,
    d: &mut GordChunkEncoded,
    e: Option<&[OrdEnt]>,
    kv: &[i64],
    av: &[i64],
    flags: (bool, bool),
    pol: CcPolicy,
    seek_pct: i64,
    host: &H,
) -> bool {
    let (dense, force) = flags;
    let mut cb = Vec::new();
    let mut wb = Vec::new();
    let mut cd = *d;
    let mut wd = *d;
    let best = longest_run(kv, e);
    let ok = match e {
        Some(es) => encode_compact_group_chunk(&mut cb, &mut cd, es, kv, av, pol, host),
        None => {
            encode_compact_chunk(&mut cb, &mut cd, kv, av, pol, host);
            true
        }
    };
    encode_plain_chunk(&mut wb, &mut wd, kv, av, dense, pol, host);
    let smaller = ok
        && (force || ((cb.len() as u64) * 5 <= (wb.len() as u64) * 4 && best < SIFT_CGORD_TIE_RUN));
    if smaller && best >= SIFT_CGORD_TIE_RUN {
        cd.pad |= SIFT_CGORD_TIES_FLAG;
    }
    if !smaller {
        seek_upgrade(&mut wb, &mut wd, kv, av, dense, seek_pct);
    }
    if smaller {
        *d = cd;
        body.extend_from_slice(&cb);
    } else {
        *d = wd;
        body.extend_from_slice(&wb);
    }
    smaller
}

pub fn pos_smaller(
    body: &mut Vec<u8>,
    d: &mut GordChunkEncoded,
    e: &[OrdEnt],
    pv: &[i64],
    max_gap: u64,
    max_pct: u64,
) -> bool {
    let m = e.len();
    let mut sum = 0u64;
    let mut n = 0u64;
    for i in 1..m {
        if e[i].group == e[i - 1].group {
            sum = sum.wrapping_add((pv[i] as u64).wrapping_sub(pv[i - 1] as u64));
            n += 1;
        }
    }
    if n == 0 || sum > n * max_gap {
        return false;
    }
    let mut pb = Vec::new();
    let pd = encode_pos_chunk(&mut pb, pv);
    let smaller = (pb.len() as u64) * 100 <= (body.len() as u64) * max_pct;
    if smaller {
        *body = pb;
        *d = pd;
    }
    smaller
}
