#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use sift_alloc::{BudgetClass, MemPressure};
use sift_host::{Host, RelHandle, SiftError, TrackerHandle};

/// Pure-Rust `Host` double with a real reversible LZ4-compatible run/match block codec
/// so compression paths in `sift-f2-cube` genuinely shrink repetitive payloads and
/// round-trip bit-for-bit in `cargo test`.
#[derive(Debug, Default)]
pub struct TestLz4Host {
    pub canceled: bool,
}

impl Host for TestLz4Host {
    fn interrupt_pending(&self) -> bool {
        self.canceled
    }

    fn check_interrupts_slow(&self) -> Result<(), SiftError> {
        if self.canceled {
            Err(SiftError::Canceled)
        } else {
            Ok(())
        }
    }

    fn mem_pressure(&self, _: Option<TrackerHandle>, _: bool) -> MemPressure {
        MemPressure::Ok
    }

    fn mem_budget_bytes(&self, _: BudgetClass, _: i32, _: i32) -> usize {
        4 * 1024 * 1024
    }

    fn pin_heap(&self) {}

    fn read_page(&self, _: RelHandle, _: u32, _: &mut [u8; 8192]) -> Result<(), SiftError> {
        Err(SiftError::unsupported("test host", "no page store"))
    }

    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        let mut h = seed ^ 0xcbf2_9ce4_8422_2325u64;
        for &b in data {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3u64);
        }
        h
    }

    fn hash_u32_ext(&self, k: u32, seed: u64) -> u64 {
        self.hash_bytes_ext(&k.to_le_bytes(), seed)
    }

    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        lz4_block_compress(src, dst)
    }

    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        lz4_block_decompress(src, dst)
    }

    fn zstd_compress(&self, src: &[u8], _level: i32, dst: &mut [u8]) -> Result<usize, SiftError> {
        lz4_block_compress(src, dst)
    }

    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        lz4_block_decompress(src, dst)
    }

    fn log(&self, _: u8, _: &str) {}
}

/// Real standard LZ4 block format compressor (pure safe Rust).
fn lz4_block_compress(src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
    if src.is_empty() {
        return Ok(0);
    }
    let mut table = [usize::MAX; 4096];
    let mut ip = 0usize;
    let mut anchor = 0usize;
    let mut op = 0usize;
    let mflimit = src.len().saturating_sub(12);
    let matchlimit = src.len().saturating_sub(5);

    let hash4 = |buf: &[u8], pos: usize| -> usize {
        let v = u32::from_le_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]);
        (v.wrapping_mul(2_654_435_761u32) >> 20) as usize
    };

    while ip < mflimit {
        let h = hash4(src, ip);
        let candidate = table[h];
        table[h] = ip;
        if candidate != usize::MAX
            && ip - candidate <= 65_535
            && src[candidate..candidate + 4] == src[ip..ip + 4]
        {
            let mut mlen = 4usize;
            while ip + mlen < matchlimit && src[candidate + mlen] == src[ip + mlen] {
                mlen += 1;
            }
            let lit_len = ip - anchor;
            let token_pos = op;
            if op >= dst.len() {
                return Err(SiftError::InvalidParam {
                    msg: "lz4 dst overflow".to_owned(),
                });
            }
            op += 1;
            let lit_tok = lit_len.min(15) as u8;
            let match_tok = (mlen - 4).min(15) as u8;
            dst[token_pos] = (lit_tok << 4) | match_tok;

            if lit_len >= 15 {
                let mut rem = lit_len - 15;
                while rem >= 255 {
                    push_byte(dst, &mut op, 255)?;
                    rem -= 255;
                }
                push_byte(dst, &mut op, rem as u8)?;
            }
            if op + lit_len > dst.len() {
                return Err(SiftError::InvalidParam {
                    msg: "lz4 dst overflow".to_owned(),
                });
            }
            dst[op..op + lit_len].copy_from_slice(&src[anchor..ip]);
            op += lit_len;

            let offset = (ip - candidate) as u16;
            if op + 2 > dst.len() {
                return Err(SiftError::InvalidParam {
                    msg: "lz4 dst overflow".to_owned(),
                });
            }
            dst[op..op + 2].copy_from_slice(&offset.to_le_bytes());
            op += 2;

            if mlen - 4 >= 15 {
                let mut rem = mlen - 4 - 15;
                while rem >= 255 {
                    push_byte(dst, &mut op, 255)?;
                    rem -= 255;
                }
                push_byte(dst, &mut op, rem as u8)?;
            }
            ip += mlen;
            anchor = ip;
        } else {
            ip += 1;
        }
    }

    // Final literals.
    let lit_len = src.len() - anchor;
    let lit_tok = lit_len.min(15) as u8;
    push_byte(dst, &mut op, lit_tok << 4)?;
    if lit_len >= 15 {
        let mut rem = lit_len - 15;
        while rem >= 255 {
            push_byte(dst, &mut op, 255)?;
            rem -= 255;
        }
        push_byte(dst, &mut op, rem as u8)?;
    }
    if op + lit_len > dst.len() {
        return Err(SiftError::InvalidParam {
            msg: "lz4 dst overflow".to_owned(),
        });
    }
    dst[op..op + lit_len].copy_from_slice(&src[anchor..]);
    op += lit_len;
    Ok(op)
}

