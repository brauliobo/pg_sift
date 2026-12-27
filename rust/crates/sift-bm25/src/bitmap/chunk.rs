//! Standalone superblock presence chunks and group bitmap kernels (`src/bm25/bitmap/`).

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;

use crate::SIFT_PAGEMASK_WORDS;
use crate::bitmap::{ContainerType, SIFT_MAX_W, om_scan, pages_count, popcount, w_for};

// ---- Standalone chunk API (DOCMAP presence) ----

/// Encodes one superblock's page mask and canonical 8-word offset masks into a standalone chunk
/// (`sift_chunk_encode`).
pub fn chunk_encode(pm: &[u64; 4], om: &[u64], ctype: ContainerType) -> Vec<u8> {
    let np = pages_count(pm) as usize;
    let (count, maxbit) = om_scan(&om[..np * SIFT_OFFMASK_WORDS]);
    let w = w_for(maxbit);
    let es = if w <= 32 { 2usize } else { 4usize };
    let nw = w.div_ceil(8);
    let array = ctype == ContainerType::Array
        || (ctype == ContainerType::Auto && (count as usize) * es < 32 + np * w);
    let size = 4 + if array {
        (count as usize) * es
    } else {
        32 + np * w
    };
    let mut out = Vec::with_capacity(size);
    let hdr = (count << 8) | (w as u32) | if array { 0x80 } else { 0 };
    out.extend_from_slice(&hdr.to_le_bytes());
    if !array {
        for &pw in pm {
            out.extend_from_slice(&pw.to_le_bytes());
        }
    }
    let mut k = 0usize;
    for (j, &pw) in pm.iter().enumerate() {
        let mut m = pw;
        while m != 0 {
            let pg = (j as u32) * 64 + m.trailing_zeros();
            if !array {
                let row_words = &om[k * SIFT_OFFMASK_WORDS..(k + 1) * SIFT_OFFMASK_WORDS];
                let mut row_bytes = [0u8; 64];
                for (wi, &rw) in row_words.iter().enumerate() {
                    row_bytes[wi * 8..(wi + 1) * 8].copy_from_slice(&rw.to_le_bytes());
                }
                out.extend_from_slice(&row_bytes[..w]);
            } else {
                for q in 0..nw {
                    let mut v = om[k * SIFT_OFFMASK_WORDS + q];
                    while v != 0 {
                        let o = (q as u32) * 64 + v.trailing_zeros();
                        if es == 2 {
                            out.push(o as u8);
                            out.push(pg as u8);
                        } else {
                            out.extend_from_slice(&((pg << 16) | o).to_le_bytes());
                        }
                        v &= v - 1;
                    }
                }
            }
            k += 1;
            m &= m - 1;
        }
    }
    out
}

/// Validates a standalone chunk (`sift_chunk_check`).
pub fn chunk_check(chunk: &[u8]) -> Result<(), SiftError> {
    let corrupt = |m: &str| Err(SiftError::corrupt_data(m));
    let Some(h) = sift_abi::bytes::try_u32_at(chunk, 0) else {
        return corrupt("shorter than its header");
    };
    let n = h >> 8;
    let w = (h & 0x7F) as usize;
    if !(1..=SIFT_MAX_W).contains(&w) {
        return corrupt("offset width out of range");
    }
    if (h & 0x80) == 0 {
        if chunk.len() < 36 {
            return corrupt("shorter than its page mask");
        }
        let np = popcount(&chunk[4..36]) as usize;
        if chunk.len() < 36 + np * w {
            return corrupt("shorter than the offsets of its pages");
        }
        return Ok(());
    }
    let es = if w <= 32 { 2usize } else { 4usize };
    if 4 + (n as usize) * es > chunk.len() {
        return corrupt("shorter than its entries");
    }
    let mut last_pg = 0u32;
    let mut last_o = 0u32;
    for k in 0..n as usize {
        let e = if es == 2 {
            u32::from(u16::from_le_bytes([chunk[4 + 2 * k], chunk[4 + 2 * k + 1]]))
        } else {
            u32::from_le_bytes([
                chunk[4 + 4 * k],
                chunk[4 + 4 * k + 1],
                chunk[4 + 4 * k + 2],
                chunk[4 + 4 * k + 3],
            ])
        };
        let (pg, o) = if es == 2 {
            (e >> 8, e & 0xFF)
        } else {
            (e >> 16, e & 0xFFFF)
        };
        if (pg as usize) >= 64 * SIFT_PAGEMASK_WORDS || (o as usize) >= 8 * w {
            return corrupt("an entry is outside the pages or the offset width");
        }
        if k > 0 && (pg < last_pg || (pg == last_pg && o <= last_o)) {
            return corrupt("entries are not ascending");
        }
        last_pg = pg;
        last_o = o;
    }
    Ok(())
}

