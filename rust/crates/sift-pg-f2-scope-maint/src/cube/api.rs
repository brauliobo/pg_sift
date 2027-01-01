use crate::cube::abi::Section;
use crate::cube::abi::*;
use crate::cube::route_api::{rs_out, rs_void};
use core::ptr;
pub(crate) unsafe fn sift_pck2_exact(s: Section<'_>) -> bool {
    unsafe { rs_out(false, |o| crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_exact(s, o)) }
}
pub(crate) unsafe fn sift_pck2_iter_open_from(s: Section<'_>, start_member: i64) -> *mut SiftPairIterC {
    unsafe {
        rs_out(ptr::null_mut(), |o| {
            crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_pck2_iter_open_from(s, start_member, o)
        })
    }
}
pub(crate) unsafe fn sift_pck2_overlay_pairmap(
    s: Section<'_>,
    edits: *mut SiftScopePairMapC,
    changed: *const i64,
    nchanged: u32,
    hint_nkeys: u32,
) -> *mut SiftScopePairMapC {
    unsafe {
        rs_out(ptr::null_mut(), |o| {
            crate::f2::cube::pair_ckpt_cow::write::sift_rs_f2a_pck2_overlay_pairmap(
                s, edits, changed, nchanged, hint_nkeys, o,
            )
        })
    }
}
pub(crate) unsafe fn sift_scope_build_add_part_owned(
    b: *mut crate::cube::abi::RustScopeBuild,
    part_gen: u64,
    ngranules: u32,
    part_id: u64,
) -> u32 {
    unsafe {
        rs_out(0u32, |o| {
            crate::f2::cube::build::sift_rs_f2a_scope_build_add_part_owned(&mut *b, part_gen, ngranules, part_id, o)
        })
    }
}
pub(crate) unsafe fn sift_scope_build_begin(
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
) -> *mut crate::cube::abi::RustScopeBuild {
    unsafe { rs_out(ptr::null_mut(), |o| crate::f2::cube::build::sift_rs_f2a_scope_build_begin(spec, pm, o)) }
}
pub(crate) use crate::f2::cube::build_run::sift_rs_f2a_scope_build_em_live as sift_scope_build_em_live;
pub(crate) unsafe fn sift_scope_build_end(
    b: *mut crate::cube::abi::RustScopeBuild,
    stats: *mut sift_abi::HostScopeBuildStats,
) {
    unsafe { rs_void(|| crate::f2::cube::build_end::emit::exports::sift_rs_f2a_scope_build_end(b, stats)) };
}
pub(crate) use crate::f2::cube::build_run::sift_rs_f2a_scope_build_key_bytes as sift_scope_build_key_bytes;
pub(crate) unsafe fn sift_scope_build_on_granule(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
) {
    unsafe { rs_void(|| crate::f2::cube::build::pass::sift_rs_f2a_scope_build_on_granule(b, src, gidx)) };
}
pub(crate) use crate::f2::cube::build::sift_rs_f2a_scope_build_ring_order as sift_scope_build_ring_order;
pub(crate) use crate::f2::cube::build_run::sift_rs_f2a_scope_build_reports_granule as sift_scope_build_reports_granule;
