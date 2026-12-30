use crate::common::{call_eb, host_alloc_in, sift_host_pg_mcxt_reset};
use crate::leaf::pg::{
    CSiftPlanPartList, CSiftTidIndexEntry, SIFT_PAR_PART_L0_SLAB, cd_patch_iter_empty,
    cd_patch_next, key_row_present, pdel_may_hit, sift_f2as_pg_cache_stats_pop,
    sift_f2as_pg_cache_stats_push, sift_f2as_pg_call_gran_sink, sift_f2as_pg_cdi_changes,
    sift_f2as_pg_cdi_snapshot_map, sift_f2as_pg_col_rel, sift_f2as_pg_dv_granule,
    sift_f2as_pg_err_raise, sift_f2as_pg_f2_rel, sift_f2as_pg_gran_read,
    sift_f2as_pg_par_ref_unpack, sift_f2as_pg_pending_head, sift_f2as_pg_pin_aux,
    sift_f2as_pg_pin_open, sift_f2as_pg_pin_unhold, sift_f2as_pg_prefetch_cols,
    sift_f2as_pg_stage_plan_init, sift_f2as_pg_vec_cursor_close,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPartDescHead};
use crate::sink::child::sift_f2_pull_ahead_reset;
use crate::sink::core::pull_unholdable_impl;
use crate::sink::slice::{
    CSiftF2PullHost, OFF_AHEAD, OFF_AHEAD_N, OFF_BOOLS, OFF_CD, OFF_CHILD_CUR, OFF_CUR, OFF_CUR_ON,
    OFF_CX, OFF_DIR, OFF_DV, OFF_E, OFF_ECX, OFF_ENT, OFF_GCX, OFF_GM, OFF_GV, OFF_HOST, OFF_INDEX,
    OFF_KEY_LEAF, OFF_KINDS, OFF_L0_HEAD, OFF_LIST, OFF_MBITS, OFF_MCUR, OFF_MCUR_ON, OFF_N,
    OFF_NAN, OFF_NCHILD_CUR, OFF_PART, OFF_PCX, OFF_PD, OFF_PI, OFF_PIN, OFF_PLAN, OFF_PRUNE,
    OFF_PX, OFF_SLAB_PENDING, OFF_SLICE_OFF, OFF_SNAP, OFF_SPEC, OFF_STAGED_PX, OFF_STATS, OFF_TIX,
    OFF_VALID, OFF_VEC, OFF_XC, OFF_XTAG, SIFT_CDCOL_GROUP_REPLACE, SIFT_CDCOL_HAS_TAG,
    SIFT_CDCOL_IS_NULL, SIFT_GRAN_VEC_CURSOR_SIZE, STAT_CACHE, pf, pf_mut, pspec, pull_field,
    pull_field_mut, pull_put_cell_impl, pull_spec,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT};
