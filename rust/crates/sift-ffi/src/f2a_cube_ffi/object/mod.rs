//! Live Rust replacement for `src/col/f2/cube/object.c`.
//!
//! Scope summary object reader, section open/close, L2/L1/L0 lookups,
//! member Bloom filter, and stored cube/year/day-range readers.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, align_of, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_colz_available, sift_host_lz4_decompress};
use crate::f2a_cube_ffi::abi::{
    PG_MAX_ALLOC_SIZE, SEC_SCOPE_ABSORBED, SEC_SCOPE_BASE_BINS, SEC_SCOPE_DAYBLOCKS,
    SEC_SCOPE_DICT, SEC_SCOPE_DIMS_META, SEC_SCOPE_DSET_STREAMS, SEC_SCOPE_ENT_ROUTE,
    SEC_SCOPE_ENTITY_MONTH, SEC_SCOPE_EXCL, SEC_SCOPE_HDR, SEC_SCOPE_KEY_PART_ROUTE,
    SEC_SCOPE_KEYDIR, SEC_SCOPE_L0_SLICE, SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_L2_YEAR,
    SEC_SCOPE_LAZY_GROUPS, SEC_SCOPE_LIST_CUBE, SEC_SCOPE_LIST_MEAS, SEC_SCOPE_MAP_MEAS,
    SEC_SCOPE_MEMBER_KEYS, SEC_SCOPE_MEMBER_POSTINGS, SEC_SCOPE_MONTHMAP, SEC_SCOPE_OPT_DIR,
    SEC_SCOPE_PAIR_CKPT_V2, SEC_SCOPE_PART_CONTRIB, SEC_SCOPE_PART_CUBES, SEC_SCOPE_PART_DIR,
    SEC_SCOPE_PART_OWNER, SEC_SCOPE_TOPK, SIFT_L1_CELL_REL, SIFT_L1_HAS_BLOOM,
    SIFT_L1_MONTHS_FROM_DAYS, SIFT_L1_REL_OFF, SIFT_L2_CELL_REL, SIFT_L2_PART_LOCAL,
    SIFT_L2_REL_OFF, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_KEY_BLOCK, SIFT_SCOPE_MEAS_CAP,
    SIFT_SCOPE_META_VER, SIFT_SCOPE_META_VER_V3, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_ROLLUPS_CAP,
    SIFT_SCOPE_SECTIONS_CAP, SIFT_SCOPE_TOPK_CAP, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SEC_FOOTER_OFF64,
    SIFT_SEC_LZ4, SIFT_SEC_TOPK_BLOCKS, SIFT_SEC_TOPK_BLOCKS64, SIFT_SMETA_CLUSTERED_PP,
    SIFT_SMETA_DSETS, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L0_OFF64, SIFT_SMETA_L1_OFF64,
    SIFT_SMETA_LIST_MEAS, SIFT_SMETA_MAP_MEAS, SIFT_SMETA_META_MAGIC, SIFT_SMETA_MULTI_TOPK,
    SIFT_SMETA_NATIVE_V3, SIFT_SMETA_NULL_FILTERED, SIFT_SMETA_OPEN_LAZY_TOPK,
    SIFT_SMETA_TOPK_DELTA, SIFT_SMETA_TOPK_WIDE, SIFT_SMETA_VAR_TOPK, SIFT_TOPK_COMPACT_GRANS,
    SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDayBlockEntryC, SiftScopeDayTableC,
    SiftScopeDimDescC, SiftScopeDimsMetaHdrC, SiftScopeGranRefC, SiftScopeL0SliceEntryC,
    SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopeMonthCellC,
    SiftScopeMonthTableC, SiftScopeNeedMaskC, SiftScopePartMapEntryC, SiftScopeRollupDefC,
    SiftScopeSecEntryC, SiftScopeSectionC, SiftScopeTopKDescC, SiftScopeTopKEntryWideC,
    SiftScopeTrailerC, SiftScopeYearCellC, sift_f2a_base_bins_read, sift_f2a_bytes_read,
    sift_f2a_bytes_view, sift_f2a_call_void_cb, sift_f2a_colz_require_lz4,
    sift_f2a_l2_month_dir_off, sift_f2a_list_meas_read, sift_f2a_map_meas_read,
    sift_f2a_mcxt_delete, sift_f2a_mcxt_switch, sift_f2a_member_hash, sift_f2a_mpost_check,
    sift_f2a_pck2_check, sift_f2a_scope_key_cube_mask, sift_f2a_scope_key_year_cube_mask,
    sift_f2a_scope_node_cube_needs, sift_f2a_scope_slice_cube_needs, sift_f2a_topk_read_blocks_fn,
    sift_f2a_v3_key_cube_needs, sift_f2a_v3_key_dayrange_cube, sift_f2a_v3_key_days_cubes,
    sift_f2a_v3_key_is_part_local, sift_f2a_v3_key_year_cube,
};
use crate::f2a_cube_ffi::cube::{scope_month_of, sift_smonth_free, sift_smonth_init};
use crate::f2a_cube_ffi::cubewire::{sift_rs_f2a_scube_read_ext, sift_rs_f2a_scube_read_needs};
use crate::f2a_cube_ffi::dayblock::{
    sift_rs_f2a_dayblock_unpack_days, sift_rs_f2a_dayblock_unpack_mask, sift_rs_f2a_l1_days_read,
    sift_rs_f2a_smonth_from_days, sift_scope_day_of, sift_scope_day_start, sift_scope_month_start,
    sift_scope_year_of, sift_sday_free, sift_sday_init,
};
use crate::f2a_cube_ffi::dayblock_sparse::sift_rs_f2a_dayblock_sparse_key_walk;
use crate::f2a_cube_ffi::native_v3::{sift_rs_f2a_v3_gidx_part, sift_rs_f2a_v3_meta_open};
use crate::f2a_cube_ffi::ring_io::sift_rs_f2a_scope_topk_open_blocks;
use crate::f2a_cube_ffi::route::sift_rs_f2a_ent_route_check;
use crate::f2a_cube_ffi::wire::{WireCurC, wire_unzig};
use crate::f2a_cube_ffi::{palloc, pfree, set_err};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod gidx;
pub(crate) mod meta;
pub(crate) mod query;

