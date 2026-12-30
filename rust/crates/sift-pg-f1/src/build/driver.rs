use crate::build::btree_reuse;
use crate::build::choose::{
    sift_rs_bld_choose_source, sift_rs_bld_heap_floor_us, sift_rs_bld_old_us,
};
use crate::build::orch::sift_rs_colb_format_choose_detail;
use crate::build::pg::entry;
use crate::build::run::sift_rs_colb_budget;
use crate::build::{
    COLB_BTREE, COLB_HEAP, COLB_OLD, SIFT_BUILD_SOURCE_HEAP, SIFT_CHOICE_ADVICE, SIFT_CHOICE_AUTO,
    SIFT_CHOICE_CAP, sift_col_build_source,
};
#[cfg(feature = "testing")]
use crate::build::{
    SIFT_TEST_COL_FROM_INDEX_USED, sift_test_col_btree_blocks, sift_test_col_btree_entries,
    sift_test_col_btree_visible, sift_test_col_build_btree, sift_test_col_build_source_used,
    sift_test_col_build_spill_said, sift_test_col_pick_blocks, sift_test_col_pick_entries,
    sift_test_col_pick_random, sift_test_col_pick_reads, sift_test_col_pick_spool_bytes,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel, PgIndexInfo};
use sift_host::SiftError;
struct ChosenPlan {
    source: c_int,
    participants: c_int,
    btree: *mut c_void,
    bt_owned: *mut c_void,
    old: *mut c_void,
    cx: *mut HostMemCtx,
}
fn choose_plan(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
    heap_only: bool,
) -> Result<ChosenPlan, SiftError> {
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
            sift_col_build_source.load(core::sync::atomic::Ordering::Relaxed)
                == SIFT_BUILD_SOURCE_HEAP,
        )?
    };
    let (plan_cx, caller, guard, bp, hblks, rows, sp_leaves, early_ret, key_cut) = (
        init.pcx,
        init.caller,
        init.guard,
        init.participants,
        init.hblks,
        init.rows,
        init.sp_leaves,
        init.early,
        init.key_cut,
    );
    let mut plan = ChosenPlan {
        source: COLB_HEAP,
        participants: 1,
        btree: ptr::null_mut(),
        bt_owned: ptr::null_mut(),
        old: ptr::null_mut(),
        cx: plan_cx,
    };
    if early_ret {
        return Ok(plan);
    }
    let mut old_us = f64::MAX;
    let mut old_seq_us = 0.0f64;
    let mut heap_floor_us = f64::MAX;
    let mut old_rows = 0u64;
    let mut old_blocks = 0u32;
    let mut old_refusal: *const c_char = ptr::null();
    if !heap_only
        && let Some((old, o_rows, o_blocks, o_why, seq_us)) =
            unsafe { btree_reuse::open_old_index(heap, index, info)? }
    {
        plan.old = old;
        old_rows = o_rows;
        old_blocks = o_blocks;
        old_refusal = o_why;
        if old_refusal.is_null() {
            old_seq_us = seq_us;
            old_us = sift_rs_bld_old_us(old_blocks, old_seq_us, old_rows);
            heap_floor_us = sift_rs_bld_heap_floor_us(hblks, old_seq_us, rows);
        }
    }
    let os = !plan.old.is_null() && old_refusal.is_null();
    #[cfg(feature = "testing")]
    let bt_ban = sift_test_col_build_btree.load(Ordering::Relaxed) < 0;
    #[cfg(not(feature = "testing"))]
    let bt_ban = false;
    let mut btree: *mut c_void = ptr::null_mut();
    let mut btrees: *const c_char = ptr::null();
    let mut bt_name: *const c_char = ptr::null();
    let (mut bt_reads, mut bt_rand_reads, mut bt_rand_us, mut bt_us, mut bt_be_us) =
        (0.0, 0.0, 0.0, f64::MAX, 0.0);
    let (mut bt_measured, mut heap_priced, mut ranges, mut no_room) = (false, false, false, false);
    let (mut heap_us, mut heap_mb, mut room_mb) = (0.0, 0.0, 0.0);
    if key_cut && !bt_ban {
        let bc = unsafe {
            btree_reuse::compute_reuse_plan(
                heap,
                index,
                info,
                caller,
                hblks,
                rows,
                sift_rs_colb_budget(1),
                bp,
                old_us,
                heap_floor_us,
            )?
        };
        btree = bc.btree.cast();
        plan.bt_owned = btree;
        btrees = bc.btrees;
        if !bc.btree.is_null() {
            let bt = unsafe { &*bc.btree };
            bt_name = bt.name;
            bt_reads = bt.reads;
            bt_rand_reads = bt.random_reads;
            bt_rand_us = bt.cost.random_us;
            bt_us = bt.btree_us;
            bt_be_us = bt.break_even_us;
            bt_measured = bt.cost.measured;
            ranges = true;
            heap_priced = bc.files_priced;
            if heap_priced {
                heap_us = bt.spool_us;
                heap_mb = bt.spool_mb;
                no_room = bc.no_room;
                room_mb = bc.room_mb;
            }
        }
    }
    if !btree.is_null() || os {
        if !heap_priced && os {
            heap_us = sift_rs_bld_heap_floor_us(hblks, old_seq_us, rows);
            ranges = key_cut;
        }
        plan.source =
            sift_rs_bld_choose_source(os, old_us, !btree.is_null(), bt_us, heap_us, no_room);
        plan.btree = if plan.source == COLB_BTREE {
            btree
        } else {
            ptr::null_mut()
        };
        plan.participants = if plan.source == COLB_BTREE { bp } else { 1 };
        #[cfg(feature = "testing")]
        sift_test_col_build_spill_said.store(i32::from(sp_leaves > 0), Ordering::Relaxed);
        let det_s = unsafe {
            sift_rs_colb_format_choose_detail(
                plan_cx,
                os,
                !plan.old.is_null(),
                old_rows,
                old_blocks,
                old_us,
                old_refusal,
                !btree.is_null(),
                bt_name,
                bt_reads,
                bt_rand_reads,
                bt_rand_us,
                bt_measured,
                bt_us,
                plan.participants,
                bt_be_us,
                ranges,
                heap_priced,
                hblks,
                heap_mb,
                heap_us,
                btrees,
                sp_leaves,
            )
        };
        unsafe {
            btree_reuse::say_build_source(
                index,
                det_s,
                bt_name,
                plan.source,
                no_room,
                heap_mb,
                room_mb,
            )?;
        }
    }
    unsafe { btree_reuse::finish_choose_mem(guard, plan_cx)? };
    #[cfg(feature = "testing")]
    sift_test_col_build_source_used.store(plan.source, Ordering::Relaxed);
    Ok(plan)
}
fn close_plan(plan: &ChosenPlan) -> Result<(), SiftError> {
    unsafe { btree_reuse::close_chosen_plan(plan.old, plan.cx, plan.bt_owned) };
    Ok(())
}
pub(crate) fn ambuild_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
) -> Result<*mut c_void, SiftError> {
    let mut build = entry::F1IndexBuild::default();
    unsafe { build.prepare(heap, index, info) }?;
    let plan = choose_plan(heap, index, info, build.heap_only)?;
    let mut res: *mut c_void = ptr::null_mut();
    let run_res = (|| -> Result<(), SiftError> {
        if plan.source == COLB_OLD {
            res = unsafe { btree_reuse::build_from_old(heap, index, plan.old)? };
        } else if plan.source == COLB_BTREE && plan.participants > 1 {
            res = unsafe {
                btree_reuse::build_from_btree(heap, index, info, plan.btree, plan.participants - 1)?
            };
        } else if plan.source == COLB_HEAP && build.parallel_workers > 0 && !build.journal_empty {
            res =
                unsafe { crate::build::pg::choices_par::sift_colp_build_impl(heap, index, info)? };
        }
        if res.is_null() {
            res = unsafe {
                crate::build::pg::run::serial_build(heap, index, info, plan.btree.cast())?
            };
        }
        Ok(())
    })();
    let cl = close_plan(&plan);
    run_res?;
    cl?;
    unsafe {
        build.finish(
            heap,
            index,
            SIFT_CHOICE_AUTO | SIFT_CHOICE_ADVICE | SIFT_CHOICE_CAP,
        )
    }?;
    Ok(res)
}
