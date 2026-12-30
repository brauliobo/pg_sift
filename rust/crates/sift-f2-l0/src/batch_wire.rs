//! Pure-Rust L0 compact slab batch wire codec helpers (`#![forbid(unsafe_code)]`).

use sift_host::SiftError;

pub const CELL_VALUE: u8 = 0;
pub const CELL_NULL: u8 = 1;
pub const CELL_TAGGED: u8 = 2;
pub const CELL_VALUE_TAGGED: u8 = 3;
pub const CELL_BYTES_MAX: u64 = 22;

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
    Err(SiftError::corrupt_index(
        "sift: a compact slab batch ends inside a number",
    ))
}

pub fn take_slice<'a>(data: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], SiftError> {
    if n > data.len() - *pos {
        return Err(SiftError::corrupt_index(
            "sift: a compact slab batch ends inside a value",
        ));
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
        return Err(SiftError::corrupt_index(format!(
            "sift: a compact slab batch holds a cell of state {state}"
        )));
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
