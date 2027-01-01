use crate::f2::consts::{SEC_VARIANT_EXC, SIFT_TTL_EXPIRED};
use crate::f2::storage::abi::base::{
    CExtent, CVariantExcSummary, pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset,
};
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftManifestRead, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::compact::core::{
    SiftDropResult, sift_drop_partition_skippable, sift_drop_plan, sift_drop_time_dirty,
};
use crate::f2::storage::l0::delvec::api::sift_dv_refresh_desc;
use crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref;
use crate::f2::storage::l0::ops::stage::api::sift_stage_flush;
use crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending;
use crate::f2::storage::meta::ttl::{sift_ttl_classify, sift_ttl_plan_free};
use crate::f2::storage::part::base::api::sift_part_read_section;
use crate::f2::storage::root::pg_prims::vac_delay_point;
use crate::f2::storage::root::stor::{sift_f2_gbuf_load, sift_f2_pin_hold, sift_f2_pin_unhold};
use crate::f2::storage::tier::build_anchor::sift_tier_release_extents;
use crate::storage::compact::runner::pg_try::{part_has_col_delta, run_pg_call};
use crate::storage::compact::runner::rust_deps::{sift_f2_pin_open, sift_fsm_reclaim, sift_manifest_find_entry};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::extent::SiftExtVec;
unsafe extern "C" {
    #[link_name = "sift_manifest_read_range"]
    fn sift_manifest_read_range_raw(
        rel: *mut sift_abi::HostRel,
        lo: *const c_void,
        hi: *const c_void,
    ) -> CSiftManifestRead;
}
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2v_drop_dsm_wide_fail, sift_f2v_drop_finish_stats, sift_f2v_drop_vm_note_eligible,
};
use crate::pg::externs::sift_tbl_is_table;
use crate::storage::compact::runner::vac::pg_leaves::{
    sift_f2v_drop_commit_manifest, sift_f2v_drop_reclaim_granule, sift_f2v_drop_store_has_reclaim,
};
unsafe fn exception_granules(rel: &sift_abi::HostRel, part: *const CSiftPart, n: &mut c_int) -> *mut u32 {
    unsafe {
        let mut len = 0u64;
        let ex = sift_part_read_section(rel.as_ptr(), part, SEC_VARIANT_EXC, &mut len).cast::<CVariantExcSummary>();
        let ne = if ex.is_null() { 0 } else { (len as usize / size_of::<CVariantExcSummary>()) as i32 };
        let g = pg_alloc(None, (ne.max(1) as usize) * size_of::<u32>(), false).cast::<u32>();
        for i in 0..ne.max(0) as usize {
            *g.add(i) = (*ex.add(i)).granule;
        }
        if !ex.is_null() {
            pg_free(ex);
        }
        *n = (crate::host::bindings().preagg.sift_drop_unique_granules)(g, ne);
        g
    }
}
pub unsafe extern "C" fn sift_part_wide_extents(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    pin: *mut CSiftF2PartPin,
    v: *mut SiftExtVec,
) {
    unsafe {
        let mut ng: c_int = 0;
        let g = exception_granules(&*rel, (*pin).part_ptr(), &mut ng);
        sift_f2v_drop_dsm_wide_fail();
        for k in 0..ng.max(0) as usize {
            let gb = sift_f2_gbuf_load(rel, store, pin.cast(), *g.add(k));
            sift_f2v_drop_reclaim_granule(&*rel, store, gb.cast(), v);
            sift_f2_gbuf_unref(gb.cast());
        }
        pg_free(g);
    }
}

