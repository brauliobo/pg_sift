use crate::common::cstr_str;
use core::ffi::{c_char, c_int, c_void};
use sift_pg_base::guard::opt_slice_mut;
use sift_table_am::cache_util_engine::{
    F2OrphanBatch, classify_alter_index_opt, granule_holds_all_tids, mark_dense_vblock_seen,
    vm_clear_ranges_page_batches, vm_clear_ranges_stripe_mask,
};
use sift_table_am::vm_plan::{SIFT_TBL_OFFMASK_WORDS, SIFT_VM_WORDS_PER_PAGE};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CClearRange {
    pub lo: u32,
    pub hi: u32,
}
pub unsafe fn sift_rs_f2_dense_vblock_mark(
    tid_min: u64,
    tid_max: u64,
    nrows: u16,
    vb: u32,
    seen: *mut u64,
) -> bool {
    if !granule_holds_all_tids(tid_min, tid_max, nrows) {
        return false;
    }
    if !seen.is_null() {
        let mut arr = [0u64; SIFT_TBL_OFFMASK_WORDS];
        let out = unsafe { opt_slice_mut(seen, SIFT_TBL_OFFMASK_WORDS) };
        arr.copy_from_slice(out);
        mark_dense_vblock_seen(tid_min, tid_max, vb, &mut arr);
        out.copy_from_slice(&arr);
    }
    true
}
pub fn sift_rs_f2_orphan_batch_new(limit: u64) -> *mut c_void {
    Box::into_raw(Box::new(F2OrphanBatch::new(limit))).cast::<c_void>()
}
pub unsafe fn sift_rs_f2_orphan_batch_take(
    b: *mut c_void,
    tid: u64,
    deferred_out: *mut bool,
) -> bool {
    unsafe {
        if b.is_null() {
            return true;
        }
        let ob = &mut *b.cast::<F2OrphanBatch>();
        let ok = ob.take(tid);
        sift_pg_base::guard::write_opt(deferred_out, ob.deferred);
        ok
    }
}
pub unsafe fn sift_rs_f2_orphan_batch_free(b: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(b.cast::<F2OrphanBatch>()) };
}
pub fn sift_rs_f2_vm_clear_stripes(ranges: &[CClearRange]) -> u32 {
    let rs = ranges;
    let pairs: Vec<(u32, u32)> = rs.iter().map(|r| (r.lo, r.hi)).collect();
    vm_clear_ranges_stripe_mask(&pairs)
}
pub unsafe fn sift_rs_f2_vm_clear_pages(
    ranges: &[CClearRange],
    apply_cb: Option<unsafe fn(*mut c_void, u64, *const u64) -> bool>,
    ctx: *mut c_void,
) {
    unsafe {
        let rs = ranges;
        let pairs: Vec<(u32, u32)> = rs.iter().map(|r| (r.lo, r.hi)).collect();
        let batches = vm_clear_ranges_page_batches(&pairs);
        if let Some(cb) = apply_cb {
            for (base, words) in batches {
                let _: [u64; SIFT_VM_WORDS_PER_PAGE] = words;
                if !cb(ctx, base, words.as_ptr()) {
                    break;
                }
            }
        }
    }
}
pub unsafe fn classify_idx_opt_raw(
    name: *const c_char,
    arg_val: *const c_char,
    is_maint: bool,
    tuning: &mut bool,
    rebind: &mut bool,
    sdef: &mut bool,
    track_lock: &mut c_int,
) {
    unsafe {
        let nm = cstr_str(name);
        let arg = if arg_val.is_null() {
            None
        } else {
            Some(cstr_str(arg_val))
        };
        let ev = classify_alter_index_opt(nm, arg, is_maint);
        if ev.is_maint {
            return;
        }
        *tuning = false;
        *rebind |= ev.sets_rebind;
        *sdef |= ev.sets_def;
        if ev.track_changes_lock != 0 {
            *track_lock = ev.track_changes_lock;
        }
    }
}
