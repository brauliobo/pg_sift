use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::part::base::api::open_part;
use crate::f2::storage::part::packed::PackItem;
use crate::f2::storage::root::maint::inspect::{CInspFastMeta, CInspRelInfo, CInspScopeLens};
use core::ffi::c_int;
use sift_pg_base::c::sift_host_free;

use sift_abi::handles::SiftApiRel;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::tid_locate::GranuleDescC;
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;

pub(super) struct GranMeta {
    pub ng: u32,
    pub ncols: u32,
    pub part_gen: u64,
    pub has_sec: bool,
    pub sec_off: u64,
    pub sec_len: u64,
    pub gdir: Vec<GranuleDescC>,
}

pub(super) unsafe fn maint_gran_meta(rel: &HostRel, part: PartViewRef<'_>) -> Result<GranMeta, SiftError> {
    unsafe {
        let ng = part.hdr().ngranules;
        let gs = crate::f2::storage::part::base::api::sift_part_section(
            part.as_ptr(),
            sift_f2_wire::tags::SiftSectionTag::SecGranules as u16,
        );
        let mut gdir = Vec::new();
        if ng > 0 {
            let dir = host_out(core::ptr::null_mut(), |output, eb| {
                crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir(
                    rel.as_ptr(),
                    part.as_ptr(),
                    output,
                    eb,
                )
            })?;
            let ptr: *const GranuleDescC = dir.cast();
            gdir = sift_pg_base::guard::opt_slice(ptr, ng as usize).to_vec();
            sift_pg_base::guard::free_opt(dir);
        }
        Ok(GranMeta {
            ng,
            ncols: u32::from(part.hdr().ncols),
            part_gen: part.hdr().part_gen,
            has_sec: !gs.is_null(),
            sec_off: if gs.is_null() { 0 } else { (*gs).off },
            sec_len: if gs.is_null() { 0 } else { (*gs).len },
            gdir,
        })
    }
}
pub(super) fn maint_seg_corrupt(part_gen: u64, bad_g: u32, outside_sec: bool) -> SiftError {
    let msg = if outside_sec {
        format!("segment {part_gen}: Granule {bad_g} of the part is outside its section.")
    } else {
        format!("segment {part_gen}: Granule {bad_g} of the part does not start with its header.")
    };
    SiftError::corrupt_index(msg)
}
pub(super) fn with_check_index(
    indexoid: u32,
    check: impl FnOnce(&HostRel) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let mut errctx = [0u64; 64];
    unsafe {
        let index = host_out(core::ptr::null_mut(), |index_out, err| {
            f2e_diagnostic_open(core::ptr::null_mut(), indexoid, errctx.as_mut_ptr().cast(), index_out, &mut false, err)
        })?;
        let result = check(&*index);
        f2e_close(index, true, errctx.as_mut_ptr().cast());
        result
    }
}
pub(super) use crate::storage::root::maint::host::maint_leaves_part_stats_rs as sift_f2s3_maint_leaves_part_stats_try;