pub use gidx::{
    sift_bloom_add, sift_bloom_blocks, sift_rs_f2a_scope_gidx_part, sift_rs_f2a_scope_key_cube,
    sift_rs_f2a_scope_key_cube_mask_stored, sift_rs_f2a_scope_key_refs,
    sift_rs_f2a_scope_node_cube_needs_stored, sift_rs_f2a_scope_node_has_member,
    sift_rs_f2a_scope_node_hits_any, sift_rs_f2a_scope_node_refs,
};
pub use meta::{
    sift_rs_f2a_scope_l2_find_ord, sift_rs_f2a_scope_meta_ensure_topk,
    sift_rs_f2a_scope_meta_open_range, sift_rs_f2a_scope_root_ordinal,
};
pub use query::{
    sift_rs_f2a_scope_dayblocks_range_read, sift_rs_f2a_scope_key_dayrange_cube_stored,
    sift_rs_f2a_scope_key_days_cubes_stored, sift_rs_f2a_scope_key_year_cube,
    sift_rs_f2a_scope_key_year_cube_mask_stored, sift_rs_f2a_scope_node_cube,
    sift_rs_f2a_scope_slice_cube, sift_rs_f2a_scope_slice_cube_needs_stored,
};

use sift_abi::format::SIFT_CC_ALG_LZ4;
const SIFT_DAYBLOCK_KEY_PACK: u8 = 1u8 << 2;
const SIFT_PAIR_CKPT_V2_HDR_SIZE: u64 = 48;
const SIFT_MEMBER_POST_HDR_SIZE: u64 = 40;
const SIFT_ENT_ROUTE_HDR_SIZE: u64 = 32;

const BLOOM_SALT: [u32; 8] = [
    0x47b6_137b,
    0x4497_4d91,
    0x8824_ad5b,
    0xa2b7_289d,
    0x7054_95c7,
    0x2df1_424b,
    0x9efc_4947,
    0x5c6b_fb31,
];

#[inline]
const fn need_all() -> SiftScopeNeedMaskC {
    legacy_need(true, true)
}

#[inline]
const fn legacy_need(distinct: bool, dim_bins: bool) -> SiftScopeNeedMaskC {
    SiftScopeNeedMaskC {
        meas_mask: SiftMeasMaskC {
            w: [u64::MAX, u64::MAX],
        },
        dim_mask: u32::MAX,
        map_mask: SiftMeasMaskC {
            w: [u64::MAX, u64::MAX],
        },
        rollup_mask: u16::MAX,
        dset_mask: if distinct { u8::MAX } else { 0 },
        distinct,
        dim_bins,
    }
}

