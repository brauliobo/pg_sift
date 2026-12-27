use crate::common::cstr_str;
use core::ffi::{c_char, c_int, c_void};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_am::cache_util_engine::{
    F2OrphanBatch, F2RowIndex, classify_alter_index_opt, granule_holds_all_tids,
    mark_dense_vblock_seen, vm_clear_ranges_page_batches, vm_clear_ranges_stripe_mask,
};
use sift_table_am::vm_plan::{SIFT_TBL_OFFMASK_WORDS, SIFT_VM_WORDS_PER_PAGE};
use sift_table_f2::pending_probe::{PageFault, PendDelRec, PendingProbe, Step};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CClearRange {
    pub lo: u32,
    pub hi: u32,
}
const PROBE_FOUND: c_int = 0;
const PROBE_DONE: c_int = -1;
const PROBE_LOAD: c_int = -2;
pub extern "C" fn sift_rs_pend_probe_new() -> *mut PendingProbe {
    Box::into_raw(Box::new(PendingProbe::default()))
}
pub unsafe extern "C" fn sift_rs_pend_probe_free(probe: *mut PendingProbe) {
    drop(unsafe { Box::from_raw(probe) });
}
pub unsafe extern "C" fn sift_rs_pend_probe_page(
    probe: *mut PendingProbe,
    blk: u32,
    recs: *const PendDelRec,
    held: usize,
    nrecs: u16,
) -> *const c_char {
    let (probe, recs) = unsafe { (&mut *probe, opt_slice(recs, held)) };
    let why = match probe.push_page(blk, recs, nrecs) {
        Ok(()) => return core::ptr::null(),
        Err(PageFault::Pair) => c"Invalid pending delete pair",
        Err(PageFault::Run) => c"Invalid pending delete run",
        Err(PageFault::Count) => c"Invalid pending delete count",
    };
    why.as_ptr()
}
pub unsafe extern "C" fn sift_rs_pend_probe_seal(probe: *mut PendingProbe, reverse: bool) {
    unsafe { &mut *probe }.seal(reverse);
}
pub unsafe extern "C" fn sift_rs_pend_probe_start(probe: *mut PendingProbe, tid: u64) {
    unsafe { &mut *probe }.start(tid);
}
pub unsafe extern "C" fn sift_rs_pend_probe_step(
    probe: *mut PendingProbe,
    pair: *mut PendDelRec,
    count: *mut c_int,
    blk: *mut u32,
    held: *mut usize,
) -> c_int {
    unsafe {
        let (probe, pair) = (&mut *probe, opt_slice_mut(pair, 2));
        match probe.step() {
            Step::Found {
                pair: found,
                count: n,
            } => {
                pair.copy_from_slice(&found);
                *count = n as c_int;
                PROBE_FOUND
            }
            Step::Load { blk: b, held: h } => {
                (*blk, *held) = (b, usize::from(h));
                PROBE_LOAD
            }
            Step::Done => PROBE_DONE,
        }
    }
}
pub unsafe extern "C" fn sift_rs_pend_probe_load(
    probe: *mut PendingProbe,
    recs: *const PendDelRec,
    held: usize,
) {
    let (probe, recs) = unsafe { (&mut *probe, opt_slice(recs, held)) };
    probe.load(recs);
}
pub extern "C" fn sift_rs_f2_rowix_new() -> *mut c_void {
    Box::into_raw(Box::new(F2RowIndex::default())).cast::<c_void>()
}
pub unsafe extern "C" fn sift_rs_f2_rowix_free(ix: *mut c_void) {
    if !ix.is_null() {
        let _ = unsafe { Box::from_raw(ix.cast::<F2RowIndex>()) };
    }
}
pub unsafe extern "C" fn sift_rs_f2_rowix_push(ix: *mut c_void, key: u64, idx: c_int, skip: bool) {
    if ix.is_null() {
        return;
    }
    let r = unsafe { &mut *ix.cast::<F2RowIndex>() };
    if skip {
        r.push_skipped(idx);
    } else {
        r.push(key, idx);
    }
}
pub unsafe extern "C" fn sift_rs_f2_rowix_newest(ix: *const c_void, key: u64) -> c_int {
    if ix.is_null() {
        return -1;
    }
    unsafe { &*ix.cast::<F2RowIndex>() }.newest(key)
}
pub unsafe extern "C" fn sift_rs_f2_rowix_prev(ix: *const c_void, idx: c_int) -> c_int {
    if ix.is_null() {
        return -1;
    }
    unsafe { &*ix.cast::<F2RowIndex>() }.prev(idx)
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
    if !b.is_null() {
        let _ = unsafe { Box::from_raw(b.cast::<F2OrphanBatch>()) };
    }
}
pub unsafe fn sift_rs_f2_vm_clear_stripes(ranges: *const CClearRange, n: c_int) -> u32 {
    let rs = unsafe { opt_slice(ranges, n.max(0) as usize) };
    let pairs: Vec<(u32, u32)> = rs.iter().map(|r| (r.lo, r.hi)).collect();
    vm_clear_ranges_stripe_mask(&pairs)
}
pub unsafe fn sift_rs_f2_vm_clear_pages(
    ranges: *const CClearRange,
    n: c_int,
    apply_cb: Option<unsafe extern "C" fn(*mut c_void, u64, *const u64) -> bool>,
    ctx: *mut c_void,
) {
    unsafe {
        let rs = opt_slice(ranges, n.max(0) as usize);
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
#[allow(clippy::too_many_arguments)]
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
