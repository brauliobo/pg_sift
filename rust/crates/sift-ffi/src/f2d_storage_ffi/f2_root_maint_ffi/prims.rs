//! Thin `F2rCall` opcode wrappers for `f2_root_maint_ffi` (`maint`, `pack`, `inspect`).

use core::ffi::{c_int, c_void};

use sift_abi::ffi::CByteRange;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::rel_view::LeafCensusC;
use sift_f2_part::tid_locate::GranuleDescC;

use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::{
    sift_f2_step_budget, sift_maint_step_spent,
};
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_maint_ffi::inspect::{
    CInspFastMeta, CInspRelInfo, CInspScopeLens, CInspSecInfo,
};
use crate::f2d_storage_ffi::f2_root_maint_ffi::pack::{PackCand, PackGroupC};

// ---- maint ops (40..50) ----

pub(super) unsafe fn sift_f2s3_maint_gran_meta_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    ng_out: *mut u32,
    ncols_out: *mut u32,
    part_gen_out: *mut u64,
    has_sec_out: *mut bool,
    sec_off_out: *mut u64,
    sec_len_out: *mut u64,
    gdir_out: *mut *mut GranuleDescC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let ng = (*part).hdr.ngranules;
            let gs = crate::r3_f2_gp_ffi::f2_part_ffi::sift_part_section(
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
                    crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_granule_dir(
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
    rel: *mut c_void,
    part: *const CSiftPart,
    ranges: *const CByteRange,
    n: c_int,
    buf: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_ranges(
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

pub(super) unsafe fn sift_f2s3_maint_check_step_try(
    ck: *mut c_void,
    rel: *mut c_void,
    which: c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = ck;
    c.p[1] = rel;
    c.i[0] = i64::from(which);
    let st = unsafe { c.e(43, err) };
    unsafe { *ok_out = c.b[0] };
    st
}

pub(super) unsafe fn sift_f2s3_maint_check_open_try(
    indexoid: u32,
    errctx_buf: *mut c_void,
    index_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.i[0] = 0;
    c.i[1] = 4;
    c.u[0] = u64::from(indexoid);
    c.p[2] = errctx_buf;
    let st = unsafe { c.e(49, err) };
    unsafe { *index_out = c.p[1] };
    st
}

pub(super) unsafe fn sift_f2s3_maint_check_close(index: *mut c_void, errctx_buf: *mut c_void) {
    let mut c = F2rCall::new();
    c.i[0] = 3;
    c.p[0] = index;
    c.p[1] = errctx_buf;
    c.b[0] = true;
    unsafe { c.e_void(49) };
}

pub(super) unsafe fn sift_f2s3_maint_leaves_begin_try(
    fcinfo: *mut c_void,
    index_out: *mut *mut c_void,
    ncols_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut oc = F2rCall::new();
            oc.i[0] = 0;
            oc.p[0] = fcinfo;
            crate::guard::host_try(|eb| oc.e(49, eb))?;
            let idx = oc.p[1];
            let mut sc = F2rCall::new();
            sc.i[0] = 2;
            sc.p[0] = fcinfo;
            if let Err(e) = crate::guard::host_try(|eb| sc.e(49, eb)) {
                let mut cc = F2rCall::new();
                cc.i[0] = 3;
                cc.p[0] = idx;
                cc.b[0] = true;
                cc.e_void(49);
                return Err(e);
            }
            let mut nc = F2rCall::new();
            nc.i[0] = 4;
            nc.p[0] = idx;
            crate::guard::host_try(|eb| nc.e(49, eb))?;
            *index_out = idx;
            *ncols_out = nc.i[1] as c_int;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_maint_leaves_part_stats_try(
    index: *mut c_void,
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
    fcinfo: *mut c_void,
    index: *mut c_void,
    lc: *const LeafCensusC,
    ncols: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::maint_leaves_emit_close_rs(fcinfo, index, lc, ncols, err) }
}

pub(super) unsafe fn sift_f2s3_maint_sql_dispatch_try(
    fn_id: c_int,
    fcinfo: *mut c_void,
    datum_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::maint_sql_dispatch_rs(fn_id, fcinfo, datum_out, err) }
}

pub(super) unsafe fn sift_f2s3_maint_verify_try(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::maint_verify_rs(fcinfo, err) }
}

// ---- pack ops (51..58) ----

pub(super) unsafe fn sift_f2s3_pack_due_try(
    rel: *mut c_void,
    due_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *due_out = crate::f2_fsm_manifest_ffi::mf_rt_read::manifest_pack_due_inner(rel)?;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_pack_read_packable_try(
    rel: *mut c_void,
    ents_out: *mut *mut CSiftPartitionEntry,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mr = crate::f2_fsm_manifest_ffi::mf_rt_read::read_range_guarded(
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
    rel: *mut c_void,
    d: *const CSiftPartDesc,
    part_id: u32,
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};
    const SIFT_PACKED_SLOT_MAX_BYTES: u64 = 2000;
    unsafe {
        let dr = &*d;
        let packable = (dr.ext_flags & SIFT_PART_EXT_REMOTE) == 0
            && ((u32::from(dr.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0
                || (dr.level > 0 && dr.nbytes <= SIFT_PACKED_SLOT_MAX_BYTES));
        if !packable {
            *len_out = 0;
            return SiftStatus::Ok;
        }
        let mut item: crate::f2d_storage_ffi::abi::CPackItem = core::mem::zeroed();
        let st = crate::f2d_storage_ffi::part_packed_ffi::sift_rs_pack_item(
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
    rel: *mut c_void,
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
    unsafe { sift_f2_step_budget() }
}

pub(super) unsafe fn sift_f2s3_pack_step_spent(budget: u64) -> bool {
    unsafe { sift_maint_step_spent(budget) }
}

pub(super) unsafe fn sift_f2s3_pack_stage_pace_try(
    first: c_int,
    nbins: c_int,
    after_bins: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.i[0] = i64::from(first);
    c.i[1] = i64::from(nbins);
    c.b[0] = after_bins;
    unsafe { c.e(55, err) }
}

pub(super) unsafe fn sift_f2s3_pack_meta_compat_try(
    rel: *mut c_void,
    compat_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let m = crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::read_meta_inner(rel)?;
            *compat_out = m.common.compat_flags;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_pack_rehome_tail_commit_try(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let edit = crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit {
                part_id: (*e).part_id,
                key_lo: (*e).key_lo.as_ptr(),
                ..Default::default()
            };
            let _ = crate::f2_fsm_manifest_ffi::mf_rt_write::manifest_commit_inner(rel, &edit)?;
            let _ = crate::f2_fsm_manifest_ffi::fsm_rt_release::reclaim_rel_inner(rel, true, true)?;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_pack_visit(tag: c_int) {
    let mut c = F2rCall::new();
    c.i[0] = i64::from(tag);
    unsafe { c.e_void(58) };
}

// ---- inspect ops (60..75) ----

pub(super) unsafe fn sift_f2s3_insp_open_try(
    relid: u32,
    for_granules: bool,
    handle_buf: *mut c_void,
    info_out: *mut CInspRelInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.u[0] = u64::from(relid);
            c.p[0] = handle_buf;
            c.p[1] = info_out.cast();
            crate::guard::host_try(|eb| c.e(60, eb))?;
            let info = &*info_out;
            if !for_granules && info.major != 2 && !(info.is_derived && info.is_empty) {
                let name =
                    crate::f2d_storage_ffi::f2_journal_ffi::prims::rel_or_att_name(info.rel, 0)?;
                sift_f2s3_insp_close(handle_buf);
                return Err(crate::f2d_storage_ffi::f2_root_host::pg_sqlstate_err(
                    *b"42809",
                    format!("index \"{name}\" is not a sift index of format major 2"),
                    "",
                ));
            }
            if for_granules && info.is_bm25 {
                let name =
                    crate::f2d_storage_ffi::f2_journal_ffi::prims::rel_or_att_name(info.rel, 0)?;
                sift_f2s3_insp_close(handle_buf);
                return Err(crate::f2d_storage_ffi::f2_root_host::pg_sqlstate_err(
                    *b"42809",
                    format!("\"{name}\" is a sift index, which has no granules"),
                    "Use sift.segments.",
                ));
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_insp_close(handle_buf: *mut c_void) {
    let mut c = F2rCall::new();
    c.p[0] = handle_buf;
    unsafe { c.e_void(61) };
}

pub(super) unsafe fn sift_f2s3_insp_begin_census_try(
    rel: *mut c_void,
    is_derived: bool,
    guarded_out: *mut bool,
    meta_out: *mut CInspFastMeta,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.p[0] = rel;
            c.b[0] = is_derived;
            crate::guard::host_try(|eb| c.e(62, eb))?;
            *guarded_out = c.b[1];
            let nb = c.u[0] as u32;
            let m = crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::read_meta_inner(rel)?;
            let mut st = crate::f2_fsm_manifest_ffi::CSiftFsmStats::default();
            crate::guard::host_try(|eb| {
                crate::f2_fsm_manifest_ffi::fsm_check::sift_rs_fsm_stats_fast(
                    rel.cast(),
                    &mut st,
                    eb,
                )
            })?;
            let mut hw = 0u32;
            crate::guard::host_try(|eb| {
                crate::f2_fsm_manifest_ffi::fsm_check::sift_rs_fsm_effective_high_water(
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

pub(super) unsafe fn sift_f2s3_insp_end_census(rel: *mut c_void, guarded: bool) {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.b[0] = guarded;
    unsafe { c.e_void(63) };
}

pub(super) unsafe fn sift_f2s3_insp_part_hdr(
    part: *const CSiftPart,
    stream_bytes_out: *mut u64,
    nsec_out: *mut c_int,
    ncols_out: *mut c_int,
    ngranules_out: *mut u32,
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
    out: *mut CInspSecInfo,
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
    rel: *mut c_void,
    header_blk: u32,
    part_gen: u64,
    out: *mut *mut CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut p = core::ptr::null_mut();
    let st = unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open(
            rel, header_blk, part_gen, 0, &mut p, err,
        )
    };
    unsafe { *out = p.cast() };
    st
}

pub(super) unsafe fn sift_f2s3_insp_gran_exact_try(
    rel: *mut c_void,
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
    rel: *mut c_void,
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
    rel: *mut c_void,
    part: *const CSiftPart,
    out: *mut CInspScopeLens,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.p[0] = rel;
            c.p[1] = part.cast_mut().cast();
            c.p[2] = out.cast();
            crate::guard::host_try(|eb| c.e(67, eb))?;
            if !c.b[0] {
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
    rel: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, u64, *const CSiftPartDesc, *mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = cb as *mut c_void;
    c.p[2] = arg;
    unsafe { c.e(68, err) }
}

pub(super) unsafe fn sift_f2s3_insp_pages_exact_try(
    rel: *mut c_void,
    nblocks: u32,
    bytes: *mut u64,
    data_pages_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_host::insp_pages_exact_rs(rel, nblocks, bytes, data_pages_out, err) }
}

pub(super) unsafe fn sift_f2s3_insp_cd_npages_try(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    npages_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let a = crate::f2_fsm_manifest_ffi::mf_rt_aux::read_col_delta_inner(rel, &*e.cast())?;
            *npages_out = u64::from(a.npages);
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_insp_emit_breakdown_try(
    fcinfo: *mut c_void,
    bytes: *const u64,
    total: u64,
    rows: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::insp_emit_breakdown_rs(fcinfo, bytes, total, rows, err) }
}

pub(super) unsafe fn sift_f2s3_insp_emit_sections_try(
    fcinfo: *mut c_void,
    rel: *mut c_void,
    leaf: *const u64,
    nleaf: c_int,
    bytes: *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::insp_emit_sections_rs(fcinfo, rel, leaf, nleaf, bytes, err) }
}

pub(super) unsafe fn sift_f2s3_insp_shrink_detail_try(
    fcinfo: *mut c_void,
    rel: *mut c_void,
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
    fcinfo: *mut c_void,
    rel: *mut c_void,
    is_proj: bool,
    is_derived: bool,
    major: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::maint_sql::insp_granules_run_rs(fcinfo, rel, is_proj, is_derived, major, err) }
}
