//! C-ABI mirrors of PAG2 structures (`src/col/f2/preagg/{v2.h,v2_soa.h}`) and
//! lossless converters into `sift_f2_preagg` safe types.

use core::slice;

use sift_f2_preagg::soa::prune::DimBound;
use sift_f2_preagg::soa::prune::PreaggReadSpec;
use sift_f2_preagg::soa::prune::SoaBlockMeta;
use sift_f2_preagg::wire::{
    PreaggCubeDesc, PreaggMeasure, SIFT_PAG_ENUM_SLOTS, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM,
    SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST,
    SIFT_PREAGG_MAX_MEAS,
};

/// C-ABI mirror of `SiftPreaggCubeDesc` in `src/col/f2/preagg/v2.h` (152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggCubeDesc {
    pub ndims: u8,
    pub nmeasures: u8,
    pub ndistinct: u8,
    pub flags: u8,
    pub gran_dir_off: u32,
    pub cells_off: u64,
    pub dim_leaf: [u16; SIFT_PREAGG_MAX_DIMS],
    pub dim_kind: [u8; SIFT_PREAGG_MAX_DIMS],
    pub meas_kind: [u8; SIFT_PREAGG_MAX_MEAS],
    pub meas_leaf: [u16; SIFT_PREAGG_MAX_MEAS],
    pub dist_leaf: [u16; SIFT_PREAGG_MAX_DIST],
    pub max_groups_per_gran: u32,
    pub bin_meas: u8,
    pub nsketches: u8,
    pub enum_leaf: u16,
    pub bin_cut: [f64; 2],
}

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

impl SiftPreaggCubeDesc {
    #[inline]
    pub fn to_rust(&self) -> PreaggCubeDesc {
        PreaggCubeDesc {
            ndims: self.ndims,
            nmeasures: self.nmeasures,
            ndistinct: self.ndistinct,
            flags: self.flags,
            gran_dir_off: self.gran_dir_off,
            cells_off: self.cells_off,
            dim_leaf: self.dim_leaf,
            dim_kind: self.dim_kind,
            meas_kind: self.meas_kind,
            meas_leaf: self.meas_leaf,
            dist_leaf: self.dist_leaf,
            max_groups_per_gran: self.max_groups_per_gran,
            bin_meas: self.bin_meas,
            nsketches: self.nsketches,
            enum_leaf: self.enum_leaf,
            bin_cut: self.bin_cut,
        }
    }

    #[inline]
    pub const fn bins_size(&self) -> u32 {
        if self.bin_meas != 0 { 24 } else { 0 }
    }

    #[inline]
    pub const fn enum_size(&self) -> u32 {
        let e = if (self.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
            48u32
        } else {
            0
        };
        let nn = if (self.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
            (SIFT_PAG_ENUM_SLOTS as u32) * 4
        } else {
            0
        };
        e + nn
    }

    #[inline]
    pub const fn fact_size(&self) -> u32 {
        if (self.flags & SIFT_PCUBE_PER_FACT) != 0 {
            8 + (self.nmeasures as u32) * 48 + self.bins_size() + self.enum_size()
        } else {
            0
        }
    }

    #[inline]
    pub const fn cell_ndist(&self) -> u32 {
        (self.ndistinct as u32)
            * if self.bin_meas != 0 {
                (SIFT_PAG_NBINS as u32) + 1
            } else {
                1
            }
    }

    #[inline]
    pub const fn cell_size(&self) -> u32 {
        144 + (self.nmeasures as u32) * 48
            + self.bins_size()
            + self.fact_size()
            + self.cell_ndist() * 8
            + (self.nsketches as u32) * 8
    }

    #[inline]
    pub const fn refs_offset(&self) -> usize {
        (self.cell_size() - (self.cell_ndist() + self.nsketches as u32) * 8) as usize
    }
}

impl From<SiftPreaggMeasure> for PreaggMeasure {
    #[inline]
    fn from(m: SiftPreaggMeasure) -> Self {
        Self {
            count_nonnull: m.count_nonnull,
            flags: m.flags,
            scale_or_special: m.scale_or_special,
            words: m.words,
        }
    }
}

impl From<PreaggMeasure> for SiftPreaggMeasure {
    #[inline]
    fn from(m: PreaggMeasure) -> Self {
        Self {
            count_nonnull: m.count_nonnull,
            flags: m.flags,
            scale_or_special: m.scale_or_special,
            words: m.words,
        }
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

/// Converts a C `SiftPreaggReadSpec` into a safe `PreaggReadSpec`.
///
/// # Safety
/// For each active dimension `d` in `spec.bound_mask`, if `nspans > 0` and
/// `span_lo`/`span_hi` are non-null, they must be valid for `nspans` `i64`s.
pub unsafe fn read_spec_to_rust(spec: &SiftPreaggReadSpec) -> PreaggReadSpec {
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
            // SAFETY: caller guarantees `span_lo` and `span_hi` hold `nspans` i64s.
            // SAFETY: caller guarantees `span_hi` holds `nspans` i64s.
            let (lo, hi) = unsafe {
                (
                    slice::from_raw_parts(cb.span_lo, n),
                    slice::from_raw_parts(cb.span_hi, n),
                )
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
