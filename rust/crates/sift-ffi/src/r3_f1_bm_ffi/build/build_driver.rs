//! Rust top-level build pipeline (`sift_rs_col_ambuild`), build-source chooser
//! (`choose`), and replaced-index rebuild (`from_index`) orchestration
//! (replaces `sift_r3_bld_ambuild_exec`, `colb_choose`, `colb_old_open`, `colb_old_build`,
//! and `r3_serial_build` in `src/host_pg/f1_pg_build{,_btree}.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_col_ffi::pg_prim::{CpgCall, cpg_call};
use crate::r3_f1_bm_ffi::build::choose::{
    sift_rs_bld_choose_source, sift_rs_bld_heap_floor_us, sift_rs_bld_old_us,
};
use crate::r3_f1_bm_ffi::build::orch::sift_rs_colb_format_choose_detail;
use crate::r3_f1_bm_ffi::build::run::sift_rs_colb_budget;
use crate::r3_f1_bm_ffi::build::{
    COLB_BTREE, COLB_HEAP, COLB_OLD, SIFT_BUILD_SOURCE_HEAP, SIFT_CHOICE_ADVICE, SIFT_CHOICE_AUTO,
    SIFT_CHOICE_CAP, sift_col_build_source,
};
#[cfg(feature = "testing")]
use crate::r3_f1_bm_ffi::build::{
    sift_test_col_btree_blocks, sift_test_col_btree_entries, sift_test_col_btree_visible,
    sift_test_col_build_btree, sift_test_col_build_source_used, sift_test_col_build_spill_said,
    sift_test_col_from_index_used, sift_test_col_pick_blocks, sift_test_col_pick_entries,
    sift_test_col_pick_random, sift_test_col_pick_reads, sift_test_col_pick_spool_bytes,
};

use crate::r3_f1_bm_ffi::build::pg_btree_old::sift_cpg_bt_op;
use crate::r3_f1_bm_ffi::build::pg_build_run::sift_cpg_bld_op;

fn bld_op(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    cpg_call(sift_cpg_bld_op, op, c)
}

fn bt_op(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    cpg_call(sift_cpg_bt_op, op, c)
}

struct ChosenPlan {
    source: c_int,
    participants: c_int,
    btree: *mut c_void,
    bt_owned: *mut c_void,
    old: *mut c_void,
    cx: *mut HostMemCtx,
}

