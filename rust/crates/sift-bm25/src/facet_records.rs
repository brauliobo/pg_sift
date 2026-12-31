//! The records that `sift.facets` sorts as bytes: a value with its row, and a value with its count.

use crate::SIFT_SB_SHIFT;

const COUNT: usize = size_of::<u64>();

/// The superblock of a row, packed as `block << 16 | offset`.
#[must_use]
pub const fn row_superblock(row: u64) -> u32 {
    ((row >> 16) as u32) >> SIFT_SB_SHIFT
}

/// Sorts by row.
pub fn pack_row_value(row: u64, value: &[u8], record: &mut Vec<u8>) {
    record.clear();
    record.extend_from_slice(&row.to_be_bytes());
    record.extend_from_slice(value);
}

#[must_use]
pub fn unpack_row_value(record: &[u8]) -> Option<(u64, &[u8])> {
    let (row, value) = record.split_first_chunk()?;
    Some((u64::from_be_bytes(*row), value))
}

/// Sorts the counts of one value next to each other. A value has less than 64 kB.
pub fn pack_partial(value: &[u8], count: i64, record: &mut Vec<u8>) {
    record.clear();
    record.extend_from_slice(&(value.len() as u16).to_be_bytes());
    record.extend_from_slice(value);
    record.extend_from_slice(&count.to_be_bytes());
}

#[must_use]
pub fn unpack_partial(record: &[u8]) -> Option<(&[u8], i64)> {
    let (_, record) = record.split_first_chunk::<2>()?;
    let (value, count) = record.split_last_chunk::<COUNT>()?;
    Some((value, i64::from_be_bytes(*count)))
}

/// Sorts the largest count first, then by value, and the missing value last.
pub fn pack_ranked(value: Option<&[u8]>, count: i64, record: &mut Vec<u8>) {
    record.clear();
    record.extend_from_slice(&(!(count as u64)).to_be_bytes());
    record.push(u8::from(value.is_none()));
    record.extend_from_slice(value.unwrap_or_default());
}

#[must_use]
pub fn unpack_ranked(record: &[u8]) -> Option<(Option<&[u8]>, i64)> {
    let (count, record) = record.split_first_chunk()?;
    let (&missing, value) = record.split_first()?;
    Some(((missing == 0).then_some(value), !u64::from_be_bytes(*count) as i64))
}
