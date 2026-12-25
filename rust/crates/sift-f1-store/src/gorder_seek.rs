#![forbid(unsafe_code)]

//! `COGD` seekable sub-block codec (`SIFT_CGORD_SEEK` minor 44), group packing, and text trailers.

use sift_abi::varint::unzigzag;
use sift_abi::varint::zigzag;
use sift_codec::kernels::bits_of;
use sift_host::SiftError;

use crate::enc::{get_bits_le, put_bits_le};
use crate::gorder::*;
use crate::wire::{WireCursor, corrupt_data, sift_key_offset};

// ============================================================================
// Seekable sub-block chunk codec (`SIFT_CGORD_SEEK` minor 44)
// ============================================================================

/// Encodes a seekable chunk (32-entry sub-blocks with fences, scaled/zigzag deltas,
/// and gap-packed address codes). Returns `(key_blob, addr_blob, pad_flags)`.
pub fn encode_seekable_chunk(
    keys: &[i64],
    addrs: &[u64],
) -> Result<(Vec<u8>, Vec<u8>, u32), SiftError> {
    if keys.len() != addrs.len() || keys.is_empty() || keys.len() > SIFT_CGORD_ROWS_FINE as usize {
        return Err(SiftError::InvalidParam {
            msg: "seekable chunk requires 1..=512 entries".to_owned(),
        });
    }
    let m = keys.len();
    let nb = m.div_ceil(SIFT_CGORD_SUB);
    let max_off = addrs
        .iter()
        .copied()
        .map(sift_key_offset)
        .max()
        .unwrap_or(0);
    let ob = bits_of(u64::from(max_off)).clamp(1, 15);
    let dv: Vec<u64> = addrs.iter().map(|&a| addr_to_code(a, ob)).collect();

    // Key blob.
    let mut neg = false;
    for w in keys.windows(2) {
        if w[1] < w[0] {
            neg = true;
            break;
        }
    }
    let mut g = 0u64;
    if !neg {
        for w in keys.windows(2) {
            g = gcd_u64(g, (w[1] as u64).wrapping_sub(w[0] as u64));
            if g == 1 {
                break;
            }
        }
    }
    let scale = if g > 1 { g } else { 1 };

    let mut fzz = false;
    for b in 1..nb {
        if keys[b * SIFT_CGORD_SUB] < keys[(b - 1) * SIFT_CGORD_SUB] {
            fzz = true;
            break;
        }
    }
    let delta_code = |hi: i64, lo: i64, zz: bool, sc: u64| -> u64 {
        let d = (hi as u64).wrapping_sub(lo as u64);
        if zz { zigzag(d as i64) } else { d / sc }
    };
    let mut fw = 0u32;
    for b in 1..nb {
        fw = fw.max(bits_of(delta_code(
            keys[b * SIFT_CGORD_SUB],
            keys[(b - 1) * SIFT_CGORD_SUB],
            fzz,
            scale,
        )));
    }
    let mut kw = vec![0u8; nb];
    for (b, kw_slot) in kw.iter_mut().enumerate().take(nb) {
        let from = b * SIFT_CGORD_SUB;
        let to = (from + SIFT_CGORD_SUB).min(m);
        let mut zz = false;
        for i in from + 1..to {
            if keys[i] < keys[i - 1] {
                zz = true;
                break;
            }
        }
        let mut w = 0u32;
        for i in from + 1..to {
            w = w.max(bits_of(delta_code(keys[i], keys[i - 1], zz, scale)));
        }
        *kw_slot = (w as u8) | if zz { 0x80 } else { 0 };
    }
    let mut kb = Vec::new();
    kb.push(fw as u8);
    kb.push(if scale > 1 { 1 } else { 0 } | if fzz { 2 } else { 0 });
    if scale > 1 {
        kb.extend_from_slice(&scale.to_le_bytes());
    }
    kb.extend_from_slice(&kw);
    let fbytes = ((nb - 1) * fw as usize).div_ceil(8);
    let f0 = kb.len();
    kb.resize(f0 + fbytes, 0);
    for b in 1..nb {
        let v = delta_code(
            keys[b * SIFT_CGORD_SUB],
            keys[(b - 1) * SIFT_CGORD_SUB],
            fzz,
            scale,
        );
        put_bits_le(&mut kb[f0..], (b - 1) * fw as usize, v, fw as usize);
    }
    for (b, &kw_b) in kw.iter().enumerate().take(nb) {
        let from = b * SIFT_CGORD_SUB;
        let to = (from + SIFT_CGORD_SUB).min(m);
        let w = (kw_b & 0x7F) as usize;
        let zz = (kw_b & 0x80) != 0;
        let sbytes = ((to - from - 1) * w).div_ceil(8);
        let s0 = kb.len();
        kb.resize(s0 + sbytes, 0);
        for i in from + 1..to {
            let v = delta_code(keys[i], keys[i - 1], zz, scale);
            put_bits_le(&mut kb[s0..], (i - from - 1) * w, v, w);
        }
    }

    // Address blob.
    let amin = dv.iter().copied().min().unwrap_or(0);
    let amax = dv.iter().copied().max().unwrap_or(0);
    let wa = bits_of(amax - amin);
    if wa > 56 {
        return Err(SiftError::InvalidParam {
            msg: "seekable chunk address span exceeds 56 bits".to_owned(),
        });
    }
    let mut meta = vec![0u8; 2 * nb];
    for b in 0..nb {
        let from = b * SIFT_CGORD_SUB;
        let to = (from + SIFT_CGORD_SUB).min(m);
        let mut gw = 0u32;
        let mut ng = 0usize;
        let mut gaps_ok = true;
        for i in from + 1..to {
            if keys[i] == keys[i - 1] {
                if dv[i] <= dv[i - 1] {
                    gaps_ok = false;
                } else {
                    gw = gw.max(bits_of(dv[i] - dv[i - 1] - 1));
                    ng += 1;
                }
            }
        }
        let plain_bits = (to - from) * wa as usize;
        let gap_bits = (to - from - ng) * wa as usize + ng * gw as usize;
        let (final_gw, bits) = if gaps_ok && ng > 0 && gw <= 56 && gap_bits < plain_bits {
            (gw as u8, gap_bits)
        } else {
            (0xFF, plain_bits)
        };
        meta[2 * b] = final_gw;
        meta[2 * b + 1] = bits.div_ceil(8) as u8;
    }
    let mut ab = Vec::new();
    ab.push(wa as u8);
    ab.extend_from_slice(&amin.to_le_bytes());
    ab.extend_from_slice(&meta);
    for b in 0..nb {
        let from = b * SIFT_CGORD_SUB;
        let to = (from + SIFT_CGORD_SUB).min(m);
        let gw = meta[2 * b];
        let a0 = ab.len();
        ab.resize(a0 + usize::from(meta[2 * b + 1]), 0);
        let mut bit = 0usize;
        for i in from..to {
            if gw != 0xFF && i > from && keys[i] == keys[i - 1] {
                put_bits_le(&mut ab[a0..], bit, dv[i] - dv[i - 1] - 1, usize::from(gw));
                bit += usize::from(gw);
            } else {
                put_bits_le(&mut ab[a0..], bit, dv[i] - amin, wa as usize);
                bit += wa as usize;
            }
        }
    }
    let pad = SIFT_CGORD_SEEK | (ob << 8);
    Ok((kb, ab, pad))
}

