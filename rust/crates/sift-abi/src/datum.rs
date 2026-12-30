use crate::pg::{BOOLOID, DATEOID, INT2OID, INT4OID};
use core::ffi::c_char;

pub const fn from_i16(v: i16) -> usize {
    v as usize
}
pub const fn from_i32(v: i32) -> usize {
    v as usize
}
pub const fn from_f32(v: f32) -> usize {
    from_i32(v.to_bits() as i32)
}
pub const fn from_int(typid: u32, v: i64) -> usize {
    match typid {
        BOOLOID => (v != 0) as usize,
        INT2OID => from_i16(v as i16),
        INT4OID | DATEOID => from_i32(v as i32),
        _ => v as usize,
    }
}
pub const fn from_len(attlen: i16, v: i64) -> usize {
    match attlen {
        1 => v as c_char as usize,
        2 => from_i16(v as i16),
        4 => from_i32(v as i32),
        _ => v as usize,
    }
}
