#![forbid(unsafe_code)]
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use sift_f2_cube::builder::BuiltKeySummary;
use sift_f2_cube::dayblock::SiftScopeDayTable;
use sift_f2_cube::shape::{ScopeRowInput, SiftScopeCubeAcc, SiftScopeShape};
use sift_f2_scope_store::ScopeCodec;
use sift_host::SiftError;

/// Pure-Rust `ScopeCodec` double with real reversible LZ4 block compression used for
/// both `lz4_*` and `zstd_*` calls so compression paths genuinely shrink
/// repetitive payloads and round-trip bit-for-bit in offline `cargo test`.
#[derive(Debug, Default)]
pub struct TestCompHost;

impl ScopeCodec for TestCompHost {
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
}

pub fn make_test_shape(nmeas: u16, ndims: u16, ndsets: u8) -> SiftScopeShape {
    SiftScopeShape {
        nmeas,
        ndims,
        ndsets,
        minmax: true,
        ..SiftScopeShape::default()
    }
}

pub fn make_key_summary(
    shape: SiftScopeShape,
    scope_key: i64,
    rows: &[(i64, i64, i64)],
) -> BuiltKeySummary {
    let mut acc = SiftScopeCubeAcc::new(shape).unwrap();
    for &(ts, m0, m1) in rows {
        let meas_vec: Vec<Option<Result<i64, ()>>> = (0..shape.nmeas)
            .map(|i| Some(Ok(if i % 2 == 0 { m0 } else { m1 })))
            .collect();
        let dims_vec: Vec<i64> = (0..shape.ndims).map(|d| (m0 + i64::from(d)) % 5).collect();
        let dsets_vec: Vec<Option<i64>> =
            (0..shape.ndsets).map(|d| Some(m0 + i64::from(d))).collect();
        let row = ScopeRowInput {
            time: Some(ts),
            meas: &meas_vec,
            dims: &dims_vec,
            dsets: &dsets_vec,
        };
        acc.add_row(&row, None);
    }
    BuiltKeySummary {
        scope_key,
        all_cube: acc,
        months: BTreeMap::new(),
        days: SiftScopeDayTable::default(),
        l1_nodes: Vec::new(),
        topk_ring_bytes: vec![0u8; 12],
        topk_count: 1,
        l2_from_l1: false,
    }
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
        let cand = table[h];
        table[h] = ip;
        if cand != usize::MAX && ip - cand <= 65_535 && src[cand..cand + 4] == src[ip..ip + 4] {
            let mut mlen = 4usize;
            while ip + mlen < matchlimit && src[cand + mlen] == src[ip + mlen] {
                mlen += 1;
            }
            let lit_len = ip - anchor;
            let lit_tok = lit_len.min(15) as u8;
            let match_tok = (mlen - 4).min(15) as u8;
            push_byte(dst, &mut op, (lit_tok << 4) | match_tok)?;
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
            let offset = (ip - cand) as u16;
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
