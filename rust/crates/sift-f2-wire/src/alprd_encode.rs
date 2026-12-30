//! Pure-Rust ALP-RD float8 bit-packing and strided sample extraction
//! (`#![forbid(unsafe_code)]`).

pub const F8_SAMPLE_WINS: usize = 8;
pub const ALPRD_HAS_EXC_FLAG: u8 = 1;

pub fn f8_take_sample_slice(vals: &[f64], samp: &mut [f64], win: usize) -> u32 {
    let nn = vals.len();
    let cap = F8_SAMPLE_WINS * win;
    if nn <= cap {
        samp[..nn].copy_from_slice(vals);
        return nn as u32;
    }
    for w in 0..F8_SAMPLE_WINS {
        let off = (((nn as u64 - win as u64) * (w as u64)) / (F8_SAMPLE_WINS as u64 - 1)) as usize;
        samp[w * win..(w + 1) * win].copy_from_slice(&vals[off..off + win]);
    }
    cap as u32
}

pub fn put_rd_bits_slice(dst: &mut [u8], at: u64, v: u64, w: i32) {
    let shift = (at & 7) as i32;
    let x = v << shift;
    let base = (at >> 3) as usize;
    let mut j = 0;
    while j * 8 < w + shift {
        dst[base + j as usize] |= (x >> (8 * j)) as u8;
        j += 1;
    }
}

#[inline]
const fn align8(n: usize) -> usize {
    (n + 7) & !7
}

pub fn encode_alp_rd_body(vals: &[f64], lb: i32, tz: i32, dict: &[u16], n_dict: usize) -> Vec<u8> {
    let nn = vals.len();
    let rb = 64 - lb - tz;
    let clen = align8((nn * 3).div_ceil(8));
    let rlen = align8((nn * (rb as usize)).div_ceil(8));
    let mut codes = vec![0u8; clen];
    let mut rights = vec![0u8; rlen];
    let mut exc_pos: Vec<u16> = Vec::with_capacity(nn / 16 + 1);
    let mut exc_left: Vec<u16> = Vec::with_capacity(nn / 16 + 1);
    let rmask = if rb >= 64 { u64::MAX } else { (1u64 << rb) - 1 };
    for (i, &v) in vals.iter().enumerate() {
        let u = v.to_bits();
        let left = (u >> (64 - lb)) as u16;
        let d = match dict[..n_dict].iter().position(|&entry| entry == left) {
            Some(pos) => pos,
            None => {
                exc_pos.push(i as u16);
                exc_left.push(left);
                0
            }
        };
        put_rd_bits_slice(&mut codes, (i as u64) * 3, d as u64, 3);
        put_rd_bits_slice(&mut rights, (i as u64) * (rb as u64), (u >> tz) & rmask, rb);
    }
    let n_exc = exc_pos.len() as u32;
    let mut out = Vec::with_capacity(8 + dict.len() * 2 + clen + rlen + exc_pos.len() * 4 + 8);
    let mut hdr = [0u8; 8];
    hdr[0] = lb as u8;
    hdr[1] = n_dict as u8;
    hdr[2] = tz as u8;
    hdr[3] = if n_exc > 0 { ALPRD_HAS_EXC_FLAG } else { 0 };
    hdr[4..8].copy_from_slice(&n_exc.to_ne_bytes());
    out.extend_from_slice(&hdr);
    for &entry in dict {
        out.extend_from_slice(&entry.to_ne_bytes());
    }
    out.extend_from_slice(&codes);
    out.extend_from_slice(&rights);
    if n_exc > 0 {
        for &p in &exc_pos {
            out.extend_from_slice(&p.to_ne_bytes());
        }
        for &l in &exc_left {
            out.extend_from_slice(&l.to_ne_bytes());
        }
        while out.len() % 8 != 0 {
            out.push(0);
        }
    }
    out
}
