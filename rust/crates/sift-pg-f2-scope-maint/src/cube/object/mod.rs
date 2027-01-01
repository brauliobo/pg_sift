use crate::cube::abi::Section;
use crate::cube::mpost_read::sift_rs_f2a_mpost_check;
use crate::cube::pair_ckpt::sift_rs_f2a_pck2_check;
use crate::cube::ring_io::blocks::topk_blocks;
use crate::cube::wire::{lz4_decompress_exact, require_lz4};
use crate::f2::cube::abi::{
    PG_MAX_ALLOC_SIZE, SEC_SCOPE_ABSORBED, SEC_SCOPE_BASE_BINS, SEC_SCOPE_DAYBLOCKS, SEC_SCOPE_DICT,
    SEC_SCOPE_DIMS_META, SEC_SCOPE_DSET_STREAMS, SEC_SCOPE_ENT_ROUTE, SEC_SCOPE_ENTITY_MONTH, SEC_SCOPE_EXCL,
    SEC_SCOPE_HDR, SEC_SCOPE_KEY_PART_ROUTE, SEC_SCOPE_KEYDIR, SEC_SCOPE_L0_SLICE, SEC_SCOPE_L1, SEC_SCOPE_L2,
    SEC_SCOPE_L2_YEAR, SEC_SCOPE_LAZY_GROUPS, SEC_SCOPE_LIST_CUBE, SEC_SCOPE_LIST_MEAS, SEC_SCOPE_MAP_MEAS,
    SEC_SCOPE_MEMBER_KEYS, SEC_SCOPE_MEMBER_LIST_CUBE, SEC_SCOPE_MEMBER_POSTINGS, SEC_SCOPE_MONTHMAP,
    SEC_SCOPE_OPT_DIR, SEC_SCOPE_PAIR_CKPT_V2, SEC_SCOPE_PART_CONTRIB, SEC_SCOPE_PART_CUBES, SEC_SCOPE_PART_DIR,
    SEC_SCOPE_PART_OWNER, SEC_SCOPE_TOPK, SIFT_L1_CELL_REL, SIFT_L1_HAS_BLOOM, SIFT_L1_MONTHS_FROM_DAYS,
    SIFT_L1_REL_OFF, SIFT_L2_CELL_REL, SIFT_L2_PART_LOCAL, SIFT_L2_REL_OFF, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_KEY_BLOCK,
    SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_META_VER, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_ROLLUPS_CAP, SIFT_SCOPE_SECTIONS_CAP,
    SIFT_SCOPE_TOPK_CAP, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SEC_FOOTER_OFF64, SIFT_SEC_LZ4, SIFT_SEC_TOPK_BLOCKS,
    SIFT_SEC_TOPK_BLOCKS64, SIFT_SMETA_CLUSTERED_PP, SIFT_SMETA_DSETS, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L0_OFF64,
    SIFT_SMETA_L1_OFF64, SIFT_SMETA_LIST_MEAS, SIFT_SMETA_MAP_MEAS, SIFT_SMETA_META_MAGIC, SIFT_SMETA_MULTI_TOPK,
    SIFT_SMETA_NULL_FILTERED, SIFT_SMETA_OPEN_LAZY_TOPK, SIFT_SMETA_TOPK_DELTA, SIFT_SMETA_TOPK_WIDE,
    SIFT_SMETA_VAR_TOPK, SIFT_TOPK_COMPACT_GRANS, ScopeGenerationRunV3C, SiftMeasMaskC, SiftScopeCubeAccC,
    SiftScopeDayBlockEntryC, SiftScopeDayTableC, SiftScopeDimsMetaHdrC, SiftScopeGranRefC, SiftScopeL0SliceEntryC,
    SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopeMonthCellC,
    SiftScopeMonthTableC, SiftScopeNeedMaskC, SiftScopePartMapEntryC, SiftScopeSecEntryC, SiftScopeSectionC,
    SiftScopeTopKDescC, SiftScopeTopKEntryWideC, SiftScopeTrailerC, SiftScopeYearCellC, sift_f2a_call_void_cb,
    sift_f2a_l2_month_dir_off, sift_f2a_mcxt_delete, sift_f2a_member_hash, sift_f2a_scope_key_cube_mask,
    sift_f2a_scope_key_year_cube_mask, sift_f2a_scope_slice_cube_needs, sift_f2a_v3_key_cube_needs,
    sift_f2a_v3_key_year_cube,
};
use crate::f2::cube::cube::{scope_month_of, sift_smonth_free, sift_smonth_init};
use crate::f2::cube::cubewire::{sift_rs_f2a_scube_read_ext, sift_rs_f2a_scube_read_needs};
use crate::f2::cube::dayblock::{
    sift_rs_f2a_dayblock_unpack_days, sift_rs_f2a_dayblock_unpack_mask, sift_rs_f2a_l1_days_read,
    sift_rs_f2a_smonth_from_days, sift_scope_day_of, sift_scope_day_start, sift_scope_month_start, sift_scope_year_of,
    sift_sday_free, sift_sday_init,
};
use crate::f2::cube::dayblock_sparse::sift_rs_f2a_dayblock_sparse_key_walk;
use crate::f2::cube::native_v3::{runs_base_off, sift_rs_f2a_v3_gidx_part, sift_rs_f2a_v3_meta_open};
use crate::f2::cube::ring_io::sift_rs_f2a_scope_topk_open_blocks;
use crate::f2::cube::route::sift_rs_f2a_ent_route_check;
use crate::f2::cube::wire::{WireCurC, wire_unzig};
use crate::f2::cube::{palloc, pfree};
use crate::host::sift_host_current_mcxt;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_host::SiftError;
use sift_pg_base::colz;
use sift_pg_f2_storage::host::{Record, record_bytes, record_bytes_mut};
use sift_pg_f2_storage::storage::cube::meas::{scope_base_bins_read, scope_list_meas_read, scope_map_meas_read};
pub(crate) mod gidx;
pub mod meta;
pub mod query;
use crate::f2::consts::SIFT_DAYBLOCK_KEY_PACK;
pub use gidx::{
    sift_bloom_add, sift_bloom_blocks, sift_rs_f2a_scope_gidx_part, sift_rs_f2a_scope_key_cube,
    sift_rs_f2a_scope_key_cube_mask_stored, sift_rs_f2a_scope_key_refs, sift_rs_f2a_scope_node_has_member,
    sift_rs_f2a_scope_node_hits_any, sift_rs_f2a_scope_node_refs,
};
pub use meta::{
    sift_rs_f2a_scope_l2_find_ord, sift_rs_f2a_scope_meta_ensure_topk, sift_rs_f2a_scope_meta_open_range,
    sift_rs_f2a_scope_root_ordinal,
};
pub use query::{
    sift_rs_f2a_scope_key_dayrange_cube_mask_stored, sift_rs_f2a_scope_key_dayrange_cube_stored,
    sift_rs_f2a_scope_key_days_cubes_stored, sift_rs_f2a_scope_key_year_cube,
    sift_rs_f2a_scope_key_year_cube_mask_stored, sift_rs_f2a_scope_slice_cube,
};
use sift_abi::format::SIFT_CC_ALG_LZ4;
const SIFT_PAIR_CKPT_V2_HDR_SIZE: u64 = 48;
const SIFT_MEMBER_POST_HDR_SIZE: u64 = 40;
const SIFT_ENT_ROUTE_HDR_SIZE: u64 = 32;
const BLOOM_SALT: [u32; 8] =
    [0x47b6_137b, 0x4497_4d91, 0x8824_ad5b, 0xa2b7_289d, 0x7054_95c7, 0x2df1_424b, 0x9efc_4947, 0x5c6b_fb31];
