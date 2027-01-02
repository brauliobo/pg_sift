//! Layout assertions and checked borrowed accessors for [`CSiftHybridOutGran`]
//! and [`CSiftHybridCtx`].

use crate::f2::storage::abi::base::CVariantExcSummary;
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran, CSiftPreaggSecHdr};
use crate::f2::storage::compact::hybrid::emit::HybridInput;
use core::mem::{align_of, offset_of, size_of};
use sift_f2_compact::compact_digest_wire_types::CTransformColDigest;
use sift_f2_compact::hybrid_emit::{ExcRaw, RangeZoneRaw, RowVerRaw, TStrideRaw, ZoneRaw};
use sift_pg_base::guard::some_slice;
use sift_pg_base::view::{opt_mut, opt_ref, slice_i32};

const _: () = {
    assert!(size_of::<CSiftHybridOutGran>() == 352);
    assert!(offset_of!(CSiftHybridOutGran, is_pass) == 0);
    assert!(offset_of!(CSiftHybridOutGran, has_lineage_src) == 1);
    assert!(offset_of!(CSiftHybridOutGran, has_col_lineage) == 2);
    assert!(offset_of!(CSiftHybridOutGran, remapped) == 3);
    assert!(offset_of!(CSiftHybridOutGran, key_cut) == 4);
    assert!(offset_of!(CSiftHybridOutGran, km_broken) == 5);
    assert!(offset_of!(CSiftHybridOutGran, src_part) == 6);
    assert!(offset_of!(CSiftHybridOutGran, src_g) == 8);
    assert!(offset_of!(CSiftHybridOutGran, spilled) == 12);
    assert!(offset_of!(CSiftHybridOutGran, col_diff_bloom) == 16);
    assert!(offset_of!(CSiftHybridOutGran, out_col_digests) == 24);
    assert!(offset_of!(CSiftHybridOutGran, epoch_id) == 32);
    assert!(offset_of!(CSiftHybridOutGran, gd) == 40);
    assert!(offset_of!(CSiftHybridOutGran, tix) == 104);
    assert!(offset_of!(CSiftHybridOutGran, tid_end) == 128);
    assert!(offset_of!(CSiftHybridOutGran, key_lo) == 132);
    assert!(offset_of!(CSiftHybridOutGran, key_hi) == 172);
    assert!(offset_of!(CSiftHybridOutGran, rec) == 216);
    assert!(offset_of!(CSiftHybridOutGran, zones) == 224);
    assert!(offset_of!(CSiftHybridOutGran, tids) == 232);
    assert!(offset_of!(CSiftHybridOutGran, vers) == 240);
    assert!(offset_of!(CSiftHybridOutGran, tstrides) == 248);
    assert!(offset_of!(CSiftHybridOutGran, ntstrides) == 256);
    assert!(offset_of!(CSiftHybridOutGran, rz) == 264);
    assert!(offset_of!(CSiftHybridOutGran, nrz) == 272);
    assert!(offset_of!(CSiftHybridOutGran, excs) == 280);
    assert!(offset_of!(CSiftHybridOutGran, nexcs) == 288);
    assert!(offset_of!(CSiftHybridOutGran, rew_pa_sec) == 296);
    assert!(offset_of!(CSiftHybridOutGran, rew_pa_len) == 304);
    assert!(offset_of!(CSiftHybridOutGran, rew_skip_sec) == 312);
    assert!(offset_of!(CSiftHybridOutGran, rew_skip_len) == 320);
    assert!(offset_of!(CSiftHybridOutGran, derived_sec) == 328);
    assert!(offset_of!(CSiftHybridOutGran, derived_len) == 336);
    assert!(offset_of!(CSiftHybridOutGran, spill_off) == 344);
    assert!(size_of::<CVariantExcSummary>() == size_of::<ExcRaw>());
};

impl CSiftHybridOutGran {
    #[inline]
    pub const fn nrows(&self) -> usize {
        self.gd.nrows as usize
    }

    #[inline]
    pub const fn data_len(&self) -> usize {
        self.gd.data_len as usize
    }

    #[inline]
    pub const fn has_rec(&self) -> bool {
        !self.rec.is_null()
    }

    #[inline]
    pub fn rec_bytes(&self) -> Option<&[u8]> {
        // SAFETY: `rec` is null or points to `gd.data_len` initialized bytes for `&self`.
        unsafe { some_slice(self.rec.cast::<u8>(), self.data_len()) }
    }

    #[inline]
    pub fn rec_prefix(&self, len: usize) -> Option<&[u8]> {
        self.rec_bytes()?.get(..len)
    }

    #[inline]
    pub fn tids(&self) -> &[u64] {
        // SAFETY: `tids` is null or points to `gd.nrows` initialized `u64` entries for `&self`.
        unsafe { some_slice(self.tids, self.nrows()) }.unwrap_or(&[])
    }

    #[inline]
    pub fn zones(&self, ncols: usize) -> &[ZoneRaw] {
        if self.is_pass {
            return &[];
        }
        self.zones_raw(ncols)
    }

    #[inline]
    pub fn zones_raw(&self, ncols: usize) -> &[ZoneRaw] {
        // SAFETY: `zones` is null or points to `ncols` initialized `ZoneRaw` entries for `&self`.
        unsafe { some_slice(self.zones.cast::<ZoneRaw>(), ncols) }.unwrap_or(&[])
    }

