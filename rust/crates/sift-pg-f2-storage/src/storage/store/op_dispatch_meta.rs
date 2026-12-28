use super::op_dispatch::{SEC_PREAGG, SIFT_SMETA_OPEN_LAZY_TOPK, sift_f2_ops_leaf_holds};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
#[repr(C)]
struct CHostOpsKeyLeaf {
    _pad: [u8; 120],
    key_leaf: Option<unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int>,
}
fn scope_storage(base: *mut c_void, summaries: *mut c_void) -> crate::host::CSiftScopeStorage {
    crate::host::CSiftScopeStorage {
        base,
        summaries,
        summary_gen: 0,
        build: core::ptr::null_mut(),
        publication_cost: 0,
    }
}
pub(super) fn count_only(spec: *mut c_void) -> Result<bool, SiftError> {
    unsafe { pg_try(move || crate::host::sift_agg_spec_count_only(spec.cast())) }
}
pub(super) fn cached_preagg(
    plan: *mut c_void,
    store: *mut sift_pg_table::types::CSiftF2Store,
    part: *mut c_void,
) -> Result<(bool, c_int, *mut c_void, *mut c_void, *mut c_void, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut loaded = 0u64;
            let mut count: c_int = 0;
            let st = &*store;
            let d = &*part.cast::<CSiftPartDesc>();
            let (pgen, hblk, sh, nc) = (d.part_gen, d.header_blk, st.schema_hash, st.ncols);
            let (mut cubes, mut phys, mut cov) = (ptr::null(), ptr::null(), ptr::null());
            let found: bool = crate::f2::storage::root::cache::views::sift_plan_preagg_get(
                crate::f2::storage::root::cache::views::SiftPlanPreaggGetArgs {
                    snap: plan.cast(),
                    part_gen: pgen,
                    header_blk: hblk,
                    schema_hash: sh,
                    nphys: nc,
                    ncubes: &mut count,
                    cubes: &mut cubes,
                    phys: &mut phys,
                    cov_loaded: &mut loaded,
                    cov: &mut cov,
                },
            );
            let descs: *mut c_void = cubes.cast_mut();
            let physical: *mut c_void = phys.cast_mut().cast();
            let coverage: *mut c_void = cov.cast_mut().cast();
            (found, count, descs, physical, coverage, loaded)
        })
    }
}
pub(super) struct CachePreaggArgs {
    pub(super) plan: *mut c_void,
    pub(super) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(super) part: *mut c_void,
    pub(super) count: c_int,
    pub(super) descs: *mut c_void,
    pub(super) physical: *mut c_void,
    pub(super) coverage: *mut c_void,
    pub(super) loaded: u64,
}
pub(super) fn cache_preagg(
    CachePreaggArgs {
        plan,
        store,
        part,
        count,
        descs,
        physical,
        coverage,
        loaded,
    }: CachePreaggArgs,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let st = &*store;
            let d = &*part.cast::<CSiftPartDesc>();
            let (pgen, hblk, sh, nc) = (d.part_gen, d.header_blk, st.schema_hash, st.ncols);
            crate::f2::storage::root::cache::views::sift_plan_preagg_put(
                crate::f2::storage::root::cache::views::SiftPlanPreaggPutArgs {
                    snap: plan.cast(),
                    part_gen: pgen,
                    header_blk: hblk,
                    schema_hash: sh,
                    ncubes: count,
                    cubes: descs,
                    phys: physical.cast(),
                    nphys: nc,
                    cov_loaded: loaded,
                    cov: coverage.cast(),
                },
            );
        })
    }
}
pub(super) fn set_coverage(
    plan: *mut c_void,
    store: *mut sift_pg_table::types::CSiftF2Store,
    part: *mut sift_pg_col::host::types::CSiftPart,
    pos: c_int,
    coverage: f64,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let st = &*store;
            let d = &*part.cast::<CSiftPartDesc>();
            let (pgen, hblk, sh) = (d.part_gen, d.header_blk, st.schema_hash);
            crate::f2::storage::root::cache::views::sift_plan_preagg_set_cov(
                plan.cast(),
                pgen,
                hblk,
                sh,
                pos,
                coverage,
            );
        })
    }
}
pub(super) fn open_preagg(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || crate::host::sift_preagg_part_open(rel, part).cast()) }
}
pub(super) fn read_preagg(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    dst: *mut c_void,
    offset: u64,
    len: u64,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let sec = crate::f2::storage::part::base::read::sift_part_section(part, SEC_PREAGG);
            let exists: bool = !sec.is_null();
            if !sec.is_null() && !dst.is_null() {
                crate::f2::storage::part::base::api::sift_part_read_section_bytes(
                    rel, part, sec, offset, len, dst,
                );
            }
            exists
        })
    }
}
pub(super) fn has_preagg(
    rel: *mut sift_abi::HostRel,
    plan: *mut c_void,
) -> Result<(bool, bool), SiftError> {
    unsafe {
        pg_try(move || {
            let mut known = false;
            let found: bool = if plan.is_null() {
                crate::host::sift_col_plan_synopsis_has_preagg_meta(rel, &mut known)
            } else {
                crate::host::sift_col_plan_synopsis_has_preagg(rel, plan, &mut known)
            };
            let has_info: bool = known;
            (found, has_info)
        })
    }
}
pub(super) fn stored_share(base: *mut c_void, summary: *mut c_void) -> Result<f64, SiftError> {
    unsafe { pg_try(move || crate::host::sift_scope_am_stored_share(base, summary)) }
}
pub(super) fn derived_share(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *mut c_void,
) -> Result<f64, SiftError> {
    unsafe { pg_try(move || crate::host::sift_agg_derived_preagg_share(heap, index, base)) }
}
pub(super) fn scope_eligible(spec: *mut c_void) -> Result<bool, SiftError> {
    unsafe { pg_try(move || crate::host::sift_agg_two_scope_eligible(spec.cast())) }
}
pub(super) fn leaf_holds(
    relid: u64,
    is_table: bool,
    att: c_int,
    kind: c_int,
) -> Result<bool, SiftError> {
    unsafe { pg_try(move || sift_f2_ops_leaf_holds(relid as u32, is_table, att, kind)) }
}
pub(super) fn key_leaf(
    store: *mut sift_pg_table::types::CSiftF2Store,
    path: *mut c_void,
    attno: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut kptr: *const c_char = ptr::null();
        super::types::sift_store_strings(path, (&raw mut kptr).cast(), 1);
        let (st_p, att) = (store, attno);
        pg_try(move || {
            let st = &*st_p;
            let ops = &*st.host.cast::<CHostOpsKeyLeaf>();
            match ops.key_leaf {
                Some(f) if !kptr.is_null() => {
                    let len = core::ffi::CStr::from_ptr(kptr).to_bytes().len() as i32;
                    f(st_p.cast(), att, kptr, len)
                }
                _ => -1,
            }
        })
    }
}
pub(super) fn scope_layout(
    rel: *mut sift_abi::HostRel,
    summary: *mut c_void,
    out: *mut c_void,
    ord: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let oid = crate::f2::storage::compact::runner::f2cv_op::sift_f2v_rel_id(rel);
            let mut ctx: sift_pg_base::abi::engine::CErrCtx = FromZeros::new_zeroed();
            crate::host::sift_errctx_push(&mut ctx, oid);
            let storage = scope_storage(rel.cast(), summary);
            let valid: bool = crate::host::sift_f2_scope_layout_storage(&storage, ord, out.cast());
            crate::host::sift_errctx_pop(&mut ctx);
            valid
        })
    }
}
pub(super) fn scope_codes(
    base: *mut c_void,
    input: *mut c_void,
    ordinal: c_int,
    count: c_int,
    key_type: u64,
) -> Result<
    (
        u64,
        *mut sift_pg_base::abi::engine::CSiftKeyMap,
        *mut c_void,
    ),
    SiftError,
