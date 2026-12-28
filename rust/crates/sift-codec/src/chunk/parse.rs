//! Validating parser for `0xC5` chunk node trees (`src/col/codec/parse.c` and
//! `cold.c`).

use sift_abi::SiftStatus;
use sift_abi::align::align8;
use sift_host::{Host, SiftError};

use crate::kernels::cc_words;
use crate::policy::CcAlg;
use crate::{
    CC_ALP_EMAX_F4, CC_ALP_EMAX_F8, CC_MAXDEPTH, CC_MAXROWS, CC_NHDR, CC_UPGRADE_HINT,
    colz_decompress, corrupt,
};

use super::decode::{nd_i64, nd_u32};
use super::{ByteRange, CC_DBYTE_BLOCK, CcKind, CcNode, CcTag, le_i64, le_u32};

fn parse_child<'a, H: Host>(
    kind: CcKind,
    data: ByteRange<'a>,
    n: u32,
    depth: u32,
    host: &H,
) -> Result<Box<CcNode<'a>>, SiftError> {
    if (data.len & 7) != 0 {
        return Err(corrupt("child length is not a multiple of 8"));
    }
    let expected = data.len;
    let (nd, used) = parse_node(kind, data, n, depth, host)?;
    if used != expected {
        return Err(corrupt("child node length does not match"));
    }
    Ok(Box::new(nd))
}

pub(crate) fn parse_node_slice<'a, H: Host>(
    kind: CcKind,
    p: &'a [u8],
    n: u32,
    depth: u32,
    host: &H,
) -> Result<(CcNode<'a>, usize), SiftError> {
    parse_node(kind, ByteRange::from_slice(p), n, depth, host)
}

