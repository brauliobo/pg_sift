//! C-ABI FFI exports for Format 1 global-order seekable/positional chunks and
//! packed group tables (`src/col/f1/gorder/gorder.h`), replacing `src/col/f1/gorder/seek.c`.

use sift_abi::varint::zigzag;
use sift_codec::kernels::bits_of;

pub const SIFT_CGORD_SEEK: u32 = 8;
pub const SIFT_CGORD_POS: u32 = 16;
pub const SIFT_CGORD_SUB: usize = 32;
pub const SIFT_CGORD_SUBS: usize = 512 / SIFT_CGORD_SUB;
pub const SIFT_CGORD_GRP_PACKED: u32 = 1u32 << 16;
pub const SIFT_CGORD_GRP_PACK_MIN: u32 = 1024;
pub(crate) const SIFT_CPOINT_TID_MAXOFF: u64 = 512;

/// C-ABI mirror of `SiftCGOrdDir` in `src/col/f1/gorder/gorder.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdDirC {
    pub first: i64,
    pub off: u32,
    pub klen: u32,
    pub alen: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftCGOrdGrp` in `src/col/f1/gorder/gorder.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdGrpC {
    pub group: i64,
    pub vstart: u32,
    pub vcount: u32,
    pub nstart: u32,
    pub ncount: u32,
}

#[inline]
fn bits_put(buf: &mut [u8], bit: u64, v: u64, w: u32) {
    if w == 0 {
        return;
    }
    if w > 56 {
        bits_put(buf, bit, v & 0xFFFF_FFFF, 32);
        bits_put(buf, bit + 32, v >> 32, w - 32);
        return;
    }
    let o = (bit >> 3) as usize;
    let mut cur = u64::from_le_bytes([
        buf[o],
        buf[o + 1],
        buf[o + 2],
        buf[o + 3],
        buf[o + 4],
        buf[o + 5],
        buf[o + 6],
        buf[o + 7],
    ]);
    cur |= v << (bit & 7);
    buf[o..o + 8].copy_from_slice(&cur.to_le_bytes());
}

#[inline]
fn gcd64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

#[inline]
fn delta_code(hi: i64, lo: i64, zz: bool, scale: u64) -> u64 {
    let d = (hi as u64).wrapping_sub(lo as u64);
    if zz { zigzag(d as i64) } else { d / scale }
}

/// Encodes the compact address codes `block << ob | offset` for a chunk.
pub(crate) fn addr_codes_slice(av: &[i64], dv: &mut [i64]) -> u32 {
    let mut maxoff = 0u64;
    for &a in av {
        maxoff = maxoff.max((a as u64) & (SIFT_CPOINT_TID_MAXOFF - 1));
    }
    let ob = (64 - (maxoff | 1).leading_zeros()).max(1);
    for (dst, &a) in dv.iter_mut().zip(av.iter()) {
        let u = a as u64;
        *dst = (((u >> 9) << ob) | (u & (SIFT_CPOINT_TID_MAXOFF - 1))) as i64;
    }
    ob
}

