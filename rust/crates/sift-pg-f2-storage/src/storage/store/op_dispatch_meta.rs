use super::op_dispatch::{SEC_PREAGG, SIFT_SMETA_OPEN_LAZY_TOPK, sift_f2_ops_leaf_holds};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
pub(super) fn count_only(spec: *mut sift_abi::handles::SiftAggSpec) -> Result<bool, SiftError> {
    unsafe { pg_try(move || crate::host::sift_agg_spec_count_only(spec.cast())) }
}
#[inline]
unsafe fn preagg_key(
    store: *const sift_pg_table::types::CSiftF2Store,
    part: *const CSiftPartDesc,
) -> (u64, u32, u32, c_int) {
    let (st, d) = unsafe { (&*store, &*part) };
    (d.part_gen, d.header_blk, st.schema_hash, st.ncols)
}
pub(super) fn cached_preagg(
    plan: *const sift_abi::handles::Plan,
    store: *const sift_pg_table::types::CSiftF2Store,
    part: *const CSiftPartDesc,
) -> Result<
    (
        bool,
        c_int,
        *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
        *const i16,
        *const f64,
        u64,
    ),
    SiftError,
> {
    let (pgen, hblk, sh, nc) = unsafe { preagg_key(store, part) };
    unsafe {
        pg_try(move || {
            let (mut loaded, mut count) = (0u64, 0 as c_int);
            let (mut cubes, mut phys, mut cov) = (ptr::null(), ptr::null(), ptr::null());
            let found = crate::f2::storage::root::cache::views::sift_plan_preagg_get(
                plan.cast(),
                pgen,
                hblk,
                sh,
                nc,
                &mut count,
                &mut cubes,
                &mut phys,
                &mut loaded,
                &mut cov,
            );
            (found, count, cubes.cast(), phys, cov, loaded)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cache_preagg(
    plan: *const sift_abi::handles::Plan,
    store: *const sift_pg_table::types::CSiftF2Store,
    part: *const CSiftPartDesc,
    count: c_int,
    descs: *const crate::f2::storage::preagg::types::SiftPreaggCubeDesc,
    physical: *const i16,
    coverage: *const f64,
    loaded: u64,
) -> Result<(), SiftError> {
    let (pgen, hblk, sh, nc) = unsafe { preagg_key(store, part) };
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::cache::views::sift_plan_preagg_put(
                plan.cast(),
                pgen,
                hblk,
                sh,
                count,
                descs.cast(),
                physical,
                nc,
                loaded,
                coverage,
            );
        })
    }
}
pub(super) fn set_coverage(
    plan: *const sift_abi::handles::Plan,
    store: *const sift_pg_table::types::CSiftF2Store,
    part: *const CSiftPartDesc,
    pos: c_int,
    coverage: f64,
) -> Result<(), SiftError> {
    let (pgen, hblk, sh, _) = unsafe { preagg_key(store, part) };
    unsafe {
        pg_try(move || {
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
    dst: *mut u8,
    offset: u64,
    len: u64,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let sec = crate::f2::storage::part::base::read::sift_part_section(part, SEC_PREAGG);
            if !sec.is_null() && !dst.is_null() {
                crate::f2::storage::part::base::api::sift_part_read_section_bytes(
                    rel,
                    part,
                    sec,
                    offset,
                    len,
                    dst.cast(),
                );
            }
            !sec.is_null()
        })
    }
}
pub(super) fn has_preagg(
    rel: *mut sift_abi::HostRel,
    plan: *mut sift_abi::handles::Plan,
) -> Result<(bool, bool), SiftError> {
    unsafe {
        pg_try(move || {
            let mut known = false;
            let found = if plan.is_null() {
                crate::host::sift_col_plan_synopsis_has_preagg_meta(rel, &mut known)
            } else {
                crate::host::sift_col_plan_synopsis_has_preagg(rel, plan.cast(), &mut known)
            };
            (found, known)
        })
    }
}
pub(super) fn stored_share(base: *mut u8, summary: *mut c_void) -> Result<f64, SiftError> {
    unsafe { pg_try(move || crate::host::sift_scope_am_stored_share(base.cast(), summary.cast())) }
}
pub(super) fn derived_share(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *mut u8,
) -> Result<f64, SiftError> {
    unsafe { pg_try(move || crate::host::sift_agg_derived_preagg_share(heap, index, base.cast())) }
}
pub(super) fn scope_eligible(spec: *mut sift_abi::handles::SiftAggSpec) -> Result<bool, SiftError> {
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
    path: *mut sift_abi::PgNode,
    attno: c_int,
) -> Result<c_int, SiftError> {
    let mut kptr: *const c_char = ptr::null();
    unsafe { super::types::sift_store_strings(path.cast(), (&raw mut kptr).cast(), 1) };
    let st_p = store;
    let att = attno;
    unsafe {
        pg_try(move || {
            let st = &*st_p;
            let ops = &*st.host;
            match ops.key_leaf {
                Some(f) if !kptr.is_null() => {
                    let len = core::ffi::CStr::from_ptr(kptr).to_bytes().len() as c_int;
                    f(st_p, att, kptr, len)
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
            let mut ctx: sift_pg_base::abi::engine::CErrCtx =
                sift_pg_base::zero::FromZeros::new_zeroed();
            crate::host::sift_errctx_push(&mut ctx, oid);
            let storage = crate::host::CSiftScopeStorage::new(rel.cast(), summary.cast());
            let valid: bool = crate::host::sift_f2_scope_layout_storage(&storage, ord, out.cast());
            crate::host::sift_errctx_pop(&mut ctx);
            valid
        })
    }
}
pub(super) fn scope_codes(
    base: *mut u8,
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
    let n = count.max(0) as usize;
    let codes = super::types::pg_alloc(ptr::null_mut(), n.max(1) * size_of::<i64>())?.cast::<i64>();
    let rel = base;
    let ord = ordinal;
    let typid = key_type as u32;
    let keys = input.cast::<usize>();
    let km = unsafe {
        pg_try(move || {
            let km = if crate::host::sift_keymap_type(typid) {
                crate::host::sift_f2_scope_keymap(rel.cast(), ord)
            } else {
                ptr::null_mut()
            };
            for i in 0..n {
                *codes.add(i) = crate::host::sift_scope_key_code(typid, km, *keys.add(i));
            }
            km
        })?
    };
    let sl = unsafe { crate::guard::opt_slice_mut(codes, n) };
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
pub(super) fn unregister(snap: *mut sift_abi::HostSnap) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            super::op_dispatch::UnregisterSnapshot(snap);
        })
    }
}