#[inline]
const fn bytes_fit(s: &SiftScopeSectionC, off: u64, len: u64) -> bool {
    off <= s.len && len <= s.len - off
}

#[inline]
const fn l2_base(r: &SiftScopeL2RootC) -> u64 {
    ((r.reserved1[1] >> 32) << 32) | (r.all_cube_off as u64)
}

#[inline]
fn is_native_v3(m: &SiftScopeMetaC) -> bool {
    m.hdr.version == SIFT_SCOPE_META_VER_V3 && (m.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0
}

#[allow(clippy::too_many_arguments)]
unsafe fn table_entry_at<T: Copy>(
    table: *const T,
    sec: &SiftScopeSectionC,
    base_off: u64,
    count: u32,
    idx: u32,
    scratch: *mut T,
    copy_if_direct: bool,
    err: *mut SiftErrBuf,
) -> Result<*const T, SiftStatus> {
    if idx >= count {
        return Err(set_err(
            err,
            SiftStatus::ErrCorruptOtherData,
            "corrupt scope object: index out of range",
        ));
    }
    if !table.is_null() {
        // SAFETY: `idx < count`.
        let p = unsafe { table.add(idx as usize) };
        if copy_if_direct && !scratch.is_null() {
            // SAFETY: `scratch` is valid writable storage for `T`.
            unsafe { *scratch = *p };
        }
        return Ok(p);
    }
    // SAFETY: reads `T` entry from section.
    let st = unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(sec).cast::<c_void>(),
            base_off + u64::from(idx) * (size_of::<T>() as u64),
            size_of::<T>() as u64,
            scratch.cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(scratch.cast_const())
}

unsafe fn root_at(
    m: &SiftScopeMetaC,
    ord: u32,
    scratch: *mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<*const SiftScopeL2RootC, SiftStatus> {
    // SAFETY: forwards validated table/section bounds.
    unsafe {
        table_entry_at(
            m.roots,
            &m.l2,
            m.roots_off,
            m.hdr.nkeys,
            ord,
            scratch,
            true,
            err,
        )
    }
}

unsafe fn node_at(
    m: &SiftScopeMetaC,
    idx: u32,
    scratch: *mut SiftScopeL1NodeC,
    err: *mut SiftErrBuf,
) -> Result<*const SiftScopeL1NodeC, SiftStatus> {
    // SAFETY: forwards validated table/section bounds.
    unsafe {
        table_entry_at(
            m.nodes,
            &m.l1,
            m.nodes_off,
            m.hdr.nl1_nodes,
            idx,
            scratch,
            false,
            err,
        )
    }
}

unsafe fn slice_at(
    m: &SiftScopeMetaC,
    idx: u32,
    scratch: *mut SiftScopeL0SliceEntryC,
    err: *mut SiftErrBuf,
) -> Result<*const SiftScopeL0SliceEntryC, SiftStatus> {
    // SAFETY: forwards validated table/section bounds.
    unsafe {
        table_entry_at(
            m.slices,
            &m.l0,
            m.slices_off,
            m.hdr.nl0_slices,
            idx,
            scratch,
            false,
            err,
        )
    }
}

unsafe fn part_at(
    m: &SiftScopeMetaC,
    idx: u32,
    scratch: *mut SiftScopePartMapEntryC,
    err: *mut SiftErrBuf,
) -> Result<*const SiftScopePartMapEntryC, SiftStatus> {
    // SAFETY: forwards validated table/section bounds.
    unsafe {
        table_entry_at(
            m.parts,
            &m.partmap,
            0,
            m.hdr.nparts,
            idx,
            scratch,
            false,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn resolve_off64(
    sec: &SiftScopeSectionC,
    table_off: u64,
    count: u32,
    rec_sz: u64,
    id: u32,
    lo: u32,
    is_off64: bool,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let val = if is_off64 {
        let hi_off = table_off + u64::from(count) * rec_sz + u64::from(id) * 4;
        let mut hi = 0u32;
        // SAFETY: reads high 32-bit offset word.
        crate::try_status!(unsafe {
            crate::f2a_cube_ffi::read_pod_into(
                ptr::from_ref(sec).cast::<c_void>(),
                hi_off,
                &mut hi,
                err,
            )
        });
        (u64::from(hi) << 32) | u64::from(lo)
    } else {
        u64::from(lo)
    };
    // SAFETY: `out` is valid.
    unsafe { *out = val };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_l0_cube_off`.
///
/// # Safety
/// `m`, `slice`, and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_l0_cube_off(
    m: *const SiftScopeMetaC,
    slice_id: u32,
    slice: *const SiftScopeL0SliceEntryC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` and `slice` are valid.
    let (mr, sr) = unsafe { (&*m, &*slice) };
    // SAFETY: resolves 32/64-bit L0 cube offset.
    unsafe {
        resolve_off64(
            &mr.l0,
            mr.slices_off,
            mr.hdr.nl0_slices,
            size_of::<SiftScopeL0SliceEntryC>() as u64,
            slice_id,
            sr.cube_off,
            mr.l0_off64,
            out,
            err,
        )
    }
}

/// FFI entrypoint for `sift_scope_l1_base`.
///
/// # Safety
/// `m`, `n`, and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_l1_base(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` and `n` are valid.
    let (mr, nr) = unsafe { (&*m, &*n) };
    // SAFETY: resolves 32/64-bit L1 base offset.
    unsafe {
        resolve_off64(
            &mr.l1,
            mr.nodes_off,
            mr.hdr.nl1_nodes,
            size_of::<SiftScopeL1NodeC>() as u64,
            nr.node_id,
            nr.ref_off,
            (nr.flags & SIFT_L1_REL_OFF) != 0,
            out,
            err,
        )
    }
}

fn section_find(
    obj: &SiftScopeSectionC,
    len: u64,
    dir: &[SiftScopeSecEntryC],
    tag: u16,
    s: &mut SiftScopeSectionC,
) -> bool {
    for d in dir {
        if d.tag == tag {
            if d.off > len || d.len > len - d.off {
                return false;
            }
            *s = *obj;
            s.p = if !obj.p.is_null() {
                obj.p.wrapping_add(d.off as usize)
            } else {
                ptr::null()
            };
            s.off += d.off;
            s.len = d.len;
            return true;
        }
    }
    false
}

unsafe fn footer_read(
    s: &SiftScopeSectionC,
    count: &mut u32,
    pool: &mut u64,
    rec_size: u64,
    recs_off: &mut u64,
    has_hi: Option<&mut bool>,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if s.len < 16 {
        return Ok(false);
    }
    let mut f = [0u32; 2];
    // SAFETY: reads footer pair.
    let st = unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(s).cast::<c_void>(),
            s.len - 16,
            8,
            f.as_mut_ptr().cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: reads pool length.
    let st = unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(s).cast::<c_void>(),
            s.len - 8,
            8,
            ptr::from_mut(pool).cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    *count = f[0];
    let hi = (f[1] & SIFT_SEC_FOOTER_OFF64) != 0;
    let extra = if hi { u64::from(f[0]) * 4 } else { 0 };
    let need = u64::from(f[0])
        .saturating_mul(rec_size)
        .saturating_add(extra)
        .saturating_add(16);
    if need > s.len || *pool > s.len {
        return Ok(false);
    }
    *recs_off = s.len - 16 - extra - u64::from(f[0]) * rec_size;
    if let Some(h) = has_hi {
        *h = hi;
    }
    Ok(*recs_off >= *pool)
}

#[allow(clippy::too_many_arguments)]
unsafe fn footer_open(
    s: &SiftScopeSectionC,
    expect: u32,
    rec_size: u64,
    off: &mut u64,
    lazy: bool,
    expect_hi: bool,
    out_hi: Option<&mut bool>,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if !lazy {
        let mut cnt = 0u32;
        let mut pool = 0u64;
        let mut hi = false;
        // SAFETY: reads and validates section footer.
        if !unsafe { footer_read(s, &mut cnt, &mut pool, rec_size, off, Some(&mut hi), err)? }
            || cnt != expect
        {
            return Ok(false);
        }
        if let Some(o) = out_hi {
            *o = hi;
        }
        return Ok(true);
    }
    let extra = if expect_hi { u64::from(expect) * 4 } else { 0 };
    if s.len < 16 || u64::from(expect) * rec_size + extra + 16 > s.len {
        return Ok(false);
    }
    *off = s.len - 16 - extra - u64::from(expect) * rec_size;
    if let Some(o) = out_hi {
        *o = expect_hi;
    }
    Ok(true)
}

#[inline]
fn table_at<T>(p: *const c_char, off: u64) -> *const T {
    if p.is_null() {
        return ptr::null();
    }
    let q = p.wrapping_add(off as usize);
    if (q as usize) & (align_of::<T>() - 1) == 0 {
        q.cast::<T>()
    } else {
        ptr::null()
    }
}

fn filter_valid(h: &SiftScopeMetaHeaderC) -> bool {
    let ok1 = if (h.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
        h.reserved[1] <= i16::MAX as u64
    } else {
        h.reserved[1] == 0
    };
    if !ok1 {
        return false;
    }
    if (h.flags & SIFT_SMETA_DSETS) != 0 {
        u32::from(h.dset_filter_meas_p1) <= SIFT_SCOPE_MEAS_CAP
    } else {
        h.dset_filter_meas_p1 == 0
    }
}

/// C-ABI export for `sift_scope_null_filter_leaf`.
///
/// # Safety
/// `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_null_filter_leaf(m: *const SiftScopeMetaC) -> i32 {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    if (mr.hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
        mr.hdr.reserved[1] as i32
    } else {
        -1
    }
}

/// C-ABI export for `sift_scope_serves_null_filter`.
///
/// # Safety
/// `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_serves_null_filter(
    m: *const SiftScopeMetaC,
    is_null_leaf: i32,
) -> bool {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    // SAFETY: `m` is valid.
    let nfl = unsafe { sift_scope_null_filter_leaf(m) };
    (mr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0
        || (mr.hdr.flags & SIFT_SMETA_NULL_FILTERED) == 0
        || is_null_leaf == nfl
}

/// C-ABI export for `sift_scope_dset_filter_meas`.
///
/// # Safety
/// `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dset_filter_meas(m: *const SiftScopeMetaC) -> i32 {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    if (mr.hdr.flags & SIFT_SMETA_DSETS) != 0
        && mr.hdr.dset_filter_meas_p1 > 0
        && u32::from(mr.hdr.dset_filter_meas_p1) <= SIFT_SCOPE_MEAS_CAP
    {
        i32::from(mr.hdr.dset_filter_meas_p1) - 1
    } else {
        -1
    }
}

fn rings_valid(h: &SiftScopeMetaHeaderC, nrings: &mut u32) -> bool {
    let mut d = SiftScopeTopKDescC::default();
    // SAFETY: copies 8 bytes from `h.reserved[0]`.
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::from_ref(&h.reserved[0]).cast::<u8>(),
            ptr::from_mut(&mut d).cast::<u8>(),
            size_of::<SiftScopeTopKDescC>(),
        );
    }
    *nrings = 1;
    if (h.flags & SIFT_SMETA_MULTI_TOPK) == 0 {
        return h.reserved[0] == 0;
    }
    if u32::from(d.ntopk_rings) < 2
        || u32::from(d.ntopk_rings) > SIFT_SCOPE_TOPK_RINGS_CAP
        || h.time_leaf < 0
        || u32::from(d.nulls_last_mask) != (1u32 << d.ntopk_rings) - 1
    {
        return false;
    }
    for i in 0..(SIFT_SCOPE_TOPK_RINGS_CAP - 1) as usize {
        if (i < (d.ntopk_rings as usize) - 1) != (d.extra_leaf[i] >= 0) {
            return false;
        }
    }
    *nrings = u32::from(d.ntopk_rings);
    true
}