pub(crate) fn encode_seek_keys(out: &mut Vec<u8>, kv: &[i64]) {
    let m = kv.len();
    let nb = m.div_ceil(SIFT_CGORD_SUB);
    let mut neg = false;
    for i in 1..m {
        neg |= kv[i] < kv[i - 1];
    }
    let mut g = 0u64;
    if !neg {
        for i in 1..m {
            if g == 1 {
                break;
            }
            g = gcd64(g, (kv[i] as u64).wrapping_sub(kv[i - 1] as u64));
        }
    }
    let scale = if g > 1 { g } else { 1 };
    let mut fzz = false;
    for b in 1..nb {
        fzz |= kv[b * SIFT_CGORD_SUB] < kv[(b - 1) * SIFT_CGORD_SUB];
    }
    let mut fw = 0u32;
    for b in 1..nb {
        fw = fw.max(bits_of(delta_code(
            kv[b * SIFT_CGORD_SUB],
            kv[(b - 1) * SIFT_CGORD_SUB],
            fzz,
            scale,
        )));
    }
    let mut kw = [0u8; SIFT_CGORD_SUBS];
    for (b, kwb) in kw.iter_mut().enumerate().take(nb) {
        let from = b * SIFT_CGORD_SUB;
        let to = m.min(from + SIFT_CGORD_SUB);
        let mut zz = false;
        for i in (from + 1)..to {
            zz |= kv[i] < kv[i - 1];
        }
        let mut w = 0u32;
        for i in (from + 1)..to {
            w = w.max(bits_of(delta_code(kv[i], kv[i - 1], zz, scale)));
        }
        *kwb = (w as u8) | if zz { 0x80 } else { 0 };
    }

    out.push(fw as u8);
    out.push((if scale > 1 { 1 } else { 0 }) | (if fzz { 2 } else { 0 }));
    if scale > 1 {
        out.extend_from_slice(&scale.to_le_bytes());
    }
    out.extend_from_slice(&kw[..nb]);
    let fence_bytes = ((nb.saturating_sub(1) as u64) * u64::from(fw)).div_ceil(8) as usize;
    let mut fbuf = vec![0u8; fence_bytes + 8];
    for b in 1..nb {
        bits_put(
            &mut fbuf,
            ((b - 1) as u64) * u64::from(fw),
            delta_code(
                kv[b * SIFT_CGORD_SUB],
                kv[(b - 1) * SIFT_CGORD_SUB],
                fzz,
                scale,
            ),
            fw,
        );
    }
    out.extend_from_slice(&fbuf[..fence_bytes]);
    for (b, &kwb) in kw.iter().enumerate().take(nb) {
        let from = b * SIFT_CGORD_SUB;
        let to = m.min(from + SIFT_CGORD_SUB);
        let w = u32::from(kwb & 0x7F);
        let zz = (kwb >> 7) != 0;
        let sb_bytes = (((to - from - 1) as u64) * u64::from(w)).div_ceil(8) as usize;
        let mut sbuf = vec![0u8; sb_bytes + 8];
        for i in (from + 1)..to {
            bits_put(
                &mut sbuf,
                ((i - from - 1) as u64) * u64::from(w),
                delta_code(kv[i], kv[i - 1], zz, scale),
                w,
            );
        }
        out.extend_from_slice(&sbuf[..sb_bytes]);
    }
}

pub(crate) fn encode_seek_addrs(out: &mut Vec<u8>, kv: &[i64], dv: &[i64]) -> bool {
    let m = kv.len();
    let nb = m.div_ceil(SIFT_CGORD_SUB);
    let mut amin = u64::MAX;
    let mut amax = 0u64;
    for &d in dv {
        let u = d as u64;
        amin = amin.min(u);
        amax = amax.max(u);
    }
    let wa = bits_of(amax.wrapping_sub(amin));
    if wa > 56 {
        return false;
    }
    let mut meta = [0u8; 2 * SIFT_CGORD_SUBS];
    for b in 0..nb {
        let from = b * SIFT_CGORD_SUB;
        let to = m.min(from + SIFT_CGORD_SUB);
        let mut gw = 0u32;
        let mut ng = 0usize;
        let mut gaps = true;
        for i in (from + 1)..to {
            if kv[i] == kv[i - 1] {
                gaps &= dv[i] > dv[i - 1];
                gw = gw.max(bits_of(
                    (dv[i] as u64)
                        .wrapping_sub(dv[i - 1] as u64)
                        .wrapping_sub(1),
                ));
                ng += 1;
            }
        }
        let mut bits = ((to - from) as u64) * u64::from(wa);
        let alt = ((to - from - ng) as u64) * u64::from(wa) + (ng as u64) * u64::from(gw);
        if gaps && ng > 0 && gw <= 56 && bits > alt {
            bits = alt;
        } else {
            gw = 0xFF;
        }
        meta[2 * b] = gw as u8;
        meta[2 * b + 1] = bits.div_ceil(8) as u8;
    }
    out.push(wa as u8);
    out.extend_from_slice(&amin.to_le_bytes());
    out.extend_from_slice(&meta[..2 * nb]);
    for b in 0..nb {
        let from = b * SIFT_CGORD_SUB;
        let to = m.min(from + SIFT_CGORD_SUB);
        let gw = u32::from(meta[2 * b]);
        let nbytes = usize::from(meta[2 * b + 1]);
        let mut sbuf = vec![0u8; nbytes + 8];
        let mut bit = 0u64;
        for i in from..to {
            if gw != 0xFF && i > from && kv[i] == kv[i - 1] {
                let gap = (dv[i] as u64)
                    .wrapping_sub(dv[i - 1] as u64)
                    .wrapping_sub(1);
                bits_put(&mut sbuf, bit, gap, gw);
                bit += u64::from(gw);
            } else {
                bits_put(&mut sbuf, bit, (dv[i] as u64).wrapping_sub(amin), wa);
                bit += u64::from(wa);
            }
        }
        out.extend_from_slice(&sbuf[..nbytes]);
    }
    true
}

