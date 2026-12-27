//! Direct C-ABI entrypoints for F2 scope plan synopsis, delta journal,
//! route members, bridge skip, and impact/members.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use sift_f2_manifest::wire::SiftColMetaPageData;

use sift_pg_base::pg::frame::pg_rs_call;

use super::bridge_skip::{sift_rs_f2b_bridge_mark_replacements, sift_rs_f2b_bridge_mark_unnamed};
use super::impact_members::{
    CScopeMemberArrays, CSiftF2MemberRead, CSiftScopeImpactPlan, sift_rs_f2b_am_plan_impact,
    sift_rs_f2b_key_members, sift_rs_f2b_member_add,
};
use super::plan_synopsis::{
    CScopePlanSynopsis, sift_rs_f2b_plan_synopsis_apply, sift_rs_f2b_plan_synopsis_build,
    sift_rs_f2b_plan_synopsis_fill_layout, sift_rs_f2b_plan_synopsis_read_meta,
};
use super::route_members::{
    CSiftScopeMultiKeyList, CSiftScopePck2Cursor, CSiftScopeReadMask,
    sift_rs_f2b_member_mask_multi, sift_rs_f2b_pck2_cursor_lookup, sift_rs_f2b_pck2_cursor_open,
    sift_rs_f2b_route_members_keys,
};
use super::scan_storage::CSiftScopeStorage;
use super::{CScopeDeltaJournalHdr, CSiftScopeSection};
use crate::scope::store::delta::journal::sift_rs_f2b_dj_read_hdr;
use crate::scope::store::delta::journal::sift_rs_f2b_dj_write;
use crate::scope::store::unnamed::CSiftScopeExecStats;
use crate::scope::store::unnamed::sift_rs_f2b_unnamed_written;
use crate::scope::store::unnamed::sift_rs_f2b_xs_explain;

/// Prefix of `SiftPartDesc` for reading `part_gen` (first `u64` field).
#[repr(C)]
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) struct PartDescGenPrefix {
    part_gen: u64,
}

/* ---- chunk_planes_io / plan_synopsis ---- */

/// Builds a scope plan synopsis (`sift_scope_plan_synopsis_build`).
///
/// # Safety
/// `index`, `ledger`, and `out` must be valid.
pub(crate) unsafe fn sift_scope_plan_synopsis_build(
    index: *mut sift_abi::HostRel,
    ledger: *const c_void,
    out: *mut CScopePlanSynopsis,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(index, || {
            sift_rs_f2b_plan_synopsis_build(index, ledger, out, &mut ok)
        });
    }
    ok
}

/// Applies a scope plan synopsis to a metapage (`sift_scope_plan_synopsis_apply`).
///
/// # Safety
/// `page` and `syn` (when `has_syn`) must be valid.
pub(crate) unsafe fn sift_scope_plan_synopsis_apply(
    page: *mut c_void,
    syn: *const CScopePlanSynopsis,
    has_syn: bool,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_plan_synopsis_apply(page, syn, has_syn)
        });
    }
}

/// Reads metapage and optional plan synopsis (`sift_scope_plan_synopsis_read_meta`).
///
/// # Safety
/// `index`, `syn_out`, and `has_syn_out` must be valid.
pub unsafe fn sift_scope_plan_synopsis_read_meta(
    index: *mut sift_abi::HostRel,
    syn_out: *mut CScopePlanSynopsis,
    has_syn_out: *mut bool,
) -> SiftColMetaPageData {
    let mut meta = MaybeUninit::<SiftColMetaPageData>::zeroed();
    // SAFETY: initializes `meta` via `sift_rs_f2b_plan_synopsis_read_meta`.
    unsafe {
        crate::pg_result(index, || {
            sift_rs_f2b_plan_synopsis_read_meta(
                index,
                syn_out,
                has_syn_out,
                meta.as_mut_ptr().cast(),
            )
        });
        meta.assume_init()
    }
}

/// Fills scope layout from plan synopsis (`sift_scope_plan_synopsis_fill_layout`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_scope_plan_synopsis_fill_layout(
    rel: *mut sift_abi::HostRel,
    owner: *mut c_void,
    store: *const c_void,
    time_leaf: i32,
    dims_layout: *mut c_void,
    has_base_bins: &mut bool,
    base_bins: *mut c_void,
    summary_gen: &mut u64,
    topk: &mut i32,
    rings: &mut *mut c_void,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(owner.cast(), || {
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
pub(crate) unsafe fn sift_scope_dj_read_hdr(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: *mut CScopeDeltaJournalHdr,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || sift_rs_f2b_dj_read_hdr(rel, part, out, &mut ok))
    };
    ok
}

/// Writes a delta journal summary (`sift_scope_dj_write`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_scope_dj_write(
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
        crate::pg_result(rel.cast(), || {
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
            )
        });
    }
    wrote
}

