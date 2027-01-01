use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::pg::McxtOps as _;
sift_pg_base::pg_status! {
    pub fn sift_pg_f2store_col_meta_read_tail_inline(p_0: *mut sift_abi::HostRel, p_1: *mut *mut c_void, p_2: *mut core::ffi::c_char, u_0: u64, u_1: *mut u64, u_2: *mut u64, u_3: *mut u64, u_4: *mut u64, u_5: *mut u64, u_6: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, s_1: *mut i32);
    pub fn sift_pg_f2store_col_meta_read_tail(p_0: *mut sift_abi::HostRel, p_2: *mut core::ffi::c_char, u_0: u64, u_1: *mut u64, u_2: *mut u64, u_3: *mut u64, u_4: *mut u64, u_5: *mut u64, u_6: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32);
    pub fn sift_pg_f2store_col_meta_read_inline(p_0: *mut sift_abi::HostRel, p_1: *mut *mut c_void, u_2: *mut u64, u_3: *mut u64, u_4: *mut u64, u_5: *mut u64, u_6: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, s_1: *mut i32);
    pub fn sift_pg_f2store_derived_meta_has_dir(p_1: *mut c_void, b_0: *mut bool);
}
leaf_try!(ColDeltaPatchesOf, |r| crate::manifest::col_delta_overlay::iter::sift_col_delta_patches_of(
    r.arg0.cast(),
    r.arg1.cast(),
    r.index1 as i16
));
leaf_try!(F2DecodeKeyp, |r| {
    let p = r.arg0;
    r.arg0 = crate::storage::root::view::sift_f2_decode_keyp(&*p.cast(), r.index1, r.index2).cast();
});
leaf_try!(F2DecodePayloads, |r| crate::storage::root::view::sift_f2_decode_payloads(
    &*r.arg0.cast(),
    r.index1,
    &mut *r.arg1.cast()
));
leaf_try!(F2DecodeView, |r| {
    let dst = r.arg3;
    core::ptr::write(
        dst.cast(),
        crate::storage::root::view::sift_f2_decode_view(
            r.arg0.cast(),
            r.arg1.cast(),
            r.index1,
            r.index2,
            r.flag0,
            r.arg2,
            r.index3,
        ),
    );
});
leaf_try!(F2PinZones, |r| r.arg0 =
    crate::storage::root::trampolines::sift_f2_pin_zones(&*r.arg0, &*r.arg1.cast(), r.index0)
        .cast::<sift_abi::HostRel>()
        .cast_mut());
leaf_try!(F2SlabView, |r| r.arg0 = crate::storage::root::scan::slab_view::sift_f2_slab_view(
    &*(r.arg0),
    &*r.arg1.cast(),
    &*r.arg2.cast(),
    sift_pg_base::pg::McxtRef::from_raw(r.arg3)
)
.map_or(core::ptr::null(), core::ptr::from_ref)
.cast::<sift_abi::HostRel>()
.cast_mut());
leaf_try!(L0SlabRows, |r| r.value0 = crate::storage::l0::ops::slab::sift_l0_slab_rows(
    sift_pg_base::pg::held(r.arg0),
    i64::from(r.index0) as u64,
    r.oid1
));
leaf_try!(PartGranuleDir, |r| r.arg0 = crate::storage::abi::sift_part_granule_dir(&*r.arg0, r.arg1.cast()).cast());
leaf_try!(PartReadSectionBytes, |r| crate::storage::part::base::api::sift_part_read_section_bytes(
    r.arg0,
    r.arg1.cast(),
    r.arg2.cast(),
    r.value0,
    r.value1,
    r.arg3.cast()
));
leaf_try!(PartSection, |r| {
    let p = r.arg0;
    r.arg0 = crate::storage::part::base::api::sift_part_section(p.cast(), r.oid1 as u16).cast::<c_void>().cast_mut();
});
leaf_try!(PlanCacheGet, |r| r.arg0 =
    crate::storage::root::cache::sift_plan_cache_get(r.arg0, r.arg1).cast::<sift_abi::HostRel>().cast_mut());
leaf_try!(F2ExcHas, |r| r.flag0 =
    crate::storage::part::pin_scan::sift_f2_exc_has(r.arg0.cast(), r.index0, r.oid1, r.index1));