unsafe fn topk_unpack(
    m: &mut SiftScopeMetaC,
    lz4: bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    m.topk_stored = m.topk.len;
    if !lz4 {
        return Ok(true);
    }
    // SAFETY: checks LZ4 codec availability.
    if m.topk.len <= 4 || !unsafe { sift_host_colz_available(SIFT_CC_ALG_LZ4) } {
        return Ok(false);
    }
    let mut raw_len = 0u32;
    // SAFETY: reads raw_len header.
    let st = unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(&m.topk).cast::<c_void>(),
            0,
            4,
            ptr::from_mut(&mut raw_len).cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    let clen = m.topk.len - 4;
    let max_raw = u64::from(m.hdr.nkeys)
        * u64::from(m.ntopk_rings)
        * u64::from(SIFT_SCOPE_TOPK_CAP)
        * (size_of::<SiftScopeTopKEntryWideC>() as u64);
    if u64::from(raw_len) <= clen || u64::from(raw_len) / 255 > clen || u64::from(raw_len) > max_raw
    {
        return Ok(false);
    }
    // SAFETY: ensures LZ4 codec is loaded.
    let st = unsafe { sift_f2a_colz_require_lz4(c"scope topk".as_ptr(), err) };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: allocates unpacked ring buffer in current context.
    let raw = unsafe { palloc(raw_len as usize, false) }.cast::<c_char>();
    let mut owned: *mut c_char = ptr::null_mut();
    let mut view: *const c_char = ptr::null();
    // SAFETY: views compressed ring bytes.
    let st = unsafe {
        sift_f2a_bytes_view(
            ptr::from_ref(&m.topk).cast::<c_void>(),
            4,
            clen,
            &mut owned,
            &mut view,
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: frees raw buffer.
        unsafe { pfree(raw.cast::<c_void>()) };
        return Err(st);
    }
    let mut dec_eb = SiftErrBuf::zeroed();
    // SAFETY: LZ4 decompresses into `raw`.
    let dec_st = unsafe {
        sift_host_lz4_decompress(
            view.cast::<u8>(),
            clen as usize,
            raw.cast::<u8>(),
            raw_len as usize,
            &mut dec_eb,
        )
    };
    // SAFETY: frees temporary view copy if allocated.
    unsafe { pfree(owned.cast::<c_void>()) };
    if !dec_st.is_ok() {
        // SAFETY: frees raw buffer on failure.
        unsafe { pfree(raw.cast::<c_void>()) };
        return Ok(false);
    }
    m.topk_raw = raw;
    m.topk.p = raw.cast_const();
    m.topk.len = u64::from(raw_len);
    Ok(true)
}

/// FFI entrypoint for `sift_scope_meta_trim`.
///
/// # Safety
/// `m` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_meta_trim(
    m: *const SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    if !mr.chunk_trim.is_null() && !mr.chunk_reader.is_null() {
        // SAFETY: calls `chunk_trim` inside `SIFT_HOST_TRY`.
        return unsafe { sift_f2a_call_void_cb(mr.chunk_trim, mr.chunk_reader, err) };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_meta_close`.
///
/// # Safety
/// `m` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_meta_close(
    m: *mut SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    if !mr.delta_overlay.is_null() {
        // SAFETY: recursively closes delta overlay.
        let st = unsafe { sift_rs_f2a_scope_meta_close(mr.delta_overlay, err) };
        mr.delta_overlay = ptr::null_mut();
        crate::try_status!(st);
    }
    // SAFETY: invokes optional close callback.
    let close_cb = |cb: *const c_void, arg: *mut c_void| -> SiftStatus {
        if !cb.is_null() && !arg.is_null() {
            // SAFETY: calls C cleanup callback inside `SIFT_HOST_TRY`.
            unsafe { sift_f2a_call_void_cb(cb, arg, err) }
        } else {
            SiftStatus::Ok
        }
    };
    crate::try_status!(close_cb(mr.hot_unpin, mr.hot_pin));
    crate::try_status!(close_cb(mr.chunk_close, mr.chunk_reader));
    if !mr.owner.is_null() {
        // SAFETY: deletes owning memory context.
        unsafe { sift_f2a_mcxt_delete(mr.owner) };
    } else {
        if !mr.delta_buf.is_null() {
            // SAFETY: frees delta buffer.
            unsafe { pfree(mr.delta_buf.cast::<c_void>()) };
        }
        // SAFETY: gets pointer to `sift_scope_topk_read_blocks`.
        if mr.topk.read == unsafe { sift_f2a_topk_read_blocks_fn() } {
            if !mr.topk_cx.is_null() {
                // SAFETY: deletes topk cache context.
                unsafe { sift_f2a_mcxt_delete(mr.topk_cx) };
            }
            if !mr.topk.arg.is_null() {
                // SAFETY: frees topk blocks state.
                unsafe { pfree(mr.topk.arg) };
            }
        } else if !mr.topk_raw.is_null() {
            // SAFETY: frees unpacked topk buffer.
            unsafe { pfree(mr.topk_raw.cast::<c_void>()) };
        }
    }
    mr.hot_pin = ptr::null_mut();
    mr.chunk_reader = ptr::null_mut();
    mr.topk.arg = ptr::null_mut();
    mr.topk_raw = ptr::null_mut();
    mr.delta_buf = ptr::null_mut();
    mr.hot_unpin = ptr::null();
    mr.chunk_close = ptr::null();
    mr.owner = ptr::null_mut();
    mr.topk_cx = ptr::null_mut();
    mr.topk.read = ptr::null();
    SiftStatus::Ok
}
