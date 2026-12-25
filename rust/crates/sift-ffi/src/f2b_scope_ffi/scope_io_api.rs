//! Direct C-ABI entrypoints for F2 scope plan synopsis, delta journal,
//! route members, bridge skip, and impact/members.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::r3_f2_pc_ffi::pg_rs_call;

use super::bridge_skip::{
    sift_rs_f2b_bridge_mark_replacements, sift_rs_f2b_bridge_mark_unnamed, sift_rs_f2b_bridge_pin,
};
use super::chunk_planes_io::sift_rs_f2b_ctree_verify;
use super::delta_journal::{
    sift_rs_f2b_dj_open, sift_rs_f2b_dj_read_hdr, sift_rs_f2b_dj_verify, sift_rs_f2b_dj_write,
};
use super::impact_members::{
    CSiftF2MemberRead, CSiftScopeImpactPlan, CSiftScopeMembers, sift_rs_f2b_am_plan_impact,
    sift_rs_f2b_key_members, sift_rs_f2b_member_add,
};
use super::misc_utils::{CSiftScopeExecStats, sift_rs_f2b_unnamed_written, sift_rs_f2b_xs_explain};
use super::plan_synopsis::{
    CScopePlanSynopsis, sift_rs_f2b_plan_synopsis_apply, sift_rs_f2b_plan_synopsis_build,
    sift_rs_f2b_plan_synopsis_fill_layout, sift_rs_f2b_plan_synopsis_read_meta,
};
use super::route_members::{
    CSiftScopeMultiKeyList, CSiftScopePck2Cursor, CSiftScopeReadMask,
    sift_rs_f2b_member_mask_multi, sift_rs_f2b_pck2_cursor_lookup, sift_rs_f2b_pck2_cursor_open,
    sift_rs_f2b_route_members_keys,
};
use super::scan_storage_ffi::CSiftScopeStorage;
use super::{CScopeDeltaJournalHdr, CSiftScopeSection};

/// Prefix of `SiftPartDesc` for reading `part_gen` (first `u64` field).
#[repr(C)]
struct PartDescGenPrefix {
    part_gen: u64,
}

/* ---- chunk_planes_io / plan_synopsis ---- */

/// Verifies a scope chunk tree part (`sift_scope_ctree_verify`).
///
/// # Safety
/// `rel` and `part` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ctree_verify(rel: *mut c_void, part: *const c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_f2b_ctree_verify(rel, part, eb)) };
}

/// Builds a scope plan synopsis (`sift_scope_plan_synopsis_build`).
///
/// # Safety
/// `index`, `ledger`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_plan_synopsis_build(
    index: *mut c_void,
    ledger: *const c_void,
    out: *mut CScopePlanSynopsis,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f2b_plan_synopsis_build(index, ledger, out, &mut ok, eb)
        });
    }
    ok
}

/// Applies a scope plan synopsis to a metapage (`sift_scope_plan_synopsis_apply`).
///
/// # Safety
/// `page` and `syn` (when `has_syn`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_plan_synopsis_apply(
    page: *mut c_void,
    syn: *const CScopePlanSynopsis,
    has_syn: bool,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_plan_synopsis_apply(page, syn, has_syn, eb)
        });
    }
}

/// Reads metapage and optional plan synopsis (`sift_scope_plan_synopsis_read_meta`).
///
/// # Safety
/// `index`, `syn_out`, and `has_syn_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_plan_synopsis_read_meta(
    index: *mut c_void,
    syn_out: *mut CScopePlanSynopsis,
    has_syn_out: *mut bool,
) -> SiftColMetaPageData {
    let mut meta = MaybeUninit::<SiftColMetaPageData>::zeroed();
    // SAFETY: initializes `meta` via `sift_rs_f2b_plan_synopsis_read_meta`.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f2b_plan_synopsis_read_meta(
                index,
                syn_out,
                has_syn_out,
                meta.as_mut_ptr().cast(),
                eb,
            )
        });
        meta.assume_init()
    }
}

/// Fills scope layout from plan synopsis (`sift_scope_plan_synopsis_fill_layout`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_plan_synopsis_fill_layout(
    rel: *mut c_void,
    owner: *mut c_void,
    store: *const c_void,
    time_leaf: i32,
    dims_layout: *mut c_void,
    has_base_bins: *mut bool,
    base_bins: *mut c_void,
    summary_gen: *mut u64,
    topk: *mut i32,
    rings: *mut *mut c_void,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(owner, |eb| {
            sift_rs_f2b_plan_synopsis_fill_layout(
                rel,
                owner,
                store,
                time_leaf,
                dims_layout,
                has_base_bins,
                base_bins,
                summary_gen,
                topk,
                rings,
                &mut ok,
                eb,
            )
        });
    }
    ok
}

/* ---- delta_journal / misc_utils / route_members / bridge_skip / impact_members ---- */

/// Reads a delta journal header (`sift_scope_dj_read_hdr`).
///
/// # Safety
/// `rel`, `part`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dj_read_hdr(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut CScopeDeltaJournalHdr,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_dj_read_hdr(rel, part, out, &mut ok, eb)
        })
    };
    ok
}

/// Opens a delta journal summary part (`sift_scope_dj_open`).
///
/// # Safety
/// `rel`, `part`, and `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dj_open(
    rel: *mut c_void,
    part: *const c_void,
    m: *mut c_void,
    flags: u32,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_dj_open(rel, part, m, flags, &mut ok, eb)
        })
    };
    ok
}

/// Verifies a delta journal summary part (`sift_scope_dj_verify`).
///
/// # Safety
/// `rel` and `part` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dj_verify(rel: *mut c_void, part: *const c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_f2b_dj_verify(rel, part, eb)) };
}

