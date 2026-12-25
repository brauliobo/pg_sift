//! Direct Rust orchestration replacing non-PG parts of `src/col/f2/preagg/{am.c, pg_bridge.c}`.

use crate::f2c_preagg_derived_ffi::pdl_pg::derived_am::sift_derived_part_id;
use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_corrupt;
use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_seg_corrupt;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_fail_corrupt;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_index_has_lookup;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_is_parallel_worker;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_preagg_family_predicate_hash;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_preagg_index_granularity;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
#[inline]
unsafe fn sift_derived_list_stamps_current(
    verdict: *mut c_void,
    lookup: *const SiftDerivedListPart,
    snap: *mut c_void,
) -> bool {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_derived_list_stamps_current(
            verdict.cast(),
            lookup,
            snap,
        )
    }
}
#[inline]
unsafe fn sift_derived_list_slots_current(
    dlp: *const SiftDerivedListPart,
    start: u32,
    nslots: u32,
    base_rel: *mut c_void,
    schema: *const c_void,
    snap: *mut c_void,
) -> bool {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_derived_list_slots_current(
            dlp.cast_mut().cast(),
            start,
            nslots,
            base_rel,
            schema.cast(),
            snap,
        )
    }
}
#[inline]
unsafe fn sift_host_preagg_packed_dv_deser(
    index: *mut c_void,
    part: *const c_void,
    hdr: *const c_void,
    len: u64,
    rows: u64,
    dir: *const CSiftGranuleDesc,
) -> *mut c_void {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_packed_dv_deser(
            index,
            part.cast(),
            hdr,
            len,
            rows,
            dir.cast(),
        ))
        .cast()
    }
}
#[inline]
unsafe fn sift_host_preagg_verdict_cert_get(
    verdict: *const c_void,
    snap: *mut c_void,
    cur_out: *mut bool,
) -> bool {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_verdict_cert_get(
            verdict.cast(),
            snap,
            cur_out,
        )
    }
}
#[inline]
unsafe fn sift_host_preagg_verdict_cert_set(verdict: *mut c_void, snap: *mut c_void, cur: bool) {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_verdict_cert_set(
            verdict.cast(),
            snap,
            cur,
        )
    }
}
#[inline]
unsafe fn sift_host_preagg_verdict_cert_info(
    verdict: *const c_void,
    stamps_out: *mut SiftConnStamp,
) -> bool {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_verdict_cert_info(
            verdict.cast(),
            stamps_out,
        )
    }
}
#[inline]
unsafe fn sift_host_preagg_stamp_part(
    hdr: *const CDerivedListHdr,
    index: *mut c_void,
    where_str: *const c_char,
    e_stamp: *const SiftConnStamp,
    l_stamp: *const SiftConnStamp,
    out: *mut SiftDerivedListPart,
) {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_stamp_part(
            hdr.cast(),
            index,
            where_str,
            e_stamp,
            l_stamp,
            out,
        )
    }
}
use crate::f2d_storage_ffi::f2_journal_ffi::ops::sift_f2_journal_flush;
use crate::f2d_storage_ffi::f2_root_rel_ffi::meta::sift_col_meta_upgrade_minor;
use crate::maint_pg_ffi::vacuum::sift_vacuum_maint_snap;
use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section;

#[inline]
unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), part_id) }
}
#[inline]
unsafe fn sift_part_read_section_prefix(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
    len: u64,
    dst: *mut c_void,
) {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section_prefix(
            rel,
            part,
            sec.cast(),
            len,
            dst,
        )
    }
}
#[inline]
unsafe fn sift_part_read_section_bytes(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section_bytes(
            rel,
            part,
            sec.cast(),
            off,
            len,
            dst,
        )
    }
}
use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2c_preagg_derived_ffi::inline_compat::preagg_cube_desc_unpack as sift_preagg_cube_desc_unpack;
use crate::f2c_preagg_derived_ffi::inline_compat::preagg_wire_layout_buf as sift_preagg_wire_layout_buf;
use crate::f2c_preagg_derived_ffi::inline_compat::sift_f2d_f24_ext_write_allowed as f24_cell_counts_write_allowed;
use crate::f2c_preagg_derived_ffi::lookup_host_rs::{
    sift_derived_list_mvcc_bypass, sift_derived_list_mvcc_ok, sift_derived_list_unlock,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_PART_FLAG_DV_SETTLED};

