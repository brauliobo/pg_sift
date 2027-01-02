use crate::col::gorder::read::{SIFT_CGORD_GAPS, SiftCGOrdSeekC, sift_cgord_seek_decode, sift_cgord_seek_open};
use crate::col::gorder::seek::{SIFT_CGORD_SEEK, SIFT_CGORD_SUB};
use crate::col::gquant::sift_gq_decode;
use sift_abi::align::align8_u64;
use sift_codec::CcChunk;
use sift_host::SiftError;
use sift_pg_base::c::CAbiHost;
use sift_pg_base::zero::FromZeros;
pub fn sift_cgord_decode_keys(blob: &[u8], m: u32, key: &mut [i64]) -> Result<bool, SiftError> {
    let chunk = CcChunk::open_rows(blob, false, m, &CAbiHost)?;
    let mut tmp = vec![0i64; m as usize];
    if key.len() > tmp.len() {
        return Ok(false);
    }
    chunk.decode_head(key.len() as u32, &mut tmp)?;
    key.copy_from_slice(&tmp[..key.len()]);
    Ok(true)
}
fn decode_cc_run(chunk: &CcChunk<'_>, start: u32, cnt: u32, dst: &mut [i64]) -> bool {
    let idx: Vec<u32> = (start..start + cnt).collect();
    chunk.decode_sel(&idx, dst).is_ok()
}
pub fn sift_cgord_decode_addrs(
    ablob: &[u8],
    pad: u32,
    m: u32,
    ks: &[i64],
    mut s: u32,
    addr: &mut [u64],
) -> Result<Option<u32>, SiftError> {
    let Ok(a1) = u32::try_from(addr.len()) else {
        return Ok(None);
    };
    if ks.len() != addr.len() || a1 > m || s > a1 {
        return Ok(None);
    }
    if s == a1 {
        return Ok(Some(s));
    }
    let ob = if pad != 0 { (pad >> 8) & 0xF } else { 9 };
    let mask = (1u64 << ob) - 1;

    if (pad & SIFT_CGORD_GAPS) != 0 {
        if ablob.len() < 8 {
            return Ok(None);
        }
        let flen = u32::from_le_bytes([ablob[0], ablob[1], ablob[2], ablob[3]]);
        let nf = u32::from_le_bytes([ablob[4], ablob[5], ablob[6], ablob[7]]);
        let g_off = 8 + (align8_u64(u64::from(flen)) as usize);
        if nf == 0 || nf >= m || g_off > ablob.len() {
            return Ok(None);
        }

        while s > 0 && ks[s as usize] == ks[s as usize - 1] {
            s -= 1;
        }
        let mut before = if s > 0 { 1u32 } else { 0u32 };
        for i in 1..(s as usize) {
            if ks[i] != ks[i - 1] {
                before += 1;
            }
        }
        let mut f = 0u32;
        for i in (s as usize)..(a1 as usize) {
            if i == 0 || ks[i] != ks[i - 1] {
                f += 1;
            }
        }
        if before + f > nf || (s - before) + (a1 - s - f) > m - nf {
            return Ok(None);
        }
        let fc = CcChunk::open_rows(&ablob[8..8 + flen as usize], false, nf, &CAbiHost)?;
        let gc = CcChunk::open_rows(&ablob[g_off..], false, m - nf, &CAbiHost)?;
        let mut fv = vec![0i64; f as usize];
        let ng = (a1 - s - f) as usize;
        let mut gv = vec![0i64; ng];
        if !decode_cc_run(&fc, before, f, &mut fv) {
            return Ok(None);
        }
        if ng > 0 && !decode_cc_run(&gc, s - before, ng as u32, &mut gv) {
            return Ok(None);
        }
        let (mut fi, mut gi, mut prev) = (0usize, 0usize, 0u64);
        for i in (s as usize)..(a1 as usize) {
            if i == 0 || ks[i] != ks[i - 1] {
                prev = fv[fi] as u64;
                fi += 1;
            } else {
                prev = prev.wrapping_add(gv[gi] as u64).wrapping_add(1);
                gi += 1;
            }
            addr[i] = ((prev >> ob) << 16) | (prev & mask);
        }
        return Ok(Some(s));
    }
    let ac = CcChunk::open_rows(ablob, false, m, &CAbiHost)?;
    let cnt = (a1 - s) as usize;
    let mut vals = vec![0i64; cnt];
    if !decode_cc_run(&ac, s, cnt as u32, &mut vals) {
        return Ok(None);
    }
    for (idx, &v) in vals.iter().enumerate() {
        let u = v as u64;
        addr[s as usize + idx] = ((u >> ob) << 16) | (u & mask);
    }
    Ok(Some(s))
}
#[derive(Debug)]
pub struct SiftCgordDecodeArgs<'a> {
    pub kb: &'a [u8],
    pub ab: &'a [u8],
    pub pad: u32,
    pub first: i64,
    pub key: &'a mut [i64],
    pub addr: &'a mut [u64],
}
pub unsafe fn sift_cgord_decode(
    SiftCgordDecodeArgs { kb, ab, pad, first, key, addr }: SiftCgordDecodeArgs<'_>,
) -> Result<bool, SiftError> {
    let m = key.len() as u32;
    if addr.len() != key.len() {
        return Ok(false);
    }
    unsafe {
        if (pad & SIFT_CGORD_SEEK) != 0 {
            let mut s: SiftCGOrdSeekC = FromZeros::new_zeroed();
            if !sift_cgord_seek_open(&mut s, kb, ab, pad, m, first) {
                return Ok(false);
            }
            let sr = s;
            for b in 0..m.div_ceil(SIFT_CGORD_SUB as u32) {
                if !sift_cgord_seek_decode(&sr, b, key, addr) {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        Ok(sift_cgord_decode_keys(kb, m, key)? && sift_cgord_decode_addrs(ab, pad, m, key, 0, addr)?.is_some())
    }
}
pub fn sift_cgord_decode_compact(
    kb: &[u8],
    ab: &[u8],
    pad: u32,
    first: i64,
    kmin: Option<&mut [i64]>,
    addr: &mut [u64],
) -> Result<Option<u32>, SiftError> {
    let sh = match kmin {
        Some(k) if k.len() == addr.len() => {
            let Some(s) = sift_gq_decode(kb, first, k) else {
                return Ok(None);
            };
            s
        }
        Some(_) => return Ok(None),
        None => 0,
    };
    let Ok(m) = addr.len().try_into() else {
        return Ok(None);
    };
    let chunk = CcChunk::open_rows(ab, false, m, &CAbiHost)?;
    let mut tmp = vec![0i64; addr.len()];
    chunk.decode_head(m, &mut tmp)?;
    let ob = (pad >> 8) & 0xf;
    let mask = (1u64 << ob) - 1;
    for (a, v) in addr.iter_mut().zip(tmp) {
        let u = v as u64;
        *a = ((u >> ob) << 16) | (u & mask);
    }
    Ok(Some(sh))
}
pub fn sift_cgord_group_bounds(
    km: &mut [i64],
    key: &mut [i64],
    exact: &mut [u64],
    first: i64,
    anch: &[u8],
    n: u32,
) -> bool {
    let pk_off = align8_u64(u64::from(n) * 2) as usize;
    let n = n as usize;
    let m = km.len();
    if m == 0 || n >= m || key.len() < m || exact.len() < m.div_ceil(64) || anch.len() < pk_off + 8 * n {
        return false;
    }
    let (mut i, mut base, mut qa) = (1, first, km[0]);
    for next in 0..=n {
        let p = if next == n { m } else { usize::from(u16::from_le_bytes([anch[next * 2], anch[next * 2 + 1]])) };
        if p < i || (next < n && p >= m) {
            return false;
        }
        let shift = base.wrapping_sub(qa);
        for slot in &mut km[i..p] {
            *slot = slot.wrapping_add(shift);
        }
        if next == n {
            break;
        }
        let at = pk_off + next * 8;
        base = sift_abi::bytes::i64_at(anch, at);
        qa = km[p];
        key[p] = base;
        exact[p / 64] |= 1u64 << (p % 64);
        km[p] = base;
        i = p + 1;
    }
    true
}