#[inline]
pub fn chunk_count(chunk: &[u8]) -> u32 {
    u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) >> 8
}

#[inline]
pub fn chunk_width(chunk: &[u8]) -> usize {
    (u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) & 0x7F) as usize
}

pub fn chunk_pagemask(chunk: &[u8]) -> [u64; 4] {
    let h = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    let n = (h >> 8) as usize;
    let w = (h & 0x7F) as usize;
    let mut pm = [0u64; 4];
    if (h & 0x80) == 0 {
        for (i, pw) in pm.iter_mut().enumerate() {
            let o = 4 + i * 8;
            *pw = u64::from_le_bytes([
                chunk[o],
                chunk[o + 1],
                chunk[o + 2],
                chunk[o + 3],
                chunk[o + 4],
                chunk[o + 5],
                chunk[o + 6],
                chunk[o + 7],
            ]);
        }
        return pm;
    }
    for k in 0..n {
        let pg = if w <= 32 {
            usize::from(chunk[4 + 2 * k + 1])
        } else {
            (u32::from_le_bytes([
                chunk[4 + 4 * k],
                chunk[4 + 4 * k + 1],
                chunk[4 + 4 * k + 2],
                chunk[4 + 4 * k + 3],
            ]) >> 16) as usize
        };
        pm[pg >> 6] |= 1u64 << (pg & 63);
    }
    pm
}

/// Decodes selected pages' canonical 8-word offset masks (`sift_chunk_offsets`).
/// Returns the number of pages written into `om`.
pub fn chunk_offsets(chunk: &[u8], sel: &[u64; 4], om: &mut [u64]) -> usize {
    let h = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    let n = (h >> 8) as usize;
    let w = (h & 0x7F) as usize;
    let p = &chunk[4..];
    if (h & 0x80) == 0 {
        let off = &p[32..];
        let mut np = 0usize;
        let mut r = 0usize;
        for (j, &sel_word) in sel.iter().enumerate() {
            let mut m = u64::from_le_bytes([
                p[j * 8],
                p[j * 8 + 1],
                p[j * 8 + 2],
                p[j * 8 + 3],
                p[j * 8 + 4],
                p[j * 8 + 5],
                p[j * 8 + 6],
                p[j * 8 + 7],
            ]);
            while m != 0 {
                let bit = m & m.wrapping_neg();
                if (sel_word & bit) != 0 {
                    let dst = &mut om[np * SIFT_OFFMASK_WORDS..(np + 1) * SIFT_OFFMASK_WORDS];
                    dst.fill(0);
                    let row = &off[r * w..(r + 1) * w];
                    let mut tmp = [0u8; 64];
                    tmp[..w].copy_from_slice(row);
                    for (wi, d) in dst.iter_mut().enumerate() {
                        *d = u64::from_le_bytes([
                            tmp[wi * 8],
                            tmp[wi * 8 + 1],
                            tmp[wi * 8 + 2],
                            tmp[wi * 8 + 3],
                            tmp[wi * 8 + 4],
                            tmp[wi * 8 + 5],
                            tmp[wi * 8 + 6],
                            tmp[wi * 8 + 7],
                        ]);
                    }
                    np += 1;
                }
                r += 1;
                m &= m - 1;
            }
        }
        return np;
    }
    let mut np = 0usize;
    let mut last = u32::MAX;
    for k in 0..n {
        let e = if w <= 32 {
            u32::from(u16::from_le_bytes([p[2 * k], p[2 * k + 1]]))
        } else {
            u32::from_le_bytes([p[4 * k], p[4 * k + 1], p[4 * k + 2], p[4 * k + 3]])
        };
        let (pg, o) = if w <= 32 {
            (e >> 8, (e & 0xFF) as usize)
        } else {
            (e >> 16, (e & 0xFFFF) as usize)
        };
        if ((sel[(pg >> 6) as usize] >> (pg & 63)) & 1) == 0 {
            continue;
        }
        if pg != last {
            let dst = &mut om[np * SIFT_OFFMASK_WORDS..(np + 1) * SIFT_OFFMASK_WORDS];
            dst.fill(0);
            np += 1;
            last = pg;
        }
        om[(np - 1) * SIFT_OFFMASK_WORDS + (o / 64)] |= 1u64 << (o & 63);
    }
    np
}

// ---- Group kernels ----