use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::record::is_synthetic_gen;
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_CUBES;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::{SiftPartBuf, SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CSecInput;
use crate::r3_f2_pc_ffi::lookup_impact_ffi::{
    CLookupPartImpact, CLookupPlanCtx, sift_lookup_plan_part,
};
use crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::derived_abi::{
    SiftConnStamp, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
    SiftDerivedSourcePart,
};
use super::super::derived_ledger_api::dir::sift_derived_ledger_first;
use super::super::derived_ledger_api::{
    record_granule_span, record_is_slice, record_slice_offset, sift_derived_get,
};
use super::super::lookup_deps::SiftDerivedListPart;
use super::super::lookup_read_api::{sift_derived_list_close, sift_derived_list_open};
use super::super::preagg_cond_io::{
    SiftPreaggCondEntry, SiftPreaggCondPart, SiftPreaggCondSecHdr, SiftPreaggCondStreamDesc,
    sift_preagg_cond_build_add_granule, sift_preagg_cond_build_begin,
    sift_preagg_cond_build_finish,
};
use super::super::preagg_distinct::{SiftDictEnc, sift_preagg_dist_decode};
use super::super::preagg_fresh_ffi::{
    sift_rs_preagg_packed_dv_check, sift_rs_preagg_record_reusable,
};
use super::super::preagg_meta::{
    SiftPreaggFamilyMeta, sift_preagg_cell_counts_serialize, sift_preagg_cell_counts_validate,
    sift_preagg_family_meta_decode, sift_preagg_family_meta_serialize,
};
use super::super::preagg_plan::SiftColIn;
use super::super::preagg_soa_pack::SiftPreaggSecHdr;
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::build_read::{sift_preagg_physical_columns, sift_preagg_read_granule};
use crate::f2_derived_compact_ffi::preagg_rollup::sift_preagg_sec_gran_cells;
use crate::r3_f2_pc_ffi::lookup_raw_map::CDerivedListHdr;

const SIFT_DERIVED_PART_ID: u32 = 1;
const SIFT_DERIVED_SRC_PATCHED: u32 = 32;
const SIFT_DERIVED_GRANULE_PAYLOAD: u32 = 1u32 << 4;
const SIFT_DERIVED_LOOKUP_STAMPS: u32 = 1u32 << 9;
const SIFT_DERIVED_BASE_DICT_REF: u32 = 1u32 << 3;
const SIFT_DERIVED_LIST_REFS: u16 = 2;
const SIFT_DERIVED_LIST_BYPASS_ONLY: u16 = 1;
const SIFT_PREAGG_GLOBAL: c_int = 2;
const SIFT_PREAGG_GRANULE: c_int = 1;
const SIFT_PARTHDR_VERSION_2_4: u16 = 4;
const SIFT_SEC_FLAG_COMPRESSED: u16 = 4;
const SIFT_CFAM_DICT_BASE_REF: u16 = 1u16 << 0;
const SIFT_CFAM_DICT_OWN: u16 = 1u16 << 1;
const SIFT_CFAM_DICT_IMAGE32: u16 = 1u16 << 2;
const SIFT_PAG_COND_MAGIC: u32 = 1_396_916_560;
const SIFT_PAG_COND_VERSION: u16 = 1;
const SIFT_PREAGG_COND_MAX_STREAMS: u16 = 16;
const SIFT_PREAGG_MAGIC: u32 = 843_530_576;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CF24SpecInfo {
    granularity: c_int,
    ncubes: c_int,
    ncond_streams: c_int,
    ncols: c_int,
    has_dict_leaves: bool,
    has_image_leaves: bool,
    _pad0: [u8; 6],
    predicate: *const c_void,
    plan: *const c_void,
    cond_streams: *const SiftPreaggCondStreamDesc,
    input_leaves: *const c_void,
}

unsafe extern "C" {
    static sift_format_write_ceiling: c_int;
    static sift_format_version: c_int;

    fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void;
    fn MemoryContextReset(cx: *mut c_void);
    fn MemoryContextDelete(cx: *mut c_void);

    fn bms_next_member(a: *const c_void, prevbit: c_int) -> c_int;
    fn sift_col_meta_read(rel: *mut c_void) -> super::abi::CColMetaPageData;

}

/* ---- 1. AM freshness & DV helpers (formerly col/f2/preagg/am.c) ---- */

/// Checks whether a prior derived record is reusable for `source` (`sift_preagg_reuse_part`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_reuse_part(
    index: *mut c_void,
    source: *const SiftDerivedSourcePart,
    old: *const SiftDerivedRecord,
) -> bool {
    if old.is_null() {
        return false;
    }
    let mut reusable = false;
    // SAFETY: `source` and `old` are valid.
    unsafe {
        let part = &(*source).part;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_record_reusable(
                (*old).link.flags,
                (*old).link.src_dv_gen,
                (*old).link.src_ndead,
                part.dv_blk != INVALID_BLOCK_NUMBER,
                (part.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0,
                part.dv_gen,
                part.ndead as u32,
                (*source).patched,
                sift_preagg_index_granularity(index) == SIFT_PREAGG_GLOBAL,
                &mut reusable,
                eb,
            )
        });
    }
    reusable
}

