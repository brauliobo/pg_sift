//! Format 1 global-quantized key stream encoder and miniblock header parser.

use sift_codec::kernels::bits_of;

pub const SIFT_GQ_MB: usize = 32;
pub const GQ_MAXW: usize = 32;

pub fn encode_gq_sh_to_vec(out: &mut Vec<u8>, keys: &[i64], sh: u32) -> u32 {
    if keys.is_empty() {
        return 0;
    }
    let m_us = keys.len();
    let first = keys[0] as u64;
    let mut qprev = 0u64;
    let nmb = m_us.div_ceil(SIFT_GQ_MB);
    let start = out.len();
    out.push(sh as u8);
    for j in 0..nmb {
        let mut d = [0u32; SIFT_GQ_MB];
        let mut cnt = [0u32; GQ_MAXW + 2];
        let mut mx = 0u32;
        for (i, di) in d.iter_mut().enumerate() {
            let at = j * SIFT_GQ_MB + i;
            let qi = if at < m_us {
                (keys[at] as u64).wrapping_sub(first) >> sh
            } else {
                qprev
            };
            let diff = (qi.wrapping_sub(qprev)) as u32;
            *di = diff;
            qprev = qi;
            let bl = bits_of(u64::from(diff));
            cnt[bl as usize] += 1;
            if bl > mx {
                mx = bl;
            }
        }
        let mut w = 0u32;
        let mut best = u32::MAX;
        let mut over = SIFT_GQ_MB as u32;
        for c in 0..=mx {
            over -= cnt[c as usize];
            let cost = 8 * (4 * c)
                + if over > 0 {
                    8 * (2 + over) + over * (mx - c)
                } else {
                    0
                };
            if cost < best {
                best = cost;
                w = c;
            }
        }
        let mut pos = [0u8; SIFT_GQ_MB];
        let mut n = 0usize;
        for (i, &di) in d.iter().enumerate() {
            if bits_of(u64::from(di)) > w {
                pos[n] = i as u8;
                n += 1;
            }
        }
        let e = mx - w;
        out.push((w as u8) | if n > 0 { 0x80 } else { 0 });
        let (w_us, base) = (w as usize, out.len());
        out.resize(base + 4 * w_us, 0);
        for (i, &di) in d.iter().enumerate() {
            for b in 0..w_us {
                if ((di >> b) & 1) != 0 {
                    let bit_pos = i * w_us + b;
                    out[base + (bit_pos >> 3)] |= 1u8 << (bit_pos & 7);
                }
            }
        }
        if n > 0 {
            out.push(n as u8);
            out.push(e as u8);
            out.extend_from_slice(&pos[..n]);
            let (e_us, pbase) = (e as usize, out.len());
            out.resize(pbase + (n * e_us).div_ceil(8), 0);
            for (k, &pk) in pos.iter().take(n).enumerate() {
                let high = d[usize::from(pk)] >> w;
                for b in 0..e_us {
                    if ((high >> b) & 1) != 0 {
                        let bit_pos = k * e_us + b;
                        out[pbase + (bit_pos >> 3)] |= 1u8 << (bit_pos & 7);
                    }
                }
            }
        }
    }
    (out.len() - start) as u32
}

#[inline]
pub fn gq_mb(b: &[u8], p: usize) -> Option<(u32, usize)> {
    if p >= b.len() {
        return None;
    }
    let hdr = b[p];
    let w = u32::from(hdr & 0x7f);
    if (w as usize) > GQ_MAXW {
        return None;
    }
    let mut used = 1 + 4 * (w as usize);
    if (hdr & 0x80) != 0 {
        if used + 2 > b.len() - p {
            return None;
        }
        let (n, e) = (usize::from(b[p + used]), usize::from(b[p + used + 1]));
        if n == 0 || n > SIFT_GQ_MB || e > GQ_MAXW {
            return None;
        }
        used += 2 + n + (n * e).div_ceil(8);
    }
    if used <= b.len() - p {
        Some((w, used))
    } else {
        None
    }
}
