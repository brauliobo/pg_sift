use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::maint_common_consts::{
    SIFT_F21_PREAGG_GRANULE_DIR, SIFT_F23_DERIVED_DIR_V3, SIFT_F25_DERIVED_EPOCH_TREE,
};
use sift_pg_base::pg::McxtOps as _;

#[inline]
unsafe fn write_meta_fields(
    m: &sift_f2_manifest::wire::SiftColMetaPageData,
    u_2: *mut u64,
    u_3: *mut u64,
    u_4: *mut u64,
    u_5: *mut u64,
    u_6: *mut u64,
    w_0: *mut u32,
    w_1: *mut u32,
    w_2: *mut u32,
) {
    unsafe {
        *u_2 = m.common.compat_flags;
        *u_3 = m.manifest_version;
        *u_4 = m.total_rows;
        *u_5 = m.total_dead;
        *u_6 = m.total_bytes;
        *w_0 = u32::from(m.common.format_minor);
        *w_1 = m.nscopes;
        *w_2 = m.npartitions;
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_pg_f2store_col_meta_read_tail_inline(
    p_0: *mut sift_abi::HostRel,
    p_1: *mut *mut c_void,
    p_2: *mut core::ffi::c_char,
    u_0: u64,
    u_1: *mut u64,
    u_2: *mut u64,
    u_3: *mut u64,
    u_4: *mut u64,
    u_5: *mut u64,
    u_6: *mut u64,
    w_0: *mut u32,
    w_1: *mut u32,
    w_2: *mut u32,
    s_1: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            let mut tail_len = 0usize;
            let m = crate::storage::meta::plan::sift_col_meta_read_tail_inline(
                p_0,
                p_1.cast(),
                s_1,
                p_2.cast(),
                u_0 as usize,
                &mut tail_len,
            );
            *u_1 = tail_len as u64;
            write_meta_fields(&m, u_2, u_3, u_4, u_5, u_6, w_0, w_1, w_2);
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_pg_f2store_col_meta_read_tail(
    p_0: *mut sift_abi::HostRel,
    p_2: *mut core::ffi::c_char,
    u_0: u64,
    u_1: *mut u64,
    u_2: *mut u64,
    u_3: *mut u64,
    u_4: *mut u64,
    u_5: *mut u64,
    u_6: *mut u64,
    w_0: *mut u32,
    w_1: *mut u32,
    w_2: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            let mut tail_len = 0usize;
            let m = crate::storage::meta::plan::sift_col_meta_read_tail(p_0, p_2.cast(), u_0 as usize, &mut tail_len);
            *u_1 = tail_len as u64;
            write_meta_fields(&m, u_2, u_3, u_4, u_5, u_6, w_0, w_1, w_2);
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_pg_f2store_col_meta_read_inline(
    p_0: *mut sift_abi::HostRel,
    p_1: *mut *mut c_void,
    u_2: *mut u64,
    u_3: *mut u64,
    u_4: *mut u64,
    u_5: *mut u64,
    u_6: *mut u64,
    w_0: *mut u32,
    w_1: *mut u32,
    w_2: *mut u32,
    s_1: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            let m = crate::storage::root::rel::meta_ops::sift_col_meta_read_inline(p_0, p_1.cast(), s_1);
            write_meta_fields(&m, u_2, u_3, u_4, u_5, u_6, w_0, w_1, w_2);
        })
    }
}

pub unsafe fn sift_pg_f2store_derived_meta_has_dir(
    p_1: *mut c_void,
    b_0: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let m = &*p_1.cast::<sift_f2_manifest::wire::SiftColMetaPageData>();
        *b_0 = (m.common.compat_flags
            & (SIFT_F21_PREAGG_GRANULE_DIR | SIFT_F23_DERIVED_DIR_V3 | SIFT_F25_DERIVED_EPOCH_TREE))
            != 0;
    }
    SiftStatus::Ok
}
leaf_try!(ColDeltaPatchesOf, |r| crate::manifest::col_delta_overlay::iter::sift_col_delta_patches_of(
    &mut *r.arg0.cast(),
    r.arg1.cast::<crate::manifest::col_delta_overlay::CSiftColDeltaGranMap>().as_ref(),
    r.index1 as i16
));
leaf_try!(F2PinZones, |r| r.arg0 =
    crate::storage::root::trampolines::sift_f2_pin_zones(&*r.arg0, &*r.arg1.cast(), r.index0)
        .map_or(core::ptr::null(), |zones| zones.as_ptr())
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
leaf_try!(PartGranuleDir, |r| r.arg0 =
    crate::storage::abi::sift_part_granule_dir(&*r.arg0, &*r.arg1.cast()).as_ptr().cast_mut().cast());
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