/// Loads and validates a packed deletion vector on a derived preagg part (`sift_preagg_packed_dv`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_packed_dv(
    index: *mut c_void,
    record: *const SiftDerivedRecord,
    part: *const c_void,
    ng: u32,
    rows: u64,
    dir: *const CSiftGranuleDesc,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut len = 0u64;
        let hdr = sift_part_read_section(
            index,
            part,
            sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16,
            &mut len,
        );
        let mut verdict: c_int = 0;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_packed_dv_check(
                (*record).link.flags,
                (*record).link.src_gen,
                (*record).link.src_dv_gen,
                (*record).link.src_ndead,
                record_is_slice(&*record),
                hdr.cast(),
                len,
                ng,
                rows,
                &mut verdict,
                eb,
            )
        });
        if verdict == 2 {
            sift_host_derived_seg_corrupt(
                index,
                (*part.cast::<super::abi::CPart>()).hdr.part_gen,
                c"The packed pre-aggregate stores an unsettled deletion vector.".as_ptr(),
            );
        }
        if verdict == 3 {
            sift_host_derived_seg_corrupt(
                index,
                (*part.cast::<super::abi::CPart>()).hdr.part_gen,
                c"The packed pre-aggregate has an invalid deletion vector header.".as_ptr(),
            );
        }
        if verdict == 0 {
            return ptr::null_mut();
        }
        let dv = sift_host_preagg_packed_dv_deser(index, part, hdr, len, rows, dir);
        sift_host_free(hdr);
        dv
    }
}

/// Slices a `SiftDv` to `[start, start + ng)` (`sift_preagg_dv_slice`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dv_slice(
    dv: *const c_void,
    start: u32,
    ng: u32,
    out: *mut c_void,
    grans_out: *mut *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG alloc.
    unsafe {
        if dv.is_null() {
            return false;
        }
        let cdv = &*dv.cast::<super::abi::CDv>();
        let stop = start + ng;
        let mut ndirty = 0usize;
        for i in 0..(cdv.ndirty.max(0) as usize) {
            let g = &*cdv.gran.add(i);
            if g.granule_id >= start && g.granule_id < stop && g.ndead > 0 {
                ndirty += 1;
            }
        }
        if ndirty == 0 {
            return false;
        }
        let grans = host_alloc_bytes(ndirty * size_of::<super::abi::CDvGran>(), false)
            .cast::<super::abi::CDvGran>();
        let mut k = 0usize;
        for i in 0..(cdv.ndirty.max(0) as usize) {
            let g = &*cdv.gran.add(i);
            if g.granule_id >= start && g.granule_id < stop && g.ndead > 0 {
                let mut cp = *g;
                cp.granule_id -= start;
                *grans.add(k) = cp;
                k += 1;
            }
        }
        let dst = out.cast::<super::abi::CDv>();
        *dst = *cdv;
        (*dst).ngranules = ng;
        (*dst).ndirty = ndirty as c_int;
        (*dst).gran = grans;
        *grans_out = grans.cast();
        true
    }
}

unsafe fn read_list_hdr(
    index: *mut c_void,
    desc: *const SiftPartDesc,
    hdr: *mut CDerivedListHdr,
    part_out: *mut *mut c_void,
) -> *mut c_char {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let part = sift_part_open_desc(index, desc, sift_derived_part_id(index));
        let sec = sift_part_section(
            part,
            sift_f2_wire::tags::SiftSectionTag::SecDerivedList as u16,
        );
        if sec.is_null() {
            sift_host_derived_corrupt(
                index,
                c"A lookup preaggregate part has no list header.".as_ptr(),
            );
        }
        sift_part_read_section_prefix(
            index,
            part,
            sec,
            size_of::<CDerivedListHdr>() as u64,
            hdr.cast(),
        );
        let mut where_str: *mut c_char = ptr::null_mut();
        if (*hdr).where_str_len > 0 {
            let wlen = (*hdr).where_str_len as usize;
            where_str = host_alloc_bytes(wlen + 1, false).cast::<c_char>();
            sift_part_read_section_bytes(
                index,
                part,
                sec,
                u64::from((*hdr).where_str_off),
                u64::from((*hdr).where_str_len),
                where_str.cast(),
            );
            *where_str.add(wlen) = 0;
        }
        if !part_out.is_null() {
            *part_out = part;
        }
        where_str
    }
}

