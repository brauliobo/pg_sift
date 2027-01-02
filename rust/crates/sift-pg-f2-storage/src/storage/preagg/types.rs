use sift_f2_preagg::soa::prune::{DimBound, PreaggReadSpec, SoaBlockMeta};
pub use sift_f2_preagg::wire::PreaggCubeDesc as SiftPreaggCubeDesc;
use sift_f2_preagg::wire::{PreaggMeasure, SIFT_PREAGG_MAX_DIMS};
const _: () = assert!(core::mem::size_of::<SiftPreaggCubeDesc>() == 152);
/// C-ABI mirror of `SiftPreaggGroupHdr` in `src/col/f2/preagg/v2.h` (144 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggGroupHdr {
    pub row_count: u64,
    pub dim_null_mask: u16,
    pub flags: u8,
    pub pad: u8,
    pub pad2: u32,
    pub keys: [i64; SIFT_PREAGG_MAX_DIMS],
}
const _: () = assert!(core::mem::size_of::<SiftPreaggGroupHdr>() == 144);
#[inline]
pub(crate) fn cell_hdr_mut(cell: &mut [u8]) -> &mut SiftPreaggGroupHdr {
    debug_assert!(cell.len() >= core::mem::size_of::<SiftPreaggGroupHdr>());
    // SAFETY: each cell buffer is aligned and at least `size_of::<SiftPreaggGroupHdr>()` bytes.
    unsafe { &mut *cell.as_mut_ptr().cast::<SiftPreaggGroupHdr>() }
}
/// C-ABI mirror of `SiftPreaggMeasure` in `src/col/f2/preagg/v2.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggMeasure {
    pub count_nonnull: u64,
    pub flags: u32,
    pub scale_or_special: u32,
    pub words: [u64; 4],
}
const _: () = assert!(core::mem::size_of::<SiftPreaggMeasure>() == 48);
/// C-ABI mirror of `SiftPreaggDistRef` in `src/col/f2/preagg/v2.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggDistRef {
    pub off: u32,
    pub len: u16,
    pub mode: u8,
    pub count: u8,
}
const _: () = assert!(core::mem::size_of::<SiftPreaggDistRef>() == 8);
/// C-ABI mirror of `SiftPreaggDimBound` in `src/col/f2/journal.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggDimBound {
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub require_nonnull: bool,
    pub require_null: bool,
    pub nspans: u16,
    pub span_lo: *const i64,
    pub span_hi: *const i64,
}
const _: () = assert!(core::mem::size_of::<SiftPreaggDimBound>() == 48);
/// C-ABI mirror of `SiftPreaggReadSpec` in `src/col/f2/journal.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggReadSpec {
    pub dim_mask: u16,
    pub meas_mask: u16,
    pub dist_mask: u64,
    pub sketch_mask: u16,
    pub need_bins: bool,
    pub need_fact: bool,
    pub soa_only: bool,
    pub bound_mask: u16,
    pub dim_bound: [SiftPreaggDimBound; SIFT_PREAGG_MAX_DIMS],
    pub max_stored_work: f64,
    pub cell_work: f64,
    pub budget_exceeded: *mut bool,
    pub slice_wlen: *mut u64,
    pub budget_work: *mut f64,
    pub budget_all_blocks: *mut bool,
}
const _: () = assert!(core::mem::size_of::<SiftPreaggReadSpec>() == 840);
sift_pg_base::from_zeros!(SiftPreaggReadSpec);
impl SiftPreaggReadSpec {
    /// Reports the work that exceeds the budget, and whether it is the work of all blocks.
    ///
    /// # Safety
    /// The output pointers are null or writable.
    pub(crate) fn report_budget(&self, work: f64, all_blocks: bool) {
        // SAFETY: as required of the caller.
        unsafe {
            if let Some(out) = self.budget_work.as_mut() {
                *out = work;
            }
            if let Some(out) = self.budget_all_blocks.as_mut() {
                *out = all_blocks;
            }
        }
    }
    pub(crate) fn set_budget_exceeded(&self, exceeded: bool) {
        // SAFETY: `budget_exceeded` is null or writable.
        if let Some(out) = unsafe { self.budget_exceeded.as_mut() } {
            *out = exceeded;
        }
    }
}
/// C-ABI mirror of `SiftPreaggSoaBlockMeta` in `src/col/f2/journal.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggSoaBlockMeta {
    pub ncells: u32,
    pub block_off: u32,
    pub block_len: u32,
    pub has_null_mask: u16,
    pub all_null_mask: u16,
    pub lead_bloom: u64,
    pub nlead_keys: u32,
    pub seek_off: u32,
    pub seek_len: u32,
    pub has_lead_bloom: bool,
    pub min_key: [i64; SIFT_PREAGG_MAX_DIMS],
    pub max_key: [i64; SIFT_PREAGG_MAX_DIMS],
}
const _: () = assert!(core::mem::size_of::<SiftPreaggSoaBlockMeta>() == 296);
impl From<SiftPreaggMeasure> for PreaggMeasure {
    #[inline]
    fn from(m: SiftPreaggMeasure) -> Self {
        Self { count_nonnull: m.count_nonnull, flags: m.flags, scale_or_special: m.scale_or_special, words: m.words }
    }
}
impl From<PreaggMeasure> for SiftPreaggMeasure {
    #[inline]
    fn from(m: PreaggMeasure) -> Self {
        Self { count_nonnull: m.count_nonnull, flags: m.flags, scale_or_special: m.scale_or_special, words: m.words }
    }
}
impl From<&SiftPreaggSoaBlockMeta> for SoaBlockMeta {
    #[inline]
    fn from(b: &SiftPreaggSoaBlockMeta) -> Self {
        Self {
            ncells: b.ncells,
            block_off: b.block_off,
            block_len: b.block_len,
            has_null_mask: b.has_null_mask,
            all_null_mask: b.all_null_mask,
            lead_bloom: b.lead_bloom,
            nlead_keys: b.nlead_keys,
            seek_off: b.seek_off,
            seek_len: b.seek_len,
            has_lead_bloom: b.has_lead_bloom,
            min_key: b.min_key,
            max_key: b.max_key,
        }
    }
}
impl From<SoaBlockMeta> for SiftPreaggSoaBlockMeta {
    #[inline]
    fn from(b: SoaBlockMeta) -> Self {
        Self {
            ncells: b.ncells,
            block_off: b.block_off,
            block_len: b.block_len,
            has_null_mask: b.has_null_mask,
            all_null_mask: b.all_null_mask,
            lead_bloom: b.lead_bloom,
            nlead_keys: b.nlead_keys,
            seek_off: b.seek_off,
            seek_len: b.seek_len,
            has_lead_bloom: b.has_lead_bloom,
            min_key: b.min_key,
            max_key: b.max_key,
        }
    }
}
pub fn read_spec_to_rust(spec: &SiftPreaggReadSpec) -> PreaggReadSpec {
    let mut out = PreaggReadSpec {
        dim_mask: spec.dim_mask,
        meas_mask: spec.meas_mask,
        dist_mask: spec.dist_mask,
        sketch_mask: spec.sketch_mask,
        need_bins: spec.need_bins,
        need_fact: spec.need_fact,
        soa_only: spec.soa_only,
        bound_mask: spec.bound_mask,
        dim_bound: core::array::from_fn(|_| DimBound::default()),
        max_stored_work: spec.max_stored_work,
        cell_work: spec.cell_work,
    };
    for d in 0..SIFT_PREAGG_MAX_DIMS {
        if (spec.bound_mask & (1u16 << d)) == 0 {
            continue;
        }
        let cb = &spec.dim_bound[d];
        let spans = if cb.nspans > 0 && !cb.span_lo.is_null() && !cb.span_hi.is_null() {
            let n = usize::from(cb.nspans);
            let (lo, hi) = unsafe {
                (sift_pg_base::guard::opt_slice(cb.span_lo, n), sift_pg_base::guard::opt_slice(cb.span_hi, n))
            };
            lo.iter().copied().zip(hi.iter().copied()).collect()
        } else {
            Vec::new()
        };
        out.dim_bound[d] = DimBound {
            has_lo: cb.has_lo,
            has_hi: cb.has_hi,
            lo: cb.lo,
            hi: cb.hi,
            require_nonnull: cb.require_nonnull,
            require_null: cb.require_null,
            spans,
        };
    }
    out
}
