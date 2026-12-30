use crate::build::BtCostsC;
use core::ffi::{c_char, c_int};
pub use sift_f1_col::build_choose::{
    PickSim as PickSimRs, clamp_us as sift_rs_bld_clamp_us,
    heap_floor_us as sift_rs_bld_heap_floor_us, key_type_ordered as sift_rs_bld_key_type_ordered,
    old_us as sift_rs_bld_old_us,
};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct PickSimResultC {
    pub entries: u64,
    pub blocks: u64,
    pub random_reads: f64,
    pub reads: f64,
    pub seq_blocks: f64,
    pub btree_us: f64,
}

pub fn sift_rs_pick_sim_new(cache_blocks: u32) -> *mut PickSimRs {
    Box::into_raw(Box::new(PickSimRs::new(cache_blocks)))
}

pub fn sift_rs_pick_sim_entry(sim: &mut PickSimRs, blk: u32) {
    sim.entry(blk);
}

pub fn sift_rs_pick_sim_entries(sim: &PickSimRs) -> u64 {
    sim.entries()
}

pub fn sift_rs_pick_sim_bytes(sim: &PickSimRs) -> usize {
    sim.mem_bytes()
}

pub unsafe fn sift_rs_pick_sim_finish(
    sim: *mut PickSimRs,
    bt_blocks: u32,
    degree: f64,
    cost: *const BtCostsC,
    out: *mut PickSimResultC,
) {
    unsafe {
        let Some(s) = sift_pg_base::guard::take_raw_box(sim) else {
            return;
        };
        let c = &*cost;
        let res = s.finish(bt_blocks, degree, c.seq_us, c.random_us);
        *out = PickSimResultC {
            entries: res.entries,
            blocks: res.blocks,
            random_reads: res.random_reads,
            reads: res.reads,
            seq_blocks: res.seq_blocks,
            btree_us: res.btree_us,
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub fn sift_rs_bld_price_files(
    entries: u64,
    row_bytes: f64,
    heap_blocks: f64,
    seq_blocks: f64,
    random_reads: f64,
    degree: f64,
    seq_us: f64,
    out_spool_mb: &mut f64,
    out_spool_us: &mut f64,
    out_break_even_us: &mut f64,
) {
    let (spool_mb, spool_us, break_even) = sift_f1_col::build_choose::price_files(
        entries,
        row_bytes,
        heap_blocks,
        seq_blocks,
        random_reads,
        degree,
        seq_us,
    );
    *out_spool_mb = spool_mb;
    *out_spool_us = spool_us;
    *out_break_even_us = break_even;
}

pub fn sift_rs_bld_choose_source(
    old_serves: bool,
    old_us_in: f64,
    has_btree: bool,
    btree_us_in: f64,
    heap_us_in: f64,
    no_room: bool,
) -> c_int {
    #[cfg(feature = "testing")]
    let (old_f, bt_f, mut_id) = {
        use core::sync::atomic::Ordering;
        (
            crate::build::SIFT_TEST_COL_FROM_INDEX_FORCED.load(Ordering::Relaxed),
            crate::build::sift_test_col_build_btree.load(Ordering::Relaxed) > 0,
            crate::build::sift_test_col_choose_mutant.load(Ordering::Relaxed),
        )
    };
    #[cfg(not(feature = "testing"))]
    let (old_f, bt_f, mut_id) = (false, false, 0);
    sift_f1_col::build_choose::choose_source(
        old_serves,
        old_us_in,
        has_btree,
        btree_us_in,
        heap_us_in,
        no_room,
        old_f,
        bt_f,
        mut_id,
    )
}

pub fn sift_rs_bld_new_layout_refusal(
    format_minor: c_int,
    nscope: c_int,
    nconn: c_int,
) -> *const c_char {
    if format_minor != crate::root::am::SIFT_COL_FORMAT_MINOR {
        return c"another column format minor is asked for".as_ptr();
    }
    if nscope > 0 {
        return c"the index has a scope".as_ptr();
    }
    if nconn > 0 {
        return c"the index has connections".as_ptr();
    }
    core::ptr::null()
}