/// Checks ledger-wide certified lookup freshness (`sift_preagg_certified_lookup_current`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_certified_lookup_current(
    index: *mut c_void,
    meta: *const c_void,
    ledger: *const SiftDerivedLedger,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if !sift_host_preagg_index_has_lookup(index) {
            return true;
        }
        if ledger.is_null() || !(*ledger).lookup_certified {
            return false;
        }
        let snap = sift_vacuum_maint_snap(false);
        if snap.is_null() {
            return false;
        }
        let mut current = false;
        if sift_host_preagg_verdict_cert_get((*ledger).verdict, snap, &mut current) {
            return current;
        }
        let mut first = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
        if (*ledger).n > 0 {
            sift_derived_get(ledger, 0, &mut first);
        } else if !meta.is_null()
            && (*meta.cast::<super::abi::CColMetaPageData>()).nderived_links > 0
        {
            let mut hdr_tmp = SiftDerivedLinkHeader::default();
            if !sift_derived_ledger_first(index, meta, &mut hdr_tmp, &mut first) {
                return false;
            }
        } else {
            return false;
        }
        if is_synthetic_gen(first.link.src_gen) || first.link.derived_gen == 0 {
            return false;
        }
        let saved = sift_f2c_current_mem_ctx().cast::<c_void>();
        let cx = sift_mem_allocset_create(saved, c"sift preagg certified lookup".as_ptr());
        MemoryContextSwitchTo(cx);
        let mut hdr = MaybeUninit::<CDerivedListHdr>::zeroed().assume_init();
        let where_str = read_list_hdr(index, &first.part, &mut hdr, ptr::null_mut());
        hdr.flags &= !SIFT_DERIVED_LIST_BYPASS_ONLY;
        let mut lookup = MaybeUninit::<SiftDerivedListPart>::zeroed().assume_init();
        sift_host_preagg_stamp_part(
            &hdr,
            index,
            where_str,
            &(*ledger).certified_lookup[0],
            &(*ledger).certified_lookup[1],
            &mut lookup,
        );
        if !(*ledger).verdict.is_null() {
            current = sift_derived_list_stamps_current((*ledger).verdict, &lookup, snap);
        } else {
            if !sift_host_preagg_is_parallel_worker() {
                sift_f2_journal_flush();
            }
            current = sift_derived_list_mvcc_ok(&lookup, snap);
            if current {
                sift_derived_list_unlock(&lookup);
            }
        }
        MemoryContextSwitchTo(saved);
        MemoryContextDelete(cx);
        sift_host_preagg_verdict_cert_set((*ledger).verdict, snap, current);
        current
    }
}

