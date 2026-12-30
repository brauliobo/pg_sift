//! Pure-Rust L0 compact slab batch wire codec helpers (`#![forbid(unsafe_code)]`).

use sift_abi::bytes::{u16_at, u32_at};
use sift_f2_wire::abi_consts::shared::SIFT_L0_COMPACT_HDR;
use sift_f2_wire::abi_consts::storage::{SIFT_L0_BATCH_HDR_SIZE, SIFT_L0_BATCH_ROW_COMPACT};
use sift_host::SiftError;

pub const CELL_VALUE: u8 = 0;
pub const CELL_NULL: u8 = 1;
pub const CELL_TAGGED: u8 = 2;
pub const CELL_VALUE_TAGGED: u8 = 3;
pub const CELL_BYTES_MAX: u64 = 22;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BatchHeader {
    pub nrows: u16,
    pub compact: bool,
    pub bytes: u32,
    pub xmin: u32,
    pub cmin: u32,
}

impl BatchHeader {
    /// Reads the header of the batch at the start of `raw`, which may go on after its end.
    pub fn read(raw: &[u8]) -> Result<Self, SiftError> {
        if raw.len() < SIFT_L0_COMPACT_HDR {
            return Err(short_batch(raw.len()));
        }
        let header = Self {
            nrows: u16_at(raw, 0),
            compact: u16_at(raw, 2) & SIFT_L0_BATCH_ROW_COMPACT != 0,
            bytes: u32_at(raw, 4),
            xmin: u32_at(raw, 8),
            cmin: u32_at(raw, 12),
        };
        let bytes = header.bytes as usize;
        let own = if header.compact { SIFT_L0_COMPACT_HDR } else { SIFT_L0_BATCH_HDR_SIZE };
        if bytes <= own {
            return Err(short_batch(bytes));
        }
        if bytes > raw.len() {
            return Err(SiftError::corrupt_index(format!(
                "sift: a slab batch of {bytes} bytes goes on after the {} which hold it",
                raw.len()
            )));
        }
        Ok(header)
    }
}

fn short_batch(bytes: usize) -> SiftError {
    SiftError::corrupt_index(format!("sift: a slab batch of {bytes} bytes is shorter than its header"))
}

#[inline]
pub const fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[inline]
pub const fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ (-((v & 1) as i64))
}

#[inline]
pub fn put_varint(buf: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        buf.push(((v as u8) & 0x7F) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

pub fn get_varint(data: &[u8], pos: &mut usize) -> Result<u64, SiftError> {
    let mut v = 0u64;
    for (step, &b) in data[*pos..].iter().enumerate() {
        let shift = step * 7;
        if shift >= 64 {
            break;
        }
        v |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            *pos += step + 1;
            return Ok(v);
        }
    }
    Err(SiftError::corrupt_index("sift: a compact slab batch ends inside a number"))
}

pub fn take_slice<'a>(data: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], SiftError> {
    if n > data.len() - *pos {
        return Err(SiftError::corrupt_index("sift: a compact slab batch ends inside a value"));
    }
    let s = &data[*pos..*pos + n];
    *pos += n;
    Ok(s)
}

#[inline]
pub const fn cell_state_of(isnull: bool, tag: u8) -> u8 {
    if isnull {
        if tag != 0 { CELL_TAGGED } else { CELL_NULL }
    } else if tag != 0 {
        CELL_VALUE_TAGGED
    } else {
        CELL_VALUE
    }
}

#[inline]
pub fn rb_is_child(parent: &[i16], c: usize) -> bool {
    !parent.is_empty() && parent[c] >= 0
}

#[inline]
pub fn count_top_cols(parent: &[i16], ncols: usize) -> usize {
    ncols - parent.iter().filter(|&&g| g >= 0).count()
}

pub fn skip_cell_wire(
    data: &[u8],
    pos: &mut usize,
    kind: i32,
    cell_int: i32,
    cell_f8: i32,
    state: u8,
) -> Result<(), SiftError> {
    if state > CELL_VALUE_TAGGED {
        return Err(SiftError::corrupt_index(format!("sift: a compact slab batch holds a cell of state {state}")));
    }
    if state == CELL_TAGGED || state == CELL_VALUE_TAGGED {
        let _ = take_slice(data, pos, 1)?;
        let len = get_varint(data, pos)?;
        if len > 0 {
            let _ = take_slice(data, pos, (len - 1) as usize)?;
        }
    }
    if state == CELL_NULL || state == CELL_TAGGED {
        return Ok(());
    }
    if kind == cell_int {
        let _ = get_varint(data, pos)?;
    } else if kind == cell_f8 {
        let _ = take_slice(data, pos, 8)?;
    } else {
        let len = get_varint(data, pos)? as usize;
        let _ = take_slice(data, pos, len)?;
    }
    Ok(())
}