    #[inline]
    pub fn excs(&self) -> &[ExcRaw] {
        // SAFETY: `excs` is null or points to `nexcs` initialized `ExcRaw` entries for `&self`.
        unsafe { slice_i32(self.excs.cast::<ExcRaw>(), self.nexcs) }
    }

    #[inline]
    pub fn exc_summaries(&self) -> &[CVariantExcSummary] {
        // SAFETY: `excs` is null or points to `nexcs` initialized `CVariantExcSummary` entries for `&self`.
        unsafe { slice_i32(self.excs.cast::<CVariantExcSummary>(), self.nexcs) }
    }

    #[inline]
    pub fn range_zones(&self) -> &[RangeZoneRaw] {
        // SAFETY: `rz` is null or points to `nrz` initialized `RangeZoneRaw` entries for `&self`.
        unsafe { slice_i32(self.rz.cast::<RangeZoneRaw>(), self.nrz) }
    }

    #[inline]
    pub fn tstrides(&self) -> &[TStrideRaw] {
        // SAFETY: `tstrides` is null or points to `ntstrides` initialized `TStrideRaw` entries for `&self`.
        unsafe { some_slice(self.tstrides.cast::<TStrideRaw>(), self.ntstrides as usize) }.unwrap_or(&[])
    }

    #[inline]
    pub fn vers(&self) -> &[RowVerRaw] {
        // SAFETY: `vers` is null or points to `gd.nrows` initialized `RowVerRaw` entries for `&self`.
        unsafe { some_slice(self.vers.cast::<RowVerRaw>(), self.nrows()) }.unwrap_or(&[])
    }

    #[inline]
    pub fn out_col_digests(&self, ncols: usize) -> Option<&[CTransformColDigest]> {
        // SAFETY: `out_col_digests` is null or points to `ncols` initialized digests for `&self`.
        unsafe { some_slice(self.out_col_digests.cast::<CTransformColDigest>(), ncols) }
    }

    #[inline]
    pub fn rew_pa_bytes(&self) -> Option<&[u8]> {
        let len = usize::try_from(self.rew_pa_len).ok()?;
        // SAFETY: `rew_pa_sec` is null or points to `rew_pa_len` initialized bytes for `&self`.
        unsafe { some_slice(self.rew_pa_sec.cast::<u8>(), len) }
    }

    #[inline]
    pub fn rew_pa_hdr(&self) -> Option<&CSiftPreaggSecHdr> {
        let len = usize::try_from(self.rew_pa_len).ok()?;
        if self.rew_pa_sec.is_null()
            || len < size_of::<CSiftPreaggSecHdr>()
            || !(self.rew_pa_sec as usize).is_multiple_of(align_of::<CSiftPreaggSecHdr>())
        {
            return None;
        }
        // SAFETY: non-null, aligned, and `rew_pa_len` covers `CSiftPreaggSecHdr`.
        unsafe { opt_ref(self.rew_pa_sec.cast::<CSiftPreaggSecHdr>()) }
    }

    #[inline]
    pub fn rew_skip_bytes(&self) -> Option<&[u8]> {
        let len = usize::try_from(self.rew_skip_len).ok()?;
        // SAFETY: `rew_skip_sec` is null or points to `rew_skip_len` initialized bytes for `&self`.
        unsafe { some_slice(self.rew_skip_sec.cast::<u8>(), len) }
    }

    #[inline]
    pub fn derived_bytes(&self) -> Option<&[u8]> {
        let len = usize::try_from(self.derived_len).ok()?;
        // SAFETY: `derived_sec` is null or points to `derived_len` initialized bytes for `&self`.
        unsafe { some_slice(self.derived_sec.cast::<u8>(), len) }
    }
}

impl<'a> CSiftHybridCtx<'a> {
    #[inline]
    pub const fn ncols(&self) -> usize {
        if self.spec.ncols > 0 { self.spec.ncols as usize } else { 0 }
    }

    #[inline]
    pub const fn key_bytes(&self) -> usize {
        self.km.key_bytes as usize
    }

    #[inline]
    pub fn range_types(&self) -> Option<&[u32]> {
        // SAFETY: `range_types` is null or points to `spec.ncols` initialized OIDs for `&self`.
        unsafe { some_slice(self.range_types, self.ncols()) }
    }

    #[inline]
    pub const fn has_spill_file(&self) -> bool {
        !self.spill_file.is_null()
    }

    #[inline]
    pub fn spill_file(&self) -> Option<&sift_abi::HostBufFile> {
        // SAFETY: `spill_file` is null or points to an open `HostBufFile` for `&self`.
        unsafe { opt_ref(self.spill_file) }
    }

    #[inline]
    pub fn spill_file_mut(&mut self) -> Option<&mut sift_abi::HostBufFile> {
        // SAFETY: `spill_file` is null or points to an open `HostBufFile` for `&mut self`.
        unsafe { opt_mut(self.spill_file) }
    }

    #[inline]
    pub fn input(&self, idx: usize) -> Option<&HybridInput<'a>> {
        self.in_parts.get(idx)
    }

    #[inline]
    pub fn input_mut(&mut self, idx: usize) -> Option<&mut HybridInput<'a>> {
        self.in_parts.get_mut(idx)
    }
}