/// Checks whether a single derived preagg source record's lookup stamps are current (`sift_preagg_index_source_current`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_index_source_current(
    index: *mut c_void,
    base: *const c_void,
    old: *const SiftDerivedRecord,
    verdict: *mut c_void,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_IN_SOURCE_CURRENT,
    );
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if !sift_host_preagg_index_has_lookup(index) {
            return true;
        }
        let snap = sift_vacuum_maint_snap(false);
        if snap.is_null() {
            return false;
        }
        if (*old).link.derived_gen == 0 {
            let cbase = base.cast::<super::abi::CDerivedBase>();
            let table_global = !cbase.is_null()
                && !(*cbase).store.is_null()
                && (*(*(*cbase).store).host).host_kind == 1
                && sift_preagg_index_granularity(index) == 2;
            return ((*old).link.flags & SIFT_DERIVED_SRC_PATCHED) != 0 && table_global;
        }
        let mut cert_stamps = [SiftConnStamp::default(); 2];
        let v_cert = !verdict.is_null()
            && sift_host_preagg_verdict_cert_info(verdict, cert_stamps.as_mut_ptr());
        let mut current = false;
        if v_cert && sift_host_preagg_verdict_cert_get(verdict, snap, &mut current) && current {
            return true;
        }
        let saved = sift_f2c_current_mem_ctx().cast::<c_void>();
        let cx = sift_mem_allocset_create(saved, c"sift preagg lookup stamp".as_ptr());
        MemoryContextSwitchTo(cx);
        let mut hdr = MaybeUninit::<CDerivedListHdr>::zeroed().assume_init();
        let mut part: *mut c_void = ptr::null_mut();
        let where_str = read_list_hdr(index, &(*old).part, &mut hdr, &mut part);
        let mut lookup = MaybeUninit::<SiftDerivedListPart>::zeroed().assume_init();
        if v_cert {
            let mut cert_hdr = hdr;
            cert_hdr.flags &= !SIFT_DERIVED_LIST_BYPASS_ONLY;
            let mut cert = MaybeUninit::<SiftDerivedListPart>::zeroed().assume_init();
            sift_host_preagg_stamp_part(
                &cert_hdr,
                index,
                where_str,
                &cert_stamps[0],
                &cert_stamps[1],
                &mut cert,
            );
            current = sift_derived_list_stamps_current(verdict, &cert, snap);
            sift_host_preagg_verdict_cert_set(verdict, snap, current);
            sift_host_preagg_stamp_part(
                &hdr,
                index,
                where_str,
                &cert_stamps[0],
                &cert_stamps[1],
                &mut lookup,
            );
            if !current && (hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0 {
                current = sift_derived_list_stamps_current(verdict, &lookup, snap);
            }
        } else {
            let has_stamps = ((*old).link.flags
                & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS))
                != 0;
            let es = if has_stamps {
                &raw const (*old).lookup_stamp[0]
            } else {
                ptr::null()
            };
            let ls = if has_stamps {
                &raw const (*old).lookup_stamp[1]
            } else {
                ptr::null()
            };
            sift_host_preagg_stamp_part(&hdr, index, where_str, es, ls, &mut lookup);
            current = sift_derived_list_stamps_current(verdict, &lookup, snap);
        }
        if !current
            && ((lookup.hdr.flags & SIFT_DERIVED_LIST_REFS) != 0
                || !sift_part_section(
                    part,
                    sift_f2_wire::tags::SiftSectionTag::SecLookupDeps as u16,
                )
                .is_null())
            && !base.is_null()
        {
            let dlp = sift_derived_list_open(index, part.cast());
            let rlen = record_granule_span(&*old);
            let pstart = record_slice_offset(&*old);
            let nslots = if rlen > 0 {
                rlen
            } else {
                (*part.cast::<super::abi::CPart>()).hdr.ngranules
            };
            if sift_derived_list_mvcc_bypass(dlp, snap) {
                let cbase = base.cast::<super::abi::CDerivedBase>();
                let brel = (*cbase).rel;
                let schema = (*(*cbase).store).schema.cast::<c_void>();
                current = sift_derived_list_slots_current(dlp, pstart, nslots, brel, schema, snap);
                #[cfg(feature = "testing")]
                if current {
                    sift_preagg_refresh_stats.lookup_exact_matches += i64::from(nslots);
                }
                sift_derived_list_unlock(dlp);
            }
            sift_derived_list_close(dlp);
        }
        MemoryContextSwitchTo(saved);
        MemoryContextDelete(cx);
        current
    }
}

/// Validates lookup freshness for a source part (`sift_preagg_validate_lookup`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_validate_lookup(
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    source: *const SiftDerivedSourcePart,
    ledger: *const SiftDerivedLedger,
    lookup_view: *mut CDerivedListBuildView,
    verdict: *mut c_void,
    lctx: *mut CLookupPlanCtx,
    note_stats: bool,
    dirty_bits: *mut u64,
    impact: *mut CLookupPartImpact,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_PREAGG_VALIDATE_LOOKUP,
    );
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_VALIDATE_PART_RECORDS,
    );
    // SAFETY: delegates directly to `sift_lookup_plan_part`.
    unsafe {
        sift_lookup_plan_part(
            index,
            base,
            spec,
            source,
            ledger,
            lookup_view,
            verdict,
            lctx,
            false,
            note_stats,
            dirty_bits,
            impact,
        )
    }
}

/* ---- 2. Bridge section helpers (formerly col/f2/preagg/pg_bridge.c) ---- */

/// Decodes distinct values or raises corrupt error (`sift_preagg_dist_values`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dist_values(
    dref: *const crate::f2_derived_compact_ffi::preagg_types::SiftPreaggDistRef,
    bytes: *const u8,
    out: *mut i64,
    cap: u32,
) -> u32 {
    // SAFETY: delegates to `sift_preagg_dist_decode`.
    unsafe {
        let n = sift_preagg_dist_decode(dref, bytes, out, cap);
        if n == u32::MAX {
            sift_host_preagg_fail_corrupt(
                c"sift: a list of distinct values is longer than its bytes".as_ptr(),
            );
        }
        n
    }
}