use sift_abi::{HostMemCtx, HostPendingIndex, HostRel, HostSnap};
use sift_f2_agg::scan::SIFT_COLTAG_JNULL;
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::f2_bridge_stream::{CSiftF2Pull, sift_f2_pull_put_nan};
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::manifest::col_delta_idx::sift_rs_cdi_walk_group;
use sift_pg_f2_storage::manifest::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, sift_col_delta_patches_all,
    sift_col_delta_patches_of,
};
use sift_pg_f2_storage::manifest::col_delta_types::CSiftCell as CdCell;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::granule::CZone;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::part::pull_prune::{
    sift_f2_pull_prune_range, sift_rs_f2_pull_prune_all, sift_rs_f2_pull_prune_begin,
    sift_rs_f2_pull_prune_open, sift_rs_f2_pull_prune_pred_all,
};
use sift_pg_table::col::api::SiftColSchema;
use sift_pg_table::types::CSiftPlanSnapshot;
use sift_vec::VEC_WORDS;
const OFF_TV: usize = 5032;
const OFF_MANIFEST_VER: usize = 5040;
const OFF_UNIT_E: usize = 4576;
const OFF_UNIT_TV: usize = 4768;
const OFF_UNIT_PD: usize = 5080;
const OFF_UNIT_LIST: usize = 5048;
const OFF_UNIT_PART: usize = 5392;
use crate::consts::SIFT_GVIS_HEAP;
use crate::scan::fill::scan::CSiftParPartRef;
use sift_abi::col::SIFT_COLTAG_UNSURE;
static EMPTY_PLAN_SNAPSHOT: [u8; 608] = [0u8; 608];
#[inline]
pub(crate) unsafe fn pull_col_schema(rel: *mut HostRel) -> Result<*const SiftColSchema, SiftError> {
    unsafe {
        let cr = call_eb(|eb| sift_f2as_pg_col_rel(rel, false, ptr::null_mut(), eb))?;
        if cr.is_null() {
            return Ok(ptr::null());
        }
        let cr_ref = &*cr.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>();
        Ok(cr_ref.schema.cast())
    }
}
pub(crate) unsafe fn pull_index_begin(
    p: *mut c_void,
    host: &CSiftF2PullHost,
    units_only: bool,
    staged_in: *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let (index, snap, cx) = (
            pull_field::<*mut HostRel>(p, OFF_INDEX),
            pull_field::<*mut HostSnap>(p, OFF_SNAP),
            pull_field::<*mut HostMemCtx>(p, OFF_CX),
        );
        let f = call_eb(|eb| sift_f2as_pg_f2_rel(index, eb))?;
        if f.is_null() {
            return Ok(());
        }
        let f_ref = &*f;
        *pull_field_mut::<*const CSiftF2PullHost>(p, OFF_HOST) = host;
        *pull_field_mut::<*const u32>(p, OFF_KINDS) = f_ref.kinds.cast();
        *pull_field_mut::<*const bool>(p, OFF_KEY_LEAF) = f_ref.key_leaf;
        let prune = p.byte_add(OFF_PRUNE);
        let spec = p.byte_add(OFF_SPEC);
        sift_rs_f2_pull_prune_begin(prune.cast(), index.cast(), spec.cast())?;
        if units_only {
            *pull_field_mut::<*const HostPendingIndex>(p, OFF_STAGED_PX) = staged_in.cast();
            *pull_field_mut::<*const CSiftPlanSnapshot>(p, OFF_PLAN) =
                EMPTY_PLAN_SNAPSHOT.as_ptr().cast();
        } else {
            let mut staged_px = ptr::null();
            let mut plan = ptr::null();
            call_eb(|eb| {
                sift_f2as_pg_stage_plan_init(index, snap, cx, &mut staged_px, &mut plan, eb);
            })?;
            *pull_field_mut::<*const HostPendingIndex>(p, OFF_STAGED_PX) = staged_px.cast();
            *pull_field_mut::<*const CSiftPlanSnapshot>(p, OFF_PLAN) = plan.cast();
        }
        Ok(())
    }
}
unsafe fn close_flagged_cursors(
    cur: *mut u8,
    on: *mut bool,
    count: usize,
) -> Result<(), SiftError> {
    unsafe {
        for (i, flag) in opt_slice_mut(on, count).iter_mut().enumerate() {
            if *flag {
                let res = call_eb(|eb| {
                    sift_f2as_pg_vec_cursor_close(
                        cur.add(i * SIFT_GRAN_VEC_CURSOR_SIZE).cast(),
                        eb,
                    );
                });
                *flag = false;
                res?;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn mark_spec_col_mask_leaves(p: *const CSiftF2Pull, want: &mut [bool]) {
    unsafe {
        let spec = pspec(p);
        let ncols = want.len();
        for c in opt_slice(spec.col, spec.ncols.max(0) as usize) {
            if c.leaf >= 0 && (c.leaf as usize) < ncols {
                want[c.leaf as usize] = true;
            }
        }
        for m in opt_slice(spec.mask, spec.nmasks.max(0) as usize) {
            if m.leaf >= 0 && (m.leaf as usize) < ncols {
                want[m.leaf as usize] = true;
            }
        }
    }
}
pub(crate) unsafe fn pull_close_cursors(p: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let spec = pull_spec(p);
        let cur = pull_field::<*mut u8>(p, OFF_CUR);
        let cur_on = pull_field::<*mut bool>(p, OFF_CUR_ON);
        close_flagged_cursors(cur, cur_on, spec.ncols.max(0) as usize)?;
        let ccur = pull_field::<*mut u8>(p, OFF_CHILD_CUR);
        let ncc = pull_field::<c_int>(p, OFF_NCHILD_CUR);
        for c in 0..ncc.max(0) as usize {
            call_eb(|eb| {
                sift_f2as_pg_vec_cursor_close(ccur.add(c * SIFT_GRAN_VEC_CURSOR_SIZE).cast(), eb);
            })?;
        }
        *pull_field_mut::<c_int>(p, OFF_NCHILD_CUR) = 0;
        let mcur = pull_field::<*mut u8>(p, OFF_MCUR);
        let mcur_on = pull_field::<*mut bool>(p, OFF_MCUR_ON);
        close_flagged_cursors(mcur, mcur_on, spec.nmasks.max(0) as usize)
    }
}
pub(crate) unsafe fn pull_release_pin(p: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let pin = pull_field::<*mut CSiftF2PartPin>(p, OFF_PIN);
        if !pin.is_null() {
            let res = call_eb(|eb| sift_f2as_pg_pin_unhold(pin, eb));
            *pull_field_mut::<*mut CSiftF2PartPin>(p, OFF_PIN) = ptr::null_mut();
            res?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn pull_begin_part(p: *mut CSiftF2Pull) -> Result<(), SiftError> {
    unsafe {
        pull_release_pin(p.cast())?;
        let pcx = pf::<*mut HostMemCtx>(p, OFF_PCX);
        sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(pcx, eb))?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pcx);
        let stats_cache = p.byte_add(OFF_STATS + STAT_CACHE).cast();
        let prev_cache = sift_f2as_pg_cache_stats_push(stats_cache);
        let res = (|| -> Result<bool, SiftError> {
            let list = &*pf::<*const CSiftPlanPartList>(p, OFF_LIST);
            let pi_ptr = pf_mut::<c_int>(p, OFF_PI);
            let pi = {
                let v = *pi_ptr;
                *pi_ptr = v + 1;
                v as usize
            };
            let (pd, index, e, tv) = (
                list.parts.add(pi),
                pf::<*mut HostRel>(p, OFF_INDEX),
                pf::<*const CSiftPartitionEntry>(p, OFF_E),
                pf::<*const CSiftPartTailView>(p, OFF_TV),
            );
            let (px, mver) = (
                pf::<*const HostPendingIndex>(p, OFF_PX),
                pf::<u64>(p, OFF_MANIFEST_VER),
            );
            let (e_ref, pd_ref) = (&*e, &*pd);
            *pf_mut::<*const CSiftPartDesc>(p, OFF_PD) = pd;
            let pin = call_eb(|eb| {
                sift_f2as_pg_pin_open(index, pd, e_ref.part_id as u32, true, true, eb)
            })?;
            if pin.is_null() {
                return Ok(false);
            }
            let pin_ref = &*pin;
            let (part, dir) = (pin_ref.part, pin_ref.gdir);
            *pf_mut::<*mut CSiftF2PartPin>(p, OFF_PIN) = pin;
            *pf_mut::<*mut CSiftPart>(p, OFF_PART) = part;
            *pf_mut::<*const CGranuleDesc>(p, OFF_DIR) = dir;
            let dv = if pd_ref.dv_blk != u32::MAX {
                call_eb(|eb| sift_f2as_pg_pin_aux(index, pin, 0, 0, eb))?
            } else {
                ptr::null()
            };
            let tix = if !px.is_null() {
                let t = call_eb(|eb| sift_f2as_pg_pin_aux(index, pin, 2, 0, eb))?;
                if t.is_null() {
                    let part_ref = &*part;
                    let pgen = part_ref.hdr.part_gen;
                    call_eb(|eb| {
                        sift_f2as_pg_err_raise(
                            1,
                            index,
                            pgen,
                            c"The part has no usable TID index.".as_ptr(),
                            c"".as_ptr(),
                            eb,
                        );
                    })?;
                    return Ok(false);
                }
                t
            } else {
                ptr::null()
            };
            let xc = p.byte_add(OFF_XC).cast();
            let cd =
                call_eb(|eb| sift_f2as_pg_cdi_snapshot_map(index, e, tv, mver, part, xc, eb))?;
            *pf_mut::<*const u8>(p, OFF_DV) = dv.cast();
            *pf_mut::<*const CSiftTidIndexEntry>(p, OFF_TIX) = tix.cast();
            *pf_mut::<*mut CSiftColDeltaPartMap>(p, OFF_CD) = cd;
            let prune = p.byte_add(OFF_PRUNE);
            let stats = p.byte_add(OFF_STATS);
            sift_rs_f2_pull_prune_open(
                prune.cast(),
                index.cast(),
                pin.cast(),
                cd.cast(),
                stats.cast(),
            )?;
            Ok(true)
        })();
        sift_f2as_pg_cache_stats_pop(prev_cache);
        drop(_old_mcxt);
        if res? {
            sift_f2_pull_ahead_reset(p);
        }
        Ok(())
    }
}
unsafe fn pending_head(
    p: *mut CSiftF2Pull,
    ecx: *mut HostMemCtx,
    part_id: u64,
    pd_head: u32,
) -> Result<*mut HostPendingIndex, SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ecx);
        let index = pf::<*mut HostRel>(p, OFF_INDEX);
        let snap = pf(p, OFF_SNAP);
        let staged = pf(p, OFF_STAGED_PX);
        let res =
            call_eb(|eb| sift_f2as_pg_pending_head(index, part_id, pd_head, snap, staged, eb));
        drop(_old_mcxt);
        res
    }
}
pub(crate) unsafe fn pull_begin_entry(p: *mut CSiftF2Pull) -> Result<(), SiftError> {
    unsafe {
        let ecx = pf::<*mut HostMemCtx>(p, OFF_ECX);
        sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(ecx, eb))?;
        let plan = &*pf::<*const CSiftPlanSnapshot>(p, OFF_PLAN);
        let ent = pf::<c_int>(p, OFF_ENT) as usize;
        let (parts_arr, tails_arr, lists_arr) = (
            plan.partitions.cast::<CSiftPartitionEntry>(),
            plan.tails.cast::<CSiftPartTailView>(),
            plan.partlists.cast::<CSiftPlanPartList>(),
        );
        let (mver, e, tv, list) = (
            plan.manifest_version,
            parts_arr.add(ent),
            tails_arr.add(ent),
            lists_arr.add(ent),
        );
        let (e_ref, tv_ref) = (&*e, &*tv);
        let l0_head = tv_ref.l0_head;
        let spec = pspec(p);
        let slab_pending = !spec.skip_slabs && l0_head != u32::MAX;
        *pf_mut::<*const CSiftPartitionEntry>(p, OFF_E) = e;
        *pf_mut::<*const CSiftPartTailView>(p, OFF_TV) = tv;
        *pf_mut::<u64>(p, OFF_MANIFEST_VER) = mver;
        *pf_mut::<*const CSiftPlanPartList>(p, OFF_LIST) = list;
        *pf_mut::<c_int>(p, OFF_PI) = 0;
        *pf_mut::<u32>(p, OFF_L0_HEAD) = l0_head;
        *pf_mut::<bool>(p, OFF_SLAB_PENDING) = slab_pending;
        let px = pending_head(p, ecx, e_ref.part_id, tv_ref.pd_head)?;
        *pf_mut::<*const HostPendingIndex>(p, OFF_PX) = px;
        *pf_mut::<c_int>(p, OFF_ENT) = (ent + 1) as c_int;
        Ok(())
    }
}
pub(crate) unsafe fn pull_unit_impl(
    p: *mut c_void,
    part_ref: &CSiftParPartRef,
    first: u32,
    n: u32,
) -> Result<(), SiftError> {
    unsafe {
        let pull: *mut CSiftF2Pull = p.cast();
        let (cur_e, unit_e_ptr, unit_tv_ptr) = (
            pf::<*const CSiftPartitionEntry>(pull, OFF_E),
            pull.byte_add(OFF_UNIT_E).cast::<CSiftPartitionEntry>(),
            pull.byte_add(OFF_UNIT_TV).cast::<CSiftPartTailView>(),
        );
        let same_entry = !cur_e.is_null() && {
            let ue = &*unit_e_ptr;
            ue.part_id == part_ref.part_id
        };
        (*unit_e_ptr, *unit_tv_ptr) = sift_f2as_pg_par_ref_unpack(part_ref);
        *pf_mut::<*const CSiftPartitionEntry>(pull, OFF_E) = unit_e_ptr;
        *pf_mut::<*const CSiftPartTailView>(pull, OFF_TV) = unit_tv_ptr;
        *pf_mut::<u64>(pull, OFF_MANIFEST_VER) = part_ref.manifest_ver;
        *pf_mut::<u32>(pull, OFF_L0_HEAD) = part_ref.l0_head;
        if !same_entry {
            let ecx = pf::<*mut HostMemCtx>(pull, OFF_ECX);
            sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(ecx, eb))?;
            let (ue, utv) = (&*unit_e_ptr, &*unit_tv_ptr);
            let px = pending_head(pull, ecx, ue.part_id, utv.pd_head)?;
            *pf_mut::<*const HostPendingIndex>(pull, OFF_PX) = px;
            *pf_mut::<*mut CSiftPart>(pull, OFF_UNIT_PART) = ptr::null_mut();
        }
        let slab_pending = (part_ref.hdr.flags & SIFT_PAR_PART_L0_SLAB) != 0;
        let unit_pd_ptr = pull.byte_add(OFF_UNIT_PD).cast::<CSiftPartDesc>();
        let unit_list_ptr = pull.byte_add(OFF_UNIT_LIST).cast::<CSiftPlanPartList>();
        *pf_mut::<*mut CSiftPart>(pull, OFF_PART) = ptr::null_mut();
        *pf_mut::<bool>(pull, OFF_SLAB_PENDING) = slab_pending;
        *unit_list_ptr = CSiftPlanPartList {
            part_id: part_ref.part_id,
            manifest_gen: part_ref.manifest_gen,
            nparts: 1,
            parts: unit_pd_ptr,
        };
        *pf_mut::<*const CSiftPlanPartList>(pull, OFF_LIST) = unit_list_ptr;
        *pf_mut::<c_int>(pull, OFF_PI) = 1;
        if !slab_pending {
            let ref_desc = &part_ref.desc;
            let unit_part = pf::<*mut CSiftPart>(pull, OFF_UNIT_PART);
            let cur_gen = (&*unit_pd_ptr).part_gen;
            if unit_part.is_null() || cur_gen != ref_desc.part_gen {
                *unit_pd_ptr = *ptr::from_ref(ref_desc).cast::<CSiftPartDesc>();
                *pf_mut::<c_int>(pull, OFF_PI) = 0;
                pull_begin_part(pull)?;
                let part = pf::<*mut CSiftPart>(pull, OFF_PART);
                *pf_mut::<*mut CSiftPart>(pull, OFF_UNIT_PART) = part;
            }
            let up = pf::<*mut CSiftPart>(pull, OFF_UNIT_PART);
            *pf_mut::<*mut CSiftPart>(pull, OFF_PART) = up;
            let prune = pull.byte_add(OFF_PRUNE);
            sift_f2_pull_prune_range(
                prune.cast(),
                part_ref.g_base + first,
                part_ref.g_base + first + n,
            );
            sift_f2_pull_ahead_reset(pull);
        }
        Ok(())
    }
}
pub(crate) unsafe fn pull_granule_answered(
    p: *const CSiftF2Pull,
    g: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let spec = pspec(p);
        let Some(gran_sink) = spec.gran_sink else {
            return Ok(false);
        };
        let dv = pf::<*const u8>(p, OFF_DV);
        let dg = if !dv.is_null() {
            sift_f2as_pg_dv_granule(dv.cast(), g)
        } else {
            ptr::null()
        };
        let prune_ptr = p.byte_add(OFF_PRUNE);
        let prune = &*prune_ptr
            .cast::<sift_pg_f2_storage::storage::part::pull_prune::abi::CSiftF2PullPrune>();
        let (npred, pred_ptr, zones_ptr, exc_ptr) = (
            prune.npred,
            prune.pred,
            prune.zones.cast::<*const CZone>(),
            prune.exc,
        );
        let (nexc, patch_ptr, npatch) = (prune.nexc, prune.patch, prune.npatch);
        let np = npred.max(0) as usize;
        let mut zones_vec: Vec<*const SiftZone> = Vec::new();
        let mut excs_vec: Vec<bool> = Vec::new();
        if np > 0 && !zones_ptr.is_null() {
            zones_vec.resize(np, ptr::null());
            excs_vec.resize(np, false);
            let preds_sl = opt_slice(pred_ptr, np);
            let zones_sl = opt_slice(zones_ptr, np);
            for k in 0..np {
                let (col, zk) = (preds_sl[k].col, zones_sl[k]);
                zones_vec[k] = if !zk.is_null() {
                    zk.add(g as usize).cast()
                } else {
                    ptr::null()
                };
                let has_exc = nexc > 0 && sift_f2_exc_has(exc_ptr, nexc, g, col);
                let has_pat = npatch > 0 && sift_f2_exc_has(patch_ptr, npatch, g, col);
                excs_vec[k] = has_exc || has_pat;
            }
        }
        let index = pf::<*mut HostRel>(p, OFF_INDEX);
        let schema = pull_col_schema(index)?;
        let (dir, cd, px) = (
            pf::<*const CGranuleDesc>(p, OFF_DIR),
            pf::<*mut CSiftColDeltaPartMap>(p, OFF_CD),
            pf::<*const HostPendingIndex>(p, OFF_PX),
        );
        let tix = pf::<*const CSiftTidIndexEntry>(p, OFF_TIX);
        let pend_hit = !px.is_null() && !tix.is_null() && pdel_may_hit(px, tix.add(g as usize));
        let mut rows_pass = false;
        sift_rs_f2_pull_prune_all(prune_ptr.cast(), g, &mut rows_pass)?;
        let offer = CSiftF2GranOffer {
            rel: index,
            part: pf::<*const CSiftPart>(p, OFF_PART).cast(),
            desc: pf::<*const CSiftPartDescHead>(p, OFF_PD),
            schema,
            g,
            gd: dir.add(g as usize),
            dead: dg,
            snap: pf::<*mut HostSnap>(p, OFF_SNAP).cast(),
            preds: pred_ptr.cast::<SiftColPred>(),
            psets: ptr::null_mut(),
            npreds: npred,
            decided: ptr::null(),
            zones: if zones_vec.is_empty() {
                ptr::null()
            } else {
                zones_vec.as_ptr()
            },
            exceptions: if excs_vec.is_empty() {
                ptr::null()
            } else {
                excs_vec.as_ptr()
            },
            pend_hit,
            patch: sift_f2as_pg_cdi_changes(cd, g).cast(),
            patch_attno: ptr::null(),
            px,
            vis: SIFT_GVIS_HEAP as u32,
            phys: ptr::null(),
            rows_pass,
        };
        call_eb(|eb| {
            sift_f2as_pg_call_gran_sink((gran_sink as *const u8).cast(), spec.gran_arg, &offer, eb)
        })
    }
}
pub(crate) unsafe fn pull_read_ahead_prefetch(
    p: *mut CSiftF2Pull,
    spans: *const [u32; 2],
    ns: c_int,
) -> Result<u64, SiftError> {
    unsafe {
        let part = pf::<*const CSiftPart>(p, OFF_PART);
        let part_ref = &*part;
        let ncols = part_ref.hdr.ncols.max(1) as usize;
        let mut want = vec![false; ncols];
        let prune_ptr = p.byte_add(OFF_PRUNE);
        let prune = &*prune_ptr
            .cast::<sift_pg_f2_storage::storage::part::pull_prune::abi::CSiftF2PullPrune>();
        let (npred, pred_ptr, index) = (prune.npred, prune.pred, pf::<*mut HostRel>(p, OFF_INDEX));
        if npred > 0 {
            let schema = pull_col_schema(index)?;
            if schema.is_null() {
                return Ok(0);
            }
            let schema_ref = &*schema;
            let cols = schema_ref.cols;
            let ahead_n = pf::<c_int>(p, OFF_AHEAD_N).max(0) as usize;
            let ahead = p.byte_add(OFF_AHEAD).cast::<u32>();
            let ahead_sl = opt_slice(ahead, ahead_n);
            let mut have_narrow = false;
            let np = npred as usize;
            let preds_sl = opt_slice(pred_ptr, np);
            let mut all_pred = vec![true; np];
            for k in 0..np {
                let col = preds_sl[k].col;
                let st = opt_slice(cols, (col as usize) + 1)[col as usize].store;
                let mut all = true;
                for &g in ahead_sl {
                    let mut ok = false;
                    sift_pg_base::pg::error::pg_try(|eb| {
                        sift_rs_f2_pull_prune_pred_all(prune_ptr.cast(), g, k as c_int, &mut ok, eb)
                    })?;
                    if !ok {
                        all = false;
                        break;
                    }
                }
                all_pred[k] = all;
                if (st == SIFT_COLS_INT || st == SIFT_COLS_F4 || st == SIFT_COLS_F8) && !all {
                    have_narrow = true;
                }
            }
            for k in 0..np {
                let col = preds_sl[k].col;
                let st = opt_slice(cols, (col as usize) + 1)[col as usize].store;
                let is_narrow = st == SIFT_COLS_INT || st == SIFT_COLS_F4 || st == SIFT_COLS_F8;
                if (have_narrow && !is_narrow) || all_pred[k] {
                    continue;
                }
                if col >= 0 && (col as usize) < ncols {
                    want[col as usize] = true;
                }
            }
        } else {
            let spec = pspec(p);
            mark_spec_col_mask_leaves(p, &mut want);
            for sg in opt_slice(spec.group, spec.ngroups.max(0) as usize) {
                if sg.leaf >= 0 && (sg.leaf as usize) < ncols {
                    want[sg.leaf as usize] = true;
                }
                if sg.image == 0 {
                    for c in 0..sg.nchild.max(0) as usize {
                        let lf = sg.child[c].leaf;
                        if lf >= 0 && (lf as usize) < ncols {
                            want[lf as usize] = true;
                        }
                    }
                }
            }
        }
        let dir = pf::<*const CGranuleDesc>(p, OFF_DIR);
        call_eb(|eb| {
            sift_f2as_pg_prefetch_cols(index, part, dir, spans, ns, want.as_ptr(), true, eb)
        })
    }
}
/* ---- Pure-Rust col-delta patch application for sink_ext_slice & sink_ext_granule ---- */
unsafe fn own_valid(p: *mut CSiftF2Pull, i: usize, cnt: u16) {
    unsafe {
        let v = &mut opt_slice_mut(pf::<*mut CSiftVec>(p, OFF_VEC), i + 1)[i];
        let pv = opt_slice(pf::<*const *mut u64>(p, OFF_VALID), i + 1)[i];
        if v.all_valid {
            opt_slice_mut(pv.cast::<u8>(), VEC_WORDS * size_of::<u64>()).fill(0xff);
        } else {
            let words = usize::from(cnt).div_ceil(64);
            sift_pg_base::guard::copy_opt(v.valid, pv, words);
        }
        v.valid = pv;
        v.all_valid = false;
    }
}
#[inline]
unsafe fn set_valid_bit(bits: *mut u64, ju: usize, set: bool) {
    let sl = unsafe { opt_slice_mut(bits, VEC_WORDS) };
    if set {
        sl[ju >> 6] |= 1u64 << (ju & 63);
    } else {
        sl[ju >> 6] &= !(1u64 << (ju & 63));
    }
}
unsafe fn put_patch(
    p: *mut CSiftF2Pull,
    col: c_int,
    j: u16,
    isnull: bool,
    tag: u8,
    cell: &CSiftCell,
) -> Result<(), SiftError> {
    let idx = col as usize;
    let cs = unsafe { opt_slice(pspec(p).col, idx + 1)[idx] };
    let (v_type, v_data, v_valid) = unsafe {
        let v = &opt_slice(pf::<*const CSiftVec>(p, OFF_VEC), idx + 1)[idx];
        (v.r#type, v.data, v.valid)
    };
    let ju = usize::from(j);
    if cs.jtype {
        let xtag_slot =
            unsafe { &mut opt_slice_mut(pf::<*mut *mut u8>(p, OFF_XTAG), idx + 1)[idx] };
        if xtag_slot.is_null() {
            let gcx = unsafe { pf::<*mut HostMemCtx>(p, OFF_GCX) };
            let n = unsafe { pf::<u32>(p, OFF_N) }.max(1) as usize;
            let buf = unsafe { host_alloc_in(gcx, n, 1, false) };
            *xtag_slot = buf;
            let gv = unsafe { p.byte_add(OFF_GV).cast() };
            call_eb(|eb| unsafe {
                sift_f2as_pg_gran_read(gv, cs.leaf, 2, buf.cast(), ptr::null_mut(), 0, eb);
            })?;
        }
        let tag_idx = usize::from(unsafe { pf::<u16>(p, OFF_SLICE_OFF) }) + ju;
        unsafe {
            opt_slice_mut(*xtag_slot, tag_idx + 1)[tag_idx] = tag;
            set_valid_bit(v_valid, ju, !isnull);
        }
        return Ok(());
    }
    unsafe { sift_f2_pull_put_nan(p, col, u32::from(j), isnull, tag) };
    let nan_ptr = unsafe { opt_slice(pf::<*const *mut u64>(p, OFF_NAN), idx + 1)[idx] };
    if tag != 0 && tag != SIFT_COLTAG_JNULL && !(!nan_ptr.is_null() && tag == SIFT_COLTAG_UNSURE) {
        unsafe { pull_unholdable_impl(p.cast()) }?;
    }
    let is_bools = unsafe { !opt_slice(pf::<*const *mut i64>(p, OFF_BOOLS), idx + 1)[idx].is_null() };
    unsafe {
        pull_put_cell_impl(p, v_type, v_data, u32::from(j), cell, is_bools)?;
        set_valid_bit(v_valid, ju, !isnull);
    }
    Ok(())
}
struct PatchColGrpCtx {
    p: *mut CSiftF2Pull,
    col: c_int,
    leaf: u16,
    j: u16,
    cnt: u16,
    err: Option<SiftError>,
}
unsafe extern "C" fn patch_col_grp_cb(
    leaf_idx: u16,
    _kind: u32,
    is_elem: bool,
    elem_idx: u32,
    _elem_count: u32,
    cell: *const CdCell,
    arg: *mut c_void,
) {
    unsafe {
        let c = &mut *(arg.cast::<PatchColGrpCtx>());
        if is_elem || elem_idx != 0 || leaf_idx != c.leaf || c.err.is_some() {
            return;
        }
        let idx = c.col as usize;
        let needs_own = {
            let v = &opt_slice(pf::<*const CSiftVec>(c.p, OFF_VEC), idx + 1)[idx];
            v.all_valid || v.valid != opt_slice(pf::<*const *mut u64>(c.p, OFF_VALID), idx + 1)[idx]
        };
        if needs_own {
            own_valid(c.p, idx, c.cnt);
        }
        let cl = &*cell;
        if let Err(e) = put_patch(c.p, c.col, c.j, cl.isnull, cl.tag, cl) {
            c.err = Some(e);
        }
    }
}
unsafe fn for_each_cd_patch(
    gm: *const CSiftColDeltaGranMap,
    attno: Option<i16>,
    want_grp: bool,
    off: u16,
    end: u16,
    mut body: impl FnMut(
        *const sift_pg_f2_storage::manifest::col_delta_types::CSiftColDeltaPatch,
    ) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let mut it = cd_patch_iter_empty();
        if let Some(a) = attno {
            sift_col_delta_patches_of(&mut it, gm, a);
        } else {
            sift_col_delta_patches_all(&mut it, gm);
        }
        loop {
            let pt = cd_patch_next(&mut it);
            if pt.is_null() {
                break;
            }
            let pd = &*pt;
            let is_grp = (pd.flags & SIFT_CDCOL_GROUP_REPLACE) != 0;
            if is_grp != want_grp || pd.row_ordinal < off || pd.row_ordinal >= end {
                continue;
            }
            body(pt)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn pull_patch_col(
    p: *mut CSiftF2Pull,
    i: c_int,
    off: u16,
    cnt: u16,
) -> Result<(), SiftError> {
    unsafe {
        let gm = pf::<*const CSiftColDeltaGranMap>(p, OFF_GM);
        if gm.is_null() {
            return Ok(());
        }
        let idx = i as usize;
        let leaf = opt_slice(pspec(p).col, idx + 1)[idx].leaf;
        let end = off.saturating_add(cnt);
        for_each_cd_patch(gm, None, true, off, end, |pt| {
            let pd = &*pt;
            let mut ctx = PatchColGrpCtx {
                p,
                col: i,
                leaf: leaf as u16,
                j: pd.row_ordinal - off,
                cnt,
                err: None,
            };
            sift_rs_cdi_walk_group(&*pt, patch_col_grp_cb, ptr::from_mut(&mut ctx).cast())?;
            if let Some(e) = ctx.err {
                return Err(e);
            }
            Ok(())
        })?;
        let vec_arr = pf::<*const CSiftVec>(p, OFF_VEC);
        let valid_arr = pf::<*const *mut u64>(p, OFF_VALID);
        for_each_cd_patch(gm, Some((leaf + 1) as i16), false, off, end, |pt| {
            let pd = &*pt;
            let needs_own = {
                let v = &opt_slice(vec_arr, idx + 1)[idx];
                v.all_valid || v.valid != opt_slice(valid_arr, idx + 1)[idx]
            };
            if needs_own {
                own_valid(p, idx, cnt);
            }
            let isnull = (pd.flags & SIFT_CDCOL_IS_NULL) != 0;
            let tag = if (pd.flags & SIFT_CDCOL_HAS_TAG) != 0 {
                pd.tag
            } else {
                0
            };
            let cell = CSiftCell {
                isnull,
                tag,
                i: pd.val_bits as i64,
                f: f64::from_bits(pd.val_bits),
                s: core::ptr::with_exposed_provenance::<c_char>(pd.val_bits as usize),
                slen: u32::from(pd.vlen),
                xp: ptr::null(),
                xplen: 0,
            };
            put_patch(p, i, pd.row_ordinal - off, isnull, tag, &cell)
        })
    }
}
struct PatchMaskGrpCtx {
    leaf: c_int,
    bits: *mut u64,
    bit: u64,
}
unsafe extern "C" fn patch_mask_grp_cb(
    leaf_idx: u16,
    _kind: u32,
    is_elem: bool,
    elem_idx: u32,
    _elem_count: u32,
    cell: *const CdCell,
    arg: *mut c_void,
) {
    unsafe {
        let c = &*(arg.cast::<PatchMaskGrpCtx>());
        if is_elem || elem_idx != 0 || c_int::from(leaf_idx) != c.leaf {
            return;
        }
        let cl = &*cell;
        if key_row_present(cl.isnull, cl.tag) {
            *c.bits |= c.bit;
        } else {
            *c.bits &= !c.bit;
        }
    }
}
pub(crate) unsafe fn pull_patch_mask(
    p: *mut CSiftF2Pull,
    m: c_int,
    off: u16,
    cnt: u16,
) -> Result<(), SiftError> {
    unsafe {
        let gm = pf::<*const CSiftColDeltaGranMap>(p, OFF_GM);
        if gm.is_null() {
            return Ok(());
        }
        let midx = m as usize;
        let leaf = opt_slice(pspec(p).mask, midx + 1)[midx].leaf;
        let mb = opt_slice(pf::<*const *mut u64>(p, OFF_MBITS), midx + 1)[midx];
        let end = off.saturating_add(cnt);
        for_each_cd_patch(gm, Some((leaf + 1) as i16), false, off, end, |pt| {
            let pd = &*pt;
            let j = usize::from(pd.row_ordinal - off);
            let isnull = (pd.flags & SIFT_CDCOL_IS_NULL) != 0;
            let tag = if (pd.flags & SIFT_CDCOL_HAS_TAG) != 0 { pd.tag } else { 0 };
            set_valid_bit(mb, j, key_row_present(isnull, tag));
            Ok(())
        })?;
        for_each_cd_patch(gm, None, true, off, end, |pt| {
            let pd = &*pt;
            let j = usize::from(pd.row_ordinal - off);
            let mut ctx = PatchMaskGrpCtx {
                leaf,
                bits: mb.add(j >> 6),
                bit: 1u64 << (j & 63),
            };
            sift_rs_cdi_walk_group(&*pt, patch_mask_grp_cb, ptr::from_mut(&mut ctx).cast())
        })
    }
}
pub(crate) use crate::sink::helpers::{
    advance_entry_check, advance_part_check, child_can_dict, pull_poison_group_patches,
    rowbuf_key_present, rowbuf_payload,
};
