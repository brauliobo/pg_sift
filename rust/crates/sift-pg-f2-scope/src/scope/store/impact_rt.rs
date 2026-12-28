use super::impact_members::{
    CSiftScopeDirty, CSiftScopeImpactPlan, sift_f2s_mark_dirty_chunks, sift_f2s_sorted_members,
};
use super::impact_slice::{
    ImpactPartInfoC, SiftRsF2bImpactBaseArgs, SiftRsF2bImpactPairArgs, sift_rs_f2b_impact_base,
    sift_rs_f2b_impact_pair,
};
use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeMetaHeaderC};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::f2::cube::route_api::sift_scope_member_keys_exact;
use crate::f2::preagg::derived::abi::SiftDerivedLedger;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
pub(crate) use crate::scope::store::pg::{
    SiftPgCurLineageHandoffExtraArgs, SiftPgCurLockAndEditsArgs, sift_pg_col_meta_manifest_version,
    sift_pg_cur_delta_and_bloom, sift_pg_cur_lineage_handoff_extra, sift_pg_cur_lock_and_edits,
    sift_pg_dv_refresh_dirty, sift_pg_plan_ensure_inputs, sift_pg_scope_dirty_fast,
};
use crate::scope::store::refresh::budget::{CSiftF2PartDiff, sift_rs_f2b_diff_parts_with_mode};
use crate::shared::{CSiftPartTailView, CSiftPartitionEntry};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::{CSiftPartDesc, SiftPlanPartList as CPlanPartList};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use std::collections::HashSet;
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut delta_only, mut bloom) = (false, 0u64);
        crate::try_status!(sift_pg_cur_delta_and_bloom(
            base.cast(),
            index,
            core::ptr::from_ref(meta).cast(),
            plan_ptr.cast(),
            &mut delta_only,
            &mut bloom,
            err,
        ));
        if delta_only {
            (*out).delta_only_exempt = true;
            return SiftStatus::Ok;
        }
        crate::try_status!(sift_pg_plan_ensure_inputs(base.cast(), &mut plan_ptr, err));
        let plan = &*plan_ptr.cast::<PlanSnapshotPrefixC>();
        let mr = ManifestReadC {
            entries: plan.partitions,
            n: plan.npartitions,
            pad: 0,
            version: plan.manifest_version,
        };
        let mut diff = CSiftF2PartDiff::default();
        crate::try_status!(sift_rs_f2b_diff_parts_with_mode(
            base.cast(),
            core::ptr::from_ref(meta),
            (&raw const mr).cast(),
            true,
            &mut diff,
            err,
        ));
        let (mut have_handoff, mut extra_gens, mut nextra) = (false, ptr::null_mut(), 0u32);
        if diff.nretired > 0 {
            let st = sift_pg_cur_lineage_handoff_extra(SiftPgCurLineageHandoffExtraArgs {
                base: base.cast(),
                meta: core::ptr::from_ref(meta).cast(),
                diff: &diff,
                bloom,
                ok_out: &mut have_handoff,
                extra_gens_out: &mut extra_gens,
                nextra_out: &mut nextra,
                err,
            });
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
        for np in opt_slice(diff.added, nadded) {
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
                let st = sift_pg_dv_refresh_dirty(base.cast(), &mut pd, ng, &mut dg, err);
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
        sift_rs_f2b_impact_base(SiftRsF2bImpactBaseArgs {
            all_added: &all_g,
            dirty_added: &dirty_g,
            parts: &pinfos,
            have_handoff,
            nretired: diff.nretired,
            any_col_delta: any_cd,
            meta_part_dir_len: meta.part_dir.len,
            meta_hdr_bytes: size_of::<SiftScopeMetaHeaderC>() as u64,
            ledger_first_nbytes,
            out,
        });
        if !diff.retired.is_null() {
            sift_host_free(diff.retired);
        }
        if !diff.added.is_null() {
            sift_host_free(diff.added);
        }
        SiftStatus::Ok
    }
}
pub(crate) struct SiftF2bHookImpactPlanRunArgs<'a0, 'a1> {
    pub(crate) _heap: *mut HostRel,
    pub(crate) base: *mut c_void,
    pub(crate) index: *mut HostRel,
    pub(crate) ledger_ptr: *const c_void,
    pub(crate) plan: *const c_void,
    pub(crate) out: *mut CSiftScopeImpactPlan,
    pub(crate) ok_out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_impact_plan_run(
    SiftF2bHookImpactPlanRunArgs {
        _heap,
        base,
        index,
        ledger_ptr,
        plan,
        out,
        ok_out,
        err,
    }: SiftF2bHookImpactPlanRunArgs<'_, '_>,
) -> SiftStatus {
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
            let (mut keys_ptr, mut nkeys, mut edits) = (ptr::null_mut(), 0u32, ptr::null_mut());
            status = sift_pg_cur_lock_and_edits(SiftPgCurLockAndEditsArgs {
                index,
                meta: (&raw const meta).cast(),
                max_edits: SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
                busy_out: &mut busy,
                have_snap_out: &mut have_snap,
                ok_out: &mut got_edits,
                keys_out: &mut keys_ptr,
                nkeys_out: &mut nkeys,
                edits_out: &mut edits,
                err,
            });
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
                        sift_rs_f2b_impact_pair(SiftRsF2bImpactPairArgs {
                            out: &mut *out,
                            kind: 0,
                            changed_n: 0,
                            ocr_nchunks,
                            marked_dirty_chunks: 0,
                            marked_est_bytes: 0,
                            ndirty_keys: 0,
                            meta_nkeys: meta.hdr.nkeys,
                            total_linked_rows: ledger.header.total_linked_rows,
                            total_derived_bytes: ledger.header.total_derived_bytes,
                        });
                    } else if nkeys > 0 {
                        if !edits.is_null() && sift_scope_member_keys_exact(&meta) {
                            let nm = sift_f2s_sorted_members(
                                opt_slice_mut(keys_ptr, nkeys as usize),
                                nkeys,
                            );
                            let (mut dirty, mut nd) = (ptr::null_mut(), 0u32);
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
                                sift_rs_f2b_impact_pair(SiftRsF2bImpactPairArgs {
                                    out: &mut *out,
                                    kind: if !ocr.is_null() { 1 } else { 2 },
                                    changed_n: nkeys,
                                    ocr_nchunks,
                                    marked_dirty_chunks: dc,
                                    marked_est_bytes: est_b,
                                    ndirty_keys: nd,
                                    meta_nkeys: meta.hdr.nkeys,
                                    total_linked_rows: ledger.header.total_linked_rows,
                                    total_derived_bytes: ledger.header.total_derived_bytes,
                                });
                            }
                            sift_pg_base::guard::free_opt(dirty);
                        } else {
                            sift_rs_f2b_impact_pair(SiftRsF2bImpactPairArgs {
                                out: &mut *out,
                                kind: 3,
                                changed_n: nkeys,
                                ocr_nchunks: 0,
                                marked_dirty_chunks: 0,
                                marked_est_bytes: 0,
                                ndirty_keys: 0,
                                meta_nkeys: meta.hdr.nkeys,
                                total_linked_rows: ledger.header.total_linked_rows,
                                total_derived_bytes: ledger.header.total_derived_bytes,
                            });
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
        sift_pg_base::try_status!(status);
        sift_pg_base::try_status!(st_close);
        (*out).valid = true;
        *ok_out = true;
        SiftStatus::Ok
    }
}
