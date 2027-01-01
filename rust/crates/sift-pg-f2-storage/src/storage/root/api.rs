use crate::f2::storage::abi::base::CDictEnc;
use crate::f2::storage::abi::granule_gp::sift_cc_rs_handle;
use crate::f2::storage::abi::sift_pg_raise_status;
use crate::f2::storage::codec::cfilt::cc::sift_rs_cf_cc_filter_live;
use crate::f2::storage::codec::cfilt::types::SiftCfTest;
use crate::f2::storage::codec::granule_float::sift_rs_alp_put_bytes;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::reclaim_vec;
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
            sift_rs_cf_cc_filter_live(
                sift_cc_rs_handle(cc.cast()).cast(),
                t,
                ptr::null(),
                dense,
                &mut tag,
                &mut handled,
            )
        });
        if st != SiftStatus::Ok {
            f2e_granule_raise(st, &eb);
        }
        f2e_filter_note(tag, handled);
        handled
    }
}
pub unsafe extern "C" fn sift_alp_put(
    s: *mut sift_pg_sys::pg::StringInfoData,
    blob: *const sift_pg_sys::pg::StringInfoData,
    vals: *const f64,
    keys: *const i64,
    nn: c_int,
    npatch: u32,
) {
    unsafe {
        let si = &*blob;
        let mut ptr = ptr::null_mut();
        let mut len = 0usize;
        let mut cap = 0usize;
        sift_rs_alp_put_bytes(
            si.data.cast(),
            si.len.max(0) as usize,
            vals,
            keys,
            nn,
            npatch,
            &mut ptr,
            &mut len,
            &mut cap,
        );
        append_owned(reclaim_vec(ptr, len, cap), |bytes, err| {
            f2e_append_chunk(s.cast(), bytes.as_ptr(), bytes.len(), false, err)
        });
    }
}
unsafe extern "C" {
    fn f2e_filter_note(tag: u8, handled: bool);
}
sift_pg_base::pg_status! {
    pub(crate) fn f2e_append_chunk(dst: *mut u8, data: *const u8, len: usize, pad: bool);
}