/// Records an unnamed scope summary write (`sift_f2s_unnamed_written`).
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe fn sift_f2s_unnamed_written(rel: *mut sift_abi::HostRel) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { crate::pg_result(rel, || sift_rs_f2b_unnamed_written(rel)) };
}

/// Emits EXPLAIN stats for scope execution (`sift_scope_xs_explain`).
///
/// # Safety
/// `x` and `es` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_xs_explain(
    x: *const CSiftScopeExecStats,
    es: *mut sift_abi::PgExplainState,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { crate::pg_result(ptr::null_mut(), || sift_rs_f2b_xs_explain(x, es)) };
}

/// Opens a v2 pair checkpoint cursor (`sift_scope_pck2_cursor_open`).
///
/// # Safety
/// `c` and `s` must be valid.
pub(crate) unsafe fn sift_scope_pck2_cursor_open(
    c: &mut CSiftScopePck2Cursor,
    s: *const CSiftScopeSection,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe { crate::pg_result(ptr::null_mut(), || sift_rs_f2b_pck2_cursor_open(c, s)) };
}

/// Looks up one member in a v2 pair checkpoint cursor (`sift_scope_pck2_cursor_lookup`).
///
/// # Safety
/// `c` and `keys` (`max` entries) must be valid.
pub(crate) unsafe fn sift_scope_pck2_cursor_lookup(
    c: *mut CSiftScopePck2Cursor,
    member: i64,
    keys: *mut i64,
    max: u32,
) -> u32 {
    let mut cnt = 0u32;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_pck2_cursor_lookup(c, member, keys, max, &mut cnt)
        });
    }
    cnt
}

/// Maps members to owning scope keys (`sift_scope_route_members_keys`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
pub unsafe fn sift_scope_route_members_keys(
    m: *const c_void,
    members: *const i64,
    nmembers: u32,
    keys: &mut *mut i64,
    nkeys: &mut u32,
    multi: *mut CSiftScopeMultiKeyList,
    keyless: &mut *mut i64,
    nkeyless: &mut u32,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_route_members_keys(
                m, members, nmembers, keys, nkeys, multi, keyless, nkeyless,
            )
        });
    }
}

/// Builds a read mask for multi-key members (`sift_scope_member_mask_multi`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
pub unsafe fn sift_scope_member_mask_multi(
    m: *const crate::cube::abi::SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    multi: *const CSiftScopeMultiKeyList,
    mask: *mut CSiftScopeReadMask,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_member_mask_multi(m, keys, nkeys, multi, mask)
        });
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Marks replacement generations on a bridge owner (`sift_f2s_bridge_mark_replacements`).
///
/// # Safety
/// `owner`, `cx`, and `new_gens` must be valid.
pub(crate) unsafe fn sift_f2s_bridge_mark_replacements(
    owner: *const c_void,
    cx: *mut sift_abi::HostMemCtx,
    new_gens: *const u64,
    nnew: u32,
) {
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_bridge_mark_replacements(owner, cx, new_gens, nnew)
        });
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Marks an unnamed part on a bridge owner (`sift_f2s_bridge_mark_unnamed`).
///
/// # Safety
/// `owner`, `cx`, and `desc` must be valid.
pub(crate) unsafe fn sift_f2s_bridge_mark_unnamed(
    owner: *const c_void,
    cx: *mut sift_abi::HostMemCtx,
    desc: *const PartDescGenPrefix,
    part_id: u64,
    dead: *const c_void,
) {
    // SAFETY: reads `desc->part_gen` and invokes Rust implementation under `pg_rs_call`.
    unsafe {
        let part_gen = (*desc).part_gen;
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_bridge_mark_unnamed(owner, cx, desc.cast(), part_gen, part_id, dead)
        });
    }
}

/// Plans scope AM refresh impact (`sift_scope_am_plan_impact`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_scope_am_plan_impact(
    heap: *mut sift_abi::HostRel,
    base: *mut c_void,
    index: *mut sift_abi::HostRel,
    ledger: *const c_void,
    plan: *const c_void,
    out: *mut CSiftScopeImpactPlan,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(index, || {
            sift_rs_f2b_am_plan_impact(heap, base, index, ledger, plan, out, &mut ok)
        });
    }
    ok
}

/// Appends one member to a member reader (`sift_f2s_member_add`).
///
/// # Safety
/// `r` must be valid.
pub(crate) unsafe fn sift_f2s_member_add(
    r: *mut CSiftF2MemberRead,
    member: i64,
    key: *const i64,
) -> bool {
    let mut ok = false;
    // SAFETY: invokes Rust implementation under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_member_add(r, member, key, &mut ok)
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
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    summary: *mut c_void,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    keys: *const i64,
    nkeys: u32,
    member_type: u32,
    by_key: bool,
    out: *mut CScopeMemberArrays,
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
