//! Pure-Rust preagg/derived test statistics & diagnostic scanners (`#[cfg(feature = "testing")]`),
//! replacing loops previously in `src/host_pg/f2_preagg_pg_stats_test.c` and
//! `src/host_pg/f2_preagg_pg_test.c`.

use crate::f2::preagg::pdl_pg::test_sql::sift_host_rel_is_derived;
use crate::f2::preagg::pdl_pg::test_sql::sift_host_test_list_emit_cell;
use crate::f2::preagg::pdl_pg::test_sql::sift_host_test_list_emit_cube;
use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section;
use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section_bytes;

#[inline]
unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    pd: *const SiftPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, pd.cast(), part_id) }
}
#[inline]
unsafe fn sift_part_open(
    rel: *mut c_void,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) -> *mut CPart {
    unsafe {
        (crate::r3_f2_gp_ffi::f2_part_ffi::sift_part_open(rel, header_blk, part_gen, part_id))
            .cast()
    }
}
#[inline]
unsafe fn sift_dv_read(
    rel: *mut c_void,
    pd: *const SiftPartDesc,
    part_id: u32,
    dir_rows: *const u16,
) -> *mut CDv {
    unsafe {
        crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_read(rel, pd.cast(), part_id, dir_rows).cast()
    }
}
#[inline]
unsafe fn f2t_dir_rows(rel: *mut c_void, part: *const CPart) -> *const u16 {
    unsafe {
        (crate::f2d_storage_ffi::test_sql::common_capi::f2t_dir_rows(rel, part.cast())).cast()
    }
}
use crate::f2::preagg::lookup_host_rs::sift_derived_list_dict;
use crate::f2::preagg::lookup_host_rs::sift_derived_list_mvcc_ok;
use crate::f2::preagg::lookup_read_api::sift_derived_list_close;
use crate::f2::preagg::lookup_read_api::sift_derived_list_open;
use crate::r3_core_ffi::horizon::sift_horizon_read_unguard;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PCUBE_ELEM_ENUM};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::record::{SIFT_DERIVED_CONTRIB_GEN_BASE, SIFT_DERIVED_GLOBAL_GEN};
use sift_f2_preagg::wire::{PreaggCubeDesc, WireLayout, detect_wire_layout};

use crate::c_host::sift_host_free as host_free;
use crate::f2_derived_compact_ffi::preagg_types::{
    SiftPreaggCubeDesc, SiftPreaggGroupHdr, SiftPreaggMeasure,
};
use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::f2d_storage_ffi::abi_structs::{CSiftManifestRead, CSiftPartitionEntry};
use crate::r3_f2_pc_ffi::preagg_v2_wire::{CPreaggGran, CPreaggPart};

use super::super::derived_abi::{SiftDerivedLedger, SiftDerivedRecord};
use super::super::derived_ledger_api::epochs::sift_derived_ledger_read;
use super::super::derived_maint_api::inspect::sift_derived_inspect_parts;
use super::super::soa_pack::SiftPreaggSecHdr;
use super::super::soa_read::sift_preagg_soa_gran_inspect;
use super::abi::{CColMetaPageData, CDv, CDvGran, CGranuleView, CPart};
use super::delta_merge::sift_preagg_v2_subtract;
use super::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
use super::test_oracle::{all_reads, pag_cell_size, sift_rs_test_preagg_cube_diff};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_CONTRIB_NODE;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_GRANULE_PAYLOAD;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_PAYLOAD_SLICE;

