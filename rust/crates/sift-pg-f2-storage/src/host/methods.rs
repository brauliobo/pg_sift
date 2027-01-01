use super::*;
use core::ptr;
use sift_f2_agg::two_preagg::SlabPullColKey;
impl Default for CPdlLookupKey {
    fn default() -> Self {
        Self { p: [ptr::null(); 3], len: [0; 3], _pad: 0 }
    }
}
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
impl core::fmt::Debug for SiftScopeMetaC {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftScopeMetaC").field("hdr", &self.hdr).field("len", &self.len).finish_non_exhaustive()
    }
}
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
impl core::fmt::Debug for CSiftF2KeySetTail {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "CSiftF2KeySetTail")
    }
}
