//! C-ABI FFI export for Format 1 cardinality statistics view construction
//! (`src/agg/cost/card_est.h`), replacing pure logic of `src/col/f1_engine/store_card.c`.

use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::align::align8;
use sift_abi::ffi::CSiftCardZone;
use sift_abi::pg::NAMEDATALEN;

use crate::am_table_ffi::host_helpers::host_alloc;

const SIFT_COLSRC_MAX_LEAVES: usize = 128;
const SIFT_CARD_SAMPLE_GRANULES: u32 = 64;
const SIFT_CARD_MCV_MAX: usize = 16;
const SIFT_CARD_HIST_BUCKETS: usize = 16;

const SCL_SCALAR: c_int = 0;
const SCV_I32: c_int = 0;
const SCV_I64: c_int = 1;
const SCV_F64: c_int = 2;
const SCV_CODE: c_int = 3;

const SIFT_CSTAT_HAS_RANGE: u16 = 1 << 0;
const SIFT_CSTAT_HAS_NDV: u16 = 1 << 1;
const SIFT_CSTAT_HAS_MEAN: u16 = 1 << 5;
const SIFT_CSTAT_HAS_SKIP: u16 = 1 << 7;

/// C-ABI mirror of `SiftSrcLeaf` (`src/col/f1/src_meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcLeafC {
    pub id: c_int,
    pub attno: c_int,
    pub parent: c_int,
    pub kind: c_int,
    pub vtype: c_int,
    pub typid: u32,
    pub shape: c_int,
    pub wtypid: u32,
    pub wide: bool,
    pub arrhead: bool,
    pub noimage: bool,
    pub arrlen: c_int,
    pub scale: c_int,
    pub lossy: bool,
    pub astext: bool,
    pub scope: bool,
    pub path: *mut c_void,
    pub name: [c_char; NAMEDATALEN],
    pub colpath: *const c_char,
}

/// C-ABI mirror of `SiftSrcLayout` (`src/col/f1/src_meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcLayoutC {
    pub heapoid: u32,
    pub is_table: bool,
    pub natts: c_int,
    pub attexprs: *mut c_void,
    pub attalias: *mut c_void,
    pub nleaves: c_int,
    pub leaf: *mut SiftSrcLeafC,
}

/// C-ABI mirror of `SiftSrcStats` (`src/col/f1/src_meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcStatsC {
    pub nrows: f64,
    pub nunits: f64,
    pub bytes: f64,
    pub keyed_frac: f64,
    pub allvisible_frac: f64,
    pub row_frac: f64,
    pub exact_frac: f64,
    pub scope: bool,
    pub ndistinct: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub null_frac: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub min: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub max: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub set_cover: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub set_keys: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub head_cover: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub gord_cover: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub gord_free: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub gord_coll: [u32; SIFT_COLSRC_MAX_LEAVES],
    pub gord_bygroup: [bool; SIFT_COLSRC_MAX_LEAVES],
    pub gord_group: [c_int; SIFT_COLSRC_MAX_LEAVES],
    pub elems_per_row: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub unheld_rows: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub ovf: [bool; SIFT_COLSRC_MAX_LEAVES],
    pub jnull: [bool; SIFT_COLSRC_MAX_LEAVES],
    pub rootless: [f64; SIFT_COLSRC_MAX_LEAVES],
    pub nokinds: [bool; SIFT_COLSRC_MAX_LEAVES],
}

/// C-ABI mirror of `SiftColZones` (`src/col/api/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColZonesC {
    pub ncols: c_int,
    pub n: u32,
    pub units: u64,
    pub seen: u64,
    pub stride: u64,
    pub lo: *mut *mut i64,
    pub hi: *mut *mut i64,
}

/// C-ABI mirror of `SiftCardMcv` (`src/agg/cost/card_est.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCardMcvC {
    pub val_or_hash: u64,
    pub freq: f32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftColCardStats` (`src/agg/cost/card_est.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColCardStatsC {
    pub col: u16,
    pub flags: u16,
    pub n_hist: u8,
    pub n_mcv: u8,
    pub pad: [u8; 2],
    pub total_rows: u64,
    pub null_rows: u64,
    pub key_present_rows: u64,
    pub unheld_rows: u64,
    pub ndv_est: f64,
    pub avg_comp_bytes_row: f64,
    pub avg_dec_bytes_row: f64,
    pub zone_overlap_ratio: f64,
    pub zone_monotonicity: f64,
    pub min_i64: i64,
    pub max_i64: i64,
    pub skip_cover: f64,
    pub skip_keys: f64,
    pub mean: f64,
    pub hist_bounds: [i64; SIFT_CARD_HIST_BUCKETS + 1],
    pub mcvs: [SiftCardMcvC; SIFT_CARD_MCV_MAX],
}