#[allow(unused_imports)]
use crate::f2::consts::SEC_DICTS;
#[allow(unused_imports)]
use crate::f2::consts::SEC_PREAGG;
#[allow(unused_imports)]
use crate::f2::consts::SEC_PREAGG_ROLLUP;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_TSTRIDE_ROWS;
use crate::f2::preagg::common::SIFT_SEC_FLAG_BLOCKED;
use crate::f2::preagg::common::SIFT_SEC_FLAG_COMPRESSED;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CPreaggBreakdownAgg {
    pub parts: i32,
    pub _pad0: u32,
    pub rows: i64,
    pub version: i32,
    pub compressed: bool,
    pub _pad1: [u8; 3],
    pub stored_bytes: i64,
    pub raw_bytes: i64,
    pub header_bytes: i64,
    pub cell_bytes: i64,
    pub dist_bytes: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CPreaggSoaInfoAgg {
    pub parts: i32,
    pub version: i32,
    pub total_blocks: i64,
    pub total_cells: i64,
    pub soa_bytes: i64,
    pub row_bytes: i64,
}

#[allow(unused_imports)]
pub use crate::abi::sift_types::CTimeStride;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct COrderScanOut {
    pub rows: i64,
    pub nulls: i64,
    pub ups: i64,
    pub downs: i64,
    pub first: c_int,
    pub last: c_int,
    pub broken: c_int,
    pub _pad: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CTestPreaggRunOut {
    pub fallback: bool,
    pub ok: bool,
    pub _pad0: [u8; 2],
    pub ndead: c_int,
    pub nrows: c_int,
    pub delta_ok: c_int,
    pub cells: c_int,
    pub live: c_int,
}

type SiftDerivedPartFn = unsafe extern "C" fn(*mut c_void, u64, *const SiftPartDesc, *mut c_void);

unsafe extern "C" {

    fn sift_manifest_read_range(
        rel: *mut c_void,
        lo: *const c_void,
        hi: *const c_void,
    ) -> CSiftManifestRead;
}

use super::exec_read::sift_granule_open_part;

#[inline]
unsafe fn sift_part_read_tstride(
    rel: *mut c_void,
    part: *const CPart,
    g: u32,
    n_out: *mut c_int,
) -> *mut CTimeStride {
    unsafe { crate::col::gran::tramps_b::sift_part_read_tstride(rel, part.cast(), g, n_out).cast() }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_manifest_read_parts(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    nparts: *mut c_int,
) -> *mut SiftPartDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_manifest_read_parts(rel, entry.cast(), nparts) }.cast()
}
#[allow(dead_code)]
#[inline]
unsafe fn sift_part_read_granule(
    rel: *mut c_void,
    part: *const CPart,
    g: u32,
    gd_out: *mut CSiftGranuleDesc,
) -> *mut c_char {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_read_granule(rel, part.cast(), g, gd_out.cast()) }
}
#[allow(dead_code)]
#[inline]
unsafe fn sift_granule_ints(v: *const CGranuleView, leaf: c_int, out: *mut i64, isnull: *mut bool) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_granule_ints(v.cast(), leaf, out, isnull) }
}
use crate::f2::preagg::common::sift_crc32c;

#[inline]
unsafe fn sift_horizon_read_guard(rel: *mut c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_horizon_read_guard(rel) }
}

#[inline]
unsafe fn sift_col_meta_read(rel: *mut c_void) -> CColMetaPageData {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::preagg::pod_cast(
            crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::sift_col_meta_read(rel),
        )
    }
}

#[inline]
fn decode_varint32(buf: &[u8]) -> Option<u32> {
    let mut val = 0u32;
    let mut shift = 0u32;
    for &b in buf {
        val |= u32::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
        if shift >= 35 {
            return None;
        }
    }
    None
}

#[inline]
fn record_granule_span(r: &SiftDerivedRecord) -> u32 {
    if (r.link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0 {
        r.payload_slice >> 16
    } else if (r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
        1
    } else {
        r.part.ngranules
    }
}

/// Visits every part of a derived or base index (`sift_test_for_each_part`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_for_each_part(
    rel: *mut c_void,
    part_fn: SiftDerivedPartFn,
    arg: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if sift_host_rel_is_derived(rel) {
            let guarded = sift_horizon_read_guard(rel);
            let meta = sift_col_meta_read(rel);
            sift_derived_inspect_parts(rel, (&raw const meta).cast(), Some(part_fn), arg);
            sift_horizon_read_unguard(rel, guarded);
            return;
        }
        let mr = sift_manifest_read_range(rel, ptr::null(), ptr::null());
        for i in 0..(mr.n as usize) {
            let entry = &*mr.entries.add(i);
            let mut np: c_int = 0;
            let pd = sift_manifest_read_parts(rel, entry, &mut np);
            for j in 0..(np as usize) {
                part_fn(rel, entry.part_id, pd.add(j), arg);
            }
        }
    }
}

