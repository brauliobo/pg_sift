//! Format 1 global-order chunk encoders (`plain`, `compact`, `compact_group`, `seek`, `pos`).

use sift_codec::{CcKind, CcPolicy, encode_chunk};

use crate::col::gorder::read::SIFT_CGORD_COMPACT;
use crate::col::gorder::read::SIFT_CGORD_GAPS;
use crate::col::gorder::read::SIFT_CGORD_RUNS_SHIFT;
use crate::col::gorder::read::SIFT_CGORD_TIES;
use crate::col::gorder::seek::SIFT_CGORD_SUB;
use crate::col::gorder::seek::SiftCGOrdDirC;
use crate::col::gorder::seek::addr_codes_slice;
use crate::col::gorder::seek::encode_pos_chunk_vec;
use crate::col::gorder::seek::encode_seek_chunk_vec;
use crate::col::gquant::encode_gq_sh_to_vec;
use crate::host_helpers::host_limit;
use sift_pg_base::c::CAbiHost;

#[cfg(feature = "testing")]
use crate::col::gorder::meta::sift_test_col_gorder_seek;
use sift_pg_base::abi::consts::SIFT_GQ_Q;

pub const SIFT_CGORD_POS_MAX_GAP: i64 = 1024;
const SIFT_CGORD_TIE_RUN: u32 = 8;
const SIFT_CGORD_SEEK_MAX_PCT: i64 = 115;
const SIFT_CGORD_POS_MAX_PCT: i64 = 75;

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

pub use sift_abi::align::pad8;

fn seek_pct() -> i64 {
    #[cfg(feature = "testing")]
    {
        if sift_test_col_gorder_seek.load(core::sync::atomic::Ordering::Relaxed) {
            return 1_000_000;
        }
    }
    host_limit(c"gord_seek_pct", SIFT_CGORD_SEEK_MAX_PCT)
}

fn encode_int_cc(out: &mut Vec<u8>, vals: &[i64], pol: CcPolicy) {
    let _ = encode_chunk(out, CcKind::Int, vals, None, &pol, &CAbiHost);
}

fn encode_addr_chunk(
    body: &mut Vec<u8>,
    d: &mut SiftCGOrdDirC,
    kv: &[i64],
    av: &[i64],
    runs: bool,
    pol: CcPolicy,
) {
    let m = kv.len();
    let mut dv = vec![0i64; m];
    let ob = addr_codes_slice(av, &mut dv);
    let mut one = Vec::new();
    encode_int_cc(&mut one, &dv, pol);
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
            encode_int_cc(&mut first, &fv, pol);
            encode_int_cc(&mut gaps, &gv, pol);
            let f_padded = (first.len() + 7) & !7;
            if 8 + f_padded + gaps.len() < one.len() {
                let k0 = body.len();
                body.extend_from_slice(&(first.len() as u32).to_le_bytes());
                body.extend_from_slice(&(fv.len() as u32).to_le_bytes());
                body.extend_from_slice(&first);
                pad8(body);
                body.extend_from_slice(&gaps);
                d.pad |= SIFT_CGORD_GAPS;
                d.alen = (body.len() - k0) as u32;
                return;
            }
        }
    }
    body.extend_from_slice(&one);
}

