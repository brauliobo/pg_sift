use crate::f2::storage::abi::base::CDictEnc;
use crate::f2::storage::abi::sift_pg_raise_status;
use crate::f2::storage::codec::cfilt::cc::sift_rs_cf_cc_filter_live;
use crate::f2::storage::codec::cfilt::types::SiftCfTest;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
#[repr(C)]
#[derive(Debug)]
pub struct CSiftChunkOpts {
    pub tier: c_int,
    pub alg: c_int,
    pub dict: *const CDictEnc,
    pub fsst: *const c_void,
    pub cdict: *const sift_abi::handles::ZstdCDict,
    pub framed: bool,
    pub framed_large: bool,
}
unsafe extern "C" {
    fn f2e_granule_raise(st: SiftStatus, eb: *const SiftErrBuf) -> !;
}
#[inline]
pub(crate) fn check_granule_st(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        unsafe { f2e_granule_raise(st, eb) };
    }
}
#[inline]
pub(crate) fn check_pg_st(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        unsafe { sift_pg_raise_status(ptr::null_mut(), st, eb) };
    }
}
pub(super) fn append_owned(bytes: Vec<u8>, append: impl FnOnce(&[u8], &mut SiftErrBuf) -> SiftStatus) {
    if bytes.is_empty() {
        return;
    }
    let mut eb = SiftErrBuf::default();
    let st = append(&bytes, &mut eb);
    drop(bytes);
    check_pg_st(st, &eb);
}
pub unsafe extern "C" fn sift_cf_cc_filter(
    cc: *const sift_abi::handles::SiftCc,
    t: *const SiftCfTest,
    dense: *mut u64,
) -> bool {
    unsafe {
        let mut tag = 0u8;
        let mut handled = false;
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || {
            let handle = (crate::host::bindings().runtime.sift_cc_rs_handle)(cc.as_ref())
                .ok_or_else(|| crate::storage::common::corrupt_data("null cfilt chunk"))?;
            (tag, handled) = sift_rs_cf_cc_filter_live(
                handle,
                t.as_ref(),
                sift_pg_base::guard::opt_slice_mut(dense, handle.filter_words()),
            )?;
            Ok(())
        });
        if st != SiftStatus::Ok {
            f2e_granule_raise(st, &eb);
        }
        f2e_filter_note(tag, handled);
        handled
    }
}
unsafe extern "C" {
    fn f2e_filter_note(tag: u8, handled: bool);
}
sift_pg_base::pg_status! {
    pub(crate) fn f2e_append_chunk(dst: *mut u8, data: *const u8, len: usize, pad: bool);
}