unsafe fn read_preagg_section_raw(
    rel: *mut c_void,
    part: *const CPart,
    tag: u16,
    raw_len_out: &mut u64,
    layout_out: &mut WireLayout,
    hdr_out: &mut SiftPreaggSecHdr,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut raw_len: u64 = 0;
        let raw_ptr = sift_part_read_section(rel, part.cast(), tag, &mut raw_len);
        if raw_ptr.is_null() || (raw_len as usize) < size_of::<SiftPreaggSecHdr>() {
            return ptr::null_mut();
        }
        let raw = core::slice::from_raw_parts(raw_ptr.cast::<u8>(), raw_len as usize);
        let Ok(layout) = detect_wire_layout(raw) else {
            host_free(raw_ptr);
            return ptr::null_mut();
        };
        *raw_len_out = raw_len;
        *layout_out = layout;
        *hdr_out = ptr::read_unaligned(raw_ptr.cast::<SiftPreaggSecHdr>());
        raw_ptr
    }
}

unsafe fn accum_preagg_section(
    rel: *mut c_void,
    part: *const CPart,
    tag: u16,
    agg: &mut CPreaggBreakdownAgg,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let sec = sift_part_section(part.cast(), tag);
        if sec.is_null() {
            return;
        }
        agg.parts += 1;
        agg.rows += (*part).hdr.nrows as i64;
        agg.stored_bytes += (*sec).len as i64;
        if ((*sec).flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0 {
            agg.compressed = true;
        }
        let mut raw_len: u64 = 0;
        let mut layout = WireLayout::Compact;
        let mut hdr = MaybeUninit::<SiftPreaggSecHdr>::zeroed().assume_init();
        let raw_ptr = read_preagg_section_raw(rel, part, tag, &mut raw_len, &mut layout, &mut hdr);
        if raw_ptr.is_null() {
            return;
        }
        let raw = core::slice::from_raw_parts(raw_ptr.cast::<u8>(), raw_len as usize);
        agg.version = agg.version.max(i32::from(hdr.version));
        agg.raw_bytes += raw_len as i64;
        let dist_bytes = if hdr.dist_off != 0 && hdr.dist_off <= raw_len {
            raw_len - hdr.dist_off
        } else {
            0
        };
        let cd_size = if layout == WireLayout::LegacyV2 {
            88u64
        } else {
            152u64
        };
        let is_byte_dir = matches!(layout, WireLayout::Compact | WireLayout::Soa);
        let mut cell_bytes = 0u64;
        for k in 0..u64::from(hdr.ncubes) {
            let off = (hdr.cubes_off + k * cd_size) as usize;
            if let Ok(cd) = PreaggCubeDesc::decode(layout, &raw[off..off + cd_size as usize]) {
                let gdir_last =
                    cd.gran_dir_off as usize + (hdr.ngranules as usize) * size_of::<u32>();
                let last = u32::from_le_bytes([
                    raw[gdir_last],
                    raw[gdir_last + 1],
                    raw[gdir_last + 2],
                    raw[gdir_last + 3],
                ]);
                cell_bytes += if !is_byte_dir {
                    u64::from(last) * (cd.wire_cell_size(layout) as u64)
                } else {
                    u64::from(last)
                };
            }
        }
        agg.dist_bytes += dist_bytes as i64;
        agg.cell_bytes += cell_bytes as i64;
        agg.header_bytes += (raw_len - cell_bytes - dist_bytes) as i64;
        host_free(raw_ptr);
    }
}

