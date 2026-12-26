//! Direct Rust orchestration replacing `src/col/f2/preagg/build_index_cd.c`.

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
use crate::f2d_storage_ffi::trampolines_api::sift_granule_state_ensure_compat;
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
unsafe fn sift_dv_read(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
    grows: *const u16,
) -> *mut c_void {
    unsafe {
        (crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_read(rel, desc.cast(), part_id, grows))
            .cast()
    }
}
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::inline_compat::preagg_part_delta_ok as sift_preagg_part_delta_ok;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_PREAGG_DEAD_MAX;
use crate::f2::preagg::common::SIFT_DERIVED_BATCH_CD;
use crate::f2::preagg::common::SIFT_DERIVED_HAS_WHERE_EXC;
use crate::f2::preagg::common::SIFT_DERIVED_PART_PARTIALS;
use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, PG_MAX_ALLOC_SIZE};

use crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_gran_map;
use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartIn, CSecInput};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::derived_abi::{SiftDerivedBuildPrefix, SiftDerivedRecord};
use super::super::derived_budget::sift_derived_progress_carried;
use super::super::derived_ledger_api::{
    sift_derived_append, sift_derived_append_carried, sift_derived_record,
};
use super::super::ops::sift_rs_preagg_filter_selected_rows;
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::build_idx::{sift_preagg_serialize_dv, sift_preagg_write_payload};
use super::build_read::{
    read_granule_pred_sel, sift_preagg_dv_granule_newly_dead, sift_preagg_physical_columns,
};
use super::cd_stamp::{
    sift_preagg_cd_begin, sift_preagg_cd_granule_digest, sift_preagg_cd_load_part,
    sift_preagg_cd_part_dv, sift_preagg_cd_serialize,
};
use super::delta_merge::sift_preagg_dv_subtract_section;
use super::{CPreaggDvGran, CPreaggDvPart, try_append_copied_sec};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_BATCH_DV;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PREAGG_GLOBAL;
use crate::f2::preagg::common::SIFT_DERIVED_BASE_DICT_REF;
use crate::f2::preagg::common::SIFT_DERIVED_GLOBAL_MEMBER;
use crate::f2::preagg::common::SIFT_DERIVED_GRANULE_LINKS;
use crate::f2::preagg::common::SIFT_DERIVED_PART_ID;
use crate::f2::preagg::common::SIFT_DERIVED_UNSETTLED_DV;

use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::common::MemoryContextReset;
#[allow(dead_code)]
#[inline]
unsafe fn sift_part_granule_dir(rel: *mut c_void, part: *const c_void) -> *const CSiftGranuleDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_granule_dir(rel, part.cast_mut().cast()) }.cast()
}
use crate::f2::preagg::common::bms_next_member;

#[inline]
unsafe fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name) }
}

unsafe fn open_base_no_remap(
    base: *const super::abi::CDerivedBase,
    part: *const SiftPartDesc,
    part_id: u32,
    base_rel_out: *mut *mut c_void,
) -> *mut super::abi::CPart {
    // SAFETY: opens base part and rejects remapped schema.
    unsafe {
        let base_rel = (*base).rel;
        *base_rel_out = base_rel;
        let bpart = sift_part_open_desc(base_rel, part, part_id).cast::<super::abi::CPart>();
        let has_remap = match (*(*(*base).store).host).build_col_remap {
            Some(f) => !f(
                (*base).store,
                base_rel,
                bpart,
                sift_f2c_current_mem_ctx().cast(),
            )
            .is_null(),
            None => false,
        };
        if has_remap {
            return ptr::null_mut();
        }
        bpart
    }
}

unsafe fn read_part_dv(
    base_rel: *mut c_void,
    part: *const SiftPartDesc,
    part_id: u32,
    dir: *const CSiftGranuleDesc,
    ng: u32,
) -> *mut c_void {
    // SAFETY: allocates grows array in current PG MemoryContext and reads DV.
    unsafe {
        let grows = host_alloc_bytes((ng.max(1) as usize) * size_of::<u16>(), false).cast::<u16>();
        for g in 0..ng {
            *grows.add(g as usize) = (*dir.add(g as usize)).nrows;
        }
        sift_dv_read(base_rel, part, part_id, grows)
    }
}

unsafe fn copy_u16_rows(src: *const u16, n: u16) -> *mut u16 {
    // SAFETY: allocates in current PG MemoryContext.
    unsafe {
        let dst = host_alloc_bytes((n as usize) * size_of::<u16>(), false).cast::<u16>();
        ptr::copy_nonoverlapping(src, dst, n as usize);
        dst
    }
}