> {
    unsafe {
        let n = count.max(0) as usize;
        let codes =
            super::types::pg_alloc(ptr::null_mut(), n.max(1) * size_of::<i64>())?.cast::<i64>();
        let (rel, ord, typid) = (base, ordinal, key_type as u32);
        let keys = input.cast::<usize>();
        let km = pg_try(move || {
            let km = if crate::host::sift_keymap_type(typid) {
                crate::host::sift_f2_scope_keymap(rel.cast(), ord)
            } else {
                ptr::null_mut()
            };
            for i in 0..n {
                *codes.add(i) = crate::host::sift_scope_key_code(typid, km, *keys.add(i));
            }
            km
        })?;
        let sl = crate::guard::opt_slice_mut(codes, n);
        sl.sort_unstable();
        let mut m = 0usize;
        for i in 0..sl.len() {
            if m == 0 || sl[i] != sl[m - 1] {
                sl[m] = sl[i];
                m += 1;
            }
        }
        let distinct: u64 = m as u64;
        let map: *mut sift_pg_base::abi::engine::CSiftKeyMap = km;
        let values: *mut c_void = codes.cast();
        Ok((distinct, map, values))
    }
}
pub(super) fn unregister(snap: *mut sift_abi::HostSnap) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            super::op_dispatch::UnregisterSnapshot(snap);
        })
    }
}
pub(super) struct KeyMembersArgs {
    pub(super) heap: *mut sift_abi::HostRel,
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) snap: *mut sift_abi::HostSnap,
    pub(super) map: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(super) codes: *mut c_void,
    pub(super) out: *mut c_void,
    pub(super) ord: c_int,
    pub(super) count: u64,
    pub(super) member_type: u64,
    pub(super) by_key: bool,
}
pub(super) fn key_members(
    KeyMembersArgs {
        heap,
        rel,
        snap,
        map,
        codes,
        out,
        ord,
        count,
        member_type,
        by_key,
    }: KeyMembersArgs,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            super::op_dispatch::sift_f2st_phase_visit(0);
            let (lo, hi) = (count as u32, member_type as u32);
            crate::host::sift_f2s_key_members(
                heap,
                rel,
                ptr::null_mut(),
                ord,
                snap,
                map,
                codes.cast(),
                lo,
                hi,
                by_key,
                out.cast(),
            );
        })
    }
}
pub(super) struct BuildRouterArgs {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) snap: *mut sift_abi::HostSnap,
    pub(super) codes: *mut c_void,
    pub(super) map: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(super) span: *mut c_void,
    pub(super) ord: c_int,
    pub(super) count: u64,
    pub(super) context: *mut sift_abi::HostMemCtx,
}
pub(super) fn build_router(
    BuildRouterArgs {
        rel,
        snap,
        codes,
        map,
        span,
        ord,
        count,
        context,
    }: BuildRouterArgs,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            let cx = context;
            let router: *mut c_void = crate::host::sift_f2_scope_build_router(
                rel,
                ord,
                snap,
                codes.cast(),
                count as u32,
                map,
                span.cast(),
                cx,
            )
            .cast();
            router
        })
    }
}
pub(super) fn open_scope(
    owner: *mut c_void,
    base: *mut c_void,
    meta: *mut c_void,
    ord: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            super::op_dispatch::sift_horizon_vacuum_read_begin(owner.cast());
            let storage = scope_storage(base, owner);
            let opened: bool = crate::host::sift_scope_storage_open(
                &storage,
                ord,
                meta,
                SIFT_SMETA_OPEN_LAZY_TOPK,
            );
            opened
        })
    }
}
pub(super) fn close_scope(
    owner: *mut c_void,
    meta: *mut c_void,
    opened: bool,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            if opened {
                crate::host::sift_scope_meta_close(meta.cast());
            }
            crate::host::sift_horizon_vacuum_read_end(owner.cast());
        })
    }
}
pub(super) fn fresh_snapshot() -> Result<*mut sift_abi::HostSnap, SiftError> {
    unsafe { pg_try(move || crate::host::sift_f2s_fresh_snapshot()) }
}
pub(super) fn pairs_unchanged(
    owner: *mut c_void,
    meta: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    ord: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || crate::host::sift_f2s_pairs_unchanged(owner.cast(), ord, meta.cast(), snap))
    }
}
pub(super) fn stamps_unchanged(
    summary: *mut c_void,
    synopsis: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    ord: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let syn = &*synopsis.cast::<crate::host::CScopePlanSynopsis>();
            let unchanged: bool = crate::host::sift_f2s_pairs_unchanged_stamps(
                summary.cast(),
                ord,
                syn.hdr.stamps.as_ptr().cast(),
                syn.hdr.summary_gen,
                snap,
            );
            unchanged
        })
    }
}
pub(super) fn find_l2(
    meta: *mut c_void,
    scratch: *mut c_void,
    key: i64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_scope_l2_find(meta.cast(), key, scratch.cast())
                .cast_mut()
                .cast()
        })
    }
}
pub(super) fn read_synopsis(
    summary: *mut c_void,
    synopsis: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let mut has = false;
            let _ = crate::host::sift_scope_plan_synopsis_read_meta(
                summary.cast(),
                synopsis.cast(),
                &mut has,
            );
            let present: bool = has;
            present
        })
    }
}
pub(super) fn find_key(synopsis: *mut c_void, key: i64) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_scope_plan_synopsis_find_key(synopsis.cast(), key)
                .cast_mut()
                .cast()
        })
    }
}
pub(super) fn may_have_key(synopsis: *mut c_void, key: i64) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || crate::host::sift_scope_plan_synopsis_may_have_key(synopsis.cast(), key))
    }
}
pub(super) fn plan_memo() -> Result<(*mut c_void, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut plan = 0u64;
            let memo: *mut c_void = super::op_dispatch::sift_col_plan_memo(&mut plan);
            (memo, plan)
        })
    }
}
pub(super) fn topk_reachable(
    meta: *mut c_void,
    keys: *mut c_void,
    count: c_int,
    hi: i64,
    want: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_f2_scope_meta_topk_in_reach(meta.cast(), keys.cast(), count, hi, want)
        })
    }
}
pub(super) fn pair_edits(
    owner: *mut c_void,
    meta: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    keys: *mut c_void,
    ord: c_int,
    count: c_int,
) -> Result<(bool, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let km = crate::host::sift_f2_scope_keymap(owner.cast(), ord);
            let mut changed = ptr::null_mut();
            let mut nchanged: u32 = 0;
            let valid: bool = crate::host::sift_f2s_pair_edits(
                owner.cast(),
                ord,
                meta.cast(),
                snap,
                keys.cast(),
                count as u32,
                km,
                &mut changed,
                &mut nchanged,
            );
            if !changed.is_null() {
                crate::c::sift_host_free(changed);
            }
            let changed: u64 = u64::from(nchanged);
            (valid, changed)
        })
    }
}
pub(super) struct BuildStorageRouterArgs {
    pub(super) index: *mut sift_abi::HostRel,
    pub(super) summary: *mut c_void,
    pub(super) snap: *mut sift_abi::HostSnap,
    pub(super) keys: *mut c_void,
    pub(super) ord: c_int,
    pub(super) count: c_int,
    pub(super) context: *mut sift_abi::HostMemCtx,
    pub(super) member: bool,
}
pub(super) fn build_storage_router(
    BuildStorageRouterArgs {
        index,
        summary,
        snap,
        keys,
        ord,
        count,
        context,
        member,
    }: BuildStorageRouterArgs,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            let storage = scope_storage(index.cast(), summary);
            let router: *mut c_void = if member {
                crate::host::sift_f2_scope_build_member_router_storage(
                    &storage,
                    ord,
                    snap,
                    keys.cast(),
                    count as u32,
                    context,
                )
            } else {
                let span = super::types::CSiftScopeSpan {
                    all: true,
                    ..Default::default()
                };
                crate::host::sift_f2_scope_build_router_storage(
                    &storage,
                    ord,
                    snap,
                    keys.cast(),
                    count as u32,
                    ptr::null_mut(),
                    (&raw const span),
                    context,
                )
            }
            .cast();
            router
        })
    }
}
pub(super) struct ProbeMembersArgs {
    pub(super) index: *mut sift_abi::HostRel,
    pub(super) summary: *mut c_void,
    pub(super) snap: *mut sift_abi::HostSnap,
    pub(super) keys: *mut c_void,
    pub(super) members: *mut c_void,
    pub(super) keep: *mut c_void,
    pub(super) ord: c_int,
    pub(super) nkeys: u64,
    pub(super) nmembers: u64,
}
pub(super) fn probe_members(
    ProbeMembersArgs {
        index,
        summary,
        snap,
        keys,
        members,
        keep,
        ord,
        nkeys,
        nmembers,
    }: ProbeMembersArgs,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let storage = scope_storage(index.cast(), summary);
            let found: bool = crate::host::sift_f2_scope_probe_members(
                &storage,
                ord,
                snap,
                keys.cast(),
                nkeys as u32,
                members.cast(),
                nmembers as u32,
                keep.cast(),
            );
            found
        })
    }
}
fn with_scope_ops<T: Copy>(f: impl Copy + FnOnce(*const c_void) -> T) -> Result<T, SiftError> {
    unsafe { pg_try(move || f((&raw const super::op_dispatch::sift_f2_scope_ops).cast())) }
}
pub(super) fn upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input: *mut c_void,
    output: *mut c_void,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<(), SiftError> {
    unsafe {
        with_scope_ops(move |scope_ops| {
            crate::host::sift_agg_scope_upper_paths(
                scope_ops,
                root,
                input.cast(),
                output.cast(),
                extra,
            );
        })
    }
}
pub(super) fn topk_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input: *mut c_void,
    output: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        with_scope_ops(move |scope_ops| {
            crate::host::sift_agg_scope_topk_paths(scope_ops, root, input.cast(), output.cast());
        })
    }
}
pub(super) struct RouteKeyArgs {
    pub(super) root: *mut c_void,
    pub(super) fact: *mut c_void,
    pub(super) pairs: *mut c_void,
    pub(super) index: *mut sift_abi::HostRel,
    pub(super) ord: *mut c_void,
    pub(super) keys: *mut c_void,
    pub(super) fact_att: c_int,
    pub(super) pairs_att: c_int,
    pub(super) summary_out: *mut u32,
}
pub(super) fn route_key(
    RouteKeyArgs {
        root,
        fact,
        pairs,
        index,
        ord,
        keys,
        fact_att,
        pairs_att,
        summary_out,
    }: RouteKeyArgs,
) -> Result<bool, SiftError> {
    unsafe {
        with_scope_ops(move |scope_ops| {
            crate::host::sift_agg_scope_route_key(
                scope_ops,
                root.cast(),
                fact,
                pairs,
                index.cast(),
                fact_att as i16,
                pairs_att as i16,
                ord.cast(),
                keys.cast(),
                summary_out,
            )
        })
    }
}
pub(super) fn route_member(
    root: *mut c_void,
    fact: *mut c_void,
    dim: *mut c_void,
    index: *mut sift_abi::HostRel,
    ord: *mut c_void,
    summary: *mut c_void,
    fact_att: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        with_scope_ops(move |scope_ops| {
            crate::host::sift_agg_scope_route_member(
                scope_ops,
                root.cast(),
                fact,
                dim,
                index.cast(),
                fact_att as i16,
                ord.cast(),
                summary.cast(),
            )
        })
    }
}
pub(super) fn quals(
    list: *mut c_void,
    dst: *mut c_void,
    cap: c_int,
) -> Result<(bool, c_int), SiftError> {
    unsafe {
        pg_try(move || {
            let mut count: c_int = 0;
            let valid: bool = super::types::sift_store_quals(list, dst, cap, &mut count);
            (valid, count)
        })
    }
}
pub(super) fn visible(rel: *mut sift_abi::HostRel) -> Result<f64, SiftError> {
    unsafe { pg_try(move || super::types::sift_store_visible(rel)) }
}
pub(super) fn blocks(rel: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    unsafe { pg_try(move || super::types::sift_store_blocks(rel)) }
}
pub(super) fn scoped(rel: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    unsafe { pg_try(move || super::types::sift_store_scoped(rel)) }
}
pub(super) struct WindowsArgs {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(super) quals: *mut c_void,
    pub(super) att: c_int,
    pub(super) count: c_int,
    pub(super) leaf: u64,
    pub(super) los: *mut c_void,
    pub(super) his: *mut c_void,
}
pub(super) fn windows(
    WindowsArgs {
        rel,
        store,
        quals,
        att,
        count,
        leaf,
        los,
        his,
    }: WindowsArgs,
) -> Result<(bool, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut windows = 0u64;
            let valid: bool = super::types::sift_store_windows(
                rel,
                store.cast(),
                quals,
                att,
                count,
                leaf,
                los.cast(),
                his.cast(),
                &mut windows,
            );
            (valid, windows)
        })
    }
}
pub(super) fn join_stats(
    owner: *mut c_void,
    ord: c_int,
) -> Result<(bool, f64, f64, i64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut via = 0i64;
            let mut rows: f64 = 0.0;
            let mut pages: f64 = 0.0;
            let joined: bool =
                super::types::sift_store_join_stats(owner, ord, &mut pages, &mut rows, &mut via);
            (joined, pages, rows, via)
        })
    }
}
