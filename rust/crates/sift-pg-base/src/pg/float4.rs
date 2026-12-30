const SIFT_F4_PAYLOAD_SHIFT: u32 = 29;
#[inline]
pub fn wide(f: f32) -> f64 {
    if !f.is_nan() {
        return f64::from(f);
    }
    let b = f.to_bits();
    let w = (u64::from(b >> 31) << 63) | 0x7FF0_0000_0000_0000u64 | (u64::from(b & 0x7F_FFFF) << SIFT_F4_PAYLOAD_SHIFT);
    f64::from_bits(w)
}
#[inline]
pub fn narrow(d: f64) -> f32 {
    if !d.is_nan() {
        return d as f32;
    }
    let w = d.to_bits();
    let mut b = (((w >> 63) as u32) << 31) | 0x7F80_0000u32 | (((w >> SIFT_F4_PAYLOAD_SHIFT) as u32) & 0x7F_FFFF);
    if (b & 0x7F_FFFF) == 0 {
        b |= 0x40_0000;
    }
    f32::from_bits(b)
}
#[inline]
pub fn datum(d: f64) -> usize {
    sift_abi::datum::from_f32(narrow(d))
}
