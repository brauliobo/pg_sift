use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_int, c_void};
use sift_agg_exec::star_lazy_index::{lazy_const_op_matches, match_index_keys_at};
pub struct SiftRsStarLazyMatchIndexKeysAtArgs {
    pub indnkeyatts: c_int,
    pub offset: c_int,
    pub nkeys: c_int,
    pub indkey: *const i16,
    pub indcollation: *const u32,
    pub key_attnum: *const i16,
    pub key_typid: *const u32,
    pub key_coll: *const u32,
    pub idx_col_out: *mut i16,
    pub eq_proc_out: *mut u32,
    pub resolve_eq_cb: Option<unsafe fn(*mut c_void, c_int, u32) -> u32>,
    pub cb_ctx: *mut c_void,
}
impl core::fmt::Debug for SiftRsStarLazyMatchIndexKeysAtArgs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsStarLazyMatchIndexKeysAtArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_star_lazy_match_index_keys_at(
    SiftRsStarLazyMatchIndexKeysAtArgs {
        indnkeyatts,
        offset,
        nkeys,
        indkey,
        indcollation,
        key_attnum,
        key_typid,
        key_coll,
        idx_col_out,
        eq_proc_out,
        resolve_eq_cb,
        cb_ctx,
    }: SiftRsStarLazyMatchIndexKeysAtArgs,
) -> bool {
    let Some(cb) = resolve_eq_cb else {
        return false;
    };
    if indnkeyatts < 0 || offset < 0 || nkeys < 0 {
        return false;
    }
    let (na, off, nk) = (indnkeyatts as usize, offset as usize, nkeys as usize);
    unsafe {
        match_index_keys_at(
            na,
            off,
            opt_slice(indkey, na),
            opt_slice(indcollation, na),
            opt_slice(key_attnum, nk),
            opt_slice(key_typid, nk),
            opt_slice(key_coll, nk),
            opt_slice_mut(idx_col_out, nk),
            opt_slice_mut(eq_proc_out, nk),
            |ic, typid| cb(cb_ctx, ic as i32, typid),
        )
    }
}
pub fn sift_rs_star_lazy_const_op_ok(
    opno: u32,
    strategy: c_int,
    bt_equal_strategy: c_int,
    indcollation: u32,
    op_inputcollid: u32,
    opcode: u32,
) -> bool {
    lazy_const_op_matches(
        opno,
        strategy,
        bt_equal_strategy,
        indcollation,
        op_inputcollid,
        opcode,
    )
}