pub(super) fn key_members(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    map: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    codes: *mut c_void,
    out: *mut c_void,
    ord: c_int,
    count: u64,
    member_type: u64,
    by_key: bool,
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

pub(super) fn build_router(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    codes: *mut c_void,
    map: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    span: *mut c_void,
    ord: c_int,
    count: u64,
    context: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            let cx = context;
            let router = crate::host::sift_f2_scope_build_router(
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
    base: *mut u8,
    meta: *mut c_void,
    ord: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            super::op_dispatch::sift_horizon_vacuum_read_begin(owner.cast());
            let storage = crate::host::CSiftScopeStorage::new(base.cast(), owner.cast());
            let opened: bool = crate::host::sift_scope_storage_open(
                &storage,
                ord,
                meta.cast(),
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
    summary: *mut sift_abi::HostRel,
    synopsis: *mut crate::host::CScopePlanSynopsis,
    snap: *mut sift_abi::HostSnap,
    ord: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let syn = &*synopsis;
            let unchanged: bool = crate::host::sift_f2s_pairs_unchanged_stamps(
                summary,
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
    scratch: *mut sift_abi::HostMemCtx,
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
    summary: *mut sift_abi::HostRel,
    synopsis: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let mut has = false;
            let _ =
                crate::host::sift_scope_plan_synopsis_read_meta(summary, synopsis.cast(), &mut has);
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
            let mut plan: u64 = 0;
            let memo: *mut c_void = super::op_dispatch::sift_col_plan_memo(&mut plan).cast();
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

pub(super) fn build_storage_router(
    index: *mut sift_abi::HostRel,
    summary: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    keys: *mut c_void,
    ord: c_int,
    count: c_int,
    context: *mut sift_abi::HostMemCtx,
    member: bool,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            let storage = crate::host::CSiftScopeStorage::new(index.cast(), summary.cast());
            let router = if member {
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

pub(super) fn probe_members(
    index: *mut sift_abi::HostRel,
    summary: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    keys: *mut c_void,
    members: *mut c_void,
    keep: *mut c_void,
    ord: c_int,
    nkeys: u64,
    nmembers: u64,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let storage = crate::host::CSiftScopeStorage::new(index.cast(), summary.cast());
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
fn with_scope_ops<T: Copy>(
    f: impl Copy + FnOnce(*const sift_abi::handles::SiftScopeOps) -> T,
) -> Result<T, SiftError> {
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

pub(super) fn route_key(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    pairs: *mut c_void,
    index: *mut sift_abi::HostRel,
    ord: *mut c_void,
    keys: *mut c_void,
    fact_att: c_int,
    pairs_att: c_int,
    summary_out: *mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        with_scope_ops(move |scope_ops| {
            crate::host::sift_agg_scope_route_key(
                scope_ops,
                root.cast(),
                fact.cast(),
                pairs.cast(),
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
    root: *mut sift_abi::HostPlannerInfo,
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
                fact.cast(),
                dim.cast(),
                index.cast(),
                fact_att as i16,
                ord.cast(),
                summary.cast(),
            )
        })
    }
}
pub(super) fn quals(
    list: *mut sift_abi::PgList,
    dst: *mut u8,
    cap: c_int,
) -> Result<(bool, c_int), SiftError> {
    unsafe {
        pg_try(move || {
            let mut count: c_int = 0;
            let valid: bool =
                super::types::sift_store_quals(list.cast(), dst.cast(), cap, &mut count);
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

pub(super) fn windows(
    rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    quals: *mut sift_abi::handles::ScanKeyData,
    att: c_int,
    count: c_int,
    leaf: u64,
    los: *mut c_void,
    his: *mut c_void,
) -> Result<(bool, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut windows: u64 = 0;
            let valid: bool = super::types::sift_store_windows(
                rel,
                store.cast(),
                quals.cast(),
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
            let mut via: i64 = 0;
            let mut rows: f64 = 0.0;
            let mut pages: f64 = 0.0;
            let joined: bool = super::types::sift_store_join_stats(
                owner.cast(),
                ord,
                &mut pages,
                &mut rows,
                &mut via,
            );
            (joined, pages, rows, via)
        })
    }
}