unsafe fn accum_soa_section(
    rel: *mut c_void,
    part: *const CPart,
    tag: u16,
    agg: &mut CPreaggSoaInfoAgg,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let sec = sift_part_section(part.cast(), tag);
        if sec.is_null() {
            return;
        }
        let mut raw_len: u64 = 0;
        let mut layout = WireLayout::Compact;
        let mut hdr = MaybeUninit::<SiftPreaggSecHdr>::zeroed().assume_init();
        let raw_ptr = read_preagg_section_raw(rel, part, tag, &mut raw_len, &mut layout, &mut hdr);
        if raw_ptr.is_null() {
            return;
        }
        let raw = core::slice::from_raw_parts(raw_ptr.cast::<u8>(), raw_len as usize);
        agg.parts += 1;
        agg.version = agg.version.max(i32::from(hdr.version));
        let cd_size = if layout == WireLayout::LegacyV2 {
            88u64
        } else {
            152u64
        };
        for k in 0..u64::from(hdr.ncubes) {
            let off = (hdr.cubes_off + k * cd_size) as usize;
            let Ok(cd) = PreaggCubeDesc::decode(layout, &raw[off..off + cd_size as usize]) else {
                continue;
            };
            let c_cd = SiftPreaggCubeDesc {
                ndims: cd.ndims,
                nmeasures: cd.nmeasures,
                ndistinct: cd.ndistinct,
                flags: cd.flags,
                gran_dir_off: cd.gran_dir_off,
                cells_off: cd.cells_off,
                dim_leaf: cd.dim_leaf,
                dim_kind: cd.dim_kind,
                meas_kind: cd.meas_kind,
                meas_leaf: cd.meas_leaf,
                dist_leaf: cd.dist_leaf,
                max_groups_per_gran: cd.max_groups_per_gran,
                bin_meas: cd.bin_meas,
                nsketches: cd.nsketches,
                enum_leaf: cd.enum_leaf,
                bin_cut: cd.bin_cut,
            };
            for g in 0..hdr.ngranules {
                let p0 = cd.gran_dir_off as usize + (g as usize) * size_of::<u32>();
                let g0 = u32::from_le_bytes([raw[p0], raw[p0 + 1], raw[p0 + 2], raw[p0 + 3]]);
                let g1 = u32::from_le_bytes([raw[p0 + 4], raw[p0 + 5], raw[p0 + 6], raw[p0 + 7]]);
                if g0 == g1 {
                    continue;
                }
                let cell_off = cd.cells_off as usize + g0 as usize;
                let span_len = (g1 - g0) as usize;
                match layout {
                    WireLayout::Soa => {
                        let mut nb = 0u32;
                        let mut nc = 0u32;
                        let mut sb = 0u64;
                        let mut rb = 0u64;
                        sift_preagg_soa_gran_inspect(
                            &c_cd,
                            raw.as_ptr().add(cell_off).cast(),
                            span_len as u64,
                            &mut nb,
                            &mut nc,
                            &mut sb,
                            &mut rb,
                        );
                        agg.total_blocks += i64::from(nb);
                        agg.total_cells += i64::from(nc);
                        agg.soa_bytes += sb as i64;
                        agg.row_bytes += rb as i64;
                    }
                    WireLayout::Compact => {
                        if let Some(nc) = decode_varint32(&raw[cell_off..cell_off + span_len]) {
                            agg.total_cells += i64::from(nc);
                        }
                        agg.total_blocks += 1;
                        agg.row_bytes += span_len as i64;
                    }
                    WireLayout::LegacyV2 | WireLayout::LegacyRc8 => {
                        agg.total_blocks += 1;
                        agg.total_cells += i64::from(g1 - g0);
                        agg.row_bytes += i64::from(g1 - g0) * (cd.wire_cell_size(layout) as i64);
                    }
                }
            }
        }
        host_free(raw_ptr);
    }
}

unsafe extern "C" fn visit_breakdown_cb(
    rel: *mut c_void,
    part_id: u64,
    pd: *const SiftPartDesc,
    arg: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let agg = &mut *arg.cast::<[CPreaggBreakdownAgg; 2]>();
        let part = sift_part_open_desc(rel, pd, part_id as u32).cast::<CPart>();
        accum_preagg_section(rel, part, SEC_PREAGG, &mut agg[0]);
        accum_preagg_section(rel, part, SEC_PREAGG_ROLLUP, &mut agg[1]);
    }
}

unsafe extern "C" fn visit_soa_cb(
    rel: *mut c_void,
    part_id: u64,
    pd: *const SiftPartDesc,
    arg: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let agg = &mut *arg.cast::<[CPreaggSoaInfoAgg; 2]>();
        let part = sift_part_open_desc(rel, pd, part_id as u32).cast::<CPart>();
        accum_soa_section(rel, part, SEC_PREAGG, &mut agg[0]);
        accum_soa_section(rel, part, SEC_PREAGG_ROLLUP, &mut agg[1]);
    }
}

/// Computes preagg storage breakdown across all parts (`sift_rs_test_preagg_storage_breakdown`).
pub unsafe extern "C" fn sift_rs_test_preagg_storage_breakdown(
    rel: *mut c_void,
    agg_out: *mut CPreaggBreakdownAgg,
) {
    // SAFETY: `agg_out` points to `[CPreaggBreakdownAgg; 2]`.
    unsafe {
        sift_test_for_each_part(rel, visit_breakdown_cb, agg_out.cast());
    }
}

