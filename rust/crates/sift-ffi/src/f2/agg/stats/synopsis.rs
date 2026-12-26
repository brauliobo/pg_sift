//! C-ABI FFI cutover for `src/col/f2/agg/synopsis.c` (`col/f2/agg/synopsis.h`):
//! Format 2.5 optional Block 0 planner cardinality synopsis (`SIFT_F25_COL_SYNOPSIS`).

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_syn_alloc_view, sift_f2e_pg_syn_build_view, sift_f2e_pg_syn_can_refresh,
    sift_f2e_pg_syn_finish_build, sift_f2e_pg_syn_plan_info, sift_f2e_pg_syn_publish_wire,
    sift_f2e_pg_syn_read_inline_only, sift_f2e_pg_syn_read_tail, sift_f2e_pg_syn_read_tail_inline,
};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use crate::f2e_f2agg_ffi::card_mstats::{CSiftCardJoint, CSiftColCardStats, SIFT_CARD_JOINT_MAX};
use sift_abi::format::SIFT_F2_FMT_2_4;

pub const SIFT_COL_SYNOPSIS_MAGIC: u32 = 0x4350_5359;
pub const SIFT_COL_SYNOPSIS_VERSION: u16 = 1;
pub const SIFT_COL_SYNOPSIS_MAX_COLS: usize = 64;

pub use crate::f2::agg::consts::SIFT_CSYN_ALL_PARTS;
pub const SIFT_CSYN_HAS_PREAGG: u16 = 1 << 1;

const SIFT_F25_COL_SYNOPSIS: u64 = 1u64 << 60;
use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_PAGE_PAYLOAD;

use crate::f2::agg::consts::SIFT_CSTAT_HAS_HIST;
use crate::f2::agg::consts::SIFT_CSTAT_HAS_MCV;
use crate::f2::agg::consts::SIFT_CSTAT_HIST_REST;

/// C-ABI mirror of `SiftColPlanSynopsisHdr` (`src/col/f2/agg/synopsis.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColPlanSynopsisHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub njoints: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub manifest_version: u64,
    pub schema_hash: u32,
    pub nfiles: u32,
    pub total_live_rows: u64,
    pub total_granules: u64,
    pub column_bytes: u64,
    pub reserved: u64,
}

/// C-ABI mirror of `SiftColPlanSynopsisCol` (`src/col/f2/agg/synopsis.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColPlanSynopsisCol {
    pub flags: u16,
    pub pad0: u16,
    pub ndv_est: f32,
    pub avg_comp_bytes_row: f32,
    pub zone_overlap_ratio: f32,
    pub zone_monotonicity: f32,
    pub null_frac: f32,
    pub key_present_frac: f32,
    pub unheld_frac: f32,
    pub skip_cover: f32,
    pub skip_keys: f32,
    pub mean: f32,
    pub pad1: u32,
    pub min_i64: i64,
    pub max_i64: i64,
}

/// C-ABI mirror of `SiftColPlanSynopsis` (`src/col/f2/agg/synopsis.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColPlanSynopsis {
    pub hdr: CSiftColPlanSynopsisHdr,
    pub cols: [CSiftColPlanSynopsisCol; SIFT_COL_SYNOPSIS_MAX_COLS],
    pub joints: [CSiftCardJoint; SIFT_CARD_JOINT_MAX],
}

impl Default for CSiftColPlanSynopsis {
    fn default() -> Self {
        Self {
            hdr: CSiftColPlanSynopsisHdr::default(),
            cols: [CSiftColPlanSynopsisCol::default(); SIFT_COL_SYNOPSIS_MAX_COLS],
            joints: [CSiftCardJoint::default(); SIFT_CARD_JOINT_MAX],
        }
    }
}

/// C-ABI mirror of `SiftCardPartition` (`src/agg/cost/card_est.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCardPartition {
    pub rows: u64,
    pub lo: i64,
    pub hi: i64,
}

/// Extracted `SiftColMetaPageData` fields used by `synopsis.rs`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSynMetaInfo {
    pub compat_flags: u64,
    pub format_minor: u16,
    pub manifest_version: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub nscopes: u32,
    pub npartitions: u32,
}

/// Extracted `SiftPlanSnapshot` fields used by `synopsis.rs`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSynPlanInfo {
    pub manifest_version: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub npartitions: c_int,
    pub total_parts: u32,
    pub partitions: *const c_void,
}

