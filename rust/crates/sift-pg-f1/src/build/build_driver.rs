//! Rust top-level build pipeline (`sift_rs_col_ambuild`), build-source chooser
//! (`choose`), and replaced-index rebuild (`from_index`) orchestration
//! (replaces `sift_r3_bld_ambuild_exec`, `colb_choose`, `colb_old_open`, `colb_old_build`,
//! and `serial_build` in `src/host_pg/f1_pg_build{,_btree}.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use crate::build::choose::{
    sift_rs_bld_choose_source, sift_rs_bld_heap_floor_us, sift_rs_bld_old_us,
};
use crate::build::orch::sift_rs_colb_format_choose_detail;
use crate::build::run::sift_rs_colb_budget;
use crate::build::{
    COLB_BTREE, COLB_HEAP, COLB_OLD, SIFT_BUILD_SOURCE_HEAP, SIFT_CHOICE_ADVICE, SIFT_CHOICE_AUTO,
    SIFT_CHOICE_CAP, sift_col_build_source,
};
#[cfg(feature = "testing")]
use crate::build::{
    sift_test_col_btree_blocks, sift_test_col_btree_entries, sift_test_col_btree_visible,
    sift_test_col_build_btree, sift_test_col_build_source_used, sift_test_col_build_spill_said,
    sift_test_col_from_index_used, sift_test_col_pick_blocks, sift_test_col_pick_entries,
    sift_test_col_pick_random, sift_test_col_pick_reads, sift_test_col_pick_spool_bytes,
};

use crate::build::btree_reuse;
use crate::build::pg_build_entry;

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
    info: *mut c_void,
    heap_only: bool,
) -> Result<ChosenPlan, SiftError> {
    #[cfg(feature = "testing")]
    {
        sift_test_col_from_index_used.store(0, Ordering::Relaxed);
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
    let mut init = btree_reuse::BeginRebuild {
        arg0: heap.cast(),
        arg1: index.cast(),
        arg2: info.cast(),
        flag0: sift_col_build_source.load(core::sync::atomic::Ordering::Relaxed)
            == SIFT_BUILD_SOURCE_HEAP,
        ..Default::default()
    };
    unsafe { init.execute() }?;
    let (plan_cx, caller, bp, hblks, rows, sp_leaves, early_ret, key_cut) = (
        init.arg3.cast::<HostMemCtx>(),
        init.arg4.cast::<HostMemCtx>(),
        init.number0 as c_int,
        init.value0 as u32,
        init.value1,
        init.number1 as c_int,
        init.flag1,
        init.flag2,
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
    if !heap_only {
        let mut o = btree_reuse::OldIndex {
            arg0: heap.cast(),
            arg1: index.cast(),
            arg2: info.cast(),
            ..Default::default()
        };
        unsafe { o.execute() }?;
        plan.old = o.arg3;
        old_rows = o.value0;
        old_blocks = o.value1 as u32;
        old_refusal = o.arg4.cast();
        if !plan.old.is_null() {
            if old_refusal.is_null() {
                old_seq_us = o.metric0;
                old_us = unsafe { sift_rs_bld_old_us(old_blocks, old_seq_us, old_rows) };
                heap_floor_us = unsafe { sift_rs_bld_heap_floor_us(hblks, old_seq_us, rows) };
            }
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
        let mut bc = btree_reuse::ReusePlan {
            arg0: heap.cast(),
            arg1: index.cast(),
            arg2: info.cast(),
            arg3: caller.cast(),
            value0: u64::from(hblks),
            value1: rows,
            ..Default::default()
        };
        bc.value2 = unsafe { sift_rs_colb_budget(1) } as u64;
        bc.number0 = i64::from(bp);
        bc.metric0 = old_us;
        bc.metric1 = heap_floor_us;
        unsafe { bc.execute() }?;
        btree = bc.arg4;
        plan.bt_owned = btree;
        btrees = bc.arg5.cast();
        if !btree.is_null() {
            let mut bi = btree_reuse::ReuseName {
                arg0: btree.cast(),
                ..Default::default()
            };
            unsafe { bi.execute() }?;
            bt_name = bi.arg1.cast();
            bt_reads = f64::from_bits(bi.value0);
            bt_rand_reads = f64::from_bits(bi.value1);
            bt_rand_us = f64::from_bits(bi.value2);
            bt_us = f64::from_bits(bi.value3);
            bt_be_us = f64::from_bits(bi.value4);
            bt_measured = bi.flag0;
            ranges = true;
            heap_priced = bc.flag0;
            if heap_priced {
                heap_us = bi.metric0;
                heap_mb = bi.metric1;
                no_room = bc.flag1;
                room_mb = f64::from_bits(bc.value3);
            }
        }
    }
    if !btree.is_null() || os {
        if !heap_priced && os {
            heap_us = unsafe { sift_rs_bld_heap_floor_us(hblks, old_seq_us, rows) };
            ranges = key_cut;
        }
        plan.source = unsafe {
            sift_rs_bld_choose_source(os, old_us, !btree.is_null(), bt_us, heap_us, no_room)
        };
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
        let mut say = btree_reuse::FinalName {
            arg0: index.cast(),
            arg1: det_s.cast(),
            arg2: bt_name.cast_mut().cast(),
            number0: i64::from(plan.source),
            flag0: no_room,
            ..Default::default()
        };
        say.metric0 = heap_mb;
        say.metric1 = room_mb;
        unsafe { say.execute() }?;
    }
    let mut fin = btree_reuse::PrepareBuild {
        arg0: caller.cast(),
        arg1: plan_cx.cast(),
        ..Default::default()
    };
    unsafe { fin.execute() }?;
    #[cfg(feature = "testing")]
    sift_test_col_build_source_used.store(plan.source, Ordering::Relaxed);
    Ok(plan)
}

fn close_plan(plan: &ChosenPlan) -> Result<(), SiftError> {
    let mut c = btree_reuse::CloseIndexes {
        arg0: plan.old.cast(),
        arg1: plan.cx.cast(),
        arg2: plan.bt_owned.cast(),
        ..Default::default()
    };
    unsafe { c.execute() }
}

pub(crate) fn ambuild_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut build = pg_build_entry::F1IndexBuild::default();
    unsafe { build.prepare(heap, index, info) }?;
    let plan = choose_plan(heap, index, info, build.heap_only)?;
    let mut res: *mut c_void = ptr::null_mut();
    let run_res = (|| -> Result<(), SiftError> {
        if plan.source == COLB_OLD {
            let mut ob = btree_reuse::BuildOld {
                arg0: heap.cast(),
                arg1: index.cast(),
                arg2: plan.old.cast(),
                ..Default::default()
            };
            unsafe { ob.execute() }?;
            res = ob.arg3;
        } else if plan.source == COLB_BTREE && plan.participants > 1 {
            let mut pb = btree_reuse::BuildBtree {
                arg0: heap.cast(),
                arg1: index.cast(),
                arg2: info.cast(),
                arg3: plan.btree.cast(),
                number0: i64::from(plan.participants - 1),
                ..Default::default()
            };
            unsafe { pb.execute() }?;
            res = pb.arg4;
        } else if plan.source == COLB_HEAP && build.parallel_workers > 0 && !build.journal_empty {
            res = unsafe { super::pg_choices_par::sift_colp_build_impl(heap, index, info)? };
        }
        if res.is_null() {
            res =
                unsafe { super::pg_build_run::serial_build(heap, index, info, plan.btree.cast())? };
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
