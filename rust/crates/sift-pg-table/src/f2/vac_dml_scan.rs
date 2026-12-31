use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_am::vac_order::SIFT_VAC_BOUND_BYTES;
use sift_table_am::vac_runs_engine::{
    F2ParImageQueue, F2PathReadyRegistry, F2ValidateBitmap, increment_bound_key, sel_popcount, tags_has_wide_blob,
};
sift_pg_base::pg_backend_local! {
    static F2_PAR_IMAGES: RefCell<F2ParImageQueue> = RefCell::new(F2ParImageQueue::default());
    static F2_PATH_READY: RefCell<F2PathReadyRegistry> = RefCell::new(F2PathReadyRegistry::default());
}
pub unsafe fn sift_rs_f2_bound_key_inc(key: *mut u8) -> bool {
    if key.is_null() {
        return false;
    }
    let s = unsafe { opt_slice_mut(key, SIFT_VAC_BOUND_BYTES) };
    let mut arr = [0u8; SIFT_VAC_BOUND_BYTES];
    arr.copy_from_slice(s);
    let ok = increment_bound_key(&mut arr);
    s.copy_from_slice(&arr);
    ok
}
pub unsafe fn sift_rs_f2_val_bmp_new(nb: u64, budget_bytes: usize, step_out: *mut u64) -> *mut F2ValidateBitmap {
    let bmp = F2ValidateBitmap::new(nb, budget_bytes);
    unsafe { sift_pg_base::guard::write_opt(step_out, bmp.step) };
    Box::into_raw(Box::new(bmp))
}
pub unsafe fn sift_rs_f2_val_bmp_clear(bmp: *mut F2ValidateBitmap) {
    if !bmp.is_null() {
        unsafe { &mut *bmp }.clear();
    }
}
pub unsafe fn sift_rs_f2_val_bmp_mark(bmp: *mut F2ValidateBitmap, blk: u32, off: u16, from_blk: u64) {
    if !bmp.is_null() {
        unsafe { &mut *bmp }.mark(blk, off, from_blk);
    }
}
pub unsafe fn sift_rs_f2_val_bmp_test(bmp: *const F2ValidateBitmap, blk: u32, off: u16, from_blk: u64) -> bool {
    if bmp.is_null() {
        return false;
    }
    unsafe { &*bmp }.is_set(blk, off, from_blk)
}
pub unsafe fn sift_rs_f2_val_bmp_free(bmp: *mut F2ValidateBitmap) {
    unsafe { sift_pg_base::guard::drop_raw_box(bmp) };
}
pub fn sift_rs_f2_par_img_push(relid: u32, subid: u32, ptr: *mut u8) {
    F2_PAR_IMAGES.with(|q| q.borrow_mut().push(relid, subid, ptr as usize));
}
pub fn sift_rs_f2_par_img_take(relid: u32) -> *mut c_void {
    (F2_PAR_IMAGES.with(|q| q.borrow_mut().take_rel(relid).map_or(ptr::null_mut(), |p| p as *mut u8))).cast()
}
pub fn sift_rs_f2_par_img_clear() {
    F2_PAR_IMAGES.with(|q| q.borrow_mut().clear());
}
pub unsafe fn sift_rs_f2_par_img_subxact(
    is_commit: bool,
    subid: u32,
    parent: u32,
    free_cb: Option<unsafe fn(*mut c_void)>,
) {
    let aborted = F2_PAR_IMAGES.with(|q| q.borrow_mut().on_subxact(is_commit, subid, parent));
    if let Some(cb) = free_cb {
        for p in aborted {
            unsafe { cb((p as *mut u8).cast()) };
        }
    }
}
pub unsafe fn sift_rs_f2_tags_has_wide(tags: *const u8, nrows: u16) -> bool {
    if tags.is_null() {
        return false;
    }
    tags_has_wide_blob(unsafe { opt_slice(tags, usize::from(nrows)) })
}
pub unsafe fn sift_rs_f2_sel_popcount(sel: *const u64, nrows: u16) -> u16 {
    if sel.is_null() {
        return 0;
    }
    let nw = usize::from(nrows).div_ceil(64);
    sel_popcount(unsafe { opt_slice(sel, nw) }, nrows)
}
pub fn sift_rs_f2_path_ready_has(store: *const crate::types::CSiftF2Store, gen_id: u64) -> bool {
    F2_PATH_READY.with(|r| r.borrow().contains(store as usize, gen_id))
}
pub fn sift_rs_f2_path_ready_put(store: *const crate::types::CSiftF2Store, gen_id: u64) {
    F2_PATH_READY.with(|r| r.borrow_mut().insert(store as usize, gen_id));
}
pub extern "C" fn sift_rs_f2_path_ready_drop(store: *mut c_void) {
    F2_PATH_READY.with(|r| r.borrow_mut().drop_store(store as usize));
}
