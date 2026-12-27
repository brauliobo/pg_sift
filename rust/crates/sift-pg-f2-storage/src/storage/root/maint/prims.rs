use core::ffi::{c_int, c_void};

use sift_abi::ffi::CByteRange;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::rel_view::LeafCensusC;
use sift_f2_part::tid_locate::GranuleDescC;

use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::compact::exec_core::vac_maint_api::{
    sift_f2_step_budget, sift_maint_step_spent,
};

use crate::f2::storage::root::maint::inspect::{
    CInspFastMeta, CInspRelInfo, CInspScopeLens, CInspSecInfo,
};
use crate::f2::storage::root::maint::pack::{PackCand, PackGroupC};

pub(super) unsafe fn sift_f2s3_maint_gran_meta_try(
    rel: *mut HostRel,
    part: *const CSiftPart,
    ng_out: &mut u32,
    ncols_out: &mut u32,
    part_gen_out: &mut u64,
    has_sec_out: &mut bool,
    sec_off_out: &mut u64,
    sec_len_out: &mut u64,
    gdir_out: *mut *mut GranuleDescC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let ng = (*part).hdr.ngranules;
            let gs = crate::f2::storage::part::base::sift_part_section(
                part.cast(),
                sift_f2_wire::tags::SiftSectionTag::SecGranules as u16,
            );
            *ng_out = ng;
            *ncols_out = u32::from((*part).hdr.ncols);
            *part_gen_out = (*part).hdr.part_gen;
            *has_sec_out = !gs.is_null();
            *sec_off_out = if gs.is_null() { 0 } else { (*gs).off };
            *sec_len_out = if gs.is_null() { 0 } else { (*gs).len };
            if ng > 0 {
                let mut dir = core::ptr::null_mut();
                crate::guard::host_try(|eb| {
                    crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir(
                        rel,
                        part.cast(),
                        &mut dir,
                        eb,
                    )
                })?;
                *gdir_out = dir.cast();
            } else {
                *gdir_out = core::ptr::null_mut();
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_maint_read_ranges_try(
    rel: *mut HostRel,
    part: *const CSiftPart,
    ranges: *const CByteRange,
    n: c_int,
    buf: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::base::read::sift_r3_part_read_ranges(
            rel,
            part.cast(),
            ranges,
            n,
            buf.cast(),
            1, // SIFT_IOS_SELECTIVE
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_maint_seg_corrupt_try(
    _rel: *mut c_void,
    part_gen: u64,
    bad_g: u32,
    outside_sec: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let msg = if outside_sec {
        format!("segment {part_gen}: Granule {bad_g} of the part is outside its section.")
    } else {
        format!("segment {part_gen}: Granule {bad_g} of the part does not start with its header.")
    };
    unsafe {
        crate::guard::run_ffi(err, || {
            Err(sift_host::SiftError::CorruptIndex {
                msg,
                detail: String::new(),
            })
        })
    }
}

pub(super) unsafe fn sift_f2s3_maint_check_open_try(
    indexoid: u32,
    errctx_buf: *mut c_void,
    index_out: *mut *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f2e_diagnostic_open(
            core::ptr::null_mut(),
            indexoid,
            errctx_buf,
            index_out,
            &mut false,
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_maint_check_close(
    index: *mut sift_abi::HostRel,
    errctx_buf: *mut c_void,
) {
    unsafe { f2e_close(index, true, errctx_buf) };
}

pub(super) unsafe fn sift_f2s3_maint_leaves_begin_try(
    fcinfo: *mut sift_abi::HostCallInfo,
    index_out: *mut *mut HostRel,
    ncols_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut idx = core::ptr::null_mut();
            let mut blocks_out = 0;
            crate::guard::host_try(|eb| f2e_open(fcinfo, 0, &mut idx, &mut blocks_out, eb))?;

            let mut result_out = core::ptr::null_mut();
            if let Err(e) = crate::guard::host_try(|eb| f2e_srf(fcinfo, 0, &mut result_out, eb)) {
                f2e_close(idx.cast(), true, core::ptr::null_mut());
                return Err(e);
            }

            let mut simd = core::ptr::null();
            crate::guard::host_try(|eb| f2e_schema(idx.cast(), ncols_out, &mut simd, eb))?;
            *index_out = idx.cast();

            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_maint_leaves_part_stats_try(
    index: *mut HostRel,
    part: *const CSiftPart,
    lc: *mut LeafCensusC,
    ncols: c_int,
    has_cs_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::maint_host::maint_leaves_part_stats_rs(index, part, lc, ncols, has_cs_out, err)
    }
}

pub(super) unsafe fn sift_f2s3_maint_leaves_emit_close_try(
    fcinfo: *mut sift_abi::HostCallInfo,
    index: *mut HostRel,
    lc: *const LeafCensusC,
    ncols: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::maint_leaves_emit_close_rs(fcinfo, index, lc, ncols, err) }
}

pub(super) unsafe fn sift_f2s3_maint_sql_dispatch_try(
    fn_id: c_int,
    fcinfo: *mut sift_abi::HostCallInfo,
    datum_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::maint_sql_dispatch_rs(fn_id, fcinfo, datum_out, err) }
}

pub(super) unsafe fn sift_f2s3_maint_verify_try(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::maint_verify_rs(fcinfo, err) }
}

pub(super) unsafe fn sift_f2s3_pack_due_try(
    rel: *mut HostRel,
    due_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *due_out = crate::f2::manifest::mf_rt_read::manifest_pack_due_inner(rel)?;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_pack_read_packable_try(
    rel: *mut HostRel,
    ents_out: *mut *mut CSiftPartitionEntry,
    n_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mr = crate::f2::manifest::mf_rt_read::read_range_guarded(
                rel,
                core::ptr::null(),
                core::ptr::null(),
                true,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )?;
            *ents_out = mr.entries.cast();
            *n_out = mr.n;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_pack_item_len_try(
    rel: *mut HostRel,
    d: *const CSiftPartDesc,
    part_id: u32,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};

    use crate::f2::consts::SIFT_PACKED_SLOT_MAX_BYTES;
    unsafe {
        let dr = &*d;
        let packable = (dr.ext_flags & SIFT_PART_EXT_REMOTE) == 0
            && ((u32::from(dr.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0
                || (dr.level > 0 && dr.nbytes <= SIFT_PACKED_SLOT_MAX_BYTES));
        if !packable {
            *len_out = 0;
            return SiftStatus::Ok;
        }
        let mut item: crate::f2::storage::abi::base::CPackItem = core::mem::zeroed();
        let st = crate::f2::storage::part::packed::sift_rs_pack_item(
            rel,
            d.cast(),
            part_id,
            &mut item,
            err,
        );
        if st == SiftStatus::Ok {
            *len_out = u32::from(item.len);
        }
        st
    }
}

pub(super) unsafe fn sift_f2s3_pack_commit_batch_try(
    rel: *mut HostRel,
    cands: *const PackCand,
    n: c_int,
    groups: *const PackGroupC,
    ng: c_int,
    swapped_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_host::pack_commit_batch_rs(rel, cands, n, groups, ng, swapped_out, err) }
}

pub(super) unsafe fn sift_f2s3_pack_step_budget() -> u64 {
    sift_f2_step_budget()
}

pub(super) unsafe fn sift_f2s3_pack_step_spent(budget: u64) -> bool {
    sift_maint_step_spent(budget)
}

pub(super) unsafe fn sift_f2s3_pack_meta_compat_try(
    rel: *mut HostRel,
    compat_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
            *compat_out = m.common.compat_flags;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_pack_rehome_tail_commit_try(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let edit = crate::f2::manifest::mf_io::CSiftManifestEdit {
                part_id: (*e).part_id,
                key_lo: (*e).key_lo.as_ptr(),
                ..Default::default()
            };
            let _ = crate::f2::manifest::mf_rt_write::manifest_commit_inner(rel, &edit)?;
            let _ = crate::f2::manifest::fsm_rt_release::reclaim_rel_inner(rel, true, true)?;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_insp_open_try(
    relid: u32,
    for_granules: bool,
    handle_buf: *mut c_void,
    info_out: *mut CInspRelInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::guard::host_try(|eb| f2e_inspect_open(handle_buf, info_out, relid, eb))?;
            let info = &*info_out;
            if !for_granules && info.major != 2 && !(info.is_derived && info.is_empty) {
                let name = crate::f2::storage::root::journal::prims::rel_or_att_name(info.rel, 0)?;
                sift_f2s3_insp_close(handle_buf);
                return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                    *b"42809",
                    format!("index \"{name}\" is not a sift index of format major 2"),
                    "",
                ));
            }
            if for_granules && info.is_bm25 {
                let name = crate::f2::storage::root::journal::prims::rel_or_att_name(info.rel, 0)?;
                sift_f2s3_insp_close(handle_buf);
                return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                    *b"42809",
                    format!("\"{name}\" is a sift index, which has no granules"),
                    "Use sift.segments.",
                ));
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_insp_begin_census_try(
    rel: *mut HostRel,
    is_derived: bool,
    guarded_out: *mut bool,
    meta_out: &mut CInspFastMeta,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut blocks_out = 0;
            crate::guard::host_try(|eb| {
                f2e_guard(rel, is_derived, guarded_out, &mut blocks_out, eb)
            })?;

            let nb = blocks_out;
            let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
            let mut st = crate::f2::manifest::common::CSiftFsmStats::default();
            crate::guard::host_try(|eb| {
                crate::f2::manifest::fsm_check::sift_rs_fsm_stats_fast(rel.cast(), &mut st, eb)
            })?;
            let mut hw = 0u32;
            crate::guard::host_try(|eb| {
                crate::f2::manifest::fsm_check::sift_rs_fsm_effective_high_water(
                    rel.cast(),
                    m.high_water,
                    nb,
                    &mut hw,
                    eb,
                )
            })?;
            let mut fb = (st.quarantine_blocks + st.struct_pending_blocks) as i64 + i64::from(nb)
                - i64::from(hw);
            for cb in st.class_blocks {
                fb += cb as i64;
            }
            *meta_out = CInspFastMeta {
                total_rows: m.total_rows,
                high_water: m.high_water,
                nblocks: nb,
                free_blocks: fb.max(0) as u64,
            };
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_insp_end_census(rel: *mut sift_abi::HostRel, guarded: bool) {
    unsafe { f2e_unguard(rel, guarded) };
}

pub(super) unsafe fn sift_f2s3_insp_part_hdr(
    part: *const CSiftPart,
    stream_bytes_out: &mut u64,
    nsec_out: &mut c_int,
    ncols_out: &mut c_int,
    ngranules_out: &mut u32,
) {
    unsafe {
        *stream_bytes_out = (*part).hdr.stream_bytes;
        *nsec_out = c_int::from((*part).hdr.nsec);
        *ncols_out = c_int::from((*part).hdr.ncols);
        *ngranules_out = (*part).hdr.ngranules;
    }
}

pub(super) unsafe fn sift_f2s3_insp_part_sec(
    part: *const CSiftPart,
    idx: c_int,
    out: &mut CInspSecInfo,
) {
    unsafe {
        let s = &*(*part).secdir.add(idx as usize);
        *out = CInspSecInfo {
            tag: s.tag,
            flags: s.flags,
            len: s.len,
        };
    }
}

pub(super) unsafe fn sift_f2s3_insp_part_open_raw_try(
    rel: *mut HostRel,
    header_blk: u32,
    part_gen: u64,
    out: *mut *mut CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut p = core::ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::part::base::format_exports::sift_r3_part_open(
            rel, header_blk, part_gen, 0, &mut p, err,
        )
    };
    unsafe { *out = p.cast() };
    st
}

pub(super) unsafe fn sift_f2s3_insp_gran_exact_try(
    rel: *mut HostRel,
    part: *const CSiftPart,
    leaf: *mut u64,
    nleaf: c_int,
    bytes: *mut u64,
    covered_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::maint_host::insp_gran_exact_rs(rel, part, leaf, nleaf, bytes, covered_out, err)
    }
}

pub(super) unsafe fn sift_f2s3_insp_col_stats_try(
    rel: *mut HostRel,
    part: *const CSiftPart,
    has_out: *mut bool,
    encs_out: *mut u16,
    lens_out: *mut u64,
    ncols: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::maint_host::insp_col_stats_rs(rel, part, has_out, encs_out, lens_out, ncols, err)
    }
}

pub(super) unsafe fn sift_f2s3_insp_scope_lens_try(
    rel: *mut HostRel,
    part: *const CSiftPart,
    out: *mut CInspScopeLens,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut opened_out = false;
            crate::guard::host_try(|eb| {
                f2e_scope_lens(rel, part.cast_mut().cast(), out, &mut opened_out, eb)
            })?;
            if !opened_out {
                return Err(sift_host::SiftError::CorruptIndex {
                    msg: "The scope summary is damaged.".to_owned(),
                    detail: String::new(),
                });
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_insp_derived_parts_try(
    rel: *mut HostRel,
    cb: unsafe extern "C" fn(*mut HostRel, u64, *const CSiftPartDesc, *mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f2e_derived_parts(rel, cb, arg, err) }
}

pub(super) unsafe fn sift_f2s3_insp_pages_exact_try(
    rel: *mut HostRel,
    nblocks: u32,
    bytes: *mut u64,
    data_pages_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_host::insp_pages_exact_rs(rel, nblocks, bytes, data_pages_out, err) }
}

pub(super) unsafe fn sift_f2s3_insp_cd_npages_try(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    npages_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let a = crate::f2::manifest::mf_rt_aux::read_col_delta_inner(rel, &*e.cast())?;
            *npages_out = u64::from(a.npages);
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_insp_emit_breakdown_try(
    fcinfo: *mut sift_abi::HostCallInfo,
    bytes: *const u64,
    total: u64,
    rows: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::insp_emit_breakdown_rs(fcinfo, bytes, total, rows, err) }
}

pub(super) unsafe fn sift_f2s3_insp_emit_sections_try(
    fcinfo: *mut sift_abi::HostCallInfo,
    rel: *mut HostRel,
    leaf: *const u64,
    nleaf: c_int,
    bytes: *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::insp_emit_sections_rs(fcinfo, rel, leaf, nleaf, bytes, err) }
}

pub(super) unsafe fn sift_f2s3_insp_shrink_detail_try(
    fcinfo: *mut sift_abi::HostCallInfo,
    rel: *mut HostRel,
    is_empty: bool,
    datum_out: *mut usize,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::maint_sql::insp_shrink_detail_rs(fcinfo, rel, is_empty, datum_out, isnull_out, err)
    }
}

pub(super) unsafe fn sift_f2s3_insp_granules_run_try(
    fcinfo: *mut sift_abi::HostCallInfo,
    rel: *mut HostRel,
    is_proj: bool,
    is_derived: bool,
    major: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::insp_granules_run_rs(fcinfo, rel, is_proj, is_derived, major, err) }
}

unsafe extern "C" {
    pub(super) fn sift_f2s3_insp_close(handle_buf: *mut c_void);
    pub(super) fn sift_f2s3_pack_stage_pace_try(
        first: c_int,
        nbins: c_int,
        after_bins: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_pack_visit(tag: c_int);
    fn f2e_scope_lens(
        rel: *mut sift_abi::HostRel,
        part: *mut c_void,
        lens: *mut CInspScopeLens,
        opened: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_inspect_open(
        handle: *mut c_void,
        info: *mut CInspRelInfo,
        relid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

use super::sql_ffi::{
    f2e_close, f2e_derived_parts, f2e_diagnostic_open, f2e_guard, f2e_open, f2e_schema, f2e_srf,
    f2e_unguard,
};