pub(super) fn parse_node<'a, H: Host>(
    kind: CcKind,
    data: ByteRange<'a>,
    n: u32,
    depth: u32,
    host: &H,
) -> Result<(CcNode<'a>, usize), SiftError> {
    if depth > CC_MAXDEPTH {
        return Err(corrupt("nodes nested too deep"));
    }
    if n > CC_MAXROWS {
        return Err(corrupt("row count out of bounds"));
    }
    if data.len < CC_NHDR {
        return Err(corrupt("node is truncated"));
    }
    let s = data.as_slice();
    let hdr = &s[..CC_NHDR];
    let raw_tag = hdr[0];
    let tag = CcTag::from_u8(raw_tag).ok_or_else(|| {
        SiftError::unsupported(
            format!("column chunk uses encoding {raw_tag}, which this build does not know"),
            CC_UPGRADE_HINT,
        )
    })?;
    let mut nd = CcNode::new(tag, kind, n);

    let used = match tag {
        CcTag::Const => {
            nd.base = le_i64(hdr, 8);
            CC_NHDR
        }
        CcTag::ForBit => {
            let w = hdr[1];
            if !(1..=32).contains(&w) {
                return Err(corrupt("bit width out of range"));
            }
            nd.w = w;
            nd.base = le_i64(hdr, 8);
            let word_bytes = cc_words(n, u32::from(w))
                .checked_mul(4)
                .ok_or_else(|| corrupt("forbit length overflow"))?;
            let len = CC_NHDR
                .checked_add(align8(word_bytes))
                .ok_or_else(|| corrupt("forbit length overflow"))?;
            if s.len() < len {
                return Err(corrupt("node is truncated"));
            }
            nd.words = Some(data.sub(CC_NHDR, len - CC_NHDR)?);
            len
        }
        CcTag::ForByte => {
            let b = hdr[1];
            if !(1..=8).contains(&b) {
                return Err(corrupt("byte width out of range"));
            }
            nd.b = b;
            nd.base = le_i64(hdr, 8);
            let raw_bytes = (n as usize)
                .checked_mul(usize::from(b))
                .ok_or_else(|| corrupt("forbyte length overflow"))?;
            let len = CC_NHDR
                .checked_add(align8(raw_bytes))
                .ok_or_else(|| corrupt("forbyte length overflow"))?;
            if s.len() < len {
                return Err(corrupt("node is truncated"));
            }
            nd.words = Some(data.sub(CC_NHDR, len - CC_NHDR)?);
            len
        }
        CcTag::Delta => {
            if n < 2 {
                return Err(corrupt("delta node with fewer than two values"));
            }
            let w = hdr[1];
            if w > 32 {
                return Err(corrupt("bit width above 32"));
            }
            if s.len() < CC_NHDR + 8 {
                return Err(corrupt("node is truncated"));
            }
            nd.w = w;
            nd.base = le_i64(hdr, 8);
            nd.mind = le_i64(s, 16);
            let nchk = ((n - 1) / 1024) as usize;
            let chk_bytes = nchk * 8;
            let word_bytes = align8(cc_words(n, u32::from(w)) * 4);
            let len = (CC_NHDR + 8)
                .checked_add(chk_bytes)
                .and_then(|x| x.checked_add(word_bytes))
                .ok_or_else(|| corrupt("delta length overflow"))?;
            if s.len() < len {
                return Err(corrupt("node is truncated"));
            }
            nd.chk = Some(data.sub(CC_NHDR + 8, chk_bytes)?);
            nd.words = Some(data.sub(CC_NHDR + 8 + chk_bytes, word_bytes)?);
            len
        }
        CcTag::Rle => {
            let nruns = le_u32(hdr, 4);
            let vl = le_u32(hdr, 8) as usize;
            let ll = le_u32(hdr, 12) as usize;
            if nruns < 1 || nruns > n {
                return Err(corrupt("run count out of range"));
            }
            let len = CC_NHDR
                .checked_add(vl)
                .and_then(|x| x.checked_add(ll))
                .ok_or_else(|| corrupt("rle length overflow"))?;
            if s.len() < len {
                return Err(corrupt("node is truncated"));
            }
            nd.nruns = nruns;
            let ca = parse_child(CcKind::Int, data.sub(CC_NHDR, vl)?, nruns, depth + 1, host)?;
            let cb = parse_child(
                CcKind::Int,
                data.sub(CC_NHDR + vl, ll)?,
                nruns,
                depth + 1,
                host,
            )?;
            let nr = nruns as usize;
            let mut rstart = vec![0u32; nr + 1];
            nd_u32(&cb, 0, &mut rstart[..nr])?;
            let mut sum = 0u64;
            for start in &mut rstart[..nr] {
                let rl = *start;
                if rl == 0 {
                    return Err(corrupt("empty run"));
                }
                *start = sum as u32;
                sum += u64::from(rl);
                if sum > u64::from(n) {
                    return Err(corrupt("runs longer than the chunk"));
                }
            }
            if sum != u64::from(n) {
                return Err(corrupt("runs shorter than the chunk"));
            }
            rstart[nr] = n;
            nd.a = Some(ca);
            nd.b_child = Some(cb);
            nd.rstart = rstart;
            len
        }
        CcTag::Dict => {
            let d = le_u32(hdr, 4);
            let dl = le_u32(hdr, 8) as usize;
            let cl = le_u32(hdr, 12) as usize;
            if d < 1 || d > n {
                return Err(corrupt("dictionary size out of range"));
            }
            let len = CC_NHDR
                .checked_add(dl)
                .and_then(|x| x.checked_add(cl))
                .ok_or_else(|| corrupt("dict length overflow"))?;
            if s.len() < len {
                return Err(corrupt("node is truncated"));
            }
            nd.d = d;
            let ca = parse_child(CcKind::Int, data.sub(CC_NHDR, dl)?, d, depth + 1, host)?;
            let cb = parse_child(CcKind::Int, data.sub(CC_NHDR + dl, cl)?, n, depth + 1, host)?;
            let mut dict = vec![0i64; d as usize];
            nd_i64(&ca, &mut dict)?;
            let inner = ca.unwrap_node();
            let guaranteed_sorted = match inner.tag {
                CcTag::Delta if inner.mind >= 1 => {
                    let max_step = i128::from(inner.mind) + i128::from((1u64 << inner.w) - 1);
                    i128::from(inner.base) + i128::from(d - 1) * max_step <= i128::from(i64::MAX)
                }
                CcTag::DeltaByte if inner.mind >= 1 => {
                    let max_step =
                        i128::from(inner.mind) + i128::from((1u64 << (8 * u32::from(inner.b))) - 1);
                    i128::from(inner.base) + i128::from(d - 1) * max_step <= i128::from(i64::MAX)
                }
                _ => false,
            };
            if !guaranteed_sorted {
                if let Some((&first, rest)) = dict.split_first() {
                    let mut prev = first;
                    let (chunks, tail) = rest.as_chunks::<4>();
                    for c in chunks {
                        if prev >= c[0] || c[0] >= c[1] || c[1] >= c[2] || c[2] >= c[3] {
                            return Err(corrupt("dictionary is not sorted"));
                        }
                        prev = c[3];
                    }
                    for &v in tail {
                        if prev >= v {
                            return Err(corrupt("dictionary is not sorted"));
                        }
                        prev = v;
                    }
                }
            }
            nd.a = Some(ca);
            nd.b_child = Some(cb);
            nd.dict = dict;
            len
        }
        CcTag::Alp => {
            if kind == CcKind::Int {
                return Err(corrupt("decimal node in an integer chunk"));
            }
            if s.len() < 32 {
                return Err(corrupt("node is truncated"));
            }
            let ahdr = &s[..32];
            let e = ahdr[1];
            let nexc = le_u32(ahdr, 4);
            let dl = le_u32(ahdr, 8) as usize;
            let pl = le_u32(ahdr, 12) as usize;
            let dmin = le_i64(ahdr, 16);
            let dmax = le_i64(ahdr, 24);
            let emax = if kind == CcKind::F8 {
                CC_ALP_EMAX_F8 as u8
            } else {
                CC_ALP_EMAX_F4 as u8
            };
            let lim: i64 = if kind == CcKind::F8 {
                1i64 << 52
            } else {
                1i64 << 24
            };
            if e > emax
                || nexc > n
                || dmax < dmin
                || dmin < -lim
                || dmax > lim
                || (dmax as u64).wrapping_sub(dmin as u64) > u64::from(u32::MAX)
            {
                return Err(corrupt("decimal node parameters out of range"));
            }
            if (nexc == 0) != (pl == 0) {
                return Err(corrupt("exception list length does not match"));
            }
            let ekeys_bytes = (nexc as usize)
                .checked_mul(8)
                .ok_or_else(|| corrupt("alp length overflow"))?;
            let len = 32usize
                .checked_add(dl)
                .and_then(|x| x.checked_add(pl))
                .and_then(|x| x.checked_add(ekeys_bytes))
                .ok_or_else(|| corrupt("alp length overflow"))?;
            if s.len() < len {
                return Err(corrupt("node is truncated"));
            }
            nd.e = e;
            nd.nexc = nexc;
            nd.dmin = dmin;
            nd.dmax = dmax;
            let ca = parse_child(CcKind::Int, data.sub(32, dl)?, n, depth + 1, host)?;
            if nexc > 0 {
                let cb = parse_child(CcKind::Int, data.sub(32 + dl, pl)?, nexc, depth + 1, host)?;
                let ne = nexc as usize;
                let mut stack_tmp = [0i64; 64];
                let mut heap_tmp = Vec::new();
                let tmp: &mut [i64] = if ne <= stack_tmp.len() {
                    &mut stack_tmp[..ne]
                } else {
                    heap_tmp.resize(ne, 0i64);
                    &mut heap_tmp[..ne]
                };
                nd_i64(&cb, tmp)?;
                let mut pos = Vec::with_capacity(ne);
                let lim_n = i64::from(n);
                let mut prev = -1i64;
                for &v in tmp.iter() {
                    if v <= prev || v >= lim_n {
                        return Err(corrupt("exception positions out of order"));
                    }
                    prev = v;
                    pos.push(v as u32);
                }
                nd.b_child = Some(cb);
                nd.pos = pos;
            }
            nd.a = Some(ca);
            nd.ekeys = Some(data.sub(32 + dl + pl, ekeys_bytes)?);
            len
        }
        CcTag::Scale => {
            if s.len() < 24 {
                return Err(corrupt("node is truncated"));
            }
            let f1 = le_u32(hdr, 4) as usize;
            let base = le_i64(hdr, 8);
            let div = le_i64(s, 16);
            if div < 2 {
                return Err(corrupt("scale factor below 2"));
            }
            let len = 24usize
                .checked_add(f1)
                .ok_or_else(|| corrupt("scale length overflow"))?;
            if s.len() < len {
                return Err(corrupt("node is truncated"));
            }
            nd.base = base;
            nd.mind = div;
            nd.a = Some(parse_child(
                CcKind::Int,
                data.sub(24, f1)?,
                n,
                depth + 1,
                host,
            )?);
            len
        }
        CcTag::Wrap => {
            let alg_raw = hdr[1];
            let f1 = le_u32(hdr, 4) as usize;
            let cl = le_u32(hdr, 8) as usize;
            let len = CC_NHDR
                .checked_add(align8(cl))
                .ok_or_else(|| corrupt("wrap length overflow"))?;
            if s.len() < len {
                return Err(corrupt("node is truncated"));
            }
            let unsupported = || {
                SiftError::unsupported(
                    format!(
                        "column chunk uses compression algorithm {alg_raw}, which this build does not provide"
                    ),
                    CC_UPGRADE_HINT,
                )
            };
            let Some(alg @ (CcAlg::Lz4 | CcAlg::Zstd)) = CcAlg::from_u8(alg_raw) else {
                return Err(unsupported());
            };
            let max_raw = u64::from(n) * 9 + 4096 + 64;
            if f1 < CC_NHDR || (f1 & 7) != 0 || (f1 as u64) > max_raw {
                return Err(corrupt("wrapped length out of range"));
            }
            let mut raw = vec![0u8; f1];
            colz_decompress(host, alg, &s[CC_NHDR..CC_NHDR + cl], &mut raw).map_err(|e| {
                if e.status() == SiftStatus::ErrUnsupported {
                    unsupported()
                } else {
                    e
                }
            })?;
            let inner = ByteRange::from_owned(raw);
            let (child, u) = parse_node(kind, inner, n, depth + 1, host)?;
            if u != f1 {
                return Err(corrupt("wrapped node length does not match"));
            }
            nd.a = Some(Box::new(child));
            len
        }
        CcTag::DeltaByte => {
            if n < 2 {
                return Err(corrupt("delta node with fewer than two values"));
            }
            let b = hdr[1];
            if !(1..=4).contains(&b) {
                return Err(corrupt("byte width of a delta node out of range"));
            }
            if s.len() < CC_NHDR + 8 {
                return Err(corrupt("node is truncated"));
            }
            nd.b = b;
            nd.base = le_i64(hdr, 8);
            nd.mind = le_i64(s, 16);
            let nchk = ((n - 1) / CC_DBYTE_BLOCK) as usize;
            let chk_bytes = nchk * 8;
            let res_bytes = align8((n as usize) * usize::from(b));
            let len = (CC_NHDR + 8)
                .checked_add(chk_bytes)
                .and_then(|x| x.checked_add(res_bytes))
                .ok_or_else(|| corrupt("delta_byte length overflow"))?;
            if s.len() < len {
                return Err(corrupt("node is truncated"));
            }
            nd.chk = Some(data.sub(CC_NHDR + 8, chk_bytes)?);
            nd.words = Some(data.sub(CC_NHDR + 8 + chk_bytes, res_bytes)?);
            len
        }
        CcTag::Bss => {
            let b = hdr[1];
            if !(2..=8).contains(&b) {
                return Err(corrupt("plane count out of range"));
            }
            nd.b = b;
            nd.base = le_i64(hdr, 8);
            let raw_bytes = (n as usize)
                .checked_mul(usize::from(b))
                .ok_or_else(|| corrupt("bss length overflow"))?;
            let len = CC_NHDR
                .checked_add(align8(raw_bytes))
                .ok_or_else(|| corrupt("bss length overflow"))?;
            if s.len() < len {
                return Err(corrupt("node is truncated"));
            }
            nd.words = Some(data.sub(CC_NHDR, len - CC_NHDR)?);
            len
        }
    };

    Ok((nd, used))
}