pub(crate) fn encode_pos_chunk_vec(out: &mut Vec<u8>, d: &mut SiftCGOrdDirC, pv: &[i64]) {
    let start = out.len();
    encode_seek_keys(out, pv);
    d.klen = (out.len() - start) as u32;
    while !out.len().is_multiple_of(8) {
        out.push(0);
    }
    out.extend_from_slice(&(pv[0] as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    d.alen = 8;
    d.pad = SIFT_CGORD_POS | (1u32 << 8);
}

pub(crate) fn encode_seek_chunk_vec(
    out: &mut Vec<u8>,
    d: &mut SiftCGOrdDirC,
    kv: &[i64],
    av: &[i64],
) -> bool {
    let mut dv = vec![0i64; av.len()];
    let ob = addr_codes_slice(av, &mut dv);
    let k0 = out.len();
    encode_seek_keys(out, kv);
    d.klen = (out.len() - k0) as u32;
    while !out.len().is_multiple_of(8) {
        out.push(0);
    }
    let a0 = out.len();
    let ok = encode_seek_addrs(out, kv, &dv);
    d.alen = (out.len() - a0) as u32;
    d.pad = SIFT_CGORD_SEEK | (ob << 8);
    while !out.len().is_multiple_of(8) {
        out.push(0);
    }
    ok
}

pub(crate) fn encode_grp_pack_vec(out: &mut Vec<u8>, gs: &[SiftCGOrdGrpC], nvals: u32) -> u32 {
    let ng = gs.len() as u32;
    if ng < SIFT_CGORD_GRP_PACK_MIN {
        return 0;
    }
    let range = (gs[gs.len() - 1].group as u64).wrapping_sub(gs[0].group as u64);
    if range > u64::from(u32::MAX) {
        return 0;
    }
    for g in gs {
        if g.ncount != 0 || g.vcount == 0 {
            return 0;
        }
    }
    let gbits = bits_of(range);
    let sbits = bits_of(u64::from(nvals));
    let total = (16 + ((u64::from(ng) * u64::from(gbits + sbits)).div_ceil(8)) + 7) & !7u64;
    let mut buf = vec![0u8; (total as usize) + 8];
    buf[0..8].copy_from_slice(&gs[0].group.to_le_bytes());
    let base_grp = gs[0].group as u64;
    for (i, g) in gs.iter().enumerate() {
        let bit = 64 + (i as u64) * u64::from(gbits + sbits);
        bits_put(
            &mut buf,
            bit,
            (g.group as u64).wrapping_sub(base_grp),
            gbits,
        );
        bits_put(&mut buf, bit + u64::from(gbits), u64::from(g.vstart), sbits);
    }
    out.extend_from_slice(&buf[..total as usize]);
    SIFT_CGORD_GRP_PACKED | (gbits << 17) | (sbits << 23)
}