fn choose_plan(
    heap: *mut c_void,
    index: *mut c_void,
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
    let mut init = CpgCall::default();
    init.p[0] = heap;
    init.p[1] = index;
    init.p[2] = info;
    init.b[0] =
        sift_col_build_source.load(core::sync::atomic::Ordering::Relaxed) == SIFT_BUILD_SOURCE_HEAP;
    bt_op(0, &mut init)?;
    let (plan_cx, caller, bp, hblks, rows, sp_leaves, early_ret, key_cut) = (
        init.p[3].cast::<HostMemCtx>(),
        init.p[4].cast::<HostMemCtx>(),
        init.i[0] as c_int,
        init.u[0] as u32,
        init.u[1],
        init.i[1] as c_int,
        init.b[1],
        init.b[2],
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
        let mut o = CpgCall::default();
        o.p[0] = heap;
        o.p[1] = index;
        o.p[2] = info;
        bt_op(1, &mut o)?;
        plan.old = o.p[3];
        old_rows = o.u[0];
        old_blocks = o.u[1] as u32;
        old_refusal = o.p[4].cast();
        if !plan.old.is_null() {
            if old_refusal.is_null() {
                old_seq_us = o.d[0];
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
        let mut bc = CpgCall::default();
        bc.p[0] = heap;
        bc.p[1] = index;
        bc.p[2] = info;
        bc.p[3] = caller.cast();
        bc.u[0] = u64::from(hblks);
        bc.u[1] = rows;
        bc.u[2] = unsafe { sift_rs_colb_budget(1) } as u64;
        bc.i[0] = i64::from(bp);
        bc.d[0] = old_us;
        bc.d[1] = heap_floor_us;
        bt_op(2, &mut bc)?;
        btree = bc.p[4];
        plan.bt_owned = btree;
        btrees = bc.p[5].cast();
        if !btree.is_null() {
            let mut bi = CpgCall::default();
            bi.p[0] = btree;
            bt_op(3, &mut bi)?;
            bt_name = bi.p[1].cast();
            bt_reads = f64::from_bits(bi.u[0]);
            bt_rand_reads = f64::from_bits(bi.u[1]);
            bt_rand_us = f64::from_bits(bi.u[2]);
            bt_us = f64::from_bits(bi.u[3]);
            bt_be_us = f64::from_bits(bi.u[4]);
            bt_measured = bi.b[0];
            ranges = true;
            heap_priced = bc.b[0];
            if heap_priced {
                heap_us = bi.d[0];
                heap_mb = bi.d[1];
                no_room = bc.b[1];
                room_mb = f64::from_bits(bc.u[3]);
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
        let mut say = CpgCall::default();
        say.p[0] = index;
        say.p[1] = det_s.cast();
        say.p[2] = bt_name.cast_mut().cast();
        say.i[0] = i64::from(plan.source);
        say.b[0] = no_room;
        say.d[0] = heap_mb;
        say.d[1] = room_mb;
        bt_op(4, &mut say)?;
    }
    let mut fin = CpgCall::default();
    fin.p[0] = caller.cast();
    fin.p[1] = plan_cx.cast();
    bt_op(5, &mut fin)?;
    #[cfg(feature = "testing")]
    sift_test_col_build_source_used.store(plan.source, Ordering::Relaxed);
    Ok(plan)
}

fn close_plan(plan: &ChosenPlan) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = plan.old;
    c.p[1] = plan.cx.cast();
    c.p[2] = plan.bt_owned;
    bt_op(6, &mut c)
}

pub(crate) fn ambuild_impl(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut pre = CpgCall::default();
    pre.p[0] = heap;
    pre.p[1] = index;
    pre.p[2] = info;
    bld_op(0, &mut pre)?;
    let (heap_only, chosen, scoped, is_concurrent, journal_empty, par_workers) = (
        pre.b[0],
        pre.b[1],
        pre.b[2],
        pre.b[3],
        pre.u[0] != 0,
        pre.i[0] as c_int,
    );
    let plan = choose_plan(heap, index, info, heap_only)?;
    let mut res: *mut c_void = ptr::null_mut();
    let run_res = (|| -> Result<(), SiftError> {
        if plan.source == COLB_OLD {
            let mut ob = CpgCall::default();
            ob.p[0] = heap;
            ob.p[1] = index;
            ob.p[2] = plan.old;
            bt_op(7, &mut ob)?;
            res = ob.p[3];
        } else if plan.source == COLB_BTREE && plan.participants > 1 {
            let mut pb = CpgCall::default();
            pb.p[0] = heap;
            pb.p[1] = index;
            pb.p[2] = info;
            pb.p[3] = plan.btree;
            pb.i[0] = i64::from(plan.participants - 1);
            bt_op(8, &mut pb)?;
            res = pb.p[4];
        } else if plan.source == COLB_HEAP && par_workers > 0 && !journal_empty {
            let mut p = CpgCall::default();
            p.p[0] = heap;
            p.p[1] = index;
            p.p[2] = info;
            bld_op(1, &mut p)?;
            res = p.p[3];
        }
        if res.is_null() {
            let mut ser = CpgCall::default();
            ser.p[0] = heap;
            ser.p[1] = index;
            ser.p[2] = info;
            ser.p[3] = plan.btree;
            bld_op(2, &mut ser)?;
            res = ser.p[4];
        }
        Ok(())
    })();
    let cl = close_plan(&plan);
    run_res?;
    cl?;

    let mut post = CpgCall::default();
    post.p[0] = heap;
    post.p[1] = index;
    post.p[2] = info;
    post.b[0] = scoped;
    post.b[1] = is_concurrent;
    post.b[2] = chosen;
    post.i[0] = i64::from(SIFT_CHOICE_AUTO | SIFT_CHOICE_ADVICE | SIFT_CHOICE_CAP);
    post.i[1] = pre.i[1];
    bld_op(3, &mut post)?;
    Ok(res)
}