impl Default for SiftColCardStatsC {
    fn default() -> Self {
        // SAFETY: all-zero is valid for plain C struct `SiftColCardStatsC`.
        unsafe { core::mem::zeroed() }
    }
}

/// C-ABI mirror of `SiftSampleGranule` (`src/agg/cost/card_est.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSampleGranuleC {
    pub part_idx: u32,
    pub nrows: u16,
    pub pad: u16,
    pub weight: f32,
    pub pad2: u32,
    pub tid_min: u64,
    pub tid_max: u64,
}

/// C-ABI mirror of `SiftCardStatsView` (`src/agg/cost/card_est.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCardStatsViewC {
    pub total_live_rows: u64,
    pub total_granules: u64,
    pub total_bytes: u64,
    pub ncols: u32,
    pub nparts: u32,
    pub nfiles: u32,
    pub n_sample: u32,
    pub has_l0: bool,
    pub rows_from_pg: bool,
    pub cols: *const SiftColCardStatsC,
    pub parts: *const c_void,
    pub sample: *const SiftSampleGranuleC,
    pub sample_zones: *const CSiftCardZone,
    pub col_zones: *const *const CSiftCardZone,
    pub ensure_col: Option<unsafe extern "C" fn(*const SiftCardStatsViewC, u32)>,
    pub scope: *const c_void,
    pub n_scope: u32,
    pub scope_total_rows: u64,
    pub joints: *const c_void,
    pub n_joints: u32,
}

fn value_bits(l: &SiftSrcLeafC, st: &SiftSrcStatsC) -> f64 {
    let i = l.id as usize;
    if l.kind != SCL_SCALAR {
        return 8.0;
    }
    if l.vtype == SCV_F64 {
        return 64.0;
    }
    if l.vtype == SCV_CODE {
        return st.ndistinct[i].max(2.0).log2().ceil().max(1.0);
    }
    if st.max[i] > st.min[i] {
        return (st.max[i] - st.min[i] + 2.0).log2().ceil().max(1.0);
    }
    if l.vtype == SCV_I32 { 32.0 } else { 64.0 }
}

fn has_range(l: &SiftSrcLeafC, st: &SiftSrcStatsC) -> bool {
    let i = l.id as usize;
    if l.kind != SCL_SCALAR {
        return st.max[i] > 0.0;
    }
    !l.wide && (l.vtype == SCV_I32 || l.vtype == SCV_I64) && st.max[i] > st.min[i]
}

fn leaf_bytes(leaves: &[SiftSrcLeafC], st: &SiftSrcStatsC) -> Vec<f64> {
    let mut per_row = vec![0.0f64; leaves.len()];
    let mut total = 0.0f64;
    for (i, l) in leaves.iter().enumerate() {
        let per = if l.parent >= 0 {
            st.elems_per_row[l.parent as usize].max(1.0)
        } else {
            1.0
        };
        per_row[i] = value_bits(l, st) / 8.0 * per;
        total += per_row[i];
    }
    if total > 0.0 && st.bytes > 0.0 && st.nrows > 0.0 {
        for v in &mut per_row {
            *v = (*v * st.bytes / st.nrows / total).min(*v);
        }
    }
    per_row
}

unsafe fn zone_overlap(
    l: &SiftSrcLeafC,
    st: &SiftSrcStatsC,
    z: &SiftColZonesC,
    nsample: u32,
) -> f64 {
    let i = l.id as usize;
    if nsample == 0 || z.lo.is_null() || z.hi.is_null() || !has_range(l, st) {
        return 1.0;
    }
    // SAFETY: `i < z.ncols`.
    let (lo_ptr, hi_ptr) = unsafe { (*z.lo.add(i), *z.hi.add(i)) };
    if lo_ptr.is_null() || hi_ptr.is_null() {
        return 1.0;
    }
    let mut span = 0.0f64;
    let mut used = 0u32;
    for g in 0..nsample {
        let k = ((u64::from(g) * u64::from(z.n)) / u64::from(nsample)) as usize;
        // SAFETY: `k < z.n`.
        let (zlo, zhi) = unsafe { (*lo_ptr.add(k), *hi_ptr.add(k)) };
        if zlo <= zhi {
            span += (((zhi as f64) - (zlo as f64)) / (st.max[i] - st.min[i])).min(1.0);
            used += 1;
        }
    }
    if used > 0 {
        span / f64::from(used)
    } else {
        1.0
    }
}