pub unsafe fn sift_drop_wide_extents(
    rel: &sift_abi::HostRel,
    store: *mut CSiftF2Store,
    part_id: u32,
    parts: *const CSiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
    release: &mut *mut CExtent,
    nrelease: c_int,
) -> c_int {
    unsafe {
        let mut v = SiftExtVec { ext: (*release).cast(), n: nrelease, cap: nrelease };
        if sift_f2v_drop_store_has_reclaim(store) {
            for &g in sift_pg_base::guard::opt_slice(gens, ngens.max(0) as usize) {
                let mut d: *const CSiftPartDesc = ptr::null();
                for j in 0..np.max(0) as usize {
                    let cand = parts.add(j);
                    if (*cand).part_gen == g {
                        d = cand;
                        break;
                    }
                }
                if d.is_null() || ((*d).ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
                    continue;
                }
                let pin = sift_f2_pin_hold(sift_f2_pin_open(rel.as_ptr(), store, d, part_id).cast()).cast();
                sift_part_wide_extents(rel.as_ptr(), store, pin, &mut v);
                sift_f2_pin_unhold(pin.cast());
            }
        }
        *release = v.ext.cast();
        v.n
    }
}
pub unsafe fn sift_drop_clear_vm(
    rel: &sift_abi::HostRel,
    parts: *const CSiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
) {
    unsafe {
        if !sift_tbl_is_table(rel.as_ptr()) {
            return;
        }
        let ranges = pg_alloc(None, (ngens.max(1) as usize) * 8, false);
        let nranges =
            (crate::host::bindings().preagg.sift_drop_vm_ranges)(parts.cast(), np, gens, ngens, ranges.cast());
        let spans = sift_pg_base::guard::opt_slice_mut(ranges.cast(), nranges as usize);
        crate::host::sift_tbl_vm_clear_ranges(rel, spans);
        if nranges > 0 && sift_f2v_drop_vm_note_eligible(rel) {
            crate::host::sift_tbl_vm_note_orphans(rel);
        }
        pg_free(ranges);
    }
}
unsafe fn commit_partition(
    rel: &sift_abi::HostRel,
    store: *mut CSiftF2Store,
    slot: c_int,
    cutoff: i64,
    horizon: u64,
    res: &mut SiftDropResult,
    e: &CSiftPartitionEntry,
) {
    unsafe {
        let dirty = e.flags & SIFT_PARTENTRY_HAS_COL_DELTA != 0 && {
            let anchor =
                crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta(rel, &*core::ptr::from_ref(e).cast());
            sift_drop_time_dirty(anchor.flags, slot)
        };
        let mut np: c_int = 0;
        let parts = sift_manifest_read_parts(rel.as_ptr(), e, &mut np);
        for i in 0..np.max(0) as usize {
            if sift_ttl_classify(parts.add(i).cast(), slot, cutoff) == SIFT_TTL_EXPIRED {
                let _ = sift_dv_refresh_desc(rel, parts.add(i).cast());
            }
        }
        let mut tally: SiftDropResult = FromZeros::new_zeroed();
        let plan = sift_drop_plan(parts.cast(), np, slot, cutoff, horizon, dirty, &mut tally);
        let nupd = (*plan).nmark + (*plan).nunmark;
        let upd = pg_alloc(None, (nupd.max(1) as usize) * size_of::<CSiftPartDesc>(), false).cast::<CSiftPartDesc>();
        (crate::host::bindings().preagg.sift_drop_flag_parts)(
            parts.cast(),
            np,
            (*plan).mark_gens,
            (*plan).nmark,
            true,
            upd.cast(),
        );
        (crate::host::bindings().preagg.sift_drop_flag_parts)(
            parts.cast(),
            np,
            (*plan).unmark_gens,
            (*plan).nunmark,
            false,
            upd.add((*plan).nmark as usize).cast(),
        );
        if (*plan).ndrop + nupd > 0 {
            let mut rel_ext = ptr::null_mut();
            let mut nrel = sift_tier_release_extents(
                rel,
                (*e).part_id,
                parts.cast(),
                np,
                (*plan).drop_gens,
                (*plan).ndrop,
                true,
                &mut rel_ext,
            );
            nrel = sift_drop_wide_extents(
                rel,
                store,
                (*e).part_id as u32,
                parts,
                np,
                (*plan).drop_gens,
                (*plan).ndrop,
                &mut rel_ext,
                nrel,
            );
            if (*plan).ndrop > 0 {
                sift_drop_clear_vm(rel, parts, np, (*plan).drop_gens, (*plan).ndrop);
                let newest = (crate::host::bindings().preagg.sift_drop_newest_xid)(
                    parts.cast(),
                    np,
                    (*plan).drop_gens,
                    (*plan).ndrop,
                );
                let _ = (crate::host::bindings().crt.sift_wal_snapshot_conflict)(
                    rel.as_ptr(),
                    INVALID_BLOCK_NUMBER,
                    newest,
                );
            }
            sift_f2v_drop_commit_manifest(
                rel,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                (*plan).drop_gens,
                (*plan).ndrop,
                upd,
                nupd,
                rel_ext,
                nrel,
            );
            if !rel_ext.is_null() {
                pg_free(rel_ext);
            }
        }
        (crate::host::bindings().preagg.sift_drop_add_tally)(res, (&raw const tally));
        sift_ttl_plan_free(plan.cast());
        pg_free(upd);
        pg_free(parts);
    }
}
pub unsafe fn sift_f2_drop_parts_before_rs(
    rel: &sift_abi::HostRel,
    store: *mut CSiftF2Store,
    slot: c_int,
    cutoff: i64,
    horizon: u64,
) -> Result<SiftDropResult, SiftError> {
    unsafe {
        let mut res: SiftDropResult = FromZeros::new_zeroed();
        if sift_stage_has_pending(rel.as_ptr()) {
            sift_stage_flush(rel.as_ptr());
        }
        let all = sift_manifest_read_range(rel.as_ptr(), ptr::null(), ptr::null());
        let old_cx = sift_f2d_current_mcxt();
        let part_cx = sift_mem_allocset_create(old_cx, c"sift drop partition".as_ptr());
        for i in 0..all.n.max(0) as usize {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx);
            let listed = all.entries.add(i);
            let skippable =
                sift_drop_partition_skippable(&*listed.cast(), part_has_col_delta(rel.as_ptr(), listed), slot, cutoff);
            let mut flagged = false;
            if skippable {
                let mut np: c_int = 0;
                let ps = sift_manifest_read_parts(rel.as_ptr(), listed, &mut np);
                for j in 0..np.max(0) as usize {
                    flagged |= ((*ps.add(j)).ext_flags & SIFT_PART_EXT_EXPIRED) != 0;
                }
                pg_free(ps);
            }
            if !skippable || flagged {
                let settled = PartLock::Compact.of(&*rel, (*listed).part_id).try_hold(LockMode::EXCLUSIVE)?;
                if settled.is_none() {
                    let mut np: c_int = 0;
                    let ps = sift_manifest_read_parts(rel.as_ptr(), listed, &mut np);
                    let mut exp = 0;
                    for j in 0..np.max(0) as usize {
                        if sift_ttl_classify(ps.add(j).cast(), slot, cutoff) == SIFT_TTL_EXPIRED {
                            exp += 1;
                        }
                    }
                    pg_free(ps);
                    res.parts_unsettled += exp;
                } else {
                    let _change = PartLock::Change.of(&*rel, (*listed).part_id).hold(LockMode::EXCLUSIVE)?;
                    let mut entry: CSiftPartitionEntry = FromZeros::new_zeroed();
                    if sift_manifest_find_entry(
                        rel,
                        (*listed).part_id,
                        (*listed).key_lo.as_ptr(),
                        (&raw mut entry).cast(),
                    ) {
                        commit_partition(rel, store, slot, cutoff, horizon, &mut res, &entry);
                    }
                }
            }
            drop(_mcxt);
            sift_f2d_mcxt_reset(part_cx);
            run_pg_call(rel.as_ptr(), vac_delay_point);
        }
        sift_f2d_mcxt_delete(part_cx);
        pg_free(all.entries);
        if res.parts_dropped == 0 {
            return Ok(res);
        }
        if (*store).nscopes > 0 {
            let _ = (crate::host::bindings().scope.sift_f2_scope_refresh)(rel.as_ptr());
        }
        let _ = sift_fsm_reclaim(rel);
        sift_f2v_drop_finish_stats(rel, store);
        Ok(res)
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
#[inline]
pub unsafe fn sift_manifest_read_parts(
    rel: *mut sift_abi::HostRel,
    e: *const CSiftPartitionEntry,
    np_out: *mut c_int,
) -> *mut CSiftPartDesc {
    unsafe { (crate::host::bindings().preagg.sift_manifest_read_parts)(rel, e.cast(), np_out).cast() }
}
#[inline]
pub unsafe fn sift_manifest_read_range(rel: *mut sift_abi::HostRel, lo: *const u8, hi: *const u8) -> CSiftManifestRead {
    unsafe { sift_manifest_read_range_raw(rel, lo.cast(), hi.cast()) }
}
