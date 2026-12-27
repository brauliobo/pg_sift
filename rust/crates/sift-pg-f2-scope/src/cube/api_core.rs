//! Direct C-ABI entrypoints for external F2 scope/agg callers of `f2a_cube_ffi`.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::HostMemCtx;

use super::abi::*;
use super::route_api::{rs_out, rs_void};

/// Direct C-ABI entrypoint `sift_dayblock_pack_month`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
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
    // SAFETY: delegates via `rs_void` to `dayblock::pack::sift_rs_f2a_dayblock_pack_month`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::dayblock::pack::sift_rs_f2a_dayblock_pack_month(
                key_ord, month_id, dt, start, nentries, out, base, entry, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_dayblock_unpack_to_table`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dayblock_unpack_to_table(
    bytes: *const c_char,
    entry: *const SiftScopeDayBlockEntryC,
    dst: *mut SiftScopeDayTableC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `dayblock::unpack::sift_rs_f2a_dayblock_unpack_to_table`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::dayblock::unpack::sift_rs_f2a_dayblock_unpack_to_table(
                bytes, entry, dst, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_em_add_cube`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_em_add_cube(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    month_id: i32,
    is_excl: u8,
    src: *const SiftScopeCubeAccC,
) {
    // SAFETY: delegates via `rs_void` to `ent_month::finish::sift_rs_f2a_em_add_cube`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::ent_month::finish::sift_rs_f2a_em_add_cube(
                a, entity_id, month_id, is_excl, src, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_em_begin`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_em_begin(
    mcxt: *mut HostMemCtx,
    shape: SiftScopeShapeC,
    bin_cut: *const [f64; 2],
    budget: usize,
    nrows: u64,
) -> *mut SiftEntityMonthAccC {
    // SAFETY: delegates via `rs_out` to `ent_month::run_writer::sift_rs_f2a_em_begin`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2::cube::ent_month::run_writer::sift_rs_f2a_em_begin(
                mcxt, shape, bin_cut, budget, nrows, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_em_finish`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_em_finish(
    a: *mut SiftEntityMonthAccC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `ent_month::finish::sift_rs_f2a_em_finish`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::ent_month::finish::sift_rs_f2a_em_finish(a, out, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_em_merge_sections`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_em_merge_sections(
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
) {
    // SAFETY: delegates via `rs_void` to `ent_month_read::merge_sec::sift_rs_f2a_em_merge_sections`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::ent_month_read::merge_sec::sift_rs_f2a_em_merge_sections(
                secs, nsecs, out, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_em_nentries`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_em_nentries(sec: *const SiftScopeSectionC) -> u32 {
    // SAFETY: delegates via `rs_out` to `ent_month_read::sift_rs_f2a_em_nentries`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2::cube::ent_month_read::sift_rs_f2a_em_nentries(sec, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_emit_begin_section`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_emit_begin_section(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
) -> u64 {
    // SAFETY: delegates via `rs_out` to `emit::sections::sift_rs_f2a_emit_begin_section`.
    unsafe {
        rs_out(0u64, |o, eb| {
            crate::f2::cube::emit::sections::sift_rs_f2a_emit_begin_section(
                out, dir, nsec, tag, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_l1_days_read`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l1_days_read(
    bytes: *const c_char,
    len: u32,
    dst: *mut SiftScopeDayTableC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `dayblock::unpack::sift_rs_f2a_l1_days_read`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::dayblock::unpack::sift_rs_f2a_l1_days_read(bytes, len, dst, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_l1_days_write`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l1_days_write(days: *const SiftScopeDayTableC, out: *mut c_void) {
    // SAFETY: delegates via `rs_void` to `dayblock::unpack::sift_rs_f2a_l1_days_write`.
    unsafe {
        rs_void(|eb| crate::f2::cube::dayblock::unpack::sift_rs_f2a_l1_days_write(days, out, eb))
    };
}

/// Direct C-ABI entrypoint `sift_l1_excl_read`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l1_excl_read(
    bytes: *const c_char,
    len: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `dayblock::unpack::sift_rs_f2a_l1_excl_read`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::dayblock::unpack::sift_rs_f2a_l1_excl_read(
                bytes, len, all, months, days, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_l1_excl_write`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l1_excl_write(
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    out: *mut c_void,
) {
    // SAFETY: delegates via `rs_void` to `dayblock::unpack::sift_rs_f2a_l1_excl_write`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::dayblock::unpack::sift_rs_f2a_l1_excl_write(all, months, days, out, eb)
        })
    };
}

/// Direct C-ABI entrypoint `sift_mpost_check`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mpost_check(s: *const SiftScopeSectionC) -> bool {
    // SAFETY: delegates via `rs_out` to `mpost_read::sift_rs_f2a_mpost_check`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::mpost_read::sift_rs_f2a_mpost_check(s, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_mpost_close`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mpost_close(a: *mut SiftMpostAccC) {
    // SAFETY: delegates via `rs_void` to `mpost::sift_rs_f2a_mpost_close`.
    unsafe { rs_void(|eb| crate::f2::cube::mpost::sift_rs_f2a_mpost_close(a, eb)) };
}

/// Direct C-ABI entrypoint `sift_mpost_finish`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mpost_finish(
    a: *mut SiftMpostAccC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    out_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: *mut SiftScopeSectionC,
) {
    // SAFETY: delegates via `rs_void` to `mpost::serialize::sift_rs_f2a_mpost_finish`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::mpost::serialize::sift_rs_f2a_mpost_finish(
                a, parts, part_ids, nparts, out_pool, out_sec, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_mpost_finish_ver`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mpost_finish_ver(
    a: *mut SiftMpostAccC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    use_v2: bool,
    out_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: *mut SiftScopeSectionC,
) {
    // SAFETY: delegates via `rs_void` to `mpost::serialize::sift_rs_f2a_mpost_finish_ver`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::mpost::serialize::sift_rs_f2a_mpost_finish_ver(
                a, parts, part_ids, nparts, use_v2, out_pool, out_sec, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_mpost_init`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mpost_init(
    a: *mut SiftMpostAccC,
    mcxt: *mut HostMemCtx,
    budget: *mut SiftScopePoolBudgetC,
) {
    // SAFETY: delegates via `rs_void` to `mpost::sift_rs_f2a_mpost_init`.
    unsafe { rs_void(|eb| crate::f2::cube::mpost::sift_rs_f2a_mpost_init(a, mcxt, budget, eb)) };
}

/// Direct C-ABI entrypoint `sift_mpost_lookup_parts`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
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
    // SAFETY: delegates via `rs_out` to `mpost_read::lookup::sift_rs_f2a_mpost_lookup_parts`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::mpost_read::lookup::sift_rs_f2a_mpost_lookup_parts(
                old,
                parts,
                part_ids,
                nparts,
                sorted_members,
                nmembers,
                covered,
                cb,
                cb_arg,
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_mpost_merge_sources`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mpost_merge_sources(
    job: *const c_void,
    out_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: *mut SiftScopeSectionC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `mpost_read::merge::sift_rs_f2a_mpost_merge_sources`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::mpost_read::merge::sift_rs_f2a_mpost_merge_sources(
                job, out_pool, out_sec, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_mpost_note`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mpost_note(
    a: *mut SiftMpostAccC,
    part_id: u64,
    member: i64,
    gidx: u32,
) {
    // SAFETY: delegates via `rs_void` to `mpost::sift_rs_f2a_mpost_note`.
    unsafe {
        rs_void(|eb| crate::f2::cube::mpost::sift_rs_f2a_mpost_note(a, part_id, member, gidx, eb))
    };
}

/// Direct C-ABI entrypoint `sift_mpost_refresh_merge`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mpost_refresh_merge(
    old: *const SiftScopeMetaC,
    fresh: *const SiftScopeMetaC,
    job: *const crate::cube::abi::RustRefreshJob,
    out_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: *mut SiftScopeSectionC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `mpost_read::merge::sift_rs_f2a_mpost_refresh_merge`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::mpost_read::merge::sift_rs_f2a_mpost_refresh_merge(
                old, fresh, job, out_pool, out_sec, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_pair_iter_diff`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_pair_iter_diff(
    old_it: *mut SiftPairIterC,
    new_it: *mut SiftPairIterC,
    cb: *const c_void,
    cb_arg: *mut c_void,
    old_pairs: *mut u64,
    new_pairs: *mut u64,
) {
    // SAFETY: delegates via `rs_void` to `pair_ckpt::view::sift_rs_f2a_pair_iter_diff`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pair_iter_diff(
                old_it, new_it, cb, cb_arg, old_pairs, new_pairs, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_pck2_exact`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_pck2_exact(s: *const SiftScopeSectionC) -> bool {
    // SAFETY: delegates via `rs_out` to `pair_ckpt::sift_rs_f2a_pck2_exact`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_exact(s, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_pck2_iter_open_from`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_pck2_iter_open_from(
    s: *const SiftScopeSectionC,
    start_member: i64,
) -> *mut SiftPairIterC {
    // SAFETY: delegates via `rs_out` to `pair_ckpt::iter::sift_rs_f2a_pck2_iter_open_from`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_pck2_iter_open_from(
                s,
                start_member,
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_pck2_overlay_pairmap`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_pck2_overlay_pairmap(
    s: *const SiftScopeSectionC,
    edits: *mut SiftScopePairMapC,
    changed: *const i64,
    nchanged: u32,
    hint_nkeys: u32,
) -> *mut SiftScopePairMapC {
    // SAFETY: delegates via `rs_out` to `pair_ckpt_cow::write::sift_rs_f2a_pck2_overlay_pairmap`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2::cube::pair_ckpt_cow::write::sift_rs_f2a_pck2_overlay_pairmap(
                s, edits, changed, nchanged, hint_nkeys, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_build_add_part_owned`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_build_add_part_owned(
    b: *mut crate::cube::abi::RustScopeBuild,
    part_gen: u64,
    ngranules: u32,
    part_id: u64,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `build::sift_rs_f2a_scope_build_add_part_owned`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2::cube::build::sift_rs_f2a_scope_build_add_part_owned(
                b, part_gen, ngranules, part_id, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_build_begin`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_build_begin(
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
) -> *mut crate::cube::abi::RustScopeBuild {
    // SAFETY: delegates via `rs_out` to `build::sift_rs_f2a_scope_build_begin`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2::cube::build::sift_rs_f2a_scope_build_begin(spec, pm, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_build_em_live`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_build_em_live(b: *const crate::cube::abi::RustScopeBuild) -> bool {
    // SAFETY: delegates directly to `build_run::sift_rs_f2a_scope_build_em_live`.
    unsafe { crate::f2::cube::build_run::sift_rs_f2a_scope_build_em_live(b) }
}

/// Direct C-ABI entrypoint `sift_scope_build_end`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_build_end(
    b: *mut crate::cube::abi::RustScopeBuild,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
) {
    // SAFETY: delegates via `rs_void` to `build_end::emit::exports::sift_rs_f2a_scope_build_end`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::build_end::emit::exports::sift_rs_f2a_scope_build_end(
                b, out, stats, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_build_key_bytes`.
pub(crate) fn sift_scope_build_key_bytes(shape: SiftScopeShapeC, timed: bool) -> usize {
    // SAFETY: delegates directly to `build_run::sift_rs_f2a_scope_build_key_bytes`.
    crate::f2::cube::build_run::sift_rs_f2a_scope_build_key_bytes(shape, timed)
}

/// Direct C-ABI entrypoint `sift_scope_build_on_granule`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_build_on_granule(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
) {
    // SAFETY: delegates via `rs_void` to `build::pass::sift_rs_f2a_scope_build_on_granule`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::build::pass::sift_rs_f2a_scope_build_on_granule(b, src, gidx, eb)
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_build_reports_granule`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_build_reports_granule(
    b: *const crate::cube::abi::RustScopeBuild,
    gidx: u32,
) -> bool {
    // SAFETY: delegates directly to `build_run::sift_rs_f2a_scope_build_reports_granule`.
    unsafe { crate::f2::cube::build_run::sift_rs_f2a_scope_build_reports_granule(b, gidx) }
}

/// Direct C-ABI entrypoint `sift_scope_build_ring_order`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_build_ring_order(
    b: *mut crate::cube::abi::RustScopeBuild,
    order: *const c_void,
) {
    // SAFETY: delegates directly to `build::sift_rs_f2a_scope_build_ring_order`.
    unsafe { crate::f2::cube::build::sift_rs_f2a_scope_build_ring_order(b, order) }
}