/// Extracted `F2CardView` fields for building a synopsis.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSynBuiltView {
    pub ok: bool,
    pub all_parts: bool,
    pub ncols: u32,
    pub nfiles: u32,
    pub n_joints: u32,
    pub total_live_rows: u64,
    pub total_granules: u64,
    pub total_bytes: u64,
    pub plan_total_bytes: u64,
    pub manifest_version: u64,
    pub schema_hash: u32,
    pub cols: *const CSiftColCardStats,
    pub joints: *const CSiftCardJoint,
    pub scratch: *mut c_void,
    pub old_cx: *mut c_void,
}

impl Default for CSynBuiltView {
    fn default() -> Self {
        Self {
            ok: false,
            all_parts: false,
            ncols: 0,
            nfiles: 0,
            n_joints: 0,
            total_live_rows: 0,
            total_granules: 0,
            total_bytes: 0,
            plan_total_bytes: 0,
            manifest_version: 0,
            schema_hash: 0,
            cols: ptr::null(),
            joints: ptr::null(),
            scratch: ptr::null_mut(),
            old_cx: ptr::null_mut(),
        }
    }
}

unsafe extern "C" {
    fn sift_crc32c(data: *const c_void, len: usize) -> u32;

}

#[inline]
const fn synopsis_bytes(ncols: u16, njoints: u16) -> usize {
    size_of::<CSiftColPlanSynopsisHdr>()
        + (ncols as usize) * size_of::<CSiftColPlanSynopsisCol>()
        + (njoints as usize) * size_of::<CSiftCardJoint>()
}

#[inline]
fn safe_frac(num: u64, den: u64) -> f32 {
    if den == 0 {
        return 0.0;
    }
    ((num as f64) / (den as f64)).min(1.0) as f32
}

#[inline]
fn frac_rows(frac: f32, total: u64) -> u64 {
    if frac <= 0.0 || total == 0 {
        return 0;
    }
    if frac >= 1.0 {
        return total;
    }
    (((frac as f64) * (total as f64) + 0.5) as u64).min(total)
}

