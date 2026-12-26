//! Pure-Rust scope impact planning orchestration (split from `dj_rt.rs`).

pub(crate) use super::pg_host::{
    sift_pg_col_meta_manifest_version, sift_pg_cur_delta_and_bloom,
    sift_pg_cur_lineage_handoff_extra, sift_pg_cur_lock_and_edits, sift_pg_dv_refresh_dirty,
    sift_pg_plan_ensure_inputs, sift_pg_scope_dirty_fast,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use std::collections::HashSet;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_free;
use crate::f2::cube::abi::{
    SiftScopeDirtyC, SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopePairMapC,
};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::f2::cube::route_api::sift_scope_member_keys_exact;
use crate::f2::preagg::derived_abi::SiftDerivedLedger;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use crate::r3_f2_gp_ffi::uniq_ffi::CPlanPartList;

use super::chunk_tree_types::CScopeChunkReader;
use super::impact_members::{
    CSiftScopeDirty, CSiftScopeImpactPlan, sift_f2s_mark_dirty_chunks, sift_f2s_sorted_members,
};
use super::impact_slice::{ImpactPartInfoC, sift_rs_f2b_impact_base, sift_rs_f2b_impact_pair};
use super::refresh_budget::{CSiftF2PartDiff, sift_rs_f2b_diff_parts_with_mode};

/* ---- impact_plan_run pure-Rust orchestration ---- */

#[allow(unused_imports)]
use crate::f2::consts::SIFT_SMETA_L2_ONLY;
use crate::f2::scope::common::SIFT_DERIVED_READY;
use crate::f2::scope::common::SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS;

#[repr(C)]
struct PlanTailStatsC {
    addr_frac: f64,
    has_l0: bool,
    pad: [u8; 7],
}

#[repr(C)]
struct PlanSnapshotPrefixC {
    locator: CRelFileLocator,
    pad0: u32,
    manifest_version: u64,
    scope_dir_gen: u64,
    total_rows: u64,
    total_dead: u64,
    total_bytes: u64,
    tail_appends: u64,
    tail_stats: PlanTailStatsC,
    tail_stats_cached: bool,
    pad1: [u8; 3],
    npartitions: i32,
    partitions: *const CSiftPartitionEntry,
    partlists: *const CPlanPartList,
    tails: *const CSiftPartTailView,
}

#[repr(C)]
struct ManifestReadC {
    entries: *const CSiftPartitionEntry,
    n: i32,
    pad: u32,
    version: u64,
}

#[inline]
fn part_at_watermark(pd: &CSiftPartDesc, meta_flags: u32) -> bool {
    (meta_flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2
}

unsafe fn plan_base_impact(
    base: *mut c_void,
    index: *mut c_void,
    ledger: &SiftDerivedLedger,
    mut plan_ptr: *const c_void,
    meta: &SiftScopeMetaC,
    out: *mut CSiftScopeImpactPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut delta_only, mut bloom) = (false, 0u64);
    let st = unsafe {
        sift_pg_cur_delta_and_bloom(
            base,
            index,
            (meta as *const SiftScopeMetaC).cast(),
            plan_ptr,
            &mut delta_only,
            &mut bloom,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if delta_only {
        unsafe { (*out).delta_only_exempt = true };
        return SiftStatus::Ok;
    }
    let st = unsafe { sift_pg_plan_ensure_inputs(base, &mut plan_ptr, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let plan = unsafe { &*plan_ptr.cast::<PlanSnapshotPrefixC>() };
    let mr = ManifestReadC {
        entries: plan.partitions,
        n: plan.npartitions,
        pad: 0,
        version: plan.manifest_version,
    };
    let mut diff: CSiftF2PartDiff = unsafe { core::mem::zeroed() };
    let st = unsafe {
        sift_rs_f2b_diff_parts_with_mode(
            base,
            (meta as *const SiftScopeMetaC).cast(),
            (&raw const mr).cast(),
            true,
            &mut diff,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut have_handoff = false;
    let mut extra_gens: *mut u64 = ptr::null_mut();
    let mut nextra = 0u32;
    if diff.nretired > 0 {
        let st = unsafe {
            sift_pg_cur_lineage_handoff_extra(
                base,
                (meta as *const SiftScopeMetaC).cast(),
                &diff,
                bloom,
                &mut have_handoff,
                &mut extra_gens,
                &mut nextra,
                err,
            )
        };
        if st != SiftStatus::Ok {
            if !diff.retired.is_null() {
                unsafe { sift_host_free(diff.retired.cast()) };
            }
            if !diff.added.is_null() {
                unsafe { sift_host_free(diff.added.cast()) };
            }
            return st;
        }
        if have_handoff {
            unsafe { (*out).can_handoff = true };
        }
    }
    let nadded = diff.nadded as usize;
    let mut dirty_part_ids: HashSet<u64> = HashSet::with_capacity(nadded.max(4));
    let mut all_g: Vec<u64> = Vec::with_capacity(nadded);
    for i in 0..nadded {
        // SAFETY: `diff.added` has `nadded` `SiftScopeNewPart` entries (part_gen@0, part_id@16? Check via slice).
        let np = unsafe { &*diff.added.add(i) };
        all_g.push(np.part_gen);
        dirty_part_ids.insert(np.part_id);
    }
    let dirty_g: Vec<u64> = if have_handoff {
        if nextra > 0 && !extra_gens.is_null() {
            let v = unsafe { core::slice::from_raw_parts(extra_gens, nextra as usize) }.to_vec();
            unsafe { sift_host_free(extra_gens.cast()) };
            v
        } else {
            Vec::new()
        }
    } else {
        all_g.clone()
    };
    let mut any_cd = false;
    let mut pinfos: Vec<ImpactPartInfoC> = Vec::new();
    let nparts = plan.npartitions.max(0) as usize;
    for i in 0..nparts {
        let has_cd = !plan.tails.is_null() && unsafe { (*plan.tails.add(i)).has_col_delta };
        any_cd |= has_cd;
        let pe = unsafe { &*plan.partitions.add(i) };
        if pe.total_dead == 0
            && pe.manifest_gen <= meta.hdr.max_part_gen
            && !dirty_part_ids.contains(&pe.part_id)
        {
            continue;
        }
        let pl = unsafe { &*plan.partlists.add(i) };
        for j in 0..(pl.nparts.max(0) as usize) {
            let mut pd = unsafe { *pl.parts.cast::<CSiftPartDesc>().add(j) };
            let ng = pd.ngranules.max(1);
            if !part_at_watermark(&pd, meta.hdr.flags) {
                continue;
            }
            let mut dg = 0u32;
            let st = unsafe { sift_pg_dv_refresh_dirty(base, &mut pd, ng, &mut dg, err) };
            if st != SiftStatus::Ok {
                if !diff.retired.is_null() {
                    unsafe { sift_host_free(diff.retired.cast()) };
                }
                if !diff.added.is_null() {
                    unsafe { sift_host_free(diff.added.cast()) };
                }
                return st;
            }
            pinfos.push(ImpactPartInfoC {
                part_gen: pd.part_gen,
                ngranules: ng,
                dirty_granules: dg,
                nrows: pd.nrows,
                ndead: pd.ndead,
                nbytes: pd.nbytes,
                has_col_delta: has_cd,
                pad: [0; 7],
            });
        }
    }
    let ledger_first_nbytes = if ledger.n > 0 && !ledger.records.is_null() {
        unsafe { (*ledger.records).part.nbytes }
    } else {
        0
    };
    // SAFETY: calls pure-Rust `sift_rs_f2b_impact_base`.
    unsafe {
        sift_rs_f2b_impact_base(
            all_g.as_ptr(),
            all_g.len() as u32,
            dirty_g.as_ptr(),
            dirty_g.len() as u32,
            pinfos.as_ptr(),
            pinfos.len() as u32,
            have_handoff,
            diff.nretired,
            any_cd,
            meta.part_dir.len,
            size_of::<SiftScopeMetaHeaderC>() as u64,
            ledger_first_nbytes,
            out,
        );
    }
    if !diff.retired.is_null() {
        unsafe { sift_host_free(diff.retired.cast()) };
    }
    if !diff.added.is_null() {
        unsafe { sift_host_free(diff.added.cast()) };
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_impact_plan_run(
    _heap: *mut c_void,
    base: *mut c_void,
    index: *mut c_void,
    ledger_ptr: *const c_void,
    plan: *const c_void,
    out: *mut CSiftScopeImpactPlan,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        ptr::write_bytes(out, 0, 1);
    }
    if base.is_null() || ledger_ptr.is_null() {
        return SiftStatus::Ok;
    }
    let ledger = unsafe { &*ledger_ptr.cast::<SiftDerivedLedger>() };
    if ledger.n <= 0
        || ledger.header.derived_state != SIFT_DERIVED_READY
        || ledger.records.is_null()
    {
        return SiftStatus::Ok;
    }
    let first = unsafe { &*ledger.records };
    let mut meta = match unsafe {
        super::dj_rt::open_desc_lazy(index, first.part.header_blk, first.part.part_gen, err)
    } {
        Ok(m) => m,
        Err(st) => return st,
    };
    let mut status = SiftStatus::Ok;
    if unsafe { sift_pg_col_meta_manifest_version(base) }
        > ledger.header.synced_base_manifest_version
    {
        status = unsafe { plan_base_impact(base, index, ledger, plan, &meta, out, err) };
    }
    if status == SiftStatus::Ok {
        let (mut busy, mut have_snap, mut got_edits) = (false, false, false);
        let mut keys_ptr: *mut i64 = ptr::null_mut();
        let mut nkeys = 0u32;
        let mut edits: *mut SiftScopePairMapC = ptr::null_mut();
        status = unsafe {
            sift_pg_cur_lock_and_edits(
                index,
                (&raw const meta).cast(),
                SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
                &mut busy,
                &mut have_snap,
                &mut got_edits,
                &mut keys_ptr,
                &mut nkeys,
                &mut edits,
                err,
            )
        };
        if status == SiftStatus::Ok {
            if busy {
                unsafe { (*out).pairs_lock_busy = true };
            } else if have_snap {
                let ocr = meta.chunk_reader.cast::<CScopeChunkReader>();
                let ocr_nchunks = if ocr.is_null() {
                    0u32
                } else {
                    u32::from(unsafe { (*ocr).hdr.nchunks })
                };
                if !got_edits {
                    unsafe {
                        sift_rs_f2b_impact_pair(
                            out,
                            0,
                            0,
                            ocr_nchunks,
                            0,
                            0,
                            0,
                            meta.hdr.nkeys,
                            ledger.header.total_linked_rows,
                            ledger.header.total_derived_bytes,
                        );
                    }
                } else if nkeys > 0 {
                    if !edits.is_null() && unsafe { sift_scope_member_keys_exact(&meta) } {
                        let nm = unsafe { sift_f2s_sorted_members(keys_ptr, nkeys) };
                        let mut dirty: *mut SiftScopeDirtyC = ptr::null_mut();
                        let mut nd = 0u32;
                        status = unsafe {
                            sift_pg_scope_dirty_fast(
                                (&raw const meta).cast(),
                                edits,
                                keys_ptr,
                                nm,
                                &mut dirty,
                                &mut nd,
                                err,
                            )
                        };
                        if status == SiftStatus::Ok {
                            let mut est_b = 0u64;
                            let dc = if !ocr.is_null() {
                                unsafe {
                                    sift_f2s_mark_dirty_chunks(
                                        ocr.cast(),
                                        ptr::null(),
                                        dirty.cast::<CSiftScopeDirty>(),
                                        nd,
                                        ptr::null_mut(),
                                        &mut est_b,
                                    )
                                }
                            } else {
                                0
                            };
                            unsafe {
                                sift_rs_f2b_impact_pair(
                                    out,
                                    if !ocr.is_null() { 1 } else { 2 },
                                    nkeys,
                                    ocr_nchunks,
                                    dc,
                                    est_b,
                                    nd,
                                    meta.hdr.nkeys,
                                    ledger.header.total_linked_rows,
                                    ledger.header.total_derived_bytes,
                                );
                            }
                        }
                        if !dirty.is_null() {
                            unsafe { sift_host_free(dirty.cast()) };
                        }
                    } else {
                        unsafe {
                            sift_rs_f2b_impact_pair(
                                out,
                                3,
                                nkeys,
                                0,
                                0,
                                0,
                                0,
                                meta.hdr.nkeys,
                                ledger.header.total_linked_rows,
                                ledger.header.total_derived_bytes,
                            );
                        }
                    }
                }
                if !keys_ptr.is_null() {
                    unsafe { sift_host_free(keys_ptr.cast()) };
                }
                if !edits.is_null() {
                    let _ = unsafe { sift_rs_f2a_spm_free(edits, err) };
                }
            }
        }
    }
    let st_close = unsafe { sift_rs_f2a_scope_meta_close(&mut meta, err) };
    if status != SiftStatus::Ok {
        return status;
    }
    if st_close != SiftStatus::Ok {
        return st_close;
    }
    unsafe {
        (*out).valid = true;
        *ok_out = true;
    }
    SiftStatus::Ok
}
