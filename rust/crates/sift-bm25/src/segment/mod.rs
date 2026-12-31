pub mod batch;
pub mod header;
pub mod live;
pub mod masks;

#[inline]
pub const fn dl_code_bits(code: i32) -> usize {
    16 >> code
}

#[inline]
pub const fn dl_row_bytes(code: i32, n: usize) -> usize {
    (n * dl_code_bits(code)).div_ceil(8)
}

pub fn expand_dl(src: &[u8], n: usize, code: i32) -> impl Iterator<Item = u16> {
    (0..n).map(move |i| match code {
        0 => u16::from_le_bytes([src[2 * i], src[2 * i + 1]]),
        1 => u16::from(src[i]),
        _ => u16::from((src[i / 2] >> ((i % 2) * 4)) & 15),
    })
}

pub fn encode_dl_row(dl: &[u16], buf: &mut [u8], code: i32) {
    match code {
        0 => {
            for (i, &value) in dl.iter().enumerate() {
                buf[2 * i..2 * i + 2].copy_from_slice(&value.to_le_bytes());
            }
        }
        1 => {
            for (i, &value) in dl.iter().enumerate() {
                buf[i] = value as u8;
            }
        }
        _ => {
            for (i, pair) in dl.chunks(2).enumerate() {
                buf[i] = pair[0] as u8 | (pair.get(1).copied().unwrap_or(0) as u8) << 4;
            }
        }
    }
}
