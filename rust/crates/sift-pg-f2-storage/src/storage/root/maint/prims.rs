use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::root::maint::inspect::{CInspFastMeta, CInspRelInfo, CInspScopeLens};
use core::ffi::{c_int, c_void};
use sift_abi::ffi::CByteRange;
use sift_abi::handles::SiftApiRel;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::tid_locate::GranuleDescC;
use sift_host::SiftError;
use sift_pg_base::guard::{call_host, host_out};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;

pub(super) struct GranMeta {
    pub ng: u32,
    pub ncols: u32,
    pub part_gen: u64,
    pub has_sec: bool,
    pub sec_off: u64,
    pub sec_len: u64,
    pub gdir: *mut GranuleDescC,
}

pub(super) unsafe fn maint_gran_meta(
    rel: *mut HostRel,
    part: *const CSiftPart,
) -> Result<GranMeta, SiftError> {
    unsafe {
        let ng = (*part).hdr.ngranules;
        let gs = crate::f2::storage::part::base::sift_part_section(
            part,
            sift_f2_wire::tags::SiftSectionTag::SecGranules as u16,
        );
        let gdir = if ng > 0 {
            host_out(core::ptr::null_mut(), |output, eb| {
                crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir(
                    rel, part, output, eb,
                )
            })?
            .cast()
        } else {
            core::ptr::null_mut()
        };
        Ok(GranMeta {
            ng,
            ncols: u32::from((*part).hdr.ncols),
            part_gen: (*part).hdr.part_gen,
            has_sec: !gs.is_null(),
            sec_off: if gs.is_null() { 0 } else { (*gs).off },
            sec_len: if gs.is_null() { 0 } else { (*gs).len },
            gdir,
        })
    }
}
pub(super) unsafe fn maint_read_ranges(
    rel: *mut HostRel,
    part: *const CSiftPart,
    ranges: *const CByteRange,
    n: c_int,
    buf: *mut u8,
) -> Result<(), SiftError> {
    call_host(|err| unsafe {
        crate::f2::storage::part::base::read::sift_r3_part_read_ranges(
            rel,
            part,
            ranges,
            n,
            buf.cast(),
            1, // SIFT_IOS_SELECTIVE
            err,
        )
    })
}
pub(super) fn maint_seg_corrupt(part_gen: u64, bad_g: u32, outside_sec: bool) -> SiftError {
    let msg = if outside_sec {
        format!("segment {part_gen}: Granule {bad_g} of the part is outside its section.")
    } else {
        format!("segment {part_gen}: Granule {bad_g} of the part does not start with its header.")
    };
    SiftError::new(sift_host::SiftErrorKind::CorruptIndex {
        msg,
        detail: String::new(),
    })
}
pub(super) unsafe fn maint_check_open(
    indexoid: u32,
    errctx_buf: *mut c_void,
) -> Result<*mut HostRel, SiftError> {
    host_out(core::ptr::null_mut(), |index_out, err| unsafe {
        f2e_diagnostic_open(
            core::ptr::null_mut(),
            indexoid,
            errctx_buf,
            index_out,
            &mut false,
            err,
        )
    })
}
pub(super) unsafe fn maint_check_close(index: *mut HostRel, errctx_buf: *mut c_void) {
    unsafe { f2e_close(index, true, errctx_buf.cast()) };
}
pub(super) unsafe fn maint_leaves_begin(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(*mut HostRel, c_int), SiftError> {
    unsafe {
        let mut idx = core::ptr::null_mut();
        host_out(0, |output, eb| f2e_open(fcinfo, 0, &mut idx, output, eb))?;
        let mut result_out = core::ptr::null_mut();
        if let Err(e) = host_result!(f2e_srf(fcinfo, 0, &mut result_out)) {
            f2e_close(idx.cast(), true, core::ptr::null_mut());
            return Err(e);
        }
        let mut ncols = 0;
        host_out(core::ptr::null(), |output, eb| {
            f2e_schema(idx.cast(), &mut ncols, output, eb)
        })?;
        Ok((idx.cast(), ncols))
    }
}
pub(super) use crate::storage::root::maint::host::maint_leaves_part_stats_rs as sift_f2s3_maint_leaves_part_stats_try;
pub(super) use crate::storage::root::maint::sql::maint_leaves_emit_close_rs as sift_f2s3_maint_leaves_emit_close_try;
pub(super) use crate::storage::root::maint::sql::maint_sql_dispatch_rs as sift_f2s3_maint_sql_dispatch_try;
pub(super) use crate::storage::root::maint::sql::maint_verify_rs as sift_f2s3_maint_verify_try;
pub(super) unsafe fn pack_read_packable(
    rel: *mut HostRel,
) -> Result<(*mut CSiftPartitionEntry, c_int), SiftError> {
    let mr = crate::f2::manifest::mf::rt_read::read_range_guarded(
        rel,
        core::ptr::null(),
        core::ptr::null(),
        true,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;
    Ok((mr.entries, mr.n))
}
pub(super) unsafe fn pack_item_len(
    rel: *mut HostRel,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> Result<u32, SiftError> {
    use crate::f2::consts::SIFT_PACKED_SLOT_MAX_BYTES;
    use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};
    unsafe {
        let dr = &*d;
        let packable = (dr.ext_flags & SIFT_PART_EXT_REMOTE) == 0
            && ((u32::from(dr.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0
                || (dr.level > 0 && dr.nbytes <= SIFT_PACKED_SLOT_MAX_BYTES));
        if !packable {
            return Ok(0);
        }
        let mut item: crate::f2::storage::abi::base::CPackItem = FromZeros::new_zeroed();
        crate::f2::storage::part::packed::sift_rs_pack_item(rel, d.cast(), part_id, &mut item)?;
        Ok(u32::from(item.len))
    }
}
pub(super) use crate::storage::root::maint::host::pack_commit_batch_rs as sift_f2s3_pack_commit_batch_try;
pub(super) unsafe fn pack_rehome_tail_commit(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
) -> Result<(), SiftError> {
    unsafe {
        let edit = crate::f2::manifest::mf::io::CSiftManifestEdit {
            part_id: (*e).part_id,
            key_lo: (*e).key_lo.as_ptr(),
            ..Default::default()
        };
        let _ = crate::f2::manifest::mf::rt_write::manifest_commit_inner(rel, &edit)?;
        let _ = crate::f2::manifest::fsm::rt_release::reclaim_rel_inner(rel, true, true)?;
        Ok(())
    }
}
pub(super) unsafe fn insp_open(
    relid: u32,
    for_granules: bool,
    handle_buf: *mut c_void,
) -> Result<CInspRelInfo, SiftError> {
    unsafe {
        let mut info: CInspRelInfo = FromZeros::new_zeroed();
        host_result!(f2e_inspect_open(handle_buf, &mut info, relid))?;
        if !for_granules && info.major != 2 && !(info.is_derived && info.is_empty) {
            let name = crate::f2::storage::root::journal::prims::rel_or_att_name(info.rel, 0)?;
            sift_f2s3_insp_close(handle_buf.cast());
            return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                *b"42809",
                format!("index \"{name}\" is not a sift index of format major 2"),
                "",
            ));
        }
        if for_granules && info.is_bm25 {
            let name = crate::f2::storage::root::journal::prims::rel_or_att_name(info.rel, 0)?;
            sift_f2s3_insp_close(handle_buf.cast());
            return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                *b"42809",
                format!("\"{name}\" is a sift index, which has no granules"),
                "Use sift.segments.",
            ));
        }
        Ok(info)
    }
}
pub(super) unsafe fn insp_begin_census(
    rel: *mut HostRel,
    is_derived: bool,
) -> Result<(bool, CInspFastMeta), SiftError> {
    unsafe {
        let mut guarded = false;
        let nb = host_out(0, |output, eb| {
            f2e_guard(rel, is_derived, &mut guarded, output, eb)
        })?;
        let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
        let mut st = crate::f2::manifest::common::CSiftFsmStats::default();
        crate::f2::manifest::fsm::check::sift_rs_fsm_stats_fast(rel, &mut st)?;
        let hw = crate::f2::manifest::fsm::check::sift_rs_fsm_effective_high_water(
            rel,
            m.high_water,
            nb,
        )?;
        let fb = (st.quarantine_blocks + st.struct_pending_blocks) as i64 + i64::from(nb)
            - i64::from(hw)
            + st.class_blocks.iter().map(|&cb| cb as i64).sum::<i64>();
        Ok((
            guarded,
            CInspFastMeta {
                total_rows: m.total_rows,
                high_water: m.high_water,
                nblocks: nb,
                free_blocks: fb.max(0) as u64,
            },
        ))
    }
}
pub(super) unsafe fn insp_end_census(rel: *mut HostRel, guarded: bool) {
    unsafe { f2e_unguard(rel, guarded) };
}
pub(super) unsafe fn insp_part_open_raw(
    rel: *mut HostRel,
    header_blk: u32,
    part_gen: u64,
) -> Result<*mut CSiftPart, SiftError> {
    host_out(core::ptr::null_mut(), |p, err| unsafe {
        crate::f2::storage::part::base::format_exports::sift_r3_part_open(
            rel, header_blk, part_gen, 0, p, err,
        )
    })
}
pub(super) use crate::storage::root::maint::host::insp_col_stats_rs as sift_f2s3_insp_col_stats_try;
pub(super) use crate::storage::root::maint::host::insp_gran_exact_rs as sift_f2s3_insp_gran_exact_try;
pub(super) unsafe fn insp_scope_lens(
    rel: *mut HostRel,
    part: *const CSiftPart,
) -> Result<CInspScopeLens, SiftError> {
    unsafe {
        let mut out: CInspScopeLens = FromZeros::new_zeroed();
        let opened = host_out(false, |output, eb| {
            f2e_scope_lens(rel, part.cast_mut().cast(), &mut out, output, eb)
        })?;
        if !opened {
            return Err(SiftError::corrupt_index(
                "The scope summary is damaged.".to_owned(),
            ));
        }
        Ok(out)
    }
}
pub(super) unsafe fn insp_derived_parts(
    rel: *mut HostRel,
    cb: unsafe extern "C" fn(*mut HostRel, u64, *const CSiftPartDesc, *mut c_void),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { host_result!(f2e_derived_parts(rel, cb, arg)) }
}
pub(super) use crate::storage::root::maint::host::insp_pages_exact_rs as sift_f2s3_insp_pages_exact_try;
pub(super) unsafe fn insp_cd_npages(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
) -> Result<u64, SiftError> {
    unsafe {
        let a = crate::f2::manifest::mf::rt_parts::read_col_delta_inner(rel, &*e.cast())?;
        Ok(u64::from(a.npages))
    }
}
pub(super) use crate::storage::root::maint::sql::insp_emit_breakdown_rs as sift_f2s3_insp_emit_breakdown_try;
pub(super) use crate::storage::root::maint::sql::insp_emit_sections_rs as sift_f2s3_insp_emit_sections_try;
pub(super) use crate::storage::root::maint::sql::insp_granules_run_rs as sift_f2s3_insp_granules_run_try;
pub(super) use crate::storage::root::maint::sql::insp_shrink_detail_rs as sift_f2s3_insp_shrink_detail_try;
unsafe extern "C" {
    pub(super) fn sift_f2s3_insp_close(handle_buf: *mut SiftApiRel);
    pub(super) fn sift_f2s3_pack_visit(tag: c_int);
}
sift_pg_base::pg_status! {
    pub(super) fn sift_f2s3_pack_stage_pace_try(first: c_int, nbins: c_int, after_bins: bool);
    fn f2e_scope_lens(rel: *mut HostRel, part: *mut sift_abi::handles::SiftPart, lens: *mut CInspScopeLens, opened: *mut bool);
    fn f2e_inspect_open(handle: *mut c_void, info: *mut CInspRelInfo, relid: u32);
}
use super::sql_ffi::{
    f2e_close, f2e_derived_parts, f2e_diagnostic_open, f2e_guard, f2e_open, f2e_schema, f2e_srf,
    f2e_unguard,
};
