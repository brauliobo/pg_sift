use super::bridge_skip::{sift_rs_f2b_bridge_mark_replacements, sift_rs_f2b_bridge_mark_unnamed};
use super::impact_members::{
    CScopeMemberArrays, CSiftF2MemberRead, CSiftScopeImpactPlan, SiftRsF2bKeyMembersArgs,
    sift_rs_f2b_am_plan_impact, sift_rs_f2b_key_members, sift_rs_f2b_member_add,
};
use super::plan_synopsis::{
    CScopePlanSynopsis, SiftRsF2bPlanSynopsisFillLayoutArgs, sift_rs_f2b_plan_synopsis_apply,
    sift_rs_f2b_plan_synopsis_build, sift_rs_f2b_plan_synopsis_fill_layout,
    sift_rs_f2b_plan_synopsis_read_meta,
};
use super::route_members::{
    CSiftScopeMultiKeyList, CSiftScopePck2Cursor, CSiftScopeReadMask,
    SiftRsF2bRouteMembersKeysArgs, sift_rs_f2b_member_mask_multi, sift_rs_f2b_pck2_cursor_lookup,
    sift_rs_f2b_pck2_cursor_open, sift_rs_f2b_route_members_keys,
};
use super::scan_storage::CSiftScopeStorage;
use super::{CScopeDeltaJournalHdr, CSiftScopeSection};
use crate::scope::store::delta::journal::{
    SiftRsF2bDjWriteArgs, sift_rs_f2b_dj_read_hdr, sift_rs_f2b_dj_write,
};
use crate::scope::store::unnamed::{
    CSiftScopeExecStats, sift_rs_f2b_unnamed_written, sift_rs_f2b_xs_explain,
};
use core::ffi::c_void;
use core::mem::MaybeUninit;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
/// Prefix of `SiftPartDesc` for reading `part_gen` (first `u64` field).
#[repr(C)]
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) struct PartDescGenPrefix {
    part_gen: u64,
}
/* ---- chunk_planes_io / plan_synopsis ---- */
pub(crate) unsafe fn sift_scope_plan_synopsis_build(
    index: *mut sift_abi::HostRel,
    ledger: *const c_void,
    out: *mut CScopePlanSynopsis,
) -> bool {
    let mut ok = false;
    unsafe {
        crate::pg_result(index, || {
            sift_rs_f2b_plan_synopsis_build(index, ledger, out, &mut ok)
        });
    }
    ok
}
pub(crate) unsafe fn sift_scope_plan_synopsis_apply(
    page: *mut u8,
    syn: *const CScopePlanSynopsis,
    has_syn: bool,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_plan_synopsis_apply(page, syn, has_syn));
    }
}
pub unsafe fn sift_scope_plan_synopsis_read_meta(
    index: *mut sift_abi::HostRel,
    syn_out: *mut CScopePlanSynopsis,
    has_syn_out: *mut bool,
) -> SiftColMetaPageData {
    let mut meta = MaybeUninit::<SiftColMetaPageData>::zeroed();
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
pub(crate) struct SiftScopePlanSynopsisFillLayoutArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) owner: *mut c_void,
    pub(crate) store: *const sift_abi::handles::SiftF2Store,
    pub(crate) time_leaf: i32,
    pub(crate) dims_layout: *mut c_void,
    pub(crate) has_base_bins: &'a0 mut bool,
    pub(crate) base_bins: *mut c_void,
    pub(crate) summary_gen: &'a1 mut u64,
    pub(crate) topk: &'a2 mut i32,
    pub(crate) rings: &'a3 mut *mut c_void,
}
pub(crate) unsafe fn sift_scope_plan_synopsis_fill_layout(
    SiftScopePlanSynopsisFillLayoutArgs {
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
    }: SiftScopePlanSynopsisFillLayoutArgs<'_, '_, '_, '_>,
) -> bool {
    let mut ok = false;
    unsafe {
        crate::pg_result(owner.cast(), || {
            sift_rs_f2b_plan_synopsis_fill_layout(SiftRsF2bPlanSynopsisFillLayoutArgs {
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
                ok_out: &mut ok,
            })
        });
    }
    ok
}
/* ---- delta_journal / misc_utils / route_members / bridge_skip / impact_members ---- */
pub(crate) unsafe fn sift_scope_dj_read_hdr(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: &mut CScopeDeltaJournalHdr,
) -> bool {
    let mut ok = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || sift_rs_f2b_dj_read_hdr(rel, part, out, &mut ok))
    };
    ok
}
pub(crate) struct SiftScopeDjWriteArgs {
    pub(crate) storage: *const CSiftScopeStorage,
    pub(crate) ord: i32,
    pub(crate) old: *const c_void,
    pub(crate) raw: *const u8,
    pub(crate) raw_len: u32,
    pub(crate) nkeys: u32,
    pub(crate) gen_id: u64,
    pub(crate) total_nkeys: u32,
    pub(crate) ref_out: *mut c_void,
    pub(crate) summary: *mut c_void,
    pub(crate) started: u64,
}
pub(crate) unsafe fn sift_scope_dj_write(
    SiftScopeDjWriteArgs {
        storage,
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
    }: SiftScopeDjWriteArgs,
) -> bool {
    let mut wrote = false;
    unsafe {
        let rel = (*storage).summaries;
        crate::pg_result(rel.cast(), || {
            sift_rs_f2b_dj_write(SiftRsF2bDjWriteArgs {
                storage: storage.cast(),
                ord,
                old,
                raw,
                raw_len,
                nkeys,
                part_gen: gen_id,
                total_nkeys,
                ref_out,
                summary,
                started,
                wrote_out: &mut wrote,
            })
        });
    }
    wrote
}
pub(crate) unsafe fn sift_f2s_unnamed_written(rel: *mut sift_abi::HostRel) {
    unsafe { crate::pg_result(rel, || sift_rs_f2b_unnamed_written(rel)) };
}
pub unsafe extern "C" fn sift_scope_xs_explain(
    x: *const CSiftScopeExecStats,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe { pg_global::result(|| sift_rs_f2b_xs_explain(&*x, es)) };
}
pub(crate) unsafe fn sift_scope_pck2_cursor_open(
    c: &mut CSiftScopePck2Cursor,
    s: *const CSiftScopeSection,
) {
    unsafe { pg_global::result(|| sift_rs_f2b_pck2_cursor_open(c, s)) };
}
pub(crate) unsafe fn sift_scope_pck2_cursor_lookup(
    c: &mut CSiftScopePck2Cursor,
    member: i64,
    keys: *mut i64,
    max: u32,
) -> u32 {
    let mut cnt = 0u32;
    unsafe {
        pg_global::result(|| sift_rs_f2b_pck2_cursor_lookup(&mut *c, member, keys, max, &mut cnt));
    }
    cnt
}
#[derive(Debug)]
pub struct SiftScopeRouteMembersKeysArgs<'a0, 'a1, 'a2, 'a3> {
    pub m: *const c_void,
    pub members: *const i64,
    pub nmembers: u32,
    pub keys: &'a0 mut *mut i64,
    pub nkeys: &'a1 mut u32,
    pub multi: *mut CSiftScopeMultiKeyList,
    pub keyless: &'a2 mut *mut i64,
    pub nkeyless: &'a3 mut u32,
}
pub unsafe fn sift_scope_route_members_keys(
    SiftScopeRouteMembersKeysArgs {
        m,
        members,
        nmembers,
        keys,
        nkeys,
        multi,
        keyless,
        nkeyless,
    }: SiftScopeRouteMembersKeysArgs<'_, '_, '_, '_>,
) {
    unsafe {
        pg_global::result(|| {
            sift_rs_f2b_route_members_keys(SiftRsF2bRouteMembersKeysArgs {
                m,
                members_ptr: opt_slice(members, nmembers as usize),
                nmembers,
                keys_out: keys,
                nkeys_out: nkeys,
                multi_out: multi,
                keyless_out: keyless,
                nkeyless_out: nkeyless,
            })
        });
    }
}
pub unsafe fn sift_scope_member_mask_multi(
    m: *const crate::cube::abi::SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    multi: *const CSiftScopeMultiKeyList,
    mask: *mut CSiftScopeReadMask,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_member_mask_multi(m, keys, nkeys, &*multi, &mut *mask));
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_f2s_bridge_mark_replacements(
    owner: *const c_void,
    cx: *mut sift_abi::HostMemCtx,
    new_gens: *const u64,
    nnew: u32,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_bridge_mark_replacements(owner, cx, new_gens, nnew));
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_f2s_bridge_mark_unnamed(
    owner: *const c_void,
    cx: *mut sift_abi::HostMemCtx,
    desc: *const PartDescGenPrefix,
    part_id: u64,
    dead: *const c_void,
) {
    unsafe {
        let part_gen = (*desc).part_gen;
        pg_global::result(|| {
            sift_rs_f2b_bridge_mark_unnamed(owner, cx, desc.cast(), part_gen, part_id, dead)
        });
    }
}
pub(crate) unsafe fn sift_scope_am_plan_impact(
    heap: *mut sift_abi::HostRel,
    base: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    ledger: *const c_void,
    plan: *const sift_abi::handles::Plan,
    out: *mut CSiftScopeImpactPlan,
) -> bool {
    let mut ok = false;
    unsafe {
        crate::pg_result(index, || {
            sift_rs_f2b_am_plan_impact(heap, base, index, ledger, plan, out, &mut ok)
        });
    }
    ok
}
pub(crate) unsafe fn sift_f2s_member_add(
    r: *mut CSiftF2MemberRead,
    member: i64,
    key: *const i64,
) -> bool {
    let mut ok = false;
    unsafe { pg_global::result(|| sift_rs_f2b_member_add(r, member, key, &mut ok)) };
    ok
}
pub unsafe extern "C" fn sift_f2s_key_members(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    keys: *const i64,
    nkeys: u32,
    member_type: u32,
    by_key: bool,
    out: *mut CScopeMemberArrays,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f2b_key_members(SiftRsF2bKeyMembersArgs {
                heap,
                index,
                summary: summary.cast(),
                ord,
                snap,
                km,
                keys,
                nkeys,
                member_type,
                by_key,
                out,
                err: eb,
            })
        });
    }
}
