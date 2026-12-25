//! Standalone superblock presence chunks and group bitmap kernels (`src/bm25/bitmap/`).

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;

use crate::SIFT_PAGEMASK_WORDS;
use crate::bitmap::{
    ContainerType, SIFT_GROUP_SHIFT, SIFT_MAX_W, SiftGrp, SiftTid, ldn, om_scan, pages_count,
    popcount, stn, w_for,
};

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

pub fn grp_count(g: &SiftGrp) -> u64 {
    if g.n > 0 {
        u64::from(g.n)
    } else {
        grp_count_mask(g, None)
    }
}

pub fn grp_count_mask(g: &SiftGrp, mask: Option<&[u64; 4]>) -> u64 {
    let mut c = 0u64;
    let mut r = 0usize;
    for j in 0..4 {
        let p = g.pages[j];
        let mut mm = match mask {
            Some(m) => p & m[j],
            None => p,
        };
        if mm == p {
            let cnt = p.count_ones() as usize;
            c += popcount(&g.off[r * g.w..(r + cnt) * g.w]);
        } else {
            while mm != 0 {
                let bit = mm & mm.wrapping_neg();
                let idx = r + (p & (bit - 1)).count_ones() as usize;
                c += popcount(&g.off[idx * g.w..(idx + 1) * g.w]);
                mm &= mm - 1;
            }
        }
        r += p.count_ones() as usize;
    }
    c
}

pub fn grp_tids(g: &SiftGrp, mask: Option<&[u64; 4]>, out: &mut Vec<SiftTid>) {
    let gbase = (u64::from(g.gid)) << (SIFT_GROUP_SHIFT + 16);
    let mut r = 0usize;
    let emit_row = |row: &[u8], blk: u64, out: &mut Vec<SiftTid>| {
        if g.w <= 8 {
            let mut v = ldn(row, g.w);
            while v != 0 {
                out.push(blk | u64::from(v.trailing_zeros() + 1));
                v &= v - 1;
            }
        } else {
            for (qi, ch) in row.chunks_exact(8).enumerate() {
                let mut v =
                    u64::from_le_bytes([ch[0], ch[1], ch[2], ch[3], ch[4], ch[5], ch[6], ch[7]]);
                while v != 0 {
                    out.push(blk | (u64::from((qi as u32) * 64 + v.trailing_zeros() + 1)));
                    v &= v - 1;
                }
            }
        }
    };
    for j in 0..4 {
        let p = g.pages[j];
        let mut mm = match mask {
            Some(m) => p & m[j],
            None => p,
        };
        if mm == p {
            while mm != 0 {
                let pg = (j as u64) * 64 + u64::from(mm.trailing_zeros());
                emit_row(&g.off[r * g.w..(r + 1) * g.w], gbase | (pg << 16), out);
                r += 1;
                mm &= mm - 1;
            }
        } else {
            while mm != 0 {
                let bit = mm & mm.wrapping_neg();
                let idx = r + (p & (bit - 1)).count_ones() as usize;
                let pg = (j as u64) * 64 + u64::from(mm.trailing_zeros());
                emit_row(&g.off[idx * g.w..(idx + 1) * g.w], gbase | (pg << 16), out);
                mm &= mm - 1;
            }
            r += p.count_ones() as usize;
        }
    }
}

pub fn grp_and2(a: &SiftGrp, b: &SiftGrp, mask: Option<&[u64; 4]>) -> SiftGrp {
    let w = a.w.min(b.w);
    let mut pages = [0u64; 4];
    let mut off = Vec::new();
    let mut ra = 0usize;
    let mut rb = 0usize;
    for j in 0..4 {
        let pa = a.pages[j];
        let pb = b.pages[j];
        let mut mm = pa & pb & mask.map_or(u64::MAX, |m| m[j]);
        while mm != 0 {
            let bit = mm & mm.wrapping_neg();
            let ia = ra + (pa & (bit - 1)).count_ones() as usize;
            let ib = rb + (pb & (bit - 1)).count_ones() as usize;
            let xa = &a.off[ia * a.w..(ia + 1) * a.w];
            let xb = &b.off[ib * b.w..(ib + 1) * b.w];
            if w <= 8 {
                let x = ldn(xa, w) & ldn(xb, w);
                if x != 0 {
                    let start = off.len();
                    off.resize(start + w, 0);
                    stn(&mut off[start..start + w], w, x);
                    pages[j] |= bit;
                }
            } else {
                let start = off.len();
                off.resize(start + w, 0);
                let mut acc = 0u64;
                for q in (0..w).step_by(8) {
                    let x = sift_abi::bytes::u64_at(xa, q) & sift_abi::bytes::u64_at(xb, q);
                    sift_abi::bytes::put_u64_at(&mut off, start + q, x);
                    acc |= x;
                }
                if acc != 0 {
                    pages[j] |= bit;
                } else {
                    off.truncate(start);
                }
            }
            mm &= mm - 1;
        }
        ra += pa.count_ones() as usize;
        rb += pb.count_ones() as usize;
    }
    SiftGrp {
        gid: a.gid,
        w,
        base: 0,
        n: 0,
        pages,
        off,
    }
}

