//! Direct C-ABI export of `sift_col_v2_ops` (replaces `src/col/f2/ops.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::f2_fsm_manifest_ffi::core_walk_meta_ffi::sift_f2_ambuildphasename;
use crate::r3_f2_gp_ffi::l0_ffi::stage_api::sift_stage_flush_all;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_FORMAT2_MAJOR;
const SIFT_F2_PHASE_SAMPLE: i64 = 10;
const SIFT_SQL_CHOICES: c_int = 16;

/// C-ABI mirror of `SiftColFormatOps` (`src/col/am/format_ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColFormatOps {
    pub major: u16,
    pub _pad0: [u8; 6],
    pub name: *const c_char,
    pub first_build_phase: i64,
    pub max_leaves: unsafe extern "C" fn() -> c_int,
    pub infer_paths: bool,
    pub _pad1: [u8; 7],
    pub derived_leaves: *const c_void,
    pub init_rel: *const c_void,
    pub stored_layout: *const c_void,
    pub rekey_layout: *const c_void,
    pub take_leaves: *const c_void,
    pub alter_check: *const c_void,
    pub check_build_features: *const c_void,
    pub ambuild: *const c_void,
    pub ambuildempty: *const c_void,
    pub ambuildphasename: *const c_void,
    pub aminsert: *const c_void,
    pub ambulkdelete: *const c_void,
    pub amvacuumcleanup: *const c_void,
    pub amcostestimate: *const c_void,
    pub ambeginscan: *const c_void,
    pub amrescan: *const c_void,
    pub amgetbitmap: *const c_void,
    pub amgettuple: *const c_void,
    pub amendscan: *const c_void,
    pub amcanreturn: *const c_void,
    pub ammarkpos: *const c_void,
    pub amrestrpos: *const c_void,
    pub flush_held: unsafe extern "C" fn(),
    pub track_trigger: *const c_void,
    pub track_reconcile: *const c_void,
    pub tracks_addresses: bool,
    pub _pad2: [u8; 7],
    pub deletes_heard: *const c_void,
    pub sql: unsafe extern "C" fn(c_int, *mut c_void) -> usize,
    pub journal: *const c_void,
    pub check: *const c_void,
}

// SAFETY: `sift_col_v2_ops` is an immutable static dispatch table of C function and data pointers.
unsafe impl Sync for CSiftColFormatOps {}

use crate::f2::storage::compat::f2d_storage_ffi::f2_journal_ffi::sift_f2_journal_flush;
use crate::f2::storage::compat::f2d_storage_ffi::f2_root_dml_ffi::track::{
    sift_f2_deletes_heard, sift_f2_track_reconcile, sift_f2_track_trigger,
};
use crate::f2::storage::compat::f2d_storage_ffi::f2_root_dml_ffi::write::{
    sift_f2_ambulkdelete, sift_f2_aminsert, sift_f2_amvacuumcleanup,
};
use crate::f2::storage::compat::f2d_storage_ffi::f2_root_maint_ffi::maint::{
    sift_col_v2_sql, sift_f2_check,
};
use crate::f2::storage::compat::f2d_storage_ffi::f2_root_plan_ffi::cost::sift_f2_amcostestimate;
use crate::f2::storage::compat::f2d_storage_ffi::f2_root_rel_ffi::rel_ops::{
    sift_f2_alter_check, sift_f2_init_rel, sift_f2_max_leaves, sift_f2_rekey_layout,
    sift_f2_stored_layout, sift_f2_take_leaves,
};

unsafe extern "C" fn sift_f2_ambuild(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
) -> *mut c_void {
    unsafe {
        crate::r3_f2_gp_ffi::build_ffi::build::build_exports::sift_f2_ambuild(heap, index, info)
            .cast()
    }
}

unsafe extern "C" fn sift_f2_ambuildempty(index: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::build_ffi::build::build_exports::sift_f2_ambuildempty(index) };
}

use crate::r3_f2as_ffi::migrated_ord_ops::sift_f2_amcanreturn;
use crate::r3_f2as_ffi::trampolines::{
    sift_f2_ambeginscan, sift_f2_amendscan, sift_f2_amgetbitmap, sift_f2_amrescan,
    sift_f2_ord_gettuple, sift_f2_ord_markpos, sift_f2_ord_restrpos,
};

unsafe extern "C" {
    fn sift_f2_index_choices(fcinfo: *mut c_void) -> usize;
    static sift_f2_journal_ops: c_void;
}

unsafe extern "C" fn f2_flush_held() {
    // SAFETY: invokes C flush hooks with zero live `Drop` locals.
    unsafe {
        sift_stage_flush_all();
        sift_f2_journal_flush();
    }
}

unsafe extern "C" fn f2_sql(fn_id: c_int, fcinfo: *mut c_void) -> usize {
    // SAFETY: dispatches SQL handler with zero live `Drop` locals.
    unsafe {
        if fn_id == SIFT_SQL_CHOICES {
            sift_f2_index_choices(fcinfo)
        } else {
            sift_col_v2_sql(fn_id, fcinfo)
        }
    }
}

/// Exported Format 2 column AM ops table (`sift_col_v2_ops`).
#[unsafe(no_mangle)]
pub static sift_col_v2_ops: CSiftColFormatOps = CSiftColFormatOps {
    major: SIFT_FORMAT2_MAJOR,
    _pad0: [0; 6],
    name: c"f2".as_ptr(),
    first_build_phase: SIFT_F2_PHASE_SAMPLE,
    max_leaves: sift_f2_max_leaves,
    infer_paths: true,
    _pad1: [0; 7],
    derived_leaves: ptr::null(),
    init_rel: sift_f2_init_rel as *const c_void,
    stored_layout: sift_f2_stored_layout as *const c_void,
    rekey_layout: sift_f2_rekey_layout as *const c_void,
    take_leaves: sift_f2_take_leaves as *const c_void,
    alter_check: sift_f2_alter_check as *const c_void,
    check_build_features: ptr::null(),
    ambuild: sift_f2_ambuild as *const c_void,
    ambuildempty: sift_f2_ambuildempty as *const c_void,
    ambuildphasename: sift_f2_ambuildphasename as *const c_void,
    aminsert: sift_f2_aminsert as *const c_void,
    ambulkdelete: sift_f2_ambulkdelete as *const c_void,
    amvacuumcleanup: sift_f2_amvacuumcleanup as *const c_void,
    amcostestimate: sift_f2_amcostestimate as *const c_void,
    ambeginscan: sift_f2_ambeginscan as *const c_void,
    amrescan: sift_f2_amrescan as *const c_void,
    amgetbitmap: sift_f2_amgetbitmap as *const c_void,
    amgettuple: sift_f2_ord_gettuple as *const c_void,
    amendscan: sift_f2_amendscan as *const c_void,
    amcanreturn: sift_f2_amcanreturn as *const c_void,
    ammarkpos: sift_f2_ord_markpos as *const c_void,
    amrestrpos: sift_f2_ord_restrpos as *const c_void,
    flush_held: f2_flush_held,
    track_trigger: sift_f2_track_trigger as *const c_void,
    track_reconcile: sift_f2_track_reconcile as *const c_void,
    tracks_addresses: true,
    _pad2: [0; 7],
    deletes_heard: sift_f2_deletes_heard as *const c_void,
    sql: f2_sql,
    journal: &raw const sift_f2_journal_ops,
    check: sift_f2_check as *const c_void,
};