/// Computes preagg SoA info across all parts (`sift_rs_test_preagg_soa_info`).
pub unsafe extern "C" fn sift_rs_test_preagg_soa_info(
    rel: *mut c_void,
    agg_out: *mut CPreaggSoaInfoAgg,
) {
    // SAFETY: `agg_out` points to `[CPreaggSoaInfoAgg; 2]`.
    unsafe {
        sift_test_for_each_part(rel, visit_soa_cb, agg_out.cast());
    }
}

/// Computes contrib tree state metrics (`sift_rs_test_preagg_contrib_tree_state`).
pub unsafe extern "C" fn sift_rs_test_preagg_contrib_tree_state(
    rel: *mut c_void,
    fallbacks: i64,
    vals_out: *mut i64,
) {
    // SAFETY: `vals_out` points to `[i64; 7]`; zero live `Drop` locals across PG calls.
    unsafe {
        let vals = core::slice::from_raw_parts_mut(vals_out, 7);
        vals.fill(0);
        let meta = sift_col_meta_read(rel);
        let mut ledger = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        sift_derived_ledger_read(rel, (&raw const meta).cast(), &mut ledger, false);
        for i in 0..(ledger.n as usize) {
            let r = &*ledger.records.add(i);
            let is_contrib = (r.link.flags & SIFT_DERIVED_CONTRIB_NODE) != 0;
            if r.link.src_gen == SIFT_DERIVED_GLOBAL_GEN {
                vals[0] = 1;
                if is_contrib {
                    vals[1] = 1;
                    vals[2] = i64::from(r.link.src_ndead >> 16);
                }
            }
            if is_contrib {
                vals[3] += 1;
                vals[5] = vals[5].max(i64::from(r.link.src_ndead & 0xFFFF));
            } else if r.link.src_gen < SIFT_DERIVED_CONTRIB_GEN_BASE {
                vals[4] += 1;
            }
        }
        vals[6] = fallbacks;
        if !ledger.records.is_null() {
            host_free(ledger.records.cast());
            host_free(ledger.blocks.cast());
        }
    }
}

/// Computes granule coverage histogram for a target `src_gen` (`sift_rs_test_derived_granule_coverage`).
pub unsafe extern "C" fn sift_rs_test_derived_granule_coverage(
    rel: *mut c_void,
    target_gen: u64,
    vals_out: *mut i64,
) {
    // SAFETY: `vals_out` points to `[i64; 6]`; zero live `Drop` locals across PG calls.
    unsafe {
        let vals = core::slice::from_raw_parts_mut(vals_out, 6);
        vals.fill(0);
        let meta = sift_col_meta_read(rel);
        let mut ledger = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        sift_derived_ledger_read(rel, (&raw const meta).cast(), &mut ledger, false);
        let mut max_end = 0u32;
        for i in 0..(ledger.n as usize) {
            let r = &*ledger.records.add(i);
            if r.link.src_gen != target_gen {
                continue;
            }
            vals[0] += 1;
            max_end = max_end.max(r.granule + record_granule_span(r));
        }
        if max_end > 0 {
            let cov = host_alloc_bytes((max_end as usize) * size_of::<u32>(), true).cast::<u32>();
            for i in 0..(ledger.n as usize) {
                let r = &*ledger.records.add(i);
                if r.link.src_gen != target_gen {
                    continue;
                }
                let start = r.granule;
                let end = start + record_granule_span(r);
                for g in start..end {
                    *cov.add(g as usize) += 1;
                }
            }
            vals[1] = i64::from(max_end);
            vals[5] = i64::from(*cov);
            for g in 0..(max_end as usize) {
                let c = *cov.add(g);
                if c > 1 {
                    vals[2] += 1;
                } else if c == 0 {
                    vals[3] += 1;
                }
                vals[4] = vals[4].max(i64::from(c));
                vals[5] = vals[5].min(i64::from(c));
            }
            host_free(cov.cast());
        }
        if !ledger.records.is_null() {
            host_free(ledger.records.cast());
            host_free(ledger.blocks.cast());
        }
    }
}

