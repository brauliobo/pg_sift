use crate::cube::abi::*;
use crate::cube::route_api::{rs_out, rs_void};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::handles::SiftScopeMergeJob;
pub unsafe extern "C" fn sift_dayblock_pack_month(
    key_ord: u32,
    month_id: i32,
    dt: *const SiftScopeDayTableC,
    start: u32,
    nentries: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    entry: *mut SiftScopeDayBlockEntryC,
) {
    unsafe {
        rs_void(|eb| {
            use crate::f2::cube::dayblock::pack as dp;
            crate::status_of(
                eb,
                dp::sift_rs_f2a_dayblock_pack_month(
                    key_ord, month_id, dt, start, nentries, out, base, entry,
                ),
            )
        })
    };
}
pub unsafe extern "C" fn sift_dayblock_unpack_to_table(
    bytes: *const c_char,
    entry: *const SiftScopeDayBlockEntryC,
    dst: *mut SiftScopeDayTableC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::dayblock::unpack::sift_rs_f2a_dayblock_unpack_to_table(
                    bytes, &*entry, dst, o,
                ),
            )
        })
    }
}
pub unsafe extern "C" fn sift_em_add_cube(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    month_id: i32,
    is_excl: u8,
    src: *const SiftScopeCubeAccC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::ent_month::finish::sift_rs_f2a_em_add_cube(
                    a, entity_id, month_id, is_excl, src,
                ),
            )
        })
    };
}
pub unsafe extern "C" fn sift_em_begin(
    mcxt: *mut HostMemCtx,
    shape: SiftScopeShapeC,
    bin_cut: *const [f64; 2],
    budget: usize,
    nrows: u64,
) -> *mut SiftEntityMonthAccC {
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::ent_month::run_writer::sift_rs_f2a_em_begin(
                    mcxt, shape, bin_cut, budget, nrows, o,
                ),
            )
        })
    }
}
pub unsafe extern "C" fn sift_em_finish(
    a: *mut SiftEntityMonthAccC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::ent_month::finish::sift_rs_f2a_em_finish(a, out, o),
            )
        })
    }
}
pub unsafe extern "C" fn sift_em_merge_sections(
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::ent_month_read::merge_sec::sift_rs_f2a_em_merge_sections(
                    secs, nsecs, out,
                ),
            )
        })
    };
}
pub unsafe extern "C" fn sift_em_nentries(sec: *const SiftScopeSectionC) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::ent_month_read::sift_rs_f2a_em_nentries(sec, o),
            )
        })
    }
}
pub unsafe extern "C" fn sift_emit_begin_section(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
) -> u64 {
    unsafe {
        rs_out(0u64, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::emit::sections::sift_rs_f2a_emit_begin_section(
                    out, dir, nsec, tag, o,
                ),
            )
        })
    }
}
pub unsafe extern "C" fn sift_l1_days_read(
    bytes: *const c_char,
    len: u32,
    dst: *mut SiftScopeDayTableC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::dayblock::unpack::sift_rs_f2a_l1_days_read(bytes, len, dst, o),
            )
        })
    }
}
pub unsafe extern "C" fn sift_l1_days_write(
    days: *const SiftScopeDayTableC,
    out: *mut sift_abi::ffi::CStringInfoData,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::dayblock::unpack::sift_rs_f2a_l1_days_write(days, out.cast()),
            )
        })
    };
}
pub unsafe extern "C" fn sift_l1_excl_read(
    bytes: *const c_char,
    len: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::dayblock::unpack::sift_rs_f2a_l1_excl_read(
                    bytes, len, all, months, days, o,
                ),
            )
        })
    }
}
pub unsafe extern "C" fn sift_l1_excl_write(
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    out: *mut sift_abi::ffi::CStringInfoData,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::dayblock::unpack::sift_rs_f2a_l1_excl_write(
                    all,
                    months,
                    days,
                    out.cast(),
                ),
            )
        })
    };
}
pub unsafe extern "C" fn sift_mpost_check(s: *const SiftScopeSectionC) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::mpost_read::sift_rs_f2a_mpost_check(s, o),
            )
        })
    }
}
pub unsafe extern "C" fn sift_mpost_close(a: *mut SiftMpostAccC) {
    unsafe {
        rs_void(|eb| crate::status_of(eb, crate::f2::cube::mpost::sift_rs_f2a_mpost_close(a)))
    };
}
pub unsafe extern "C" fn sift_mpost_finish(
    a: *mut SiftMpostAccC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    out_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: *mut SiftScopeSectionC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::mpost::serialize::sift_rs_f2a_mpost_finish(
                    a, parts, part_ids, nparts, out_pool, out_sec,
                ),
            )
        })
    };
}
pub unsafe extern "C" fn sift_mpost_finish_ver(
    a: *mut SiftMpostAccC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    use_v2: bool,
    out_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: *mut SiftScopeSectionC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::mpost::serialize::sift_rs_f2a_mpost_finish_ver(
                    a, parts, part_ids, nparts, use_v2, out_pool, out_sec,
                ),
            )
        })
    };
}
pub unsafe extern "C" fn sift_mpost_init(
    a: *mut SiftMpostAccC,
    mcxt: *mut HostMemCtx,
    budget: *mut SiftScopePoolBudgetC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::mpost::sift_rs_f2a_mpost_init(a, mcxt, budget),
            )
        })
    };
}
pub unsafe extern "C" fn sift_mpost_lookup_parts(
    old: *const SiftScopeMetaC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    sorted_members: *const i64,
    nmembers: u32,
    covered: *mut bool,
    cb: *const c_void,
    cb_arg: *mut c_void,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::mpost_read::lookup::sift_rs_f2a_mpost_lookup_parts(
                    &*old,
                    parts,
                    part_ids,
                    nparts,
                    sorted_members,
                    nmembers,
                    covered,
                    cb,
                    cb_arg,
                    o,
                ),
            )
        })
    }
}
pub unsafe extern "C" fn sift_mpost_merge_sources(
    job: *const SiftScopeMergeJob,
    out_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: *mut SiftScopeSectionC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::mpost_read::merge::sift_rs_f2a_mpost_merge_sources(
                    job.cast(),
                    out_pool,
                    out_sec,
                    o,
                ),
            )
        })
    }
}
pub unsafe extern "C" fn sift_mpost_note(
    a: *mut SiftMpostAccC,
    part_id: u64,
    member: i64,
    gidx: u32,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::mpost::sift_rs_f2a_mpost_note(a, part_id, member, gidx),
            )
        })
    };
}
pub unsafe extern "C" fn sift_mpost_refresh_merge(
    old: *const SiftScopeMetaC,
    fresh: *const SiftScopeMetaC,
    job: *const crate::cube::abi::RustRefreshJob,
    out_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: *mut SiftScopeSectionC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::mpost_read::merge::sift_rs_f2a_mpost_refresh_merge(
                    old, fresh, job, out_pool, out_sec, o,
                ),
            )
        })
    }
}
pub(crate) unsafe fn sift_pair_iter_diff(
    old_it: *mut SiftPairIterC,
    new_it: *mut SiftPairIterC,
    cb: *const c_void,
    cb_arg: *mut c_void,
    old_pairs: &mut u64,
    new_pairs: &mut u64,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pair_iter_diff(
                    old_it, new_it, cb, cb_arg, old_pairs, new_pairs,
                ),
            )
        })
    };
}
pub(crate) unsafe fn sift_pck2_exact(s: *const SiftScopeSectionC) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(eb, crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_exact(s, o))
        })
    }
}
pub(crate) unsafe fn sift_pck2_iter_open_from(
    s: *const SiftScopeSectionC,
    start_member: i64,
) -> *mut SiftPairIterC {
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_pck2_iter_open_from(
                    s,
                    start_member,
                    o,
                ),
            )
        })
    }
}
pub(crate) unsafe fn sift_pck2_overlay_pairmap(
    s: *const SiftScopeSectionC,
    edits: *mut SiftScopePairMapC,
    changed: *const i64,
    nchanged: u32,
    hint_nkeys: u32,
) -> *mut SiftScopePairMapC {
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pair_ckpt_cow::write::sift_rs_f2a_pck2_overlay_pairmap(
                    s, edits, changed, nchanged, hint_nkeys, o,
                ),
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
        rs_out(0u32, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::build::sift_rs_f2a_scope_build_add_part_owned(
                    &mut *b, part_gen, ngranules, part_id, o,
                ),
            )
        })
    }
}
pub(crate) unsafe fn sift_scope_build_begin(
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
) -> *mut crate::cube::abi::RustScopeBuild {
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::build::sift_rs_f2a_scope_build_begin(spec, pm, o),
            )
        })
    }
}
pub(crate) use crate::f2::cube::build_run::sift_rs_f2a_scope_build_em_live as sift_scope_build_em_live;
pub(crate) unsafe fn sift_scope_build_end(
    b: *mut crate::cube::abi::RustScopeBuild,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::build_end::emit::exports::sift_rs_f2a_scope_build_end(
                    b, out, stats,
                ),
            )
        })
    };
}
pub(crate) use crate::f2::cube::build_run::sift_rs_f2a_scope_build_key_bytes as sift_scope_build_key_bytes;
pub(crate) unsafe fn sift_scope_build_on_granule(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::build::pass::sift_rs_f2a_scope_build_on_granule(b, src, gidx),
            )
        })
    };
}
pub(crate) use crate::f2::cube::build::sift_rs_f2a_scope_build_ring_order as sift_scope_build_ring_order;
pub(crate) use crate::f2::cube::build_run::sift_rs_f2a_scope_build_reports_granule as sift_scope_build_reports_granule;