/// Appends optional `(sift_f2_wire::tags::SiftSectionTag::SecPreaggCellCounts as u16)` section (`sift_preagg_cell_counts_build_sec`).
///
/// # Safety
/// `secs` and `nsec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cell_counts_build_sec(
    hdr_ver: u16,
    secs: *mut CSecInput,
    nsec: *mut c_int,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if hdr_ver < SIFT_PARTHDR_VERSION_2_4 || !f24_cell_counts_write_allowed() {
            return;
        }
        let n = *nsec;
        let mut pag_idx: c_int = -1;
        for i in 0..n {
            let s = &*secs.add(i as usize);
            if s.tag == sift_f2_wire::tags::SiftSectionTag::SecPreaggCellCounts as u16 {
                return;
            }
            if s.tag == sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16
                && !s.data.is_null()
                && s.len > 0
                && s.fill.is_none()
                && (s.flags & SIFT_SEC_FLAG_COMPRESSED) == 0
            {
                pag_idx = i;
            }
        }
        if pag_idx < 0 {
            return;
        }
        let pag = &*secs.add(pag_idx as usize);
        let mut cc_len = 0u64;
        let cc_data = sift_preagg_cell_counts_serialize(pag.data, pag.len, &mut cc_len);
        if cc_data.is_null() || cc_len == 0 {
            return;
        }
        *secs.add(n as usize) = CSecInput {
            tag: sift_f2_wire::tags::SiftSectionTag::SecPreaggCellCounts as u16,
            data: cc_data,
            len: cc_len,
            ..CSecInput::default()
        };
        *nsec = n + 1;
    }
}

/// Reads and validates `(sift_f2_wire::tags::SiftSectionTag::SecPreaggCellCounts as u16)` (`sift_preagg_cell_counts_read`).
pub(super) unsafe fn read_optional_sec(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    len_out: &mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if part.is_null() || sift_part_section(part, tag).is_null() {
            *len_out = 0;
            return ptr::null_mut();
        }
        sift_part_read_section(rel, part, tag, len_out)
    }
}

/// Validates and returns raw cell-counts section (`sift_preagg_cell_counts_read`).
///
/// # Safety
/// `rel` and `part` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cell_counts_read(
    rel: *mut c_void,
    part: *const c_void,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut len = 0u64;
        let raw = read_optional_sec(
            rel,
            part,
            sift_f2_wire::tags::SiftSectionTag::SecPreaggCellCounts as u16,
            &mut len,
        );
        if raw.is_null() {
            return ptr::null_mut();
        }
        if !sift_preagg_cell_counts_validate(raw, len, ptr::null(), 0) {
            sift_host_free(raw);
            return ptr::null_mut();
        }
        raw
    }
}

/// Reads and decodes `(sift_f2_wire::tags::SiftSectionTag::SecPreaggFamilyMeta as u16)` (`sift_preagg_family_meta_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_family_meta_read(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut SiftPreaggFamilyMeta,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        ptr::write_bytes(out, 0, 1);
        if part.is_null()
            || sift_part_section(
                part,
                sift_f2_wire::tags::SiftSectionTag::SecPreaggFamilyMeta as u16,
            )
            .is_null()
        {
            return false;
        }
        let mut len = 0u64;
        let raw = sift_part_read_section(
            rel,
            part,
            sift_f2_wire::tags::SiftSectionTag::SecPreaggFamilyMeta as u16,
            &mut len,
        );
        if raw.is_null() {
            return false;
        }
        let ok = sift_preagg_family_meta_decode(raw, len, out);
        sift_host_free(raw);
        ok
    }
}

/// Ensures index metapage has F2.4 family meta compat flag (`sift_preagg_family_meta_ensure_compat`).
///
/// # Safety
/// `index` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_family_meta_ensure_compat(index: *mut c_void) {
    // SAFETY: delegates metapage check/upgrade to PG leaf.
    unsafe {
        let meta = sift_col_meta_read(index);
        if meta.format_minor < SIFT_F2_FMT_2_4 || (meta.compat_flags & (1u64 << 28)) == 0 {
            sift_col_meta_upgrade_minor(index, SIFT_F2_FMT_2_4, 1u64 << 28);
        }
    };
}

mod cond;
pub use cond::*;
