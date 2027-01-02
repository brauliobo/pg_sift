//! Format 1 table AM routine & slot operations, ported from `postgres/am/table/leaf.c`.

use crate::dml::am_slot::{
    sift_rs_f1_slot_clear, sift_rs_f1_slot_cpy, sift_rs_f1_slot_getsomeattrs, sift_rs_f1_slot_getsysattr,
    sift_rs_f1_slot_htup, sift_rs_f1_slot_is_curr, sift_rs_f1_slot_mat, sift_rs_f1_slot_release,
};
use core::ffi::c_int;
use sift_abi::HostSlot;
use sift_pg_sys::pg::{self, Datum, HeapTuple, Relation, TableAmRoutine, TupleTableSlot, TupleTableSlotOps};
use std::sync::OnceLock;

unsafe extern "C" {
    fn sift_tbl_f1_cost_init();
}

static F1_SLOT_OPS: OnceLock<usize> = OnceLock::new();

unsafe extern "C-unwind" fn f1_slot_release(sl: *mut TupleTableSlot) {
    unsafe { sift_rs_f1_slot_release(&mut *sl.cast::<HostSlot>()) };
}
unsafe extern "C-unwind" fn f1_slot_clear(sl: *mut TupleTableSlot) {
    unsafe { sift_rs_f1_slot_clear(&mut *sl.cast::<HostSlot>()) };
}
unsafe extern "C-unwind" fn f1_slot_getsomeattrs(sl: *mut TupleTableSlot, natts: c_int) {
    unsafe { sift_rs_f1_slot_getsomeattrs(&mut *sl.cast::<HostSlot>(), natts) };
}
unsafe extern "C-unwind" fn f1_slot_getsysattr(sl: *mut TupleTableSlot, attnum: c_int, isnull: *mut bool) -> Datum {
    unsafe { sift_rs_f1_slot_getsysattr(&mut *sl.cast::<HostSlot>(), attnum, &mut *isnull.cast()) }
}
unsafe extern "C-unwind" fn f1_slot_is_curr(sl: *mut TupleTableSlot) -> bool {
    unsafe { sift_rs_f1_slot_is_curr(&mut *sl.cast::<HostSlot>()) }
}
unsafe extern "C-unwind" fn f1_slot_mat(sl: *mut TupleTableSlot) {
    unsafe { sift_rs_f1_slot_mat(&mut *sl.cast::<HostSlot>()) };
}
unsafe extern "C-unwind" fn f1_slot_cpy(dst: *mut TupleTableSlot, src: *mut TupleTableSlot) {
    unsafe { sift_rs_f1_slot_cpy(&mut *dst.cast::<HostSlot>(), &mut *src.cast::<HostSlot>()) };
}
unsafe extern "C-unwind" fn f1_slot_htup(sl: *mut TupleTableSlot) -> HeapTuple {
    unsafe { sift_rs_f1_slot_htup(&mut *sl.cast::<HostSlot>()) }
}

/// Returns the Format 1 table `TupleTableSlotOps`, initializing it on first use.
pub fn sift_tbl_slot_ops() -> &'static TupleTableSlotOps {
    let ptr = *F1_SLOT_OPS.get_or_init(|| unsafe {
        let mut ops = pg::TTSOpsVirtual;
        ops.base_slot_size = pg::SIFT_F1_TBL_SLOT_SIZE;
        ops.release = Some(f1_slot_release);
        ops.clear = Some(f1_slot_clear);
        ops.getsomeattrs = Some(f1_slot_getsomeattrs);
        ops.getsysattr = Some(f1_slot_getsysattr);
        ops.is_current_xact_tuple = Some(f1_slot_is_curr);
        ops.materialize = Some(f1_slot_mat);
        ops.copyslot = Some(f1_slot_cpy);
        ops.copy_heap_tuple = Some(f1_slot_htup);
        sift_pg_sys::version::f1_slot_ops_set_mtup(&mut ops);
        Box::into_raw(Box::new(ops)) as usize
    });
    unsafe { &*(ptr as *const TupleTableSlotOps) }
}

unsafe extern "C-unwind" fn f1_slot_cbs(_rel: Relation) -> *const TupleTableSlotOps {
    sift_tbl_slot_ops()
}

/// Initializes Format 1 table slot operations and cost hooks (called from `postgres/am/table/dml.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_f1_init() {
    let _ = sift_tbl_slot_ops();
    unsafe { sift_tbl_f1_cost_init() };
}

/// Format 1 `TableAmRoutine` table.
#[repr(transparent)]
#[derive(Debug)]
pub struct SyncF1Tam(pub TableAmRoutine);
// SAFETY: `TableAmRoutine` holds only constant function pointers and a `NodeTag`.
unsafe impl Sync for SyncF1Tam {}

pub static SIFT_TBL_F1_METHODS: SyncF1Tam = SyncF1Tam(sift_pg_sys::version::build_f1_tam_routine(f1_slot_cbs));