/// Attempts in-place column-delta folding onto prior part preaggregate (`sift_preagg_try_fold_cd_delta`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_preagg_try_fold_cd_delta(
    _heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    part: *const SiftPartDesc,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cbase = base.cast::<super::abi::CDerivedBase>();
        let cspec = spec.cast::<super::abi::CPreaggIndexSpec>();
        let store_ncols = (*(*cbase).store).spec.ncols;
        let old = if !(*build).previous.is_null() {
            sift_derived_record((*build).previous, (*part).part_gen)
        } else {
            ptr::null()
        };
        let has_dv = (*part).dv_blk != INVALID_BLOCK_NUMBER;
        let cur_dv_gen = if has_dv { (*part).dv_gen } else { 0 };
        let cur_ndead = if has_dv { (*part).ndead } else { 0 };
        let bad_old =
            SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF | SIFT_DERIVED_UNSETTLED_DV;
        if (*cspec).granularity == SIFT_PREAGG_GLOBAL
            || (*cspec).ncond_streams > 0
            || !(*cspec).predicate.is_null()
            || !(*cspec).dict_leaves.is_null()
            || old.is_null()
            || (*old).link.derived_gen == 0
            || (*old).part.ngranules != 1
            || ((*old).link.flags & bad_old) != 0
            || (*old).link.src_dv_gen != cur_dv_gen
            || u64::from((*old).link.src_ndead) != cur_ndead
        {
            return false;
        }
        let mut base_rel: *mut c_void = ptr::null_mut();
        let bpart = open_base_no_remap(cbase, part, part_id, &mut base_rel);
        if bpart.is_null() {
            return false;
        }
        let ng = (*bpart).hdr.ngranules;
        let cd_map = sift_preagg_cd_load_part(
            base_rel,
            (*build).plan,
            part_id,
            (*part).part_gen,
            ng,
            (*cspec).att_bloom,
        );
        if cd_map.is_null() {
            return false;
        }
        let outer = sift_f2c_current_mem_ctx().cast::<c_void>();
        let work_cx = sift_mem_allocset_create(outer, c"sift preagg cd fold".as_ptr());
        let gran_cx = sift_mem_allocset_create(work_cx, c"sift preagg cd gran".as_ptr());
        MemoryContextSwitchTo(work_cx);
        let mut ok = false;
        'cleanup: {
            let dir = sift_part_granule_dir(base_rel, bpart.cast());
            let dv = if has_dv && ((*part).flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0 {
                read_part_dv(base_rel, part, part_id, dir, ng)
            } else {
                ptr::null_mut()
            };
            let want = host_alloc_bytes(store_ncols.max(1) as usize, true).cast::<bool>();
            let mut lf = -1;
            loop {
                lf = bms_next_member((*cspec).input_leaves, lf);
                if lf < 0 {
                    break;
                }
                *want.add(lf as usize) = true;
            }
            let _ = (
                sift_preagg_physical_columns,
                sift_col_delta_gran_map,
                sift_preagg_cd_granule_digest,
            );
            let cd_digests = sift_preagg_cd_begin(cd_map, ng);
            let mut corr_buf = MaybeUninit::<super::abi::CCorrRowBuf>::zeroed().assume_init();
            let mut fold_rows = 0u64;
            let mut scanned_bytes = 0u64;
            if !super::exec_read::cd_fold_collect_corrs_exec(
                cbase,
                bpart,
                dir,
                part,
                cd_map,
                dv.cast(),
                want,
                (*cspec).att_bloom,
                (*cspec).input_leaves,
                cd_digests,
                work_cx,
                gran_cx,
                &mut corr_buf,
                &mut fold_rows,
                &mut scanned_bytes,
            ) {
                break 'cleanup;
            }
            (*build).scanned_bytes += scanned_bytes;
            if fold_rows == 0 {
                break 'cleanup;
            }
            let mut pa_len = 0u64;
            let (old_part, pa_data) = super::cd_stamp::read_derived_part_section(
                index,
                old,
                sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
                &mut pa_len,
            );
            if pa_data.is_null() || pa_len == 0 {
                break 'cleanup;
            }
            let mut out_data: *mut c_void = ptr::null_mut();
            let mut out_len = 0u64;
            if !super::exec_read::patch_cd_section_exec(
                index,
                cspec,
                pa_data,
                pa_len,
                1,
                false,
                (*part).part_gen,
                ng,
                &corr_buf,
                &mut out_data,
                &mut out_len,
            ) {
                break 'cleanup;
            }
            let mut sections = [CSecInput::default(); 4];
            sections[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
            sections[0].data = out_data;
            sections[0].len = out_len;
            let mut nsections: c_int = 1;
            let mut rollup_out: *mut c_void = ptr::null_mut();
            let mut rollup_out_len = 0u64;
            if ng > 1 && ((*old).link.flags & SIFT_DERIVED_PART_PARTIALS) != 0 {
                let mut rlen = 0u64;
                let rdata = sift_part_read_section(
                    index,
                    old_part,
                    sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16,
                    &mut rlen,
                );
                if rdata.is_null() || rlen == 0 {
                    break 'cleanup;
                }
                if !super::exec_read::patch_cd_section_exec(
                    index,
                    cspec,
                    rdata,
                    rlen,
                    ng,
                    true,
                    (*part).part_gen,
                    ng,
                    &corr_buf,
                    &mut rollup_out,
                    &mut rollup_out_len,
                ) {
                    break 'cleanup;
                }
                sections[nsections as usize] = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16,
                    data: rollup_out,
                    len: rollup_out_len,
                    ..CSecInput::default()
                };
                nsections += 1;
            }
            if has_dv {
                try_append_copied_sec(
                    index,
                    old_part,
                    sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16,
                    sections.as_mut_ptr(),
                    &mut nsections,
                    sift_part_read_section,
                );
            }
            let gran_links = (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
            let mut record = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
            record.link.src_gen = (*part).part_gen;
            record.link.src_ndead = cur_ndead as u32;
            record.link.src_dv_gen = cur_dv_gen;
            record.link.flags = (if !rollup_out.is_null() {
                SIFT_DERIVED_PART_PARTIALS
            } else {
                0
            }) | (if gran_links { SIFT_DERIVED_BATCH_DV } else { 0 });
            let mut cd_len = 0u64;
            let mut has_cd = false;
            let cd_data = sift_preagg_cd_serialize(
                cd_digests,
                dv,
                cur_dv_gen,
                ((*part).flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0,
                0,
                ng,
                &mut has_cd,
                &mut cd_len,
            );
            if !cd_data.is_null() {
                sift_granule_state_ensure_compat(index);
                sections[nsections as usize] = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecGranuleState as u16,
                    data: cd_data,
                    len: cd_len,
                    ..CSecInput::default()
                };
                nsections += 1;
                if has_cd {
                    record.link.flags |= SIFT_DERIVED_BATCH_CD;
                }
            }
            let mut pin = MaybeUninit::<CPartIn>::zeroed().assume_init();
            pin.part_id = SIFT_DERIVED_PART_ID;
            pin.level = u16::from((*part).level);
            pin.ncols = (*cspec).plan.ncols as u16;
            pin.nrows = (*part).nrows;
            pin.ngranules = if gran_links { ng } else { 1 };
            pin.sections = sections.as_ptr();
            pin.nsections = nsections;
            pin.inline_extent_cap = -1;
            sift_preagg_write_payload(index, &mut pin, &mut record, build);
            sift_derived_append(build.cast(), &record);
            (*build).base_rows_rescanned += fold_rows;
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.base_rows_rescanned += fold_rows as i64;
            }
            if (*part).nrows > fold_rows {
                sift_derived_progress_carried(build, (*part).nrows - fold_rows);
            }
            ok = true;
        }
        MemoryContextSwitchTo(outer);
        MemoryContextDelete(work_cx);
        ok
    }
}

