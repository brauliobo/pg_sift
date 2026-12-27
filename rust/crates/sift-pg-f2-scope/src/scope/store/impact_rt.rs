//! Pure-Rust scope impact planning orchestration (split from `dj_rt.rs`).

pub(crate) use crate::scope::store::pg::sift_pg_col_meta_manifest_version;
pub(crate) use crate::scope::store::pg::sift_pg_cur_delta_and_bloom;
pub(crate) use crate::scope::store::pg::sift_pg_cur_lineage_handoff_extra;
pub(crate) use crate::scope::store::pg::sift_pg_cur_lock_and_edits;
pub(crate) use crate::scope::store::pg::sift_pg_dv_refresh_dirty;
pub(crate) use crate::scope::store::pg::sift_pg_plan_ensure_inputs;
pub(crate) use crate::scope::store::pg::sift_pg_scope_dirty_fast;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use std::collections::HashSet;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeMetaHeaderC};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::f2::cube::route_api::sift_scope_member_keys_exact;
use crate::f2::preagg::derived::abi::SiftDerivedLedger;
use crate::shared::CSiftPartTailView;
use crate::shared::CSiftPartitionEntry;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::abi::sift_types::SiftPlanPartList as CPlanPartList;

use super::impact_members::{
    CSiftScopeDirty, CSiftScopeImpactPlan, sift_f2s_mark_dirty_chunks, sift_f2s_sorted_members,
};
use super::impact_slice::{ImpactPartInfoC, sift_rs_f2b_impact_base, sift_rs_f2b_impact_pair};
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::refresh::budget::sift_rs_f2b_diff_parts_with_mode;

/* ---- impact_plan_run pure-Rust orchestration ---- */

