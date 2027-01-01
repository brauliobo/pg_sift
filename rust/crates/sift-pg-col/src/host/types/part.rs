#[cfg(feature = "host-pg")]
use super::{CDictsEntry, CGranuleDesc};
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftLazyGranule` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLazyGranule {
    pub part: *const c_void,
    pub gd: CGranuleDesc,
    pub rec: *mut c_char,
    pub loaded: *mut bool,
    pub base: u64,
    pub prefix_len: u32,
    pub nchunks: u32,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CLazyGranule);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPartDict` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartDict {
    pub col: u16,
    pub kind: u8,
    pub _pad: u8,
    pub n: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub fsst: *mut c_void,
    pub zstd_ddict: *mut sift_abi::handles::ZstdDDict,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CPartDict);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPartDicts` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartDicts {
    pub n: c_int,
    pub _pad: c_int,
    pub d: *mut CPartDict,
    pub dir: *mut CDictsEntry,
}
#[cfg(feature = "host-pg")]
pub const SIFT_IOS_FULL_SEQ: c_int = 0;
#[cfg(feature = "host-pg")]
pub use super::CZone;
#[cfg(feature = "host-pg")]
impl CZone {
    #[inline]
    pub fn min_i64(&self) -> i64 {
        self.min
    }
    #[inline]
    pub fn max_i64(&self) -> i64 {
        self.max
    }
    #[inline]
    pub fn set_i64(&mut self, lo: i64, hi: i64) {
        self.min = lo;
        self.max = hi;
    }
    #[inline]
    pub fn fmin(&self) -> f64 {
        f64::from_bits(self.min as u64)
    }
    #[inline]
    pub fn fmax(&self) -> f64 {
        f64::from_bits(self.max as u64)
    }
    #[inline]
    pub fn set_f64(&mut self, lo: f64, hi: f64) {
        self.min = lo.to_bits() as i64;
        self.max = hi.to_bits() as i64;
    }
}