fn leaf_stats(
    l: &SiftSrcLeafC,
    st: &SiftSrcStatsC,
    rows: f64,
    bytes_row: f64,
    overlap: f64,
) -> SiftColCardStatsC {
    let i = l.id as usize;
    let vals = if l.parent >= 0 {
        rows * st.elems_per_row[l.parent as usize].max(1.0)
    } else {
        rows
    };
    let mut cs = SiftColCardStatsC {
        col: i as u16,
        total_rows: vals as u64,
        null_rows: (st.null_frac[i] * vals) as u64,
        avg_comp_bytes_row: bytes_row,
        avg_dec_bytes_row: bytes_row.max(8.0),
        zone_overlap_ratio: overlap,
        unheld_rows: st.unheld_rows[i] as u64,
        ..SiftColCardStatsC::default()
    };
    if l.kind == SCL_SCALAR && st.ndistinct[i] > 0.0 {
        cs.flags |= SIFT_CSTAT_HAS_NDV;
        cs.ndv_est = st.ndistinct[i];
    }
    if l.kind != SCL_SCALAR && st.null_frac[i] < 1.0 {
        cs.flags |= SIFT_CSTAT_HAS_MEAN;
        cs.mean = st.elems_per_row[i] / (1.0 - st.null_frac[i]);
    }
    if st.set_cover[i] > 0.0 {
        cs.flags |= SIFT_CSTAT_HAS_SKIP;
        cs.skip_cover = st.set_cover[i];
        cs.skip_keys = st.set_keys[i];
    }
    if has_range(l, st) {
        cs.flags |= SIFT_CSTAT_HAS_RANGE;
        cs.min_i64 = st.min[i] as i64;
        cs.max_i64 = st.max[i] as i64;
    }
    cs
}

unsafe fn sample_zone(
    l: &SiftSrcLeafC,
    st: &SiftSrcStatsC,
    z: &SiftColZonesC,
    k: usize,
    unit_rows: u32,
) -> CSiftCardZone {
    let i = l.id as usize;
    let nulls = (st.null_frac[i] * f64::from(unit_rows)) as u32;
    if z.lo.is_null() || z.hi.is_null() || l.wide {
        return CSiftCardZone {
            min: i64::MIN,
            max: i64::MAX,
            nnull: nulls,
            flags: 0,
        };
    }
    // SAFETY: `i < z.ncols`.
    let (lo_ptr, hi_ptr) = unsafe { (*z.lo.add(i), *z.hi.add(i)) };
    if lo_ptr.is_null() || hi_ptr.is_null() {
        return CSiftCardZone {
            min: i64::MIN,
            max: i64::MAX,
            nnull: nulls,
            flags: 0,
        };
    }
    // SAFETY: `k < z.n`.
    let (zlo, zhi) = unsafe { (*lo_ptr.add(k), *hi_ptr.add(k)) };
    if zlo > zhi {
        return CSiftCardZone {
            min: i64::MIN,
            max: i64::MAX,
            nnull: unit_rows,
            flags: 0,
        };
    }
    if zlo == i64::MIN && zhi == i64::MAX && has_range(l, st) {
        return CSiftCardZone {
            min: st.min[i] as i64,
            max: st.max[i] as i64,
            nnull: nulls,
            flags: 0,
        };
    }
    CSiftCardZone {
        min: zlo,
        max: zhi,
        nnull: nulls,
        flags: 0,
    }
}