use crate::f2::consts::SIFT_SMETA_L2_ONLY;
use crate::f2::scope::common::{SIFT_DERIVED_READY, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS};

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
    index: *mut HostRel,
    ledger: &SiftDerivedLedger,
    mut plan_ptr: *const c_void,
    meta: &SiftScopeMetaC,
    out: *mut CSiftScopeImpactPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (mut delta_only, mut bloom) = (false, 0u64);
        crate::try_status!(sift_pg_cur_delta_and_bloom(
            base,
            index,
            core::ptr::from_ref(meta).cast(),
            plan_ptr,
            &mut delta_only,
            &mut bloom,
            err,
        ));
        if delta_only {
            (*out).delta_only_exempt = true;
            return SiftStatus::Ok;
        }
        crate::try_status!(sift_pg_plan_ensure_inputs(base, &mut plan_ptr, err));
        let plan = &*plan_ptr.cast::<PlanSnapshotPrefixC>();
        let mr = ManifestReadC {
            entries: plan.partitions,
            n: plan.npartitions,
            pad: 0,
            version: plan.manifest_version,
        };
        let mut diff: CSiftF2PartDiff = core::mem::zeroed();
        crate::try_status!(sift_rs_f2b_diff_parts_with_mode(
            base.cast(),
            core::ptr::from_ref(meta),
            (&raw const mr).cast(),
            true,
            &mut diff,
            err,
        ));
        let mut have_handoff = false;
        let mut extra_gens = ptr::null_mut();
        let mut nextra = 0u32;
        if diff.nretired > 0 {
            let st = sift_pg_cur_lineage_handoff_extra(
                base,
                core::ptr::from_ref(meta).cast(),
                &diff,
                bloom,
                &mut have_handoff,
                &mut extra_gens,
                &mut nextra,
                err,
            );
            if st != SiftStatus::Ok {
                if !diff.retired.is_null() {
                    sift_host_free(diff.retired);
                }
                if !diff.added.is_null() {
                    sift_host_free(diff.added);
                }
                return st;
            }
            if have_handoff {
                (*out).can_handoff = true;
            }
        }
        let nadded = diff.nadded as usize;
        let mut dirty_part_ids: HashSet<u64> = HashSet::with_capacity(nadded.max(4));
        let mut all_g: Vec<u64> = Vec::with_capacity(nadded);
        for np in sift_pg_base::guard::opt_slice(diff.added, nadded) {
            all_g.push(np.part_gen);
            dirty_part_ids.insert(np.part_id);
        }
        let dirty_g: Vec<u64> = if have_handoff {
            if nextra > 0 && !extra_gens.is_null() {
                let v = core::slice::from_raw_parts(extra_gens, nextra as usize).to_vec();
                sift_host_free(extra_gens);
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
            let has_cd = !plan.tails.is_null() && (*plan.tails.add(i)).has_col_delta;
            any_cd |= has_cd;
            let pe = &*plan.partitions.add(i);
            if pe.total_dead == 0
                && pe.manifest_gen <= meta.hdr.max_part_gen
                && !dirty_part_ids.contains(&pe.part_id)
            {
                continue;
            }
            let pl = &*plan.partlists.add(i);
            for j in 0..(pl.nparts.max(0) as usize) {
                let mut pd = *pl.parts.add(j);
                let ng = pd.ngranules.max(1);
                if !part_at_watermark(&pd, meta.hdr.flags) {
                    continue;
                }
                let mut dg = 0u32;
                let st = sift_pg_dv_refresh_dirty(base, &mut pd, ng, &mut dg, err);
                if st != SiftStatus::Ok {
                    if !diff.retired.is_null() {
                        sift_host_free(diff.retired);
                    }
                    if !diff.added.is_null() {
                        sift_host_free(diff.added);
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
            (*ledger.records).part.nbytes
        } else {
            0
        };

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

        if !diff.retired.is_null() {
            sift_host_free(diff.retired);
        }
        if !diff.added.is_null() {
            sift_host_free(diff.added);
        }
        SiftStatus::Ok
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_impact_plan_run(
    _heap: *mut HostRel,
    base: *mut c_void,
    index: *mut HostRel,
    ledger_ptr: *const c_void,
    plan: *const c_void,
    out: *mut CSiftScopeImpactPlan,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *ok_out = false;
        ptr::write_bytes(out, 0, 1);

        if base.is_null() || ledger_ptr.is_null() {
            return SiftStatus::Ok;
        }
        let ledger = &*ledger_ptr.cast::<SiftDerivedLedger>();
        if ledger.n <= 0
            || ledger.header.derived_state != SIFT_DERIVED_READY
            || ledger.records.is_null()
        {
            return SiftStatus::Ok;
        }
        let first = &*ledger.records;
        let mut meta = match super::dj_rt::open_desc_lazy(
            index,
            first.part.header_blk,
            first.part.part_gen,
            err,
        ) {
            Ok(m) => m,
            Err(st) => return st,
        };
        let mut status = SiftStatus::Ok;
        if sift_pg_col_meta_manifest_version(base.cast())
            > ledger.header.synced_base_manifest_version
        {
            status = plan_base_impact(base, index, ledger, plan, &meta, out, err);
        }
        if status == SiftStatus::Ok {
            let (mut busy, mut have_snap, mut got_edits) = (false, false, false);
            let mut keys_ptr = ptr::null_mut();
            let mut nkeys = 0u32;
            let mut edits = ptr::null_mut();
            status = sift_pg_cur_lock_and_edits(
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
            );
            if status == SiftStatus::Ok {
                if busy {
                    (*out).pairs_lock_busy = true;
                } else if have_snap {
                    let ocr = meta.chunk_reader.cast::<CScopeChunkReader>();
                    let ocr_nchunks = if ocr.is_null() {
                        0u32
                    } else {
                        u32::from((*ocr).hdr.nchunks)
                    };
                    if !got_edits {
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
                    } else if nkeys > 0 {
                        if !edits.is_null() && sift_scope_member_keys_exact(&meta) {
                            let nm = sift_f2s_sorted_members(keys_ptr, nkeys);
                            let mut dirty = ptr::null_mut();
                            let mut nd = 0u32;
                            status = sift_pg_scope_dirty_fast(
                                (&raw const meta).cast(),
                                edits,
                                keys_ptr,
                                nm,
                                &mut dirty,
                                &mut nd,
                                err,
                            );
                            if status == SiftStatus::Ok {
                                let mut est_b = 0u64;
                                let dc = if !ocr.is_null() {
                                    sift_f2s_mark_dirty_chunks(
                                        ocr.cast(),
                                        ptr::null(),
                                        dirty.cast::<CSiftScopeDirty>(),
                                        nd,
                                        ptr::null_mut(),
                                        &mut est_b,
                                    )
                                } else {
                                    0
                                };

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
                            sift_pg_base::guard::free_opt(dirty);
                        } else {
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
                    sift_pg_base::guard::free_opt(keys_ptr);
                    if !edits.is_null() {
                        let _ = sift_rs_f2a_spm_free(edits, err);
                    }
                }
            }
        }
        let st_close = sift_rs_f2a_scope_meta_close(&mut meta, err);
        if status != SiftStatus::Ok {
            return status;
        }
        if st_close != SiftStatus::Ok {
            return st_close;
        }

        (*out).valid = true;
        *ok_out = true;

        SiftStatus::Ok
    }
}