/// Attempts incremental DV delta subtraction onto prior part preaggregate (`sift_preagg_try_fold_dv_delta`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_preagg_try_fold_dv_delta(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    part: *const SiftPartDesc,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cbase = base.cast::<super::abi::CDerivedBase>();
        let cspec = spec.cast::<super::abi::CPreaggIndexSpec>();
        let store_ncols = (*(*cbase).store).spec.ncols;
        let has_predicate = !(*cspec).predicate.is_null();
        let dv_settled = ((*part).flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0
            && (*part).dv_blk != INVALID_BLOCK_NUMBER;
        let old = if !(*build).previous.is_null() {
            sift_derived_record((*build).previous, (*part).part_gen)
        } else {
            ptr::null()
        };
        let bad_old = SIFT_DERIVED_HAS_WHERE_EXC
            | SIFT_DERIVED_BASE_DICT_REF
            | SIFT_DERIVED_UNSETTLED_DV
            | SIFT_DERIVED_PART_PARTIALS;
        if (*cspec).ncond_streams > 0
            || !dv_settled
            || (*part).ndead == 0
            || old.is_null()
            || (*old).link.derived_gen == 0
            || ((*old).link.flags & bad_old) != 0
        {
            return false;
        }
        if (*old).link.src_dv_gen == 0 && (*old).link.src_ndead != 0 {
            return false;
        }
        if (*old).link.src_dv_gen != 0
            && ((*part).ndead < u64::from((*old).link.src_ndead)
                || !sift_preagg_part_delta_ok(
                    (*part).nrows,
                    (*part).ndead - u64::from((*old).link.src_ndead),
                ))
        {
            return false;
        }
        if (*old).link.src_dv_gen == 0 && !sift_preagg_part_delta_ok((*part).nrows, (*part).ndead) {
            return false;
        }
        let mut base_rel: *mut c_void = ptr::null_mut();
        let bpart = open_base_no_remap(cbase, part, part_id, &mut base_rel);
        if bpart.is_null() {
            return false;
        }
        let dir = sift_part_granule_dir(base_rel, bpart.cast());
        let ng = (*bpart).hdr.ngranules;
        let prev_dv = if (*old).link.src_dv_gen != 0 {
            let p = sift_preagg_cd_part_dv(index, old, dir, ng);
            if p.is_null() {
                return false;
            }
            p
        } else {
            ptr::null()
        };
        let dv = read_part_dv(base_rel, part, part_id, dir, ng);
        let cdv = dv.cast::<super::abi::CDv>();
        let cprev_dv = prev_dv.cast::<super::abi::CDv>();
        let dv_ndirty = if !cdv.is_null() { (*cdv).ndirty } else { 0 };
        let prev_ndirty = if !cprev_dv.is_null() {
            (*cprev_dv).ndirty
        } else {
            0
        };
        let grans = host_alloc_bytes(
            (dv_ndirty.max(1) as usize) * size_of::<CPreaggDvGran>(),
            true,
        )
        .cast::<CPreaggDvGran>();
        let mut ngrans: c_int = 0;
        let mut pred_buf = MaybeUninit::<super::abi::CDerivedPredicate>::zeroed().assume_init();
        let mut input_buf = MaybeUninit::<super::abi::CPreaggPartInput>::zeroed().assume_init();
        let mut pred_want: *mut bool = ptr::null_mut();
        let mut pred_phys: *mut bool = ptr::null_mut();
        let mut gran_cx: *mut c_void = ptr::null_mut();
        if has_predicate {
            super::exec_read::dv_pred_begin_exec(
                heap,
                cbase,
                bpart,
                cspec,
                &mut pred_buf,
                &mut pred_want,
                &mut pred_phys,
                &mut input_buf,
            );
            gran_cx = sift_mem_allocset_create(
                sift_f2c_current_mem_ctx().cast(),
                c"sift preagg dv predicate".as_ptr(),
            );
        }
        let mut ok = false;
        'cleanup: {
            let mut p: c_int = 0;
            let mut fold_rows = 0u64;
            for k in 0..dv_ndirty {
                let g = (*(*cdv).gran.add(k as usize)).granule_id;
                if !cprev_dv.is_null() && p < prev_ndirty {
                    let pg = (*(*cprev_dv).gran.add(p as usize)).granule_id;
                    if pg < g {
                        break 'cleanup;
                    }
                    if pg == g {
                        p += 1;
                    }
                }
                let mut diff_buf = [0u16; SIFT_PREAGG_DEAD_MAX];
                let mut ndiff = 0u16;
                let gdesc = &*dir.add(g as usize);
                if !sift_preagg_dv_granule_newly_dead(
                    prev_dv,
                    g,
                    dv,
                    g,
                    gdesc.nrows,
                    diff_buf.as_mut_ptr(),
                    &mut ndiff,
                ) {
                    break 'cleanup;
                }
                if ndiff == 0 {
                    continue;
                }
                let rows: *mut u16;
                let mut n = 0u16;
                if has_predicate {
                    rows =
                        host_alloc_bytes((ndiff as usize) * size_of::<u16>(), false).cast::<u16>();
                    let mut selected: *const bool = ptr::null();
                    let read_ok = read_granule_pred_sel(
                        gran_cx,
                        (&input_buf as *const super::abi::CPreaggPartInput).cast(),
                        store_ncols,
                        g,
                        gdesc,
                        pred_want,
                        pred_phys,
                        &mut selected,
                    );
                    if read_ok {
                        pg_rs_call(ptr::null_mut(), |eb| {
                            sift_rs_preagg_filter_selected_rows(
                                selected,
                                u32::from(gdesc.nrows),
                                diff_buf.as_ptr(),
                                ndiff,
                                rows,
                                &mut n,
                                eb,
                            )
                        });
                    }
                    MemoryContextReset(gran_cx);
                    if !read_ok {
                        break 'cleanup;
                    }
                } else {
                    rows = copy_u16_rows(diff_buf.as_ptr(), ndiff);
                    n = ndiff;
                }
                if n > 0 {
                    grans.add(ngrans as usize).write(CPreaggDvGran {
                        granule: g,
                        nrows: n,
                        _pad0: 0,
                        rows,
                    });
                    ngrans += 1;
                }
                fold_rows += u64::from(gdesc.nrows);
                (*build).scanned_bytes += u64::from(gdesc.data_len);
            }
            if !prev_dv.is_null() && p < prev_ndirty {
                break 'cleanup;
            }
            let mut sections = [CSecInput::default(); 3];
            sections[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
            let mut nsections: c_int = 1;
            if ngrans > 0 {
                let delta = CPreaggDvPart {
                    desc: *part,
                    part_id,
                    ngrans,
                    grans,
                };
                let max_deltas = (PG_MAX_ALLOC_SIZE / size_of::<CPreaggDvPart>()) as c_int;
                let st = (*build).am_state.cast::<super::abi::CPreaggDvState>();
                if !st.is_null() && (*st).ndeltas >= max_deltas {
                    break 'cleanup;
                }
                if !sift_preagg_dv_subtract_section(
                    index,
                    base_rel,
                    spec,
                    old,
                    &delta,
                    1,
                    sections.as_mut_ptr(),
                    &mut nsections,
                ) {
                    break 'cleanup;
                }
                let mut dvlen = 0u32;
                let dvdata = sift_preagg_serialize_dv(dv, &mut dvlen);
                sections[nsections as usize] = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16,
                    data: dvdata.cast(),
                    len: u64::from(dvlen),
                    ..CSecInput::default()
                };
                nsections += 1;
            }
            let mut record = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
            record.link.src_gen = (*part).part_gen;
            record.link.src_ndead = (*part).ndead as u32;
            record.link.src_dv_gen = (*part).dv_gen;
            record.link.flags = if (*cspec).granularity == SIFT_PREAGG_GLOBAL {
                (*old).link.flags & SIFT_DERIVED_GLOBAL_MEMBER
            } else if ngrans == 0 {
                (*old).link.flags & (SIFT_DERIVED_PART_PARTIALS | SIFT_DERIVED_BATCH_CD)
            } else {
                0
            };
            if ngrans > 0 {
                let mut pin = MaybeUninit::<CPartIn>::zeroed().assume_init();
                pin.part_id = SIFT_DERIVED_PART_ID;
                pin.level = u16::from((*part).level);
                pin.ncols = (*cspec).plan.ncols as u16;
                pin.nrows = (*part).nrows;
                pin.ngranules = 1;
                pin.sections = sections.as_ptr();
                pin.nsections = nsections;
                pin.inline_extent_cap = -1;
                sift_preagg_write_payload(index, &mut pin, &mut record, build);
                sift_derived_append(build.cast(), &record);
            } else {
                record.link.derived_gen = (*old).link.derived_gen;
                record.part = (*old).part;
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.summary_granules_reused +=
                        i64::from((*part).ngranules);
                }
                sift_derived_append_carried(build.cast(), &record);
            }
            if (record.link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0 && ngrans > 0 {
                let saved = MemoryContextSwitchTo(super::abi::derived_build_guard_cx(build));
                super::exec_read::dv_state_append_exec(
                    build, base_rel, part, part_id, grans, ngrans,
                );
                MemoryContextSwitchTo(saved);
            }
            (*build).base_rows_rescanned += fold_rows;
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.base_rows_rescanned += fold_rows as i64;
            }
            if (*part).nrows > fold_rows {
                sift_derived_progress_carried(build, (*part).nrows - fold_rows);
            }
            ok = true;
        }
        if !gran_cx.is_null() {
            MemoryContextDelete(gran_cx);
        }
        if has_predicate {
            super::exec_read::dv_pred_end_exec(&mut pred_buf);
        }
        ok
    }
}
