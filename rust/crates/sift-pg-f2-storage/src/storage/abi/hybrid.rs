//! Checked borrowed accessors for [`CSiftHybridOutGran`] and [`CSiftHybridCtx`].

use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran, CSiftPreaggSecHdr};
use core::mem::{align_of, offset_of, size_of};
use sift_f2_compact::compact_digest_wire_types::CTransformColDigest;
use sift_f2_compact::hybrid_emit::{ExcRaw, RangeZoneRaw, RowVerRaw, TStrideRaw, ZoneRaw};
use sift_pg_base::guard::some_slice;
use sift_pg_base::view::{opt_ref, slice_i32};

const _: () = {
    assert!(size_of::<CSiftHybridOutGran>() == 352);
    assert!(offset_of!(CSiftHybridOutGran, gd) == 40 && offset_of!(CSiftHybridOutGran, rec) == 216);
    assert!(offset_of!(CSiftHybridOutGran, spill_off) == 344);
};

impl CSiftHybridOutGran {
    pub fn rec_bytes(&self) -> Option<&[u8]> {
        unsafe { some_slice(self.rec.cast::<u8>(), self.gd.data_len as usize) }
    }
    pub fn rec_prefix(&self, len: usize) -> Option<&[u8]> {
        self.rec_bytes()?.get(..len)
    }
    pub fn tids(&self) -> &[u64] {
        unsafe { some_slice(self.tids, self.gd.nrows as usize) }.unwrap_or(&[])
    }
    pub fn zones(&self, ncols: usize) -> &[ZoneRaw] {
        if self.is_pass { &[] } else { self.zones_raw(ncols) }
    }
    pub fn zones_raw(&self, ncols: usize) -> &[ZoneRaw] {
        unsafe { some_slice(self.zones.cast::<ZoneRaw>(), ncols) }.unwrap_or(&[])
    }
    pub fn excs(&self) -> &[ExcRaw] {
        unsafe { slice_i32(self.excs.cast::<ExcRaw>(), self.nexcs) }
    }
    pub fn range_zones(&self) -> &[RangeZoneRaw] {
        unsafe { slice_i32(self.rz.cast::<RangeZoneRaw>(), self.nrz) }
    }
    pub fn tstrides(&self) -> &[TStrideRaw] {
        unsafe { some_slice(self.tstrides.cast::<TStrideRaw>(), self.ntstrides as usize) }.unwrap_or(&[])
    }
    pub fn vers(&self) -> &[RowVerRaw] {
        unsafe { some_slice(self.vers.cast::<RowVerRaw>(), self.gd.nrows as usize) }.unwrap_or(&[])
    }
    pub fn out_col_digests(&self, ncols: usize) -> Option<&[CTransformColDigest]> {
        unsafe { some_slice(self.out_col_digests.cast::<CTransformColDigest>(), ncols) }
    }
    pub fn rew_pa_bytes(&self) -> Option<&[u8]> {
        let len = usize::try_from(self.rew_pa_len).ok()?;
        unsafe { some_slice(self.rew_pa_sec.cast::<u8>(), len) }
    }
    pub fn rew_pa_hdr(&self) -> Option<&CSiftPreaggSecHdr> {
        let len = usize::try_from(self.rew_pa_len).ok()?;
        if self.rew_pa_sec.is_null()
            || len < size_of::<CSiftPreaggSecHdr>()
            || !(self.rew_pa_sec as usize).is_multiple_of(align_of::<CSiftPreaggSecHdr>())
        {
            return None;
        }
        unsafe { opt_ref(self.rew_pa_sec.cast::<CSiftPreaggSecHdr>()) }
    }
    pub fn rew_skip_bytes(&self) -> Option<&[u8]> {
        let len = usize::try_from(self.rew_skip_len).ok()?;
        unsafe { some_slice(self.rew_skip_sec.cast::<u8>(), len) }
    }
    pub fn derived_bytes(&self) -> Option<&[u8]> {
        let len = usize::try_from(self.derived_len).ok()?;
        unsafe { some_slice(self.derived_sec.cast::<u8>(), len) }
    }
}

impl<'a> CSiftHybridCtx<'a> {
    pub const fn ncols(&self) -> usize {
        if self.spec.ncols > 0 { self.spec.ncols as usize } else { 0 }
    }
    pub const fn key_bytes(&self) -> usize {
        self.km.key_bytes as usize
    }
    pub fn range_types(&self) -> Option<&[u32]> {
        unsafe { some_slice(self.range_types, self.ncols()) }
    }
}
