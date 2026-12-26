use super::*;
use core::ptr;
use sift_cost::card_stats::{CardMcv, ColCardStatsSource};
#[cfg(feature = "host-pg")]
use sift_f2_agg::two_preagg::SlabPullColKey;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRefreshPolicy {
    pub dirty: u64,
    pub trigger: f64,
    pub delay_ms: i32,
    pub base: u32,
    pub flags: u8,
    pub _pad: [u8; 7],
}
impl Default for CMaintPartKey8 {
    fn default() -> Self {
        Self {
            raw: [0; SIFT_BOUND_BYTES],
        }
    }
}
impl CMaintPartKey8 {
    #[inline]
    pub fn refresh(&self) -> CRefreshPolicy {
        // SAFETY: `CMaintPartKey8` is 8-byte aligned and 40 >= 32 bytes; `CRefreshPolicy` is POD.
        unsafe { core::ptr::read(self.raw.as_ptr().cast::<CRefreshPolicy>()) }
    }

    #[inline]
    pub fn set_refresh(&mut self, r: CRefreshPolicy) {
        // SAFETY: `CMaintPartKey8` is 8-byte aligned and 40 >= 32 bytes.
        unsafe { core::ptr::write(self.raw.as_mut_ptr().cast::<CRefreshPolicy>(), r) }
    }
}
impl Default for CMaintCursor {
    fn default() -> Self {
        Self {
            key_lo: [0; SIFT_BOUND_BYTES],
            retry: 0,
            active: false,
            rewind: false,
            compact: 0,
            _pad: 0,
            compact_part: 0,
        }
    }
}
impl Default for CApiSpace {
    fn default() -> Self {
        // SAFETY: all fields are plain integers, bools, or raw pointers; zero is valid.
        unsafe { core::mem::zeroed() }
    }
}
impl ColCardStatsSource for SiftColCardStats {
    fn flags(&self) -> u16 {
        self.flags
    }
    fn total_rows(&self) -> u64 {
        self.total_rows
    }
    fn null_rows(&self) -> u64 {
        self.null_rows
    }
    fn key_present_rows(&self) -> u64 {
        self.key_present_rows
    }
    fn unheld_rows(&self) -> u64 {
        self.unheld_rows
    }
    fn ndv_est(&self) -> f64 {
        self.ndv_est
    }
    fn avg_comp_bytes_row(&self) -> f64 {
        self.avg_comp_bytes_row
    }
    fn avg_dec_bytes_row(&self) -> f64 {
        self.avg_dec_bytes_row
    }
    fn zone_overlap_ratio(&self) -> f64 {
        self.zone_overlap_ratio
    }
    fn zone_monotonicity(&self) -> f64 {
        self.zone_monotonicity
    }
    fn min_i64(&self) -> i64 {
        self.min_i64
    }
    fn max_i64(&self) -> i64 {
        self.max_i64
    }
    fn skip_cover(&self) -> f64 {
        self.skip_cover
    }
    fn skip_keys(&self) -> f64 {
        self.skip_keys
    }
    fn mean(&self) -> f64 {
        self.mean
    }

    #[inline]
    fn hist_fences(&self) -> &[i64] {
        let nh = usize::from(self.n_hist).min(CARD_HIST_BUCKETS);
        if nh > 0 {
            &self.hist_bounds[..=nh]
        } else {
            &[]
        }
    }

    #[inline]
    fn n_mcv(&self) -> usize {
        usize::from(self.n_mcv).min(CARD_MCV_MAX)
    }

    #[inline]
    fn mcv(&self, idx: usize) -> CardMcv {
        let m = self.mcvs[idx];
        CardMcv {
            val_or_hash: m.val_or_hash,
            freq: m.freq,
            flags: m.flags,
        }
    }
}
#[cfg(feature = "host-pg")]
impl Default for CPdlLookupKey {
    fn default() -> Self {
        Self {
            p: [ptr::null(); 3],
            len: [0; 3],
            _pad: 0,
        }
    }
}
#[cfg(feature = "host-pg")]
impl Default for CPdlLookupEntry {
    fn default() -> Self {
        Self {
            key: CPdlLookupKey::default(),
            charge: 0,
            out: [ptr::null(); 2],
            dict_code: [0; 2],
            dict_gen: 0,
            found: false,
            invalid: false,
            _pad: [0; 2],
        }
    }
}
#[cfg(feature = "host-pg")]
impl core::fmt::Debug for SiftScopeMetaC {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftScopeMetaC")
            .field("hdr", &self.hdr)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}