/// Builds a `SiftCardStatsView` in `CurrentMemoryContext` from Format 1 layout, stats, and zones.
///
/// # Safety
/// `lay`, `st`, and `z` must be valid pointers per `src/col/f1_engine/store_card.c`.
pub unsafe extern "C" fn sift_rs_f1_card_view(
    lay: *const SiftSrcLayoutC,
    st: *const SiftSrcStatsC,
    z: *const SiftColZonesC,
) -> *const SiftCardStatsViewC {
    if lay.is_null() || st.is_null() || z.is_null() {
        return ptr::null();
    }
    // SAFETY: caller guarantees valid `lay`, `st`, and `z`.
    let (lr, sr, zr) = unsafe { (&*lay, &*st, &*z) };
    let nleaves = lr.nleaves.max(0) as usize;
    // SAFETY: `lr.leaf` holds `nleaves` entries.
    let leaves = unsafe { opt_slice(lr.leaf, nleaves) };
    let nsample = zr.n.min(SIFT_CARD_SAMPLE_GRANULES);
    let rows = sr.nrows.max(1.0);
    let unit_rows = (rows / sr.nunits.max(1.0)).min(f64::from(u16::MAX)) as u32;

    let sz_view = align8(size_of::<SiftCardStatsViewC>());
    let sz_cols = align8(nleaves * size_of::<SiftColCardStatsC>());
    let sz_samp = align8((nsample as usize) * size_of::<SiftSampleGranuleC>());
    let sz_zones = align8(nleaves * (nsample as usize) * size_of::<CSiftCardZone>());
    // SAFETY: allocates zeroed contiguous block in `CurrentMemoryContext`.
    let base = unsafe {
        host_alloc(
            ptr::null_mut(),
            sz_view + sz_cols + sz_samp + sz_zones,
            8,
            true,
        )
    };
    if base.is_null() {
        return ptr::null();
    }
    let v_ptr = base.cast::<SiftCardStatsViewC>();
    // SAFETY: offsets lie within allocated `base`.
    let cols_ptr = unsafe { base.add(sz_view) }.cast::<SiftColCardStatsC>();
    // SAFETY: offsets lie within allocated `base`.
    let samp_ptr = unsafe { base.add(sz_view + sz_cols) }.cast::<SiftSampleGranuleC>();
    // SAFETY: offsets lie within allocated `base`.
    let zones_ptr = unsafe { base.add(sz_view + sz_cols + sz_samp) }.cast::<CSiftCardZone>();

    let bytes = leaf_bytes(leaves, sr);
    // SAFETY: `v_ptr` points to writable `SiftCardStatsViewC`.
    unsafe {
        *v_ptr = SiftCardStatsViewC {
            total_live_rows: rows as u64,
            total_granules: sr.nunits.max(1.0) as u64,
            total_bytes: sr.bytes as u64,
            ncols: nleaves as u32,
            nparts: 0,
            nfiles: 1,
            n_sample: nsample,
            has_l0: false,
            rows_from_pg: true,
            cols: cols_ptr,
            parts: ptr::null(),
            sample: samp_ptr,
            sample_zones: zones_ptr,
            col_zones: ptr::null(),
            ensure_col: None,
            scope: ptr::null(),
            n_scope: 0,
            scope_total_rows: 0,
            joints: ptr::null(),
            n_joints: 0,
        };
    }
    for (i, l) in leaves.iter().enumerate() {
        // SAFETY: `zr` holds valid zone arrays for `l`.
        let ov = unsafe { zone_overlap(l, sr, zr, nsample) };
        // SAFETY: `i < nleaves`.
        unsafe { *cols_ptr.add(i) = leaf_stats(l, sr, rows, bytes[i], ov) };
    }
    for g in 0..nsample {
        let k = ((u64::from(g) * u64::from(zr.n)) / u64::from(nsample)) as usize;
        let denom = f64::from(nsample) * f64::from(unit_rows.max(1));
        // SAFETY: `g < nsample`.
        unsafe {
            *samp_ptr.add(g as usize) = SiftSampleGranuleC {
                part_idx: 0,
                nrows: unit_rows as u16,
                pad: 0,
                weight: (rows / denom) as f32,
                pad2: 0,
                tid_min: 0,
                tid_max: 0,
            };
        }
        for (i, l) in leaves.iter().enumerate() {
            // SAFETY: `k < zr.n` and `i * nsample + g` is within `zones_ptr`.
            let cz = unsafe { sample_zone(l, sr, zr, k, unit_rows) };
            // SAFETY: within `zones_ptr` capacity.
            unsafe { *zones_ptr.add(i * (nsample as usize) + (g as usize)) = cz };
        }
    }
    v_ptr
}
