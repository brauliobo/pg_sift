use crate::cd::compact::{
    CSiftColDeltaBatch, CSiftColDeltaCompactPlan, CSiftColDeltaPageSource, CSiftColDeltaRemap, SiftColDeltaCarryRs,
    sift_col_delta_carry_begin, sift_col_delta_carry_free, sift_rs_col_delta_carry_end, sift_rs_col_delta_carry_feed,
};
use crate::cd::epq::CSiftColDeltaLast;
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::host::sift_col_delta_batch_free;
use crate::leaf::cd_disk::cd_disk_release_and_free;
use crate::leaf::cd_exec::{
    cd_chain_out_alloc, cd_chain_out_append_page, cd_chain_out_disk_ptr, cd_chain_out_drop, cd_chain_out_prep_feed,
    cd_chain_out_take_carry, cd_latest_of_into, cd_modify_verdict_into,
};
use core::ffi::c_void;
use core::ptr;
use sift_pg_core::sys::common::CFullTransactionId;
unsafe extern "C" fn chain_out_page_cb(ctx: *mut c_void, p: *mut CSiftColDeltaBatch) {
    unsafe {
        cd_chain_out_append_page(ctx.cast(), p);
        sift_col_delta_batch_free(p);
    }
}
pub unsafe fn sift_col_delta_chain_out_begin(
    r: *mut c_void,
    e: *const c_void,
    a: &mut CSiftColDeltaAnchor,
) -> *mut c_void {
    let mut carry_slot = ptr::null_mut();
    unsafe {
        let o = cd_chain_out_alloc(&*r.cast(), e.cast(), a, chain_out_page_cb, &mut carry_slot);
        *carry_slot = sift_col_delta_carry_begin(chain_out_page_cb, o).cast();
        o
    }
}
pub unsafe fn sift_col_delta_chain_out_feed(
    o: *mut c_void,
    p: &CSiftColDeltaCompactPlan,
    s: *const CSiftColDeltaPageSource,
    next: CFullTransactionId,
    rm: *const CSiftColDeltaRemap,
) {
    unsafe {
        let carry = cd_chain_out_prep_feed(o.cast(), (*s).npages, next).cast::<SiftColDeltaCarryRs>();
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            sift_rs_col_delta_carry_feed(&mut *carry, p, &*s, next.value, rm)
        });
    }
}
pub unsafe fn sift_col_delta_chain_out_seal(o: *mut c_void) {
    unsafe {
        let carry = cd_chain_out_take_carry(o.cast()).cast::<SiftColDeltaCarryRs>();
        if !carry.is_null() {
            crate::common::tbl_pg_void(ptr::null_mut(), || sift_rs_col_delta_carry_end(carry));
        }
    }
}
pub unsafe fn sift_col_delta_chain_out_free(o: *mut c_void) {
    unsafe {
        let carry = cd_chain_out_take_carry(o.cast()).cast::<SiftColDeltaCarryRs>();
        if !carry.is_null() {
            sift_col_delta_carry_free(carry);
        }
        cd_chain_out_drop(o.cast());
    }
}
pub unsafe fn sift_col_delta_chain_out_disk(o: *mut c_void) -> *mut c_void {
    unsafe { cd_chain_out_disk_ptr(o.cast()).cast() }
}
pub unsafe fn sift_col_delta_disk_abort(d: *mut c_void) {
    if !d.is_null() {
        unsafe { cd_disk_release_and_free(d.cast(), true) };
    }
}
pub unsafe fn sift_col_delta_disk_finish(d: *mut c_void) {
    if !d.is_null() {
        unsafe { cd_disk_release_and_free(d.cast(), false) };
    }
}
pub unsafe fn sift_col_delta_latest_of(r: *mut c_void, l: *const c_void, t: u64) -> CSiftColDeltaLast {
    let mut last = CSiftColDeltaLast { found: false, xid: 0, cid: 0 };
    unsafe { cd_latest_of_into(r.cast(), l.cast(), t, &mut last) };
    last
}
pub unsafe fn sift_tbl_cd_modify_verdict_into(
    r: *mut c_void,
    l: *const c_void,
    t: u64,
    c: u32,
    s: *mut c_void,
    out: *mut c_void,
) {
    unsafe {
        let last = sift_col_delta_latest_of(r, l, t);
        cd_modify_verdict_into(r.cast(), l.cast(), t, c, s.cast(), &last, out.cast());
    }
}
