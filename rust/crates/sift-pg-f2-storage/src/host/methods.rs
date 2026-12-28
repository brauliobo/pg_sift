use super::*;
#[cfg(feature = "host-pg")]
use core::ptr;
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
