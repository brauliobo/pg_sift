use crate::build::btree_reuse;
use crate::build::choose::{sift_rs_bld_choose_source, sift_rs_bld_heap_floor_us, sift_rs_bld_old_us};
use crate::build::orch::format_choose_detail;
use crate::build::pg::btree::{BtPlan, colb_btree_build_par};
use crate::build::pg::entry;
use crate::build::{
    COLB_BTREE, COLB_HEAP, COLB_OLD, SIFT_BUILD_SOURCE_HEAP, SIFT_CHOICE_ADVICE, SIFT_CHOICE_AUTO, SIFT_CHOICE_CAP,
    sift_col_build_source,
};
#[cfg(feature = "testing")]
use crate::build::{
    SIFT_TEST_COL_FROM_INDEX_USED, sift_test_col_btree_blocks, sift_test_col_btree_entries,
    sift_test_col_btree_visible, sift_test_col_build_btree, sift_test_col_build_source_used,
    sift_test_col_build_spill_said, sift_test_col_pick_blocks, sift_test_col_pick_entries, sift_test_col_pick_random,
    sift_test_col_pick_reads, sift_test_col_pick_spool_bytes,
};
use core::ffi::{c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::{HostRel, PgIndexInfo};
use sift_host::SiftError;
struct ChosenPlan {
    source: c_int,
    participants: c_int,
    old: Option<btree_reuse::ColOld>,
    btree: Option<Box<BtPlan>>,
    init: btree_reuse::RebuildInit,
}
fn choose_plan(heap: &HostRel, index: &HostRel, info: &PgIndexInfo, heap_only: bool) -> Result<ChosenPlan, SiftError> {
    #[cfg(feature = "testing")]
    {
        SIFT_TEST_COL_FROM_INDEX_USED.store(0, Ordering::Relaxed);
        sift_test_col_build_source_used.store(0, Ordering::Relaxed);
        sift_test_col_build_spill_said.store(0, Ordering::Relaxed);
        sift_test_col_btree_entries.store(0, Ordering::Relaxed);
        sift_test_col_btree_visible.store(0, Ordering::Relaxed);
        sift_test_col_btree_blocks.store(0, Ordering::Relaxed);
        sift_test_col_pick_entries.store(0, Ordering::Relaxed);
        sift_test_col_pick_blocks.store(0, Ordering::Relaxed);
        sift_test_col_pick_reads.store(0, Ordering::Relaxed);
        sift_test_col_pick_random.store(0, Ordering::Relaxed);
        sift_test_col_pick_spool_bytes.store(0, Ordering::Relaxed);
    }
    let init = unsafe {
        btree_reuse::begin_rebuild(
            heap,
            index,
            info,
            sift_col_build_source.load(core::sync::atomic::Ordering::Relaxed) == SIFT_BUILD_SOURCE_HEAP,
        )?
    };
    let mut plan = ChosenPlan { source: COLB_HEAP, participants: 1, old: None, btree: None, init };
    if plan.init.early {
        return Ok(plan);
    }
    if !heap_only {
        plan.old = unsafe { btree_reuse::open_old_index(heap, index, info)? };
    }
    let (mut old_us, mut heap_floor_us) = (f64::MAX, f64::MAX);
    let serves = plan.old.as_ref().is_some_and(|o| o.why.is_none());
    if let Some(old) = &plan.old {
        let seq_us = old.sequential_cost(index)?;
        if serves {
            old_us = sift_rs_bld_old_us(old.blocks, seq_us, old.rows);
            heap_floor_us = sift_rs_bld_heap_floor_us(plan.init.hblks, seq_us, plan.init.rows);
        }
    }
    #[cfg(feature = "testing")]
    let bt_ban = sift_test_col_build_btree.load(Ordering::Relaxed) < 0;
    #[cfg(not(feature = "testing"))]
    let bt_ban = false;
    let price = if plan.init.key_cut && !bt_ban {
        unsafe { btree_reuse::compute_reuse_plan(heap, index, info, &plan.init, old_us, heap_floor_us)? }
    } else {
        btree_reuse::ReusePlanResult::default()
    };
    if price.btree.is_some() || serves {
        let bt = price.btree.as_deref();
        let heap_us = if price.files_priced {
            bt.map_or(0.0, |b| b.spool_us)
        } else if serves {
            heap_floor_us
        } else {
            0.0
        };
        plan.source = sift_rs_bld_choose_source(
            serves,
            old_us,
            bt.is_some(),
            bt.map_or(f64::MAX, |b| b.btree_us),
            heap_us,
            price.no_room,
        );
        if plan.source == COLB_BTREE {
            plan.participants = plan.init.participants;
        }
        #[cfg(feature = "testing")]
        sift_test_col_build_spill_said.store(i32::from(plan.init.sp_leaves > 0), Ordering::Relaxed);
        let detail = format_choose_detail(&plan.init, plan.old.as_ref(), old_us, &price, plan.participants);
        btree_reuse::say_build_source(
            index,
            &detail,
            bt.map_or("", |b| b.name.as_str()),
            plan.source,
            price.no_room,
            bt.map_or(0.0, |b| b.spool_mb),
            price.room_mb,
        )?;
    }
    plan.btree = price.btree;
    btree_reuse::finish_choose_mem(&mut plan.init)?;
    #[cfg(feature = "testing")]
    sift_test_col_build_source_used.store(plan.source, Ordering::Relaxed);
    Ok(plan)
}
pub(crate) fn ambuild_impl(heap: &HostRel, index: &HostRel, info: &PgIndexInfo) -> Result<*mut c_void, SiftError> {
    let mut build = entry::F1IndexBuild::default();
    unsafe { build.prepare(heap, index, info) }?;
    let mut plan = choose_plan(heap, index, info, build.heap_only)?;
    let mut res: *mut c_void = ptr::null_mut();
    let run_res = (|| -> Result<(), SiftError> {
        let btree = if plan.source == COLB_BTREE { plan.btree.as_deref() } else { None };
        if plan.source == COLB_OLD {
            let old = plan.old.as_mut().ok_or_else(|| SiftError::invariant("missing replaced index"))?;
            res = unsafe { btree_reuse::colb_old_build(heap, index, old)? };
        } else if let Some(bt) = btree
            && plan.participants > 1
        {
            res = unsafe { colb_btree_build_par(heap, index, info, bt, plan.participants - 1)? };
        } else if plan.source == COLB_HEAP && build.parallel_workers > 0 && !build.journal_empty {
            res = unsafe { crate::build::pg::choices_par::sift_colp_build_impl(heap, index, info)? };
        }
        if res.is_null() {
            res = unsafe { crate::build::pg::run::serial_build(heap, index, info, btree)? };
        }
        Ok(())
    })();
    drop(plan);
    run_res?;
    unsafe { build.finish(heap, index, SIFT_CHOICE_AUTO | SIFT_CHOICE_ADVICE | SIFT_CHOICE_CAP) }?;
    Ok(res)
}