/// Core execution of `sift_test_f2_preagg` (`sift_rs_test_f2_preagg_run`).
/// Returns `false` if the part has no 1-dim cube or no dead rows in granule `g`.
pub unsafe extern "C" fn sift_rs_test_f2_preagg_run(
    rel: *mut c_void,
    d: *const SiftPartDesc,
    part_id: u32,
    g: u32,
    out: *mut CTestPreaggRunOut,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let o = &mut *out;
        *o = CTestPreaggRunOut::default();
        let p = sift_part_open(rel, (*d).header_blk, (*d).part_gen, part_id);
        let pp = sift_preagg_part_open(rel, p.cast());
        let dv = if (*d).dv_blk != INVALID_BLOCK_NUMBER {
            sift_dv_read(rel, d, part_id, f2t_dir_rows(rel, p))
        } else {
            ptr::null_mut()
        };
        let dg = if !dv.is_null() {
            sift_dv_granule(dv.cast(), g).cast::<CDvGran>()
        } else {
            ptr::null()
        };
        let mut gd = MaybeUninit::<CSiftGranuleDesc>::zeroed().assume_init();
        let rec = sift_part_read_granule(rel, p, g, &mut gd);
        let v = sift_granule_open_part(rel, p, rec, gd.data_len, &gd);
        let mut k: c_int = -1;
        if !pp.is_null() {
            for c in 0..c_int::from((*pp).hdr.ncubes) {
                if (*pp).cube[c as usize].ndims == 1 {
                    k = c;
                    break;
                }
            }
        }
        if k < 0 || dg.is_null() {
            return false;
        }
        let mut gran = MaybeUninit::<CPreaggGran>::zeroed().assume_init();
        sift_preagg_gran_read(rel, pp, k, g, &mut gran);
        let reads = all_reads();
        let cd = &(*pp).cube[k as usize];
        if !sift_preagg_v2_subtract(
            cd,
            &mut gran,
            (&raw const v).cast(),
            (*dg).rows,
            (*dg).ndead as u16,
            &reads,
        ) {
            o.fallback = true;
            o.ndead = (*dg).ndead;
            o.nrows = c_int::from(gd.nrows);
            let cap = 1228u32.min((u32::from(gd.nrows) * 15) / 100);
            o.delta_ok = c_int::from(((*dg).ndead as u32) <= cap);
            return true;
        }
        let dead = host_alloc_bytes(usize::from(gd.nrows).max(1), true).cast::<bool>();
        for i in 0..((*dg).ndead as usize) {
            *dead.add(usize::from(*(*dg).rows.add(i))) = true;
        }
        let csz = pag_cell_size(cd);
        let mut cells: c_int = 0;
        let mut live: c_int = 0;
        for c in 0..(gran.ncells as usize) {
            let gh = &*gran
                .cells
                .cast::<u8>()
                .add(c * csz)
                .cast::<SiftPreaggGroupHdr>();
            if gh.row_count > 0 && gh.dim_null_mask == 0 {
                cells += 1;
            }
            live += gh.row_count as c_int;
        }
        o.ok = sift_rs_test_preagg_cube_diff(rel, pp, k, &gran, &v, dead) == 0;
        o.cells = cells;
        o.live = live;
        true
    }
}

/// Verifies time strides on a freshly written part (`sift_rs_test_f2_tstride_verify`).
pub unsafe extern "C" fn sift_rs_test_f2_tstride_verify(
    rel: *mut c_void,
    part: *const CPart,
    n: c_int,
    good_out: *mut c_int,
    strides_out: *mut c_int,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut good: c_int = 0;
        let mut strides: c_int = 0;
        for g in 0..(*part).hdr.ngranules {
            let cnt =
                (n - (g as c_int) * (SIFT_GRANULE_ROWS as c_int)).min(SIFT_GRANULE_ROWS as c_int);
            let mut m: c_int = 0;
            let st = sift_part_read_tstride(rel, part, g, &mut m);
            let mut ok = m == (cnt + SIFT_TSTRIDE_ROWS - 1) / SIFT_TSTRIDE_ROWS;
            for k in 0..m {
                if !ok {
                    break;
                }
                let first = i64::from(g) * (SIFT_GRANULE_ROWS as i64)
                    + i64::from(k) * i64::from(SIFT_TSTRIDE_ROWS);
                let end = (first + i64::from(SIFT_TSTRIDE_ROWS))
                    .min(i64::from(g) * (SIFT_GRANULE_ROWS as i64) + i64::from(cnt));
                let s = &*st.add(k as usize);
                ok = s.time_min == first && s.time_max == end - 1;
            }
            if ok {
                good += 1;
            }
            strides += m;
        }
        *good_out = good;
        *strides_out = strides;
    }
}

