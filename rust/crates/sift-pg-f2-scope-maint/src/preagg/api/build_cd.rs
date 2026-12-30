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
use crate::f2::consts::{SIFT_DERIVED_BATCH_DV, SIFT_PREAGG_DEAD_MAX, SIFT_PREAGG_GLOBAL};
use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::common::{
    MemoryContextDelete, MemoryContextReset, SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD,
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_HAS_WHERE_EXC,
    SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_UNSETTLED_DV,
};
pub(crate) use crate::f2::preagg::common::{
    sift_dv_read, sift_part_granule_dir, sift_part_open_desc,
};
use crate::f2::preagg::part::preagg_part_delta_ok as sift_preagg_part_delta_ok;
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use crate::host::{host_alloc_bytes, sift_col_delta_gran_map};
use crate::host::{sift_granule_state_ensure_compat, sift_part_read_section};
use crate::preagg::derived::abi::{SiftDerivedBuildPrefix, SiftDerivedRecord};
use crate::preagg::derived::budget::sift_derived_progress_carried;
use crate::shared::{CPartIn, CSecInput, SiftPartDesc};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, PG_MAX_ALLOC_SIZE};
use sift_pg_base::pg::frame::global as pg_global;
unsafe fn open_base_no_remap(
    base: *const super::abi::CDerivedBase,
    part: *const SiftPartDesc,
    part_id: u32,
    base_rel_out: &mut *mut c_void,
) -> *mut super::abi::CPart {
    unsafe {
        let base = &*base;
        let base_rel = base.rel;
        *base_rel_out = base_rel.cast();
        let bpart = sift_part_open_desc(base_rel, part, part_id).cast::<super::abi::CPart>();
        let has_remap = match (*(*base.store).host).build_col_remap {
            Some(f) => !f(
                base.store.cast(),
                base_rel.cast(),
                bpart.cast(),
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
    base_rel: *mut sift_abi::HostRel,
    part: *const SiftPartDesc,
    part_id: u32,
    dir: *const CSiftGranuleDesc,
    ng: u32,
) -> *mut c_void {
    unsafe {
        let grows = host_alloc_bytes((ng.max(1) as usize) * size_of::<u16>(), false).cast::<u16>();
        let grows_s = sift_pg_base::guard::opt_slice_mut(grows, (ng) as usize);
        let dir_s = sift_pg_base::guard::opt_slice(dir, (ng) as usize);
        for g in 0..ng {
            grows_s[g as usize] = dir_s[g as usize].nrows;
        }
        sift_dv_read(base_rel, part, part_id, grows).cast()
    }
}
unsafe fn copy_u16_rows(src: *const u16, n: u16) -> *mut u16 {
    unsafe {
        let dst = host_alloc_array::<u16>(n as usize, false);
        sift_pg_base::guard::copy_opt(src, dst, n as usize);
        dst
    }
}
pub unsafe fn sift_preagg_try_fold_cd_delta(
    _heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const super::abi::CDerivedBase,
    spec: *const super::abi::CPreaggIndexSpec,
    part: *const SiftPartDesc,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    unsafe {
        let part_ref = &*part;
        let cbase = base;
        let cspec = spec;
        let cspec_ref = &*cspec;
        let store_ncols = (*(*cbase).store).spec.ncols;
        let build_ref = &*build;
        let old = if !build_ref.previous.is_null() {
            sift_derived_record(build_ref.previous, part_ref.part_gen)
        } else {
            ptr::null()
        };
        let has_dv = part_ref.dv_blk != INVALID_BLOCK_NUMBER;
        let cur_dv_gen = if has_dv { part_ref.dv_gen } else { 0 };
        let cur_ndead = if has_dv { part_ref.ndead } else { 0 };
        let bad_old =
            SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF | SIFT_DERIVED_UNSETTLED_DV;
        if cspec_ref.granularity == SIFT_PREAGG_GLOBAL
            || cspec_ref.ncond_streams > 0
            || !cspec_ref.predicate.is_null()
            || !cspec_ref.dict_leaves.is_null()
            || old.is_null()
            || (*old).link.derived_gen == 0
            || (*old).part.ngranules != 1
            || ((*old).link.flags & bad_old) != 0
            || (*old).link.src_dv_gen != cur_dv_gen
            || u64::from((*old).link.src_ndead) != cur_ndead
        {
            return false;
        }
        let mut base_rel = ptr::null_mut();
        let bpart = open_base_no_remap(cbase, part, part_id, &mut base_rel);
        if bpart.is_null() {
            return false;
        }
        let ng = (*bpart).hdr.ngranules;
        let cd_map = sift_preagg_cd_load_part(
            base_rel.cast(),
            build_ref.plan.cast(),
            part_id,
            part_ref.part_gen,
            ng,
            cspec_ref.att_bloom,
        );
        if cd_map.is_null() {
            return false;
        }
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let work_cx = sift_mem_allocset_create(outer.cast(), c"sift preagg cd fold".as_ptr());
        let gran_cx = sift_mem_allocset_create(work_cx.cast(), c"sift preagg cd gran".as_ptr());
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(work_cx.cast());
        let ok = (|| {
            let dir = sift_part_granule_dir(base_rel.cast(), bpart.cast());
            let dv = if has_dv && (part_ref.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0 {
                read_part_dv(base_rel.cast(), part, part_id, dir, ng)
            } else {
                ptr::null_mut()
            };
            let want = host_alloc_bytes(store_ncols.max(1) as usize, true).cast::<bool>();
            for lf in sift_pg_base::pg::ast::bms_iter(cspec_ref.input_leaves.cast()) {
                *want.add(lf as usize) = true;
            }
            let _ = (
                sift_preagg_physical_columns,
                sift_col_delta_gran_map,
                sift_preagg_cd_granule_digest,
            );
            let cd_digests = sift_preagg_cd_begin(cd_map, ng);
            let mut corr_buf: super::abi::CCorrRowBuf = sift_pg_base::zero::FromZeros::new_zeroed();
            let (mut fold_rows, mut scanned_bytes) = (0u64, 0u64);
            if !super::exec_read::cd_fold_collect_corrs_exec(
                cbase,
                bpart,
                dir,
                part,
                cd_map,
                dv.cast(),
                want,
                cspec_ref.att_bloom,
                cspec_ref.input_leaves,
                cd_digests,
                work_cx.cast(),
                gran_cx.cast(),
                &mut corr_buf,
                &mut fold_rows,
                &mut scanned_bytes,
            ) {
                return false;
            }
            (*build).scanned_bytes += scanned_bytes;
            if fold_rows == 0 {
                return false;
            }
            let mut pa_len = 0u64;
            let (old_part, pa_data) = super::cd_stamp::read_derived_part_section(
                index,
                old,
                sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
                &mut pa_len,
            );
            if pa_data.is_null() || pa_len == 0 {
                return false;
            }
            let (mut out_data, mut out_len) = (ptr::null_mut(), 0u64);
            if !super::exec_read::patch_cd_section_exec(
                index,
                cspec,
                pa_data,
                pa_len,
                1,
                false,
                part_ref.part_gen,
                ng,
                &corr_buf,
                &mut out_data,
                &mut out_len,
            ) {
                return false;
            }
            let mut sections = [CSecInput::default(); 4];
            sections[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
            sections[0].data = out_data.cast();
            sections[0].len = out_len;
            let mut nsections: c_int = 1;
            let (mut rollup_out, mut rollup_out_len) = (ptr::null_mut(), 0u64);
            if ng > 1 && ((*old).link.flags & SIFT_DERIVED_PART_PARTIALS) != 0 {
                let mut rlen = 0u64;
                let rdata = sift_part_read_section(
                    index,
                    old_part,
                    sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16,
                    &mut rlen,
                );
                if rdata.is_null() || rlen == 0 {
                    return false;
                }
                if !super::exec_read::patch_cd_section_exec(
                    index,
                    cspec,
                    rdata,
                    rlen,
                    ng,
                    true,
                    part_ref.part_gen,
                    ng,
                    &corr_buf,
                    &mut rollup_out,
                    &mut rollup_out_len,
                ) {
                    return false;
                }
                sections[nsections as usize] = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16,
                    data: rollup_out.cast(),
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
                    crate::host::sift_part_read_section,
                );
            }
            let gran_links = (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
            let mut record = SiftDerivedRecord::default();
            record.link.src_gen = part_ref.part_gen;
            record.link.src_ndead = cur_ndead as u32;
            record.link.src_dv_gen = cur_dv_gen;
            record.link.flags = (if !rollup_out.is_null() {
                SIFT_DERIVED_PART_PARTIALS
            } else {
                0
            }) | (if gran_links { SIFT_DERIVED_BATCH_DV } else { 0 });
            let (mut cd_len, mut has_cd) = (0u64, false);
            let cd_data = sift_preagg_cd_serialize(
                cd_digests,
                dv,
                cur_dv_gen,
                (part_ref.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0,
                0,
                ng,
                &mut has_cd,
                &mut cd_len,
            );
            if !cd_data.is_null() {
                sift_granule_state_ensure_compat(index);
                sections[nsections as usize] = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecGranuleState as u16,
                    data: cd_data.cast(),
                    len: cd_len,
                    ..CSecInput::default()
                };
                nsections += 1;
                if has_cd {
                    record.link.flags |= SIFT_DERIVED_BATCH_CD;
                }
            }
            let mut pin = CPartIn::default();
            pin.part_id = SIFT_DERIVED_PART_ID;
            pin.level = u16::from(part_ref.level);
            pin.ncols = cspec_ref.plan.ncols as u16;
            pin.nrows = part_ref.nrows;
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
            if part_ref.nrows > fold_rows {
                sift_derived_progress_carried(build, part_ref.nrows - fold_rows);
            }
            true
        })();
        drop(_mcxt);
        MemoryContextDelete(work_cx.cast());
        ok
    }
}
pub unsafe fn sift_preagg_try_fold_dv_delta(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const super::abi::CDerivedBase,
    spec: *const super::abi::CPreaggIndexSpec,
    part: *const SiftPartDesc,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    unsafe {
        let part_ref = &*part;
        let cbase = base;
        let cspec = spec;
        let cspec_ref = &*cspec;
        let store_ncols = (*(*cbase).store).spec.ncols;
        let has_predicate = !cspec_ref.predicate.is_null();
        let dv_settled = (part_ref.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0
            && part_ref.dv_blk != INVALID_BLOCK_NUMBER;
        let old = if !(*build).previous.is_null() {
            sift_derived_record((*build).previous, part_ref.part_gen)
        } else {
            ptr::null()
        };
        let bad_old = SIFT_DERIVED_HAS_WHERE_EXC
            | SIFT_DERIVED_BASE_DICT_REF
            | SIFT_DERIVED_UNSETTLED_DV
            | SIFT_DERIVED_PART_PARTIALS;
        if cspec_ref.ncond_streams > 0
            || !dv_settled
            || part_ref.ndead == 0
            || old.is_null()
            || (*old).link.derived_gen == 0
            || ((*old).link.flags & bad_old) != 0
        {
            return false;
        }
        let old_ref = &*old;
        if old_ref.link.src_dv_gen == 0 && old_ref.link.src_ndead != 0 {
            return false;
        }
        if old_ref.link.src_dv_gen != 0
            && (part_ref.ndead < u64::from(old_ref.link.src_ndead)
                || !sift_preagg_part_delta_ok(
                    part_ref.nrows,
                    part_ref.ndead - u64::from(old_ref.link.src_ndead),
                ))
        {
            return false;
        }
        if old_ref.link.src_dv_gen == 0
            && !sift_preagg_part_delta_ok(part_ref.nrows, part_ref.ndead)
        {
            return false;
        }
        let mut base_rel = ptr::null_mut();
        let bpart = open_base_no_remap(cbase, part, part_id, &mut base_rel);
        if bpart.is_null() {
            return false;
        }
        let dir = sift_part_granule_dir(base_rel.cast(), bpart.cast());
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
        let dv = read_part_dv(base_rel.cast(), part, part_id, dir, ng);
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
        let mut pred_buf = super::abi::CDerivedPredicate::default();
        let mut input_buf: super::abi::CPreaggPartInput =
            sift_pg_base::zero::FromZeros::new_zeroed();
        let (mut pred_want, mut pred_phys) = (ptr::null_mut(), ptr::null_mut());
        let mut gran_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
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
                sift_f2c_current_mem_ctx(),
                c"sift preagg dv predicate".as_ptr(),
            )
            .cast();
        }
        let ok = (|| {
            let mut p: c_int = 0;
            let mut fold_rows = 0u64;
            for k in 0..dv_ndirty {
                let g = (*(*cdv).gran.add(k as usize)).granule_id;
                if !cprev_dv.is_null() && p < prev_ndirty {
                    let pg = (*(*cprev_dv).gran.add(p as usize)).granule_id;
                    if pg < g {
                        return false;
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
                    return false;
                }
                if ndiff == 0 {
                    continue;
                }
                let rows: *mut u16;
                let mut n = 0u16;
                if has_predicate {
                    rows = host_alloc_array::<u16>(ndiff as usize, false);
                    let mut selected = ptr::null();
                    let read_ok = read_granule_pred_sel(
                        gran_cx,
                        (&raw const input_buf).cast(),
                        store_ncols,
                        g,
                        gdesc,
                        pred_want,
                        pred_phys,
                        &mut selected,
                    );
                    if read_ok {
                        pg_global::result(|| {
                            sift_rs_preagg_filter_selected_rows(
                                selected,
                                u32::from(gdesc.nrows),
                                diff_buf.as_ptr(),
                                ndiff,
                                rows,
                                &mut n,
                            )
                        });
                    }
                    MemoryContextReset(gran_cx);
                    if !read_ok {
                        return false;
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
                return false;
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
                    return false;
                }
                if !sift_preagg_dv_subtract_section(
                    index,
                    base_rel.cast(),
                    spec.cast(),
                    old,
                    &delta,
                    1,
                    sections.as_mut_ptr(),
                    &mut nsections,
                ) {
                    return false;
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
            let mut record = SiftDerivedRecord::default();
            record.link.src_gen = part_ref.part_gen;
            record.link.src_ndead = part_ref.ndead as u32;
            record.link.src_dv_gen = part_ref.dv_gen;
            record.link.flags = if cspec_ref.granularity == SIFT_PREAGG_GLOBAL {
                (*old).link.flags & SIFT_DERIVED_GLOBAL_MEMBER
            } else if ngrans == 0 {
                (*old).link.flags & (SIFT_DERIVED_PART_PARTIALS | SIFT_DERIVED_BATCH_CD)
            } else {
                0
            };
            if ngrans > 0 {
                let mut pin = CPartIn::default();
                pin.part_id = SIFT_DERIVED_PART_ID;
                pin.level = u16::from(part_ref.level);
                pin.ncols = cspec_ref.plan.ncols as u16;
                pin.nrows = part_ref.nrows;
                pin.ngranules = 1;
                pin.sections = sections.as_ptr();
                pin.nsections = nsections;
                pin.inline_extent_cap = -1;
                sift_preagg_write_payload(index, &mut pin, &mut record, build);
                sift_derived_append(build.cast(), &record);
            } else {
                let old_ref = &*old;
                record.link.derived_gen = old_ref.link.derived_gen;
                record.part = old_ref.part;
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.summary_granules_reused +=
                        i64::from(part_ref.ngranules);
                }
                sift_derived_append_carried(build.cast(), &record);
            }
            if (record.link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0 && ngrans > 0 {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(
                    super::abi::derived_build_guard_cx(build),
                );
                super::exec_read::dv_state_append_exec(
                    build,
                    base_rel.cast(),
                    part,
                    part_id,
                    grans,
                    ngrans,
                );
                drop(_mcxt);
            }
            (*build).base_rows_rescanned += fold_rows;
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.base_rows_rescanned += fold_rows as i64;
            }
            if part_ref.nrows > fold_rows {
                sift_derived_progress_carried(build, part_ref.nrows - fold_rows);
            }
            true
        })();
        if !gran_cx.is_null() {
            MemoryContextDelete(gran_cx);
        }
        if has_predicate {
            super::exec_read::dv_pred_end_exec(&mut pred_buf);
        }
        ok
    }
}