pub fn grp_or2(a: &SiftGrp, b: &SiftGrp) -> SiftGrp {
    let w = a.w.max(b.w);
    let mut pages = [0u64; 4];
    let mut off = Vec::new();
    let mut ia = 0usize;
    let mut ib = 0usize;
    for (j, page_slot) in pages.iter_mut().enumerate() {
        let pa = a.pages[j];
        let pb = b.pages[j];
        *page_slot = pa | pb;
        let mut mm = pa | pb;
        while mm != 0 {
            let bit = mm & mm.wrapping_neg();
            let xa = if (pa & bit) != 0 {
                let s = &a.off[ia * a.w..(ia + 1) * a.w];
                ia += 1;
                Some(s)
            } else {
                None
            };
            let xb = if (pb & bit) != 0 {
                let s = &b.off[ib * b.w..(ib + 1) * b.w];
                ib += 1;
                Some(s)
            } else {
                None
            };
            let start = off.len();
            off.resize(start + w, 0);
            if w <= 8 {
                let va = xa.map_or(0, |s| ldn(s, a.w));
                let vb = xb.map_or(0, |s| ldn(s, b.w));
                stn(&mut off[start..start + w], w, va | vb);
            } else {
                for q in (0..w).step_by(8) {
                    let va = xa.map_or(0, |s| ldq(s, a.w, q));
                    let vb = xb.map_or(0, |s| ldq(s, b.w, q));
                    off[start + q..start + q + 8].copy_from_slice(&(va | vb).to_le_bytes());
                }
            }
            mm &= mm - 1;
        }
    }
    SiftGrp {
        gid: a.gid,
        w,
        base: 0,
        n: 0,
        pages,
        off,
    }
}

pub fn grp_andnot(a: &SiftGrp, b: &SiftGrp) -> SiftGrp {
    let w = a.w;
    let wm = w.min(b.w);
    let mut pages = [0u64; 4];
    let mut off = Vec::new();
    let mut ia = 0usize;
    let mut rb = 0usize;
    for (j, page_slot) in pages.iter_mut().enumerate() {
        let pa = a.pages[j];
        let pb = b.pages[j];
        let mut mm = pa;
        while mm != 0 {
            let bit = mm & mm.wrapping_neg();
            let xa = &a.off[ia * a.w..(ia + 1) * a.w];
            ia += 1;
            let xb = if (pb & bit) != 0 {
                let ib = rb + (pb & (bit - 1)).count_ones() as usize;
                Some(&b.off[ib * b.w..(ib + 1) * b.w])
            } else {
                None
            };
            if w <= 8 {
                let x = ldn(xa, w) & !xb.map_or(0, |s| ldn(s, wm));
                if x != 0 {
                    let start = off.len();
                    off.resize(start + w, 0);
                    stn(&mut off[start..start + w], w, x);
                    *page_slot |= bit;
                }
            } else {
                let start = off.len();
                off.resize(start + w, 0);
                let mut acc = 0u64;
                for q in (0..w).step_by(8) {
                    let va = ldq(xa, w, q);
                    let vb = xb.map_or(0, |s| ldq(s, wm, q));
                    let x = va & !vb;
                    off[start + q..start + q + 8].copy_from_slice(&x.to_le_bytes());
                    acc |= x;
                }
                if acc != 0 {
                    *page_slot |= bit;
                } else {
                    off.truncate(start);
                }
            }
            mm &= mm - 1;
        }
        rb += pb.count_ones() as usize;
    }
    SiftGrp {
        gid: a.gid,
        w,
        base: 0,
        n: 0,
        pages,
        off,
    }
}

#[inline]
fn ldq(p: &[u8], w: usize, q: usize) -> u64 {
    if q >= w {
        0
    } else if w < 8 {
        ldn(p, w)
    } else {
        u64::from_le_bytes([
            p[q],
            p[q + 1],
            p[q + 2],
            p[q + 3],
            p[q + 4],
            p[q + 5],
            p[q + 6],
            p[q + 7],
        ])
    }
}

pub fn offmask_and(out: &mut [u64], a: &[u64], b: &[u64]) {
    for ((o, &x), &y) in out.iter_mut().zip(a.iter()).zip(b.iter()) {
        *o = x & y;
    }
}

pub fn offmask_or(out: &mut [u64], a: &[u64], b: &[u64]) {
    for ((o, &x), &y) in out.iter_mut().zip(a.iter()).zip(b.iter()) {
        *o = x | y;
    }
}

pub fn offmask_andnot(out: &mut [u64], a: &[u64], b: &[u64]) {
    for ((o, &x), &y) in out.iter_mut().zip(a.iter()).zip(b.iter()) {
        *o = x & !y;
    }
}

pub fn offmask_popcount(a: &[u64]) -> u64 {
    a.iter().map(|&w| u64::from(w.count_ones())).sum()
}