#[inline]
const fn need_all() -> SiftScopeNeedMaskC {
    legacy_need(true, true)
}
#[inline]
const fn legacy_need(distinct: bool, dim_bins: bool) -> SiftScopeNeedMaskC {
    SiftScopeNeedMaskC {
        meas_mask: SiftMeasMaskC { w: [u64::MAX, u64::MAX] },
        dim_mask: u32::MAX,
        map_mask: SiftMeasMaskC { w: [u64::MAX, u64::MAX] },
        rollup_mask: u16::MAX,
        dset_mask: if distinct { u8::MAX } else { 0 },
        distinct,
        dim_bins,
    }
}
use crate::f2::cube::emit::bytes_fit;
use crate::f2::cube::views::MetaView;
#[inline]
const fn l2_base(r: &SiftScopeL2RootC) -> u64 {
    ((r.reserved1[1] >> 32) << 32) | (r.all_cube_off as u64)
}
fn record_at<T: Record>(table: &[T], sec: Section<'_>, base_off: u64, count: u32, idx: u32) -> Result<T, SiftError> {
    if idx >= count {
        let msg = format!("corrupt scope object: entry {idx} of a table of {count}");
        return Err(crate::err_of(SiftStatus::ErrCorruptIndex, &msg));
    }
    table.get(idx as usize).map_or_else(|| sec.read_nth(base_off, idx), |record| Ok(*record))
}
pub fn root_at(m: &SiftScopeMetaC, ord: u32) -> Result<SiftScopeL2RootC, SiftError> {
    record_at(MetaView::new(m).roots(), m.l2.get(), m.roots_off, m.hdr.nkeys, ord)
}
pub fn node_at(m: &SiftScopeMetaC, idx: u32) -> Result<SiftScopeL1NodeC, SiftError> {
    record_at(MetaView::new(m).nodes(), m.l1.get(), m.nodes_off, m.hdr.nl1_nodes, idx)
}
fn slice_at(m: &SiftScopeMetaC, idx: u32) -> Result<SiftScopeL0SliceEntryC, SiftError> {
    record_at(MetaView::new(m).slices(), m.l0.get(), m.slices_off, m.hdr.nl0_slices, idx)
}
pub fn part_at(m: &SiftScopeMetaC, idx: u32) -> Result<SiftScopePartMapEntryC, SiftError> {
    if m.is_native_v3() {
        let run: ScopeGenerationRunV3C =
            record_at(&[], m.part_dir.get(), runs_base_off(&m.root_v3), m.hdr.nparts, idx)?;
        return Ok(SiftScopePartMapEntryC {
            part_gen: run.part_gen,
            base_granule_idx: run.local_base as u32,
            ngranules: run.granule_count,
        });
    }
    record_at(MetaView::new(m).parts(), m.partmap.get(), 0, m.hdr.nparts, idx)
}
pub fn key_is_part_local(m: &SiftScopeMetaC, ord: u32) -> Result<bool, SiftError> {
    Ok(m.is_native_v3() && ord < m.hdr.nkeys && (root_at(m, ord)?.flags & SIFT_L2_PART_LOCAL) != 0)
}
fn resolve_off64<T>(
    sec: Section<'_>,
    table_off: u64,
    count: u32,
    id: u32,
    lo: u32,
    is_off64: bool,
) -> Result<u64, SiftError> {
    if !is_off64 {
        return Ok(u64::from(lo));
    }
    let hi: u32 = sec.read_nth(table_off + u64::from(count) * size_of::<T>() as u64, id)?;
    Ok((u64::from(hi) << 32) | u64::from(lo))
}
pub fn sift_rs_f2a_scope_l0_cube_off(
    m: &SiftScopeMetaC,
    slice_id: u32,
    slice: &SiftScopeL0SliceEntryC,
) -> Result<u64, SiftError> {
    resolve_off64::<SiftScopeL0SliceEntryC>(
        m.l0.get(),
        m.slices_off,
        m.hdr.nl0_slices,
        slice_id,
        slice.cube_off,
        m.l0_off64,
    )
}
pub fn sift_rs_f2a_scope_l1_base(m: &SiftScopeMetaC, n: &SiftScopeL1NodeC) -> Result<u64, SiftError> {
    resolve_off64::<SiftScopeL1NodeC>(
        m.l1.get(),
        m.nodes_off,
        m.hdr.nl1_nodes,
        n.node_id,
        n.ref_off,
        (n.flags & SIFT_L1_REL_OFF) != 0,
    )
}
fn footer_read(s: Section<'_>, rec_size: u64) -> Result<Option<(u32, u64, bool)>, SiftError> {
    let Some(at) = s.len().checked_sub(16) else {
        return Ok(None);
    };
    let [count, flags]: [u32; 2] = s.read(at)?;
    let pool: u64 = s.read(at + 8)?;
    let hi = (flags & SIFT_SEC_FOOTER_OFF64) != 0;
    let table = u64::from(count).saturating_mul(rec_size).saturating_add(if hi { u64::from(count) * 4 } else { 0 });
    if table > at || pool > s.len() {
        return Ok(None);
    }
    let off = at - table;
    Ok((off >= pool).then_some((count, off, hi)))
}
fn footer_open(
    s: Section<'_>,
    expect: u32,
    rec_size: u64,
    lazy: bool,
    expect_hi: bool,
) -> Result<Option<(u64, bool)>, SiftError> {
    if !lazy {
        return Ok(footer_read(s, rec_size)?.filter(|f| f.0 == expect).map(|(_, off, hi)| (off, hi)));
    }
    let table = u64::from(expect) * (rec_size + if expect_hi { 4 } else { 0 });
    Ok(s.len().checked_sub(table + 16).map(|off| (off, expect_hi)))
}
#[inline]
fn table_at<T: Record>(sec: Section<'_>, off: u64) -> *const T {
    match sec.memory().and_then(|bytes| bytes.get(off as usize..)) {
        Some(bytes) if bytes.as_ptr().cast::<T>().is_aligned() => bytes.as_ptr().cast(),
        _ => ptr::null(),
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
pub(crate) fn sift_scope_null_filter_leaf(m: &SiftScopeMetaC) -> i32 {
    let mr = m;
    if (mr.hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 { mr.hdr.reserved[1] as i32 } else { -1 }
}
pub(crate) fn sift_scope_serves_null_filter(m: &SiftScopeMetaC, is_null_leaf: i32) -> bool {
    let mr = &*m;
    let nfl = sift_scope_null_filter_leaf(m);
    (mr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0 || (mr.hdr.flags & SIFT_SMETA_NULL_FILTERED) == 0 || is_null_leaf == nfl
}
pub(crate) fn sift_scope_dset_filter_meas(m: &SiftScopeMetaC) -> i32 {
    let mr = m;
    if (mr.hdr.flags & SIFT_SMETA_DSETS) != 0
        && mr.hdr.dset_filter_meas_p1 > 0
        && u32::from(mr.hdr.dset_filter_meas_p1) <= SIFT_SCOPE_MEAS_CAP
    {
        i32::from(mr.hdr.dset_filter_meas_p1) - 1
    } else {
        -1
    }
}
pub(crate) fn topk_desc(h: &SiftScopeMetaHeaderC) -> SiftScopeTopKDescC {
    let mut desc = SiftScopeTopKDescC::default();
    record_bytes_mut(core::slice::from_mut(&mut desc))
        .copy_from_slice(&record_bytes(&h.reserved)[..size_of::<SiftScopeTopKDescC>()]);
    desc
}
fn rings_valid(h: &SiftScopeMetaHeaderC) -> Option<u32> {
    if (h.flags & SIFT_SMETA_MULTI_TOPK) == 0 {
        return (h.reserved[0] == 0).then_some(1);
    }
    let d = topk_desc(h);
    let n = usize::from(d.ntopk_rings);
    let valid = (2..=SIFT_SCOPE_TOPK_RINGS_CAP).contains(&n)
        && h.time_leaf >= 0
        && u32::from(d.nulls_last_mask) == (1u32 << n) - 1
        && d.extra_leaf[..SIFT_SCOPE_TOPK_RINGS_CAP - 1]
            .iter()
            .enumerate()
            .all(|(i, &leaf)| (i < n - 1) == (leaf >= 0));
    valid.then_some(n as u32)
}
unsafe fn topk_unpack(m: &SiftScopeMetaC) -> Result<bool, SiftError> {
    let topk = m.topk.get();
    m.topk_stored.set(topk.len());
    if topk.len() <= 4 || !colz::available(SIFT_CC_ALG_LZ4) {
        return Ok(false);
    }
    let raw_len = u64::from(topk.read::<u32>(0)?);
    let clen = topk.len() - 4;
    let max_raw = u64::from(m.hdr.nkeys)
        * u64::from(m.ntopk_rings)
        * SIFT_SCOPE_TOPK_CAP as u64
        * (size_of::<SiftScopeTopKEntryWideC>() as u64);
    if raw_len <= clen || raw_len / 255 > clen || raw_len > max_raw {
        return Ok(false);
    }
    require_lz4()?;
    unsafe {
        let raw = palloc(raw_len as usize, false);
        let rings = sift_pg_base::guard::opt_slice_mut(raw, raw_len as usize);
        match topk.view(4, clen).map(|packed| lz4_decompress_exact(&packed, rings)) {
            Ok(true) => {}
            failed => {
                pfree(raw);
                return failed;
            }
        }
        m.topk_raw.set(raw.cast());
        m.topk.set(Section::from(&*rings));
    }
    Ok(true)
}
pub unsafe fn sift_rs_f2a_scope_meta_trim(m: &SiftScopeMetaC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mr = m;
        if !mr.chunk_trim.is_null() && !mr.chunk_reader.is_null() {
            return sift_f2a_call_void_cb(mr.chunk_trim, mr.chunk_reader);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_scope_meta_close(m: *mut SiftScopeMetaC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mr = &mut *m;
        if !mr.delta_overlay.is_null() {
            let res = sift_rs_f2a_scope_meta_close(mr.delta_overlay);
            mr.delta_overlay = ptr::null_mut();
            res?;
        }
        let close_cb = |cb: *const c_void, arg: *mut c_void| -> Result<(), sift_host::SiftError> {
            if !cb.is_null() && !arg.is_null() { sift_f2a_call_void_cb(cb, arg) } else { Ok(()) }
        };
        close_cb(mr.hot_unpin, mr.hot_pin)?;
        close_cb(mr.chunk_close, mr.chunk_reader)?;
        if !mr.owner.is_null() {
            sift_f2a_mcxt_delete(mr.owner);
        } else {
            if !mr.delta_buf.is_null() {
                pfree(mr.delta_buf);
            }
            let topk = mr.topk.get();
            if let Some(blocks) = topk_blocks(topk) {
                sift_f2a_mcxt_delete(mr.topk_cx.get());
                pfree(blocks);
            } else {
                pfree(mr.topk_raw.get());
            }
        }
        mr.hot_pin = ptr::null_mut();
        mr.chunk_reader = ptr::null_mut();
        mr.topk.clear();
        mr.topk_raw.set(ptr::null_mut());
        mr.delta_buf = ptr::null_mut();
        mr.hot_unpin = ptr::null();
        mr.chunk_close = ptr::null();
        mr.owner = ptr::null_mut();
        mr.topk_cx.set(ptr::null_mut());
        Ok(())
    }
}