/// Computes `(ngranules, crc32c)` digest of dicts + granules for one part (`sift_rs_test_f2_part_digest_one`).
pub unsafe extern "C" fn sift_rs_test_f2_part_digest_one(
    rel: *mut c_void,
    pd: *const SiftPartDesc,
    part_id: u32,
    ngranules_out: *mut u32,
) -> u32 {
    // SAFETY: zero live `Drop` locals across PG calls (no Rust Vec across PG calls!).
    unsafe {
        let part = sift_part_open(rel, (*pd).header_blk, (*pd).part_gen, part_id);
        let mut dlen: u64 = 0;
        let dicts = sift_part_read_section(rel, part.cast(), SEC_DICTS, &mut dlen);
        let mut cap: usize = (dlen as usize).max(4096);
        let mut buf = host_alloc_bytes(cap, false);
        let mut len: usize = 0;
        if !dicts.is_null() && dlen > 0 {
            ptr::copy_nonoverlapping(dicts.cast::<u8>(), buf, dlen as usize);
            len = dlen as usize;
        }
        let ng = (*part).hdr.ngranules;
        for g in 0..ng {
            let mut gd = MaybeUninit::<CSiftGranuleDesc>::zeroed().assume_init();
            let rec = sift_part_read_granule(rel, part, g, &mut gd);
            let need = len + gd.data_len as usize;
            if need > cap {
                while cap < need {
                    cap *= 2;
                }
                let nb = host_alloc_bytes(cap, false);
                if len > 0 {
                    ptr::copy_nonoverlapping(buf, nb, len);
                }
                host_free(buf.cast());
                buf = nb;
            }
            ptr::copy_nonoverlapping(rec.cast::<u8>(), buf.add(len), gd.data_len as usize);
            len += gd.data_len as usize;
            host_free(rec.cast());
        }
        let crc = sift_crc32c(buf.cast(), len);
        host_free(buf.cast());
        *ngranules_out = ng;
        crc
    }
}

/// Scans lead key column ordering across parts (`sift_rs_test_f2_order_scan`).
pub unsafe extern "C" fn sift_rs_test_f2_order_scan(
    rel: *mut c_void,
    parts: *const SiftPartDesc,
    nparts: c_int,
    part_id: u32,
    key_col0: c_int,
    out: *mut COrderScanOut,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let o = &mut *out;
        *o = COrderScanOut::default();
        for i in 0..(nparts as usize) {
            let pd = &*parts.add(i);
            let p = sift_part_open(rel, pd.header_blk, pd.part_gen, part_id);
            let mut started = false;
            let mut prev_null = false;
            let mut have_val = false;
            let mut null_run_done = false;
            let mut part_first = false;
            let mut part_broken = false;
            let mut prev = 0i64;
            for g in 0..(*p).hdr.ngranules {
                let mut gd = MaybeUninit::<CSiftGranuleDesc>::zeroed().assume_init();
                let rec = sift_part_read_granule(rel, p, g, &mut gd);
                let v = sift_granule_open_part(rel, p, rec, gd.data_len, &gd);
                let nr = usize::from(gd.nrows);
                let val = host_alloc_bytes(nr.max(1) * size_of::<i64>(), false).cast::<i64>();
                let isnull = host_alloc_bytes(nr.max(1), false).cast::<bool>();
                sift_granule_ints(&v, key_col0, val, isnull);
                for r in 0..nr {
                    let is_n = *isnull.add(r);
                    o.rows += 1;
                    if is_n {
                        o.nulls += 1;
                    }
                    if !started && is_n {
                        part_first = true;
                    }
                    if started && prev_null != is_n {
                        if null_run_done {
                            part_broken = true;
                        }
                        null_run_done = true;
                    }
                    if !is_n {
                        let x = *val.add(r);
                        if have_val {
                            if x > prev {
                                o.ups += 1;
                            }
                            if x < prev {
                                o.downs += 1;
                            }
                        }
                        prev = x;
                        have_val = true;
                    }
                    prev_null = is_n;
                    started = true;
                }
                host_free(val.cast());
                host_free(isnull.cast());
                host_free(rec.cast());
            }
            if part_first {
                o.first += 1;
            }
            if !part_first && null_run_done {
                o.last += 1;
            }
            if part_broken {
                o.broken += 1;
            }
        }
    }
}

mod list;
pub use list::*;