fn push_byte(dst: &mut [u8], op: &mut usize, b: u8) -> Result<(), SiftError> {
    if *op >= dst.len() {
        return Err(SiftError::InvalidParam {
            msg: "lz4 dst overflow".to_owned(),
        });
    }
    dst[*op] = b;
    *op += 1;
    Ok(())
}

/// Real standard LZ4 block format decompressor (pure safe Rust).
fn lz4_block_decompress(src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
    let mut ip = 0usize;
    let mut op = 0usize;
    while ip < src.len() {
        let token = src[ip];
        ip += 1;
        let mut lit_len = usize::from(token >> 4);
        if lit_len == 15 {
            loop {
                let b = *src.get(ip).ok_or_else(|| SiftError::CorruptData {
                    msg: "truncated lz4 lit len".to_owned(),
                    detail: String::new(),
                })?;
                ip += 1;
                lit_len += usize::from(b);
                if b != 255 {
                    break;
                }
            }
        }
        if ip + lit_len > src.len() || op + lit_len > dst.len() {
            return Err(SiftError::CorruptData {
                msg: "lz4 literal out of bounds".to_owned(),
                detail: String::new(),
            });
        }
        dst[op..op + lit_len].copy_from_slice(&src[ip..ip + lit_len]);
        ip += lit_len;
        op += lit_len;
        if ip >= src.len() {
            break;
        }
        if ip + 2 > src.len() {
            return Err(SiftError::CorruptData {
                msg: "truncated lz4 match offset".to_owned(),
                detail: String::new(),
            });
        }
        let offset = usize::from(u16::from_le_bytes([src[ip], src[ip + 1]]));
        ip += 2;
        if offset == 0 || offset > op {
            return Err(SiftError::CorruptData {
                msg: "invalid lz4 match offset".to_owned(),
                detail: String::new(),
            });
        }
        let mut match_len = usize::from(token & 0x0F) + 4;
        if (token & 0x0F) == 15 {
            loop {
                let b = *src.get(ip).ok_or_else(|| SiftError::CorruptData {
                    msg: "truncated lz4 match len".to_owned(),
                    detail: String::new(),
                })?;
                ip += 1;
                match_len += usize::from(b);
                if b != 255 {
                    break;
                }
            }
        }
        if op + match_len > dst.len() {
            return Err(SiftError::CorruptData {
                msg: "lz4 match overflows dst".to_owned(),
                detail: String::new(),
            });
        }
        for _ in 0..match_len {
            dst[op] = dst[op - offset];
            op += 1;
        }
    }
    if op != dst.len() {
        return Err(SiftError::CorruptData {
            msg: format!("lz4 decoded {op} bytes != expected {}", dst.len()),
            detail: String::new(),
        });
    }
    Ok(())
}