/// Writes a delta journal summary (`sift_scope_dj_write`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dj_write(
    storage: *const CSiftScopeStorage,
    ord: i32,
    old: *const c_void,
    raw: *const u8,
    raw_len: u32,
    nkeys: u32,
    gen_id: u64,
    total_nkeys: u32,
    ref_out: *mut c_void,
    summary: *mut c_void,
    started: u64,
) -> bool {
    let mut wrote = false;
    // SAFETY: reads `storage->summaries` and invokes Rust implementation under `pg_rs_call`.
    unsafe {
        let rel = (*storage).summaries;
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_dj_write(
                storage.cast(),
                ord,
                old,
                raw,
                raw_len,
                nkeys,
                gen_id,
                total_nkeys,
                ref_out,
                summary,
                started,
                &mut wrote,
                eb,
            )
        });
    }
    wrote
}

/// Records an unnamed scope summary write (`sift_f2s_unnamed_written`).
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_unnamed_written(rel: *mut c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_f2b_unnamed_written(rel, eb)) };
}

/// Emits EXPLAIN stats for scope execution (`sift_scope_xs_explain`).
///
/// # Safety
/// `x` and `es` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_xs_explain(x: *const CSiftScopeExecStats, es: *mut c_void) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_xs_explain(x, es, eb)) };
}

/// Opens a v2 pair checkpoint cursor (`sift_scope_pck2_cursor_open`).
///
/// # Safety
/// `c` and `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_pck2_cursor_open(
    c: *mut CSiftScopePck2Cursor,
    s: *const CSiftScopeSection,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_pck2_cursor_open(c, s, eb)) };
}

/// Looks up one member in a v2 pair checkpoint cursor (`sift_scope_pck2_cursor_lookup`).
///
/// # Safety
/// `c` and `keys` (`max` entries) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_pck2_cursor_lookup(
    c: *mut CSiftScopePck2Cursor,
    member: i64,
    keys: *mut i64,
    max: u32,
) -> u32 {
    let mut cnt = 0u32;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_pck2_cursor_lookup(c, member, keys, max, &mut cnt, eb)
        });
    }
    cnt
}

/// Maps members to owning scope keys (`sift_scope_route_members_keys`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_route_members_keys(
    m: *const c_void,
    members: *const i64,
    nmembers: u32,
    keys: *mut *mut i64,
    nkeys: *mut u32,
    multi: *mut CSiftScopeMultiKeyList,
    keyless: *mut *mut i64,
    nkeyless: *mut u32,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_route_members_keys(
                m, members, nmembers, keys, nkeys, multi, keyless, nkeyless, eb,
            )
        });
    }
}

/// Builds a read mask for multi-key members (`sift_scope_member_mask_multi`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_member_mask_multi(
    m: *const c_void,
    keys: *const i64,
    nkeys: u32,
    multi: *const CSiftScopeMultiKeyList,
    mask: *mut CSiftScopeReadMask,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_member_mask_multi(m, keys, nkeys, multi, mask, eb)
        });
    }
}

/// Pins a bridge reader (`sift_f2s_bridge_pin`).
///
/// # Safety
/// `owner`, `cx`, and `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_pin(
    owner: *const c_void,
    cx: *mut c_void,
    rel: *mut c_void,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_f2b_bridge_pin(owner, cx, rel, eb)) };
}

/// Marks replacement generations on a bridge owner (`sift_f2s_bridge_mark_replacements`).
///
/// # Safety
/// `owner`, `cx`, and `new_gens` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_mark_replacements(
    owner: *const c_void,
    cx: *mut c_void,
    new_gens: *const u64,
    nnew: u32,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_bridge_mark_replacements(owner, cx, new_gens, nnew, eb)
        });
    }
}

/// Marks an unnamed part on a bridge owner (`sift_f2s_bridge_mark_unnamed`).
///
/// # Safety
/// `owner`, `cx`, and `desc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_mark_unnamed(
    owner: *const c_void,
    cx: *mut c_void,
    desc: *const c_void,
    part_id: u64,
    dead: *const c_void,
) {
    // SAFETY: reads `desc->part_gen` and invokes Rust implementation under `pg_rs_call`.
    unsafe {
        let part_gen = (*desc.cast::<PartDescGenPrefix>()).part_gen;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_bridge_mark_unnamed(owner, cx, desc.cast(), part_gen, part_id, dead, eb)
        });
    }
}

/// Plans scope AM refresh impact (`sift_scope_am_plan_impact`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_am_plan_impact(
    heap: *mut c_void,
    base: *mut c_void,
    index: *mut c_void,
    ledger: *const c_void,
    plan: *const c_void,
    out: *mut CSiftScopeImpactPlan,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f2b_am_plan_impact(heap, base, index, ledger, plan, out, &mut ok, eb)
        });
    }
    ok
}

/// Appends one member to a member reader (`sift_f2s_member_add`).
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_member_add(
    r: *mut CSiftF2MemberRead,
    member: i64,
    key: *const i64,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_member_add(r, member, key, &mut ok, eb)
        })
    };
    ok
}

/// Reads key members for a scope query (`sift_f2s_key_members`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_key_members(
    heap: *mut c_void,
    index: *mut c_void,
    summary: *mut c_void,
    ord: i32,
    snap: *mut c_void,
    km: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    member_type: u32,
    by_key: bool,
    out: *mut CSiftScopeMembers,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f2b_key_members(
                heap,
                index,
                summary,
                ord,
                snap,
                km,
                keys,
                nkeys,
                member_type,
                by_key,
                out,
                eb,
            )
        });
    }
}