fn encode_compact_chunk(
    body: &mut Vec<u8>,
    d: &mut SiftCGOrdDirC,
    kv: &[i64],
    av: &[i64],
    pol: CcPolicy,
) {
    let m = kv.len();
    let tgt = if m > 1 {
        (kv[m - 1] as u64).wrapping_sub(kv[0] as u64) / ((m - 1) as u64) / u64::from(SIFT_GQ_Q)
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
    encode_addr_chunk(body, d, kv, av, false, pol);
    d.pad |= SIFT_CGORD_COMPACT;
    pad8(body);
}

pub fn encode_plain_chunk(
    body: &mut Vec<u8>,
    d: &mut SiftCGOrdDirC,
    kv: &[i64],
    av: &[i64],
    dense: bool,
    pol: CcPolicy,
) {
    let k0 = body.len();
    encode_int_cc(body, kv, pol);
    d.klen = (body.len() - k0) as u32;
    pad8(body);
    let a0 = body.len();
    if dense {
        encode_addr_chunk(body, d, kv, av, true, pol);
    } else {
        encode_int_cc(body, av, pol);
        d.alen = (body.len() - a0) as u32;
    }
    pad8(body);
}

pub fn seek_upgrade(pb: &mut Vec<u8>, d: &mut SiftCGOrdDirC, kv: &[i64], av: &[i64], dense: bool) {
    let pct = seek_pct();
    if !dense || kv.len() < SIFT_CGORD_SUB || pct <= 0 {
        return;
    }
    let mut sb = Vec::new();
    let mut sd = *d;
    if encode_seek_chunk_vec(&mut sb, &mut sd, kv, av)
        && (sb.len() as u64) * 100 <= (pb.len() as u64) * (pct as u64)
    {
        *d = SiftCGOrdDirC {
            first: d.first,
            off: d.off,
            klen: sd.klen,
            alen: sd.alen,
            pad: sd.pad,
        };
        *pb = sb;
    }
}

fn longest_run(kv: &[i64], e: Option<&[OrdEnt]>) -> u32 {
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

fn encode_compact_group_chunk(
    body: &mut Vec<u8>,
    d: &mut SiftCGOrdDirC,
    e: &[OrdEnt],
    kv: &[i64],
    av: &[i64],
    pol: CcPolicy,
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
    let sh = if ngap > 0 && gapsum / ngap / u64::from(SIFT_GQ_Q) >= 2 {
        63 - (gapsum / ngap / u64::from(SIFT_GQ_Q)).leading_zeros()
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
    encode_addr_chunk(body, d, kv, av, false, pol);
    d.pad |= SIFT_CGORD_COMPACT | ((nan as u32) << SIFT_CGORD_RUNS_SHIFT);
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

#[derive(Debug)]
pub struct CompactSmallerArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub body: &'a0 mut Vec<u8>,
    pub d: &'a1 mut SiftCGOrdDirC,
    pub e: Option<&'a2 [OrdEnt]>,
    pub kv: &'a3 [i64],
    pub av: &'a4 [i64],
    pub dense: bool,
    pub force: bool,
    pub pol: CcPolicy,
}
pub fn compact_smaller(
    CompactSmallerArgs {
        body,
        d,
        e,
        kv,
        av,
        dense,
        force,
        pol,
    }: CompactSmallerArgs<'_, '_, '_, '_, '_>,
) -> bool {
    let mut cb = Vec::new();
    let mut wb = Vec::new();
    let mut cd = *d;
    let mut wd = *d;
    let best = longest_run(kv, e);
    let ok = match e {
        Some(es) => encode_compact_group_chunk(&mut cb, &mut cd, es, kv, av, pol),
        None => {
            encode_compact_chunk(&mut cb, &mut cd, kv, av, pol);
            true
        }
    };
    encode_plain_chunk(&mut wb, &mut wd, kv, av, dense, pol);
    let smaller = ok
        && (force || ((cb.len() as u64) * 5 <= (wb.len() as u64) * 4 && best < SIFT_CGORD_TIE_RUN));
    if smaller && best >= SIFT_CGORD_TIE_RUN {
        cd.pad |= SIFT_CGORD_TIES;
    }
    if !smaller {
        seek_upgrade(&mut wb, &mut wd, kv, av, dense);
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

pub fn pos_smaller(body: &mut Vec<u8>, d: &mut SiftCGOrdDirC, e: &[OrdEnt], pv: &[i64]) -> bool {
    let m = e.len();
    let mut sum = 0u64;
    let mut n = 0u64;
    for i in 1..m {
        if e[i].group == e[i - 1].group {
            sum = sum.wrapping_add((pv[i] as u64).wrapping_sub(pv[i - 1] as u64));
            n += 1;
        }
    }
    let max_gap = host_limit(c"gord_pos_gap", SIFT_CGORD_POS_MAX_GAP).max(0) as u64;
    if n == 0 || sum > n * max_gap {
        return false;
    }
    let mut pb = Vec::new();
    let mut pd = *d;
    encode_pos_chunk_vec(&mut pb, &mut pd, pv);
    let max_pct = host_limit(c"gord_pos_pct", SIFT_CGORD_POS_MAX_PCT).max(0) as u64;
    let smaller = (pb.len() as u64) * 100 <= (body.len() as u64) * max_pct;
    if smaller {
        *body = pb;
        *d = SiftCGOrdDirC {
            first: d.first,
            off: d.off,
            klen: pd.klen,
            alen: pd.alen,
            pad: pd.pad,
        };
    }
    smaller
}