pub(super) use crate::storage::root::maint::sql::maint_sql_dispatch_rs as sift_f2s3_maint_sql_dispatch_try;
pub(super) use crate::storage::root::maint::sql::maint_verify_rs as sift_f2s3_maint_verify_try;
pub(super) fn pack_read_packable(rel: &HostRel) -> Result<Vec<CSiftPartitionEntry>, SiftError> {
    let mr = crate::f2::manifest::mf::rt_read::read_range_guarded(
        rel,
        core::ptr::null(),
        core::ptr::null(),
        true,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;
    unsafe {
        let entries = sift_pg_base::guard::opt_slice(mr.entries, mr.n.max(0) as usize).to_vec();
        sift_host_free(mr.entries);
        Ok(entries)
    }
}
pub(super) unsafe fn pack_item_len(rel: &HostRel, dr: &CSiftPartDesc, part_id: u32) -> Result<u32, SiftError> {
    use crate::f2::consts::SIFT_PACKED_SLOT_MAX_BYTES;
    use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};
    unsafe {
        let packable = (dr.ext_flags & SIFT_PART_EXT_REMOTE) == 0
            && ((u32::from(dr.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0
                || (dr.level > 0 && dr.nbytes <= SIFT_PACKED_SLOT_MAX_BYTES));
        if !packable {
            return Ok(0);
        }
        Ok(PackItem::read(rel, &*core::ptr::from_ref(dr).cast(), part_id)?.len() as u32)
    }
}
pub(super) use crate::storage::root::maint::host::pack_commit_batch_rs as sift_f2s3_pack_commit_batch_try;
pub(super) fn pack_rehome_tail_commit(rel: &HostRel, e: &CSiftPartitionEntry) -> Result<(), SiftError> {
    let edit = crate::f2::manifest::mf::io::CSiftManifestEdit {
        part_id: e.part_id,
        key_lo: e.key_lo.as_ptr(),
        ..Default::default()
    };
    let _ = crate::f2::manifest::mf::rt_write::manifest_commit_inner(rel, &edit)?;
    let _ = crate::f2::manifest::fsm::rt_release::reclaim_rel(rel, true, true)?;
    Ok(())
}
struct Inspection(*mut SiftApiRel);
impl Drop for Inspection {
    fn drop(&mut self) {
        unsafe { sift_f2s3_insp_close(self.0) }
    }
}
pub(super) unsafe fn insp_open<T>(
    relid: u32,
    for_granules: bool,
    visit: impl FnOnce(&HostRel, &CInspRelInfo) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    unsafe {
        let mut info: CInspRelInfo = FromZeros::new_zeroed();
        let mut handle = core::ptr::null_mut();
        host_result!(f2e_inspect_open(&mut handle, &mut info, relid))?;
        let _inspection = Inspection(handle);
        if !for_granules && info.major != 2 && !(info.is_derived && info.is_empty) {
            let name = crate::f2::storage::root::journal::prims::rel_or_att_name(&*info.rel, 0)?;
            return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                *b"42809",
                format!("index \"{name}\" is not a sift index of format major 2"),
                "",
            ));
        }
        if for_granules && info.is_bm25 {
            let name = crate::f2::storage::root::journal::prims::rel_or_att_name(&*info.rel, 0)?;
            return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                *b"42809",
                format!("\"{name}\" is a sift index, which has no granules"),
                "Use sift.segments.",
            ));
        }
        visit(&*info.rel, &info)
    }
}
pub(super) fn insp_begin_census(rel: &HostRel, is_derived: bool) -> Result<(bool, CInspFastMeta), SiftError> {
    unsafe {
        let mut guarded = false;
        let nb = host_out(0, |output, eb| f2e_guard(rel.as_ptr(), is_derived, &mut guarded, output, eb))?;
        let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
        let st = crate::f2::manifest::fsm::check::stats_fast(rel)?;
        let hw = crate::f2::manifest::fsm::check::sift_rs_fsm_effective_high_water(rel, m.high_water, nb)?;
        let fb = (st.quarantine_blocks + st.struct_pending_blocks) as i64 + i64::from(nb) - i64::from(hw)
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
pub(super) fn insp_end_census(rel: &HostRel, guarded: bool) {
    unsafe { f2e_unguard(rel.as_ptr(), guarded) };
}
pub(super) fn insp_part_open<'a>(
    rel: &'a HostRel,
    header_blk: u32,
    part_gen: u64,
) -> Result<PartViewRef<'a>, SiftError> {
    unsafe {
        let part = host_out(core::ptr::null_mut(), |p, err| {
            crate::f2::storage::part::base::format_exports::sift_r3_part_open(
                rel.as_ptr(),
                header_blk,
                part_gen,
                0,
                p,
                err,
            )
        })?;
        open_part(part)
    }
}
pub(super) use crate::storage::root::maint::host::insp_gran_exact_rs as sift_f2s3_insp_gran_exact_try;
pub(super) unsafe fn insp_scope_lens(rel: &HostRel, part: PartViewRef<'_>) -> Result<CInspScopeLens, SiftError> {
    unsafe {
        let mut out: CInspScopeLens = FromZeros::new_zeroed();
        let opened = host_out(false, |output, eb| {
            f2e_scope_lens(rel.as_ptr(), crate::host::input_ptr(part.as_ptr()), &mut out, output, eb)
        })?;
        if !opened {
            return Err(SiftError::corrupt_index("The scope summary is damaged.".to_owned()));
        }
        Ok(out)
    }
}
pub(super) unsafe fn insp_derived_parts(
    rel: &HostRel,
    ctx: &mut super::inspect::DerivedCensusCtx<'_>,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(f2e_derived_parts(
            rel.as_ptr(),
            super::inspect::census_derived_cb,
            core::ptr::from_mut(ctx).cast()
        ))
    }
}
pub(super) use crate::storage::root::maint::host::insp_pages_exact_rs as sift_f2s3_insp_pages_exact_try;
pub(super) unsafe fn insp_cd_npages(rel: &HostRel, e: &CSiftPartitionEntry) -> Result<u64, SiftError> {
    unsafe {
        let a = crate::f2::manifest::mf::rt_parts::read_col_delta_inner(rel, &*core::ptr::from_ref(e).cast())?;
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
    fn f2e_inspect_open(handle: *mut *mut SiftApiRel, info: *mut CInspRelInfo, relid: u32);
}
use super::sql_ffi::{f2e_close, f2e_derived_parts, f2e_diagnostic_open, f2e_guard, f2e_unguard};