/// Decodes a seekable chunk (`SIFT_CGORD_SEEK`) into `(keys, addrs)`.
pub fn decode_seekable_chunk(
    kb: &[u8],
    ab: &[u8],
    pad: u32,
    m: usize,
    first: i64,
) -> Result<(Vec<i64>, Vec<u64>), SiftError> {
    if m == 0 || m > SIFT_CGORD_ROWS_FINE as usize {
        return Err(corrupt_data("seekable chunk entry count out of range"));
    }
    let nb = m.div_ceil(SIFT_CGORD_SUB);
    let mut kc = WireCursor::new(kb);
    let fw = usize::from(kc.read_u8()?);
    let kflags = kc.read_u8()?;
    if fw > 64 || (kflags & !3) != 0 {
        return Err(corrupt_data("seekable chunk key header invalid"));
    }
    let scale = if (kflags & 1) != 0 { kc.read_u64()? } else { 1 };
    if scale == 0 {
        return Err(corrupt_data("seekable chunk scale cannot be 0"));
    }
    let fzz = (kflags & 2) != 0;
    let kw = kc.read_bytes(nb)?;
    let fbytes = ((nb - 1) * fw).div_ceil(8);
    let fbuf = kc.read_bytes(fbytes)?;
    let mut fences = vec![0i64; nb];
    fences[0] = first;
    for b in 1..nb {
        let raw = get_bits_le(fbuf, (b - 1) * fw, fw);
        let delta = if fzz {
            unzigzag(raw)
        } else {
            (raw.wrapping_mul(scale)) as i64
        };
        fences[b] = fences[b - 1].wrapping_add(delta);
    }

    let mut keys = vec![0i64; m];
    for b in 0..nb {
        let from = b * SIFT_CGORD_SUB;
        let to = (from + SIFT_CGORD_SUB).min(m);
        let w = usize::from(kw[b] & 0x7F);
        let zz = (kw[b] & 0x80) != 0;
        if w > 64 {
            return Err(corrupt_data("seekable sub-block width > 64"));
        }
        let sbytes = ((to - from - 1) * w).div_ceil(8);
        let sbuf = kc.read_bytes(sbytes)?;
        keys[from] = fences[b];
        for i in from + 1..to {
            let raw = get_bits_le(sbuf, (i - from - 1) * w, w);
            let delta = if zz {
                unzigzag(raw)
            } else {
                (raw.wrapping_mul(scale)) as i64
            };
            keys[i] = keys[i - 1].wrapping_add(delta);
        }
    }

    let mut ac = WireCursor::new(ab);
    let wa = usize::from(ac.read_u8()?);
    if wa > 56 {
        return Err(corrupt_data("seekable chunk address width > 56"));
    }
    let amin = ac.read_u64()?;
    let meta = ac.read_bytes(2 * nb)?;
    let ob = cgord_offset_bits(pad);
    let mut addrs = vec![0u64; m];
    for b in 0..nb {
        let from = b * SIFT_CGORD_SUB;
        let to = (from + SIFT_CGORD_SUB).min(m);
        let gw = meta[2 * b];
        let bbytes = usize::from(meta[2 * b + 1]);
        let sbuf = ac.read_bytes(bbytes)?;
        let mut bit = 0usize;
        let mut prev_code = 0u64;
        for i in from..to {
            let code = if gw != 0xFF && i > from && keys[i] == keys[i - 1] {
                if usize::from(gw) > 56 || bit + usize::from(gw) > bbytes * 8 {
                    return Err(corrupt_data("seekable address gap overflow"));
                }
                let gap = get_bits_le(sbuf, bit, usize::from(gw));
                bit += usize::from(gw);
                prev_code.wrapping_add(gap + 1)
            } else {
                if bit + wa > bbytes * 8 {
                    return Err(corrupt_data("seekable address code overflow"));
                }
                let v = get_bits_le(sbuf, bit, wa);
                bit += wa;
                amin.wrapping_add(v)
            };
            prev_code = code;
            addrs[i] = code_to_addr(code, ob);
        }
    }
    Ok((keys, addrs))
}