#[cfg(feature = "host-pg")]
impl Default for SiftF2AsPgReq {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 12],
            u64s: [0; 6],
            i64s: [0; 4],
            f64s: [0.0; 4],
            u32s: [0; 6],
            i32s: [0; 6],
            b: [false; 6],
        }
    }
}
#[cfg(feature = "host-pg")]
impl SiftF2AsPgReq {
    #[inline]
    pub fn sub(s: i32) -> Self {
        let mut r = Self::default();
        r.i32s[0] = s;
        r
    }
    #[inline]
    pub fn p(mut self, idx: usize, v: *mut c_void) -> Self {
        self.p[idx] = v;
        self
    }
    #[inline]
    pub fn ps(mut self, ptrs: &[*mut c_void]) -> Self {
        for (i, &v) in ptrs.iter().enumerate() {
            self.p[i] = v;
        }
        self
    }
    #[inline]
    pub fn i(mut self, idx: usize, v: i32) -> Self {
        self.i32s[idx] = v;
        self
    }
    #[inline]
    pub fn u(mut self, idx: usize, v: u32) -> Self {
        self.u32s[idx] = v;
        self
    }
    #[inline]
    pub fn u64v(mut self, idx: usize, v: u64) -> Self {
        self.u64s[idx] = v;
        self
    }
    #[inline]
    pub fn i64v(mut self, idx: usize, v: i64) -> Self {
        self.i64s[idx] = v;
        self
    }
    #[inline]
    pub fn f64v(mut self, idx: usize, v: f64) -> Self {
        self.f64s[idx] = v;
        self
    }
    #[inline]
    pub fn b(mut self, idx: usize, v: bool) -> Self {
        self.b[idx] = v;
        self
    }
}
#[cfg(feature = "host-pg")]
impl CSiftF2PullCol {
    #[inline]
    pub fn key(self) -> SlabPullColKey {
        SlabPullColKey {
            leaf: self.leaf,
            vec_type: self.vec_type,
            scale: i32::from(self.scale),
            kind: self.kind,
            jtype: self.jtype,
            jbase: self.jbase,
            int_bits: self.int_bits,
            null_raises: self.null_raises,
            nan: self.nan,
        }
    }
}
#[cfg(feature = "host-pg")]
impl CSiftF2GranOffer {
    /// The rows the offer covers: those of its granule, or of the whole part.
    ///
    /// # Safety
    /// `self.desc` must be valid, and `self.gd` null or valid.
    #[inline]
    pub unsafe fn nrows(&self) -> u64 {
        // SAFETY: caller contract.
        unsafe {
            self.gd
                .as_ref()
                .map_or_else(|| (*self.desc).nrows, |gd| u64::from(gd.nrows))
        }
    }

    /// Maps logical leaf id to physical leaf id in the offered part.
    ///
    /// # Safety
    /// When `self.phys` is non-null, `leaf` must be a valid non-negative index into `self.phys`.
    #[inline]
    pub unsafe fn offer_leaf(&self, leaf: i32) -> i32 {
        if self.phys.is_null() {
            leaf
        } else {
            // SAFETY: caller guarantees `leaf` is a valid index into `self.phys`.
            i32::from(unsafe { *self.phys.add(leaf as usize) })
        }
    }
}
#[cfg(feature = "host-pg")]
impl core::fmt::Debug for CSiftF2KeySetTail {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "CSiftF2KeySetTail")
    }
}
#[cfg(feature = "host-pg")]
impl CSiftMeasMask {
    pub const ZERO: Self = Self { w: [0, 0] };
    pub const ALL: Self = Self {
        w: [u64::MAX, u64::MAX],
    };

    #[inline]
    pub fn bit(idx: u32) -> Self {
        let mut m = Self::ZERO;
        m.set(idx);
        m
    }

    #[inline]
    pub fn set(&mut self, idx: u32) {
        let i = idx as usize;
        if i < 64 {
            self.w[0] |= 1u64 << i;
        } else if i < 128 {
            self.w[1] |= 1u64 << (i - 64);
        }
    }

    #[inline]
    pub fn test(&self, idx: u32) -> bool {
        let i = idx as usize;
        if i < 64 {
            (self.w[0] & (1u64 << i)) != 0
        } else if i < 128 {
            (self.w[1] & (1u64 << (i - 64))) != 0
        } else {
            false
        }
    }

    #[inline]
    pub fn any(&self) -> bool {
        (self.w[0] | self.w[1]) != 0
    }

    #[inline]
    pub fn and(self, other: Self) -> Self {
        Self {
            w: [self.w[0] & other.w[0], self.w[1] & other.w[1]],
        }
    }

    #[inline]
    pub fn or(self, other: Self) -> Self {
        Self {
            w: [self.w[0] | other.w[0], self.w[1] | other.w[1]],
        }
    }

    #[inline]
    pub fn pop_next(&mut self) -> i32 {
        if self.w[0] != 0 {
            let b = self.w[0].trailing_zeros();
            self.w[0] &= self.w[0] - 1;
            return b as i32;
        }
        if self.w[1] != 0 {
            let b = self.w[1].trailing_zeros();
            self.w[1] &= self.w[1] - 1;
            return (b + 64) as i32;
        }
        -1
    }
}