unsafe fn decode_with_meta(
    mi: &CSynMetaInfo,
    tail: *const c_void,
    tail_len: usize,
    schema_hash: u32,
    ncols: u32,
    out: *mut CSiftColPlanSynopsis,
) -> bool {
    // SAFETY: `out` is valid writable memory.
    unsafe { ptr::write_bytes(out, 0, 1) };
    if (mi.compat_flags & SIFT_F25_COL_SYNOPSIS) == 0
        || tail.is_null()
        || tail_len < size_of::<CSiftColPlanSynopsisHdr>()
    {
        return false;
    }
    let mut hdr = CSiftColPlanSynopsisHdr::default();
    // SAFETY: `tail_len >= size_of::<CSiftColPlanSynopsisHdr>()`.
    unsafe {
        ptr::copy_nonoverlapping(
            tail.cast::<u8>(),
            (&mut hdr as *mut CSiftColPlanSynopsisHdr).cast::<u8>(),
            size_of::<CSiftColPlanSynopsisHdr>(),
        );
    }
    if hdr.magic != SIFT_COL_SYNOPSIS_MAGIC
        || hdr.version != SIFT_COL_SYNOPSIS_VERSION
        || hdr.ncols == 0
        || (hdr.ncols as usize) > SIFT_COL_SYNOPSIS_MAX_COLS
        || (hdr.njoints as usize) > SIFT_CARD_JOINT_MAX
        || hdr.manifest_version == 0
        || hdr.manifest_version > mi.manifest_version
        || (schema_hash != 0 && hdr.schema_hash != schema_hash)
        || (ncols != 0 && u32::from(hdr.ncols) != ncols)
    {
        return false;
    }
    let expected = synopsis_bytes(hdr.ncols, hdr.njoints);
    if tail_len != expected {
        return false;
    }
    let crc_from = offset_of!(CSiftColPlanSynopsisHdr, manifest_version);
    // SAFETY: `tail` has `tail_len >= crc_from` bytes.
    let crc = unsafe {
        sift_crc32c(
            tail.cast::<u8>().add(crc_from).cast::<c_void>(),
            tail_len - crc_from,
        )
    };
    if crc != hdr.crc32c {
        return false;
    }
    // SAFETY: `out` is valid and `tail` has `expected` bytes.
    unsafe {
        (*out).hdr = hdr;
        let mut p = tail.cast::<u8>().add(size_of::<CSiftColPlanSynopsisHdr>());
        let col_bytes = (hdr.ncols as usize) * size_of::<CSiftColPlanSynopsisCol>();
        ptr::copy_nonoverlapping(p, (*out).cols.as_mut_ptr().cast::<u8>(), col_bytes);
        p = p.add(col_bytes);
        if hdr.njoints > 0 {
            let j_bytes = (hdr.njoints as usize) * size_of::<CSiftCardJoint>();
            ptr::copy_nonoverlapping(p, (*out).joints.as_mut_ptr().cast::<u8>(), j_bytes);
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
unsafe fn materialize_synopsis_view(
    rel: *mut c_void,
    syn: &CSiftColPlanSynopsis,
    parts: *const c_void,
    npartitions: c_int,
    live: u64,
    ncols: u32,
    timed: bool,
    has_l0: bool,
    is_table: bool,
    card_cx: *mut c_void,
) -> *mut c_void {
    let (mut cols_ptr, mut col_loaded_ptr, mut parts_ptr, mut joints_dst) = (
        ptr::null_mut::<CSiftColCardStats>(),
        ptr::null_mut::<u8>(),
        ptr::null_mut::<CSiftCardPartition>(),
        ptr::null_mut::<CSiftCardJoint>(),
    );
    // SAFETY: allocates `F2CardView` in `card_cx` and initializes header fields.
    let v = unsafe {
        sift_f2e_pg_syn_alloc_view(
            rel,
            syn,
            parts,
            npartitions,
            live,
            ncols,
            timed,
            has_l0,
            is_table,
            card_cx,
            &mut cols_ptr,
            &mut col_loaded_ptr,
            &mut parts_ptr,
            &mut joints_dst,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
    if v.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: populates partition entries and joints + per-column stats.
    unsafe {
        if npartitions > 0 {
            let pents = core::slice::from_raw_parts(
                parts.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry>(),
                npartitions as usize,
            );
            for (i, e) in pents.iter().enumerate() {
                let pt = timed
                    && crate::f2e_f2agg_ffi::partentry_l0_blk(e) == u32::MAX
                    && (e.flags & 4) != 0;
                *parts_ptr.add(i) = CSiftCardPartition {
                    rows: e.total_rows.saturating_sub(e.total_dead),
                    lo: if pt { e.time_min[0] } else { i64::MIN },
                    hi: if pt { e.time_max[0] } else { i64::MAX },
                };
            }
        }
        if syn.hdr.njoints > 0 && !joints_dst.is_null() {
            ptr::copy_nonoverlapping(syn.joints.as_ptr(), joints_dst, syn.hdr.njoints as usize);
        }
        for c in 0..(ncols as usize) {
            let sc = &syn.cols[c];
            let cs = &mut *cols_ptr.add(c);
            cs.col = c as u16;
            cs.flags = sc.flags;
            cs.total_rows = live;
            cs.null_rows = frac_rows(sc.null_frac, live);
            cs.key_present_rows = frac_rows(sc.key_present_frac, live);
            cs.unheld_rows = frac_rows(sc.unheld_frac, live);
            cs.ndv_est = f64::from(sc.ndv_est);
            cs.avg_comp_bytes_row = f64::from(sc.avg_comp_bytes_row);
            cs.avg_dec_bytes_row = cs.avg_comp_bytes_row.max(8.0);
            cs.zone_overlap_ratio = f64::from(sc.zone_overlap_ratio);
            cs.zone_monotonicity = f64::from(sc.zone_monotonicity);
            cs.min_i64 = sc.min_i64;
            cs.max_i64 = sc.max_i64;
            cs.skip_cover = f64::from(sc.skip_cover);
            cs.skip_keys = f64::from(sc.skip_keys);
            cs.mean = f64::from(sc.mean);
            *col_loaded_ptr.add(c) = 1;
        }
    }
    v
}

#[allow(clippy::too_many_arguments)]
unsafe fn load_inline_col_synopsis(
    rel: *mut c_void,
    schema_hash: u32,
    ncols: u32,
    require_zero_dead: bool,
    require_zero_scopes: bool,
    syn: &mut CSiftColPlanSynopsis,
    ents_out: Option<&mut *mut c_void>,
    nents_out: Option<&mut c_int>,
    total_parts_out: Option<&mut u32>,
    has_l0_out: Option<&mut bool>,
    live_out: Option<&mut u64>,
) -> bool {
    let mut raw = [0u8; SIFT_PAGE_PAYLOAD];
    let mut tlen = 0usize;
    let mut ents: *mut c_void = ptr::null_mut();
    let mut nents: c_int = 0;
    let mut mi = CSynMetaInfo::default();
    // SAFETY: reads metapage tail and inline partition entries.
    unsafe {
        sift_f2e_pg_syn_read_tail_inline(
            rel,
            &mut ents,
            &mut nents,
            raw.as_mut_ptr(),
            raw.len(),
            &mut tlen,
            &mut mi,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        );
    }
    let live = mi.total_rows.saturating_sub(mi.total_dead);
    // SAFETY: `raw` holds `tlen` bytes from the metapage tail.
    let decoded = unsafe {
        tlen > 0
            && decode_with_meta(
                &mi,
                raw.as_ptr().cast::<c_void>(),
                tlen,
                schema_hash,
                ncols,
                syn,
            )
    };
    if nents <= 0
        || ents.is_null()
        || (require_zero_dead && mi.total_dead != 0)
        || (require_zero_scopes && mi.nscopes != 0)
        || !decoded
    {
        if !ents.is_null() {
            // SAFETY: frees `ents`.
            unsafe { crate::f2e_f2agg_ffi::host_free_ptr(ents) };
        }
        return false;
    }
    let mut total_parts = 0u32;
    let mut has_l0 = false;
    if !ents.is_null() && nents > 0 {
        // SAFETY: `ents` holds `nents` valid `CSiftPartitionEntry` items.
        let sl = unsafe {
            core::slice::from_raw_parts(
                ents.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry>(),
                nents as usize,
            )
        };
        for e in sl {
            total_parts = total_parts.wrapping_add(e.nparts);
            if e.l0_count > 0 || crate::f2e_f2agg_ffi::partentry_l0_blk(e) != u32::MAX {
                has_l0 = true;
            }
        }
    }
    if syn.hdr.nfiles != total_parts || syn.hdr.total_live_rows != live {
        // SAFETY: frees `ents`.
        unsafe { crate::f2e_f2agg_ffi::host_free_ptr(ents) };
        return false;
    }
    if let Some(dst) = ents_out {
        *dst = ents;
    } else {
        // SAFETY: caller doesn't want `ents`.
        unsafe { crate::f2e_f2agg_ffi::host_free_ptr(ents) };
    }
    if let Some(dst) = nents_out {
        *dst = nents;
    }
    if let Some(dst) = total_parts_out {
        *dst = total_parts;
    }
    if let Some(dst) = has_l0_out {
        *dst = has_l0;
    }
    if let Some(dst) = live_out {
        *dst = live;
    }
    true
}

/// Load a planner card view directly from Block 0 inline synopsis metadata.
///
/// # Safety
/// `rel` and `card_cx` must be valid pointers.
pub(crate) unsafe fn synopsis_load_meta_view_impl(
    rel: *mut c_void,
    schema_hash: u32,
    ncols: u32,
    timed: bool,
    is_table: bool,
    card_cx: *mut c_void,
) -> *mut c_void {
    let mut syn = Box::new(CSiftColPlanSynopsis::default());
    let mut ents: *mut c_void = ptr::null_mut();
    let mut nents: c_int = 0;
    let mut total_parts = 0u32;
    let mut has_l0 = false;
    let mut live = 0u64;

    // SAFETY: reads inline synopsis.
    let ok = unsafe {
        load_inline_col_synopsis(
            rel,
            schema_hash,
            ncols,
            false,
            true,
            &mut syn,
            Some(&mut ents),
            Some(&mut nents),
            Some(&mut total_parts),
            Some(&mut has_l0),
            Some(&mut live),
        )
    };
    if !ok {
        return ptr::null_mut();
    }
    let mut v = ptr::null_mut();
    if live > 0 && total_parts >= 4 {
        // SAFETY: materializes view from validated synopsis.
        v = unsafe {
            materialize_synopsis_view(
                rel, &syn, ents, nents, live, ncols, timed, has_l0, is_table, card_cx,
            )
        };
    }
    // SAFETY: frees `ents`.
    unsafe { crate::f2e_f2agg_ffi::host_free_ptr(ents) };
    v
}

unsafe fn load_synopsis_tail(
    rel: *mut c_void,
    plan: *const c_void,
    schema_hash: u32,
    ncols: u32,
) -> Option<(Box<CSiftColPlanSynopsis>, CSynMetaInfo, CSynPlanInfo, u64)> {
    let mut syn = Box::new(CSiftColPlanSynopsis::default());
    let mut raw = [0u8; SIFT_PAGE_PAYLOAD];
    let mut tlen = 0usize;
    let mut mi = CSynMetaInfo::default();
    let mut pi = CSynPlanInfo::default();
    // SAFETY: reads metapage tail and plan fields.
    unsafe {
        sift_f2e_pg_syn_read_tail(
            rel,
            raw.as_mut_ptr(),
            raw.len(),
            &mut tlen,
            &mut mi,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        );
        sift_f2e_pg_syn_plan_info(plan, &mut pi);
    }
    let live = pi.total_rows.saturating_sub(pi.total_dead);
    // SAFETY: `raw` holds `tlen` bytes from the metapage tail.
    let decoded = tlen > 0
        && unsafe {
            decode_with_meta(
                &mi,
                raw.as_ptr().cast::<c_void>(),
                tlen,
                schema_hash,
                ncols,
                &mut *syn,
            )
        };
    decoded.then_some((syn, mi, pi, live))
}

/// Load a planner card view from Block 0 synopsis validated against `plan`.
///
/// # Safety
/// `rel`, `plan`, and `card_cx` must be valid pointers.
pub(crate) unsafe fn synopsis_load_view_impl(
    rel: *mut c_void,
    plan: *const c_void,
    schema_hash: u32,
    ncols: u32,
    timed: bool,
    has_l0: bool,
    is_table: bool,
    card_cx: *mut c_void,
) -> *mut c_void {
    // SAFETY: reads and decodes metapage synopsis tail.
    let Some((syn, mi, pi, live)) = (unsafe { load_synopsis_tail(rel, plan, schema_hash, ncols) })
    else {
        return ptr::null_mut();
    };
    if mi.nscopes != 0 {
        return ptr::null_mut();
    }
    if pi.total_parts < 4
        || syn.hdr.manifest_version > pi.manifest_version
        || syn.hdr.nfiles != pi.total_parts
        || syn.hdr.total_live_rows != live
    {
        return ptr::null_mut();
    }
    // SAFETY: materializes view from validated synopsis.
    unsafe {
        materialize_synopsis_view(
            rel,
            &syn,
            pi.partitions,
            pi.npartitions,
            live,
            ncols,
            timed,
            has_l0,
            is_table,
            card_cx,
        )
    }
}

/// Read live row count from Block 0 synopsis when zero-dead and zero-scope.
///
/// # Safety
/// `rel` and `live_rows_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_plan_synopsis_stats(
    rel: *mut c_void,
    live_rows_out: *mut u64,
) -> bool {
    let mut syn = Box::new(CSiftColPlanSynopsis::default());
    let mut live = 0u64;
    // SAFETY: reads inline synopsis.
    if !unsafe {
        load_inline_col_synopsis(
            rel,
            0,
            0,
            true,
            true,
            &mut syn,
            None,
            None,
            None,
            None,
            Some(&mut live),
        )
    } {
        return false;
    }
    // SAFETY: `live_rows_out` is valid.
    unsafe { *live_rows_out = live };
    true
}

/// Check whether Block 0 inline synopsis indicates embedded preagg presence.
///
/// # Safety
/// `rel` and `known_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_plan_synopsis_has_preagg_meta(
    rel: *mut c_void,
    known_out: *mut bool,
) -> bool {
    // SAFETY: `known_out` is valid.
    unsafe { *known_out = false };
    let mut syn = Box::new(CSiftColPlanSynopsis::default());
    // SAFETY: reads inline synopsis.
    if !unsafe {
        load_inline_col_synopsis(
            rel, 0, 0, false, false, &mut syn, None, None, None, None, None,
        )
    } {
        return false;
    }
    // SAFETY: `known_out` is valid.
    unsafe { *known_out = true };
    (syn.hdr.flags & SIFT_CSYN_HAS_PREAGG) != 0
}

/// Check whether Block 0 synopsis validated against `plan` indicates embedded preagg presence.
///
/// # Safety
/// `rel`, `plan`, and `known_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_plan_synopsis_has_preagg(
    rel: *mut c_void,
    plan: *const c_void,
    known_out: *mut bool,
) -> bool {
    // SAFETY: `known_out` is valid.
    unsafe { *known_out = false };
    // SAFETY: reads and decodes metapage synopsis tail.
    let Some((syn, _mi, pi, live)) = (unsafe { load_synopsis_tail(rel, plan, 0, 0) }) else {
        return false;
    };
    if syn.hdr.manifest_version > pi.manifest_version
        || syn.hdr.nfiles != pi.total_parts
        || syn.hdr.total_live_rows != live
    {
        return false;
    }
    // SAFETY: `known_out` is valid.
    unsafe { *known_out = true };
    (syn.hdr.flags & SIFT_CSYN_HAS_PREAGG) != 0
}

unsafe fn build_col_synopsis(
    rel: *mut c_void,
    is_table: bool,
    single_part: bool,
    out: &mut CSiftColPlanSynopsis,
    target_version_out: &mut u64,
) -> bool {
    *out = CSiftColPlanSynopsis::default();
    *target_version_out = 0;

    let mut bv = CSynBuiltView::default();
    // SAFETY: builds `F2CardView` in a temporary scratch context.
    unsafe {
        sift_f2e_pg_syn_build_view(
            rel,
            is_table,
            single_part,
            &mut bv,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
    let mut ok = false;
    if bv.ok && bv.ncols > 0 && (bv.ncols as usize) <= SIFT_COL_SYNOPSIS_MAX_COLS {
        out.hdr.magic = SIFT_COL_SYNOPSIS_MAGIC;
        out.hdr.version = SIFT_COL_SYNOPSIS_VERSION;
        out.hdr.ncols = bv.ncols as u16;
        out.hdr.njoints = (bv.n_joints as usize).min(SIFT_CARD_JOINT_MAX) as u16;
        out.hdr.flags = (if bv.all_parts { SIFT_CSYN_ALL_PARTS } else { 0 })
            | (if bv.total_bytes < bv.plan_total_bytes {
                SIFT_CSYN_HAS_PREAGG
            } else {
                0
            });
        out.hdr.manifest_version = bv.manifest_version;
        out.hdr.schema_hash = bv.schema_hash;
        out.hdr.nfiles = bv.nfiles;
        out.hdr.total_live_rows = bv.total_live_rows;
        out.hdr.total_granules = bv.total_granules;
        out.hdr.column_bytes = bv.total_bytes;

        for c in 0..(bv.ncols as usize) {
            // SAFETY: `bv.cols` has `bv.ncols` valid entries while `bv.scratch` is alive.
            let cs = unsafe { &*bv.cols.add(c) };
            let sc = &mut out.cols[c];
            sc.flags =
                cs.flags & !(SIFT_CSTAT_HAS_HIST | SIFT_CSTAT_HAS_MCV | SIFT_CSTAT_HIST_REST);
            sc.ndv_est = cs.ndv_est as f32;
            sc.avg_comp_bytes_row = cs.avg_comp_bytes_row as f32;
            sc.zone_overlap_ratio = cs.zone_overlap_ratio as f32;
            sc.zone_monotonicity = cs.zone_monotonicity as f32;
            sc.null_frac = safe_frac(cs.null_rows, bv.total_live_rows);
            sc.key_present_frac = safe_frac(cs.key_present_rows, bv.total_live_rows);
            sc.unheld_frac = safe_frac(cs.unheld_rows, bv.total_live_rows);
            sc.skip_cover = cs.skip_cover as f32;
            sc.skip_keys = cs.skip_keys as f32;
            sc.mean = cs.mean as f32;
            sc.min_i64 = cs.min_i64;
            sc.max_i64 = cs.max_i64;
        }
        if out.hdr.njoints > 0 && !bv.joints.is_null() {
            // SAFETY: `bv.joints` has at least `out.hdr.njoints` entries.
            unsafe {
                ptr::copy_nonoverlapping(
                    bv.joints,
                    out.joints.as_mut_ptr(),
                    out.hdr.njoints as usize,
                );
            }
        }
        *target_version_out = bv.manifest_version;
        ok = true;
    }
    if !bv.scratch.is_null() {
        // SAFETY: switches back to `old_cx` and deletes `scratch`.
        unsafe { sift_f2e_pg_syn_finish_build(bv.scratch, bv.old_cx) };
    }
    ok
}

/// Rebuild and WAL-publish the Block 0 planner synopsis if eligible.
///
/// # Safety
/// `rel` may be null or point to a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_plan_synopsis_refresh(
    rel: *mut c_void,
    is_table: bool,
    local_only: bool,
) {
    // SAFETY: `rel` is non-null when checked.
    let can_refresh = !rel.is_null()
        && unsafe { sift_f2e_pg_syn_can_refresh(rel, SiftErrBuf::uninit_header().as_mut_ptr()) };
    if !can_refresh {
        return;
    }
    let mut ents: *mut c_void = ptr::null_mut();
    let mut nents: c_int = 0;
    let mut mi = CSynMetaInfo::default();
    // SAFETY: reads inline metapage and partition entries.
    unsafe {
        sift_f2e_pg_syn_read_inline_only(
            rel,
            &mut ents,
            &mut nents,
            &mut mi,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
    if mi.format_minor < SIFT_F2_FMT_2_4
        || mi.nscopes != 0
        || mi.total_rows <= mi.total_dead
        || (local_only && mi.npartitions > 1)
    {
        if !ents.is_null() {
            // SAFETY: frees `ents`.
            unsafe { crate::f2e_f2agg_ffi::host_free_ptr(ents) };
        }
        return;
    }
    let mut total_parts = 0u32;
    if !ents.is_null() && nents > 0 {
        // SAFETY: `ents` holds `nents` valid `CSiftPartitionEntry` items.
        let sl = unsafe {
            core::slice::from_raw_parts(
                ents.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry>(),
                nents as usize,
            )
        };
        for e in sl {
            total_parts = total_parts.wrapping_add(e.nparts);
        }
    }
    if !ents.is_null() {
        // SAFETY: frees `ents`.
        unsafe { crate::f2e_f2agg_ffi::host_free_ptr(ents) };
    }
    if nents > 0 && total_parts < 4 {
        return;
    }
    let single_part = mi.npartitions == 1 && nents == 1;

    let mut syn = Box::new(CSiftColPlanSynopsis::default());
    let mut target_version = 0u64;
    // SAFETY: builds full synopsis.
    if !unsafe { build_col_synopsis(rel, is_table, single_part, &mut syn, &mut target_version) } {
        return;
    }
    let syn_bytes = synopsis_bytes(syn.hdr.ncols, syn.hdr.njoints);
    if syn_bytes > SIFT_PAGE_PAYLOAD {
        return;
    }
    let mut wire = [0u8; SIFT_PAGE_PAYLOAD];
    let hdr_bytes = size_of::<CSiftColPlanSynopsisHdr>();
    let col_bytes = (syn.hdr.ncols as usize) * size_of::<CSiftColPlanSynopsisCol>();
    let j_bytes = (syn.hdr.njoints as usize) * size_of::<CSiftCardJoint>();
    // SAFETY: `syn_bytes == hdr_bytes + col_bytes + j_bytes <= wire.len()`.
    unsafe {
        let mut wp = wire.as_mut_ptr();
        ptr::copy_nonoverlapping(
            (&syn.hdr as *const CSiftColPlanSynopsisHdr).cast::<u8>(),
            wp,
            hdr_bytes,
        );
        wp = wp.add(hdr_bytes);
        ptr::copy_nonoverlapping(syn.cols.as_ptr().cast::<u8>(), wp, col_bytes);
        wp = wp.add(col_bytes);
        if j_bytes > 0 {
            ptr::copy_nonoverlapping(syn.joints.as_ptr().cast::<u8>(), wp, j_bytes);
        }
        sift_f2e_pg_syn_publish_wire(
            rel,
            target_version,
            wire.as_mut_ptr(),
            syn_bytes,
            offset_of!(CSiftColPlanSynopsisHdr, crc32c),
            offset_of!(CSiftColPlanSynopsisHdr, manifest_version),
            SiftErrBuf::uninit_header().as_mut_ptr(),
        );
    }
}
