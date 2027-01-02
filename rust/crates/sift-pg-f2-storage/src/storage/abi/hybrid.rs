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

/// Borrowed slices parsed once from [`CSiftHybridOutGran`].
#[derive(Copy, Clone, Debug)]
pub struct HybridOutGranView<'a> {
    pub rec_bytes: Option<&'a [u8]>,
    pub tids: &'a [u64],
    pub excs: &'a [ExcRaw],
    pub exc_summaries: &'a [CVariantExcSummary],
    pub range_zones: &'a [RangeZoneRaw],
    pub tstrides: &'a [TStrideRaw],
    pub vers: &'a [RowVerRaw],
    pub rew_pa_bytes: Option<&'a [u8]>,
    pub rew_pa_hdr: Option<&'a CSiftPreaggSecHdr>,
    pub rew_skip_bytes: Option<&'a [u8]>,
    pub derived_bytes: Option<&'a [u8]>,
}

/// Column-indexed slices borrowed from [`CSiftHybridOutGran`].
#[derive(Copy, Clone, Debug)]
pub struct HybridOutGranCols<'a> {
    pub zones: &'a [ZoneRaw],
    pub zones_raw: &'a [ZoneRaw],
    pub out_col_digests: Option<&'a [CTransformColDigest]>,
}

/// Borrowed view parsed once from [`CSiftHybridCtx`].
#[derive(Copy, Clone, Debug)]
pub struct HybridCtxView<'a> {
    pub range_types: Option<&'a [u32]>,
    pub spill_file: Option<&'a sift_abi::HostBufFile>,
}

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

    /// Parses all self-sized pointer/length pairs of this output granule once.
    #[inline]
    pub fn view(&self) -> HybridOutGranView<'_> {
        let nrows = self.nrows();
        let pa_len = usize::try_from(self.rew_pa_len).ok();
        let skip_len = usize::try_from(self.rew_skip_len).ok();
        let derived_len = usize::try_from(self.derived_len).ok();
        let hdr_ok = pa_len.is_some_and(|len| {
            !self.rew_pa_sec.is_null()
                && len >= size_of::<CSiftPreaggSecHdr>()
                && (self.rew_pa_sec as usize).is_multiple_of(align_of::<CSiftPreaggSecHdr>())
        });
        // SAFETY: each non-null pointer in `CSiftHybridOutGran` points to its paired
        // count of initialized elements for the lifetime of `&self`.
        unsafe {
            HybridOutGranView {
                rec_bytes: some_slice(self.rec.cast::<u8>(), self.data_len()),
                tids: some_slice(self.tids, nrows).unwrap_or(&[]),
                excs: slice_i32(self.excs.cast::<ExcRaw>(), self.nexcs),
                exc_summaries: slice_i32(self.excs.cast::<CVariantExcSummary>(), self.nexcs),
                range_zones: slice_i32(self.rz.cast::<RangeZoneRaw>(), self.nrz),
                tstrides: some_slice(self.tstrides.cast::<TStrideRaw>(), self.ntstrides as usize).unwrap_or(&[]),
                vers: some_slice(self.vers.cast::<RowVerRaw>(), nrows).unwrap_or(&[]),
                rew_pa_bytes: pa_len.and_then(|len| some_slice(self.rew_pa_sec.cast::<u8>(), len)),
                rew_pa_hdr: if hdr_ok { opt_ref(self.rew_pa_sec.cast::<CSiftPreaggSecHdr>()) } else { None },
                rew_skip_bytes: skip_len.and_then(|len| some_slice(self.rew_skip_sec.cast::<u8>(), len)),
                derived_bytes: derived_len.and_then(|len| some_slice(self.derived_sec.cast::<u8>(), len)),
            }
        }
    }

    /// Parses column-sized slices (`zones`, `out_col_digests`) for `ncols` columns.
    #[inline]
    pub fn cols_view(&self, ncols: usize) -> HybridOutGranCols<'_> {
        // SAFETY: `zones` and `out_col_digests` are null or point to `ncols` initialized entries for `&self`.
        unsafe {
            let zones_raw = some_slice(self.zones.cast::<ZoneRaw>(), ncols).unwrap_or(&[]);
            HybridOutGranCols {
                zones: if self.is_pass { &[] } else { zones_raw },
                zones_raw,
                out_col_digests: some_slice(self.out_col_digests.cast::<CTransformColDigest>(), ncols),
            }
        }
    }

    #[inline]
    pub fn rec_bytes(&self) -> Option<&[u8]> {
        self.view().rec_bytes
    }

    #[inline]
    pub fn rec_prefix(&self, len: usize) -> Option<&[u8]> {
        self.rec_bytes()?.get(..len)
    }

    #[inline]
    pub fn tids(&self) -> &[u64] {
        self.view().tids
    }

    #[inline]
    pub fn zones(&self, ncols: usize) -> &[ZoneRaw] {
        self.cols_view(ncols).zones
    }

    #[inline]
    pub fn zones_raw(&self, ncols: usize) -> &[ZoneRaw] {
        self.cols_view(ncols).zones_raw
    }

    #[inline]
    pub fn excs(&self) -> &[ExcRaw] {
        self.view().excs
    }

    #[inline]
    pub fn exc_summaries(&self) -> &[CVariantExcSummary] {
        self.view().exc_summaries
    }

    #[inline]
    pub fn range_zones(&self) -> &[RangeZoneRaw] {
        self.view().range_zones
    }

    #[inline]
    pub fn tstrides(&self) -> &[TStrideRaw] {
        self.view().tstrides
    }

    #[inline]
    pub fn vers(&self) -> &[RowVerRaw] {
        self.view().vers
    }

    #[inline]
    pub fn out_col_digests(&self, ncols: usize) -> Option<&[CTransformColDigest]> {
        self.cols_view(ncols).out_col_digests
    }

    #[inline]
    pub fn rew_pa_bytes(&self) -> Option<&[u8]> {
        self.view().rew_pa_bytes
    }

    #[inline]
    pub fn rew_pa_hdr(&self) -> Option<&CSiftPreaggSecHdr> {
        self.view().rew_pa_hdr
    }

    #[inline]
    pub fn rew_skip_bytes(&self) -> Option<&[u8]> {
        self.view().rew_skip_bytes
    }

    #[inline]
    pub fn derived_bytes(&self) -> Option<&[u8]> {
        self.view().derived_bytes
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
    pub fn view(&self) -> HybridCtxView<'_> {
        // SAFETY: `range_types` is null or points to `spec.ncols` OIDs, and `spill_file`
        // is null or points to an open `HostBufFile` for `&self`.
        unsafe {
            HybridCtxView {
                range_types: some_slice(self.range_types, self.ncols()),
                spill_file: opt_ref(self.spill_file),
            }
        }
    }

    #[inline]
    pub fn range_types(&self) -> Option<&[u32]> {
        self.view().range_types
    }

    #[inline]
    pub const fn has_spill_file(&self) -> bool {
        !self.spill_file.is_null()
    }

    #[inline]
    pub fn spill_file(&self) -> Option<&sift_abi::HostBufFile> {
        self.view().spill_file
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
