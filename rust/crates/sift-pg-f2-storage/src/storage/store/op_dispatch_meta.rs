use super::op_dispatch::{SEC_PREAGG, SIFT_SMETA_OPEN_LAZY_TOPK};
use super::types::{CPlanSnapshot, CQualInfo, CScopeMemberArrays, CSiftScopePlanSynopsis, CSiftScopeSpan};
use crate::f2::storage::abi::structs::{CSiftF2Store, CSiftPart};
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::host::{CScopePlanSynopsis, SiftScopeMetaC};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::SiftScopeLayout;
use sift_abi::{HostRel, HostSnap, PgList};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::{McxtRef, RelFields as _};
use sift_pg_sys::pg::ScanKeyData;
pub(super) unsafe fn open_preagg(rel: &HostRel, part: &CSiftPart) -> Result<*mut c_void, SiftError> {
    let part = ptr::from_ref(part).cast_mut();
    unsafe { crate::f2::storage::preagg::v2_read::section::open_preagg(rel.as_ptr(), part).map(<*mut _>::cast) }
}
pub(super) unsafe fn read_preagg(
    rel: &HostRel,
    part: &CSiftPart,
    dst: &mut [u32],
    offset: u64,
) -> Result<bool, SiftError> {
    let (part, dst_ptr, len) = (ptr::from_ref(part).cast_mut(), dst.as_mut_ptr(), core::mem::size_of_val(dst) as u64);
    unsafe {
        pg_try(move || {
            let sec = crate::f2::storage::part::base::api::sift_part_section(part, SEC_PREAGG);
            if !sec.is_null() && len > 0 {
                crate::f2::storage::part::base::api::sift_part_read_section_bytes(
                    rel.as_ptr(),
                    part,
                    sec,
                    offset,
                    len,
                    dst_ptr.cast(),
                );
            }
            !sec.is_null()
        })
    }
}
pub(super) unsafe fn has_preagg(rel: &HostRel, plan: Option<&CPlanSnapshot>) -> Result<(bool, bool), SiftError> {
    let plan = plan.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        pg_try(move || {
            let mut known = false;
            let found = if plan.is_null() {
                (crate::host::bindings().agg.sift_col_plan_synopsis_has_preagg_meta)(rel.as_ptr(), &mut known)
            } else {
                (crate::host::bindings().agg.sift_col_plan_synopsis_has_preagg)(rel.as_ptr(), plan.cast(), &mut known)
            };
            (found, known)
        })
    }
}
pub(super) fn stored_share(base: &HostRel, summary: &HostRel) -> Result<f64, SiftError> {
    unsafe {
        pg_try(move || (crate::host::bindings().scope.sift_scope_am_stored_share)(base.as_ptr(), summary.as_ptr()))
    }
}
pub(super) fn derived_share(heap: &HostRel, index: &HostRel, base: &HostRel) -> Result<f64, SiftError> {
    unsafe {
        pg_try(move || {
            (crate::host::bindings().agg.sift_agg_derived_preagg_share)(heap.as_ptr(), index.as_ptr(), base.as_ptr())
        })
    }
}
pub(super) fn leaf_holds(relid: u64, is_table: bool, att: c_int, kind: c_int) -> Result<bool, SiftError> {
    unsafe { pg_try(move || (crate::host::bindings().agg.sift_f2_ops_leaf_holds)(relid as u32, is_table, att, kind)) }
}
pub(super) unsafe fn key_leaf(store: &CSiftF2Store, path: Option<&PgList>, attno: c_int) -> Result<c_int, SiftError> {
    let store = ptr::from_ref(store).cast_mut();
    let path_ptr = path.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        let kptr = sift_pg_base::pg::list_iter::<sift_pg_base::sys::String>(path_ptr)
            .next()
            .map_or(ptr::null(), |s| sift_pg_base::sys::pg_str_value(s));
        pg_try(move || {
            let st = &*store;
            let ops = &*st.host;
            match ops.key_leaf {
                Some(f) if !kptr.is_null() => {
                    let len = core::ffi::CStr::from_ptr(kptr).to_bytes().len() as c_int;
                    f(store, attno, kptr, len)
                }
                _ => -1,
            }
        })
    }
}
pub(super) unsafe fn scope_layout(
    rel: &HostRel,
    summary: &HostRel,
    out: &mut SiftScopeLayout,
    ord: c_int,
) -> Result<bool, SiftError> {
    let (oid, rel_p, sum_p, out_p) = (rel.oid(), rel.as_ptr(), summary.as_ptr(), ptr::from_mut(out));
    unsafe {
        pg_try(move || {
            let mut ctx: sift_pg_base::abi::engine::CErrCtx = sift_pg_base::zero::FromZeros::new_zeroed();
            (crate::host::bindings().crt.sift_errctx_push)(&mut ctx, oid);
            let storage = crate::host::CSiftScopeStorage::new(rel_p, sum_p);
            let valid: bool = (crate::host::bindings().scope.sift_f2_scope_layout_storage)(&storage, ord, out_p.cast());
            (crate::host::bindings().crt.sift_errctx_pop)(&mut ctx);
            valid
        })
    }
}
pub(super) unsafe fn scope_codes(
    base: &HostRel,
    input: &[u64],
    ordinal: c_int,
    key_type: u64,
) -> Result<(u64, *mut CSiftKeyMap, *mut i64), SiftError> {
    let n = input.len();
    let codes = super::types::pg_alloc(ptr::null_mut(), n.max(1) * size_of::<i64>())?.cast::<i64>();
    let typid = key_type as u32;
    let keys = input.as_ptr().cast::<usize>();
    let base_p = base.as_ptr();
    unsafe {
        let km = pg_try(move || {
            let km = if crate::host::sift_keymap_type(typid) {
                (crate::host::bindings().scope.sift_f2_scope_keymap)(base_p, ordinal)
            } else {
                ptr::null_mut()
            };
            for i in 0..n {
                *codes.add(i) = (crate::host::bindings().agg.sift_scope_key_code)(typid, km, *keys.add(i));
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
        Ok((m as u64, km, codes))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn key_members(
    heap: &HostRel,
    rel: &HostRel,
    snap: &HostSnap,
    map: Option<&CSiftKeyMap>,
    codes: &[i64],
    out: &mut [CScopeMemberArrays],
    ord: c_int,
    member_type: u64,
    by_key: bool,
) -> Result<(), SiftError> {
    let (snap, map, codes_ptr, count, out_ptr) = (
        snap.as_ptr(),
        map.map_or(ptr::null_mut(), |m| ptr::from_ref(m).cast_mut()),
        codes.as_ptr(),
        codes.len() as u32,
        out.as_mut_ptr(),
    );
    unsafe {
        pg_try(move || {
            super::op_dispatch::sift_f2st_phase_visit(0);
            (crate::host::bindings().scope.sift_f2s_key_members)(
                heap.as_ptr(),
                rel.as_ptr(),
                ptr::null_mut(),
                ord,
                snap,
                map,
                codes_ptr.cast(),
                count,
                member_type as u32,
                by_key,
                out_ptr.cast(),
            );
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn build_router(
    rel: &HostRel,
    snap: &HostSnap,
    codes: &[i64],
    map: Option<&CSiftKeyMap>,
    span: &CSiftScopeSpan,
    ord: c_int,
    context: McxtRef<'_>,
) -> Result<*mut c_void, SiftError> {
    let (snap, codes_ptr, count, map, span, context) = (
        snap.as_ptr(),
        codes.as_ptr(),
        codes.len() as u32,
        map.map_or(ptr::null_mut(), |m| ptr::from_ref(m).cast_mut()),
        ptr::from_ref(span),
        context.as_ptr(),
    );
    unsafe {
        pg_try(move || {
            (crate::host::bindings().scope.sift_f2_scope_build_router)(
                rel.as_ptr(),
                ord,
                snap,
                codes_ptr.cast(),
                count,
                map,
                span.cast(),
                context,
            )
            .cast()
        })
    }
}
pub(super) unsafe fn open_scope(
    owner: &HostRel,
    base: &HostRel,
    meta: &mut SiftScopeMetaC,
    ord: c_int,
) -> Result<bool, SiftError> {
    let (owner_p, base_p, meta_p) = (owner.as_ptr(), base.as_ptr(), ptr::from_mut(meta));
    unsafe {
        pg_try(move || {
            (crate::host::bindings().crt.sift_horizon_vacuum_read_begin)(owner_p);
            let storage = crate::host::CSiftScopeStorage::new(base_p, owner_p);
            (crate::host::bindings().scope.sift_scope_storage_open)(
                &storage,
                ord,
                meta_p.cast(),
                SIFT_SMETA_OPEN_LAZY_TOPK,
            )
        })
    }
}
pub(super) unsafe fn close_scope(owner: &HostRel, meta: &mut SiftScopeMetaC, opened: bool) -> Result<(), SiftError> {
    let (owner_p, meta_p) = (owner.as_ptr(), ptr::from_mut(meta));
    unsafe {
        pg_try(move || {
            if opened {
                (crate::host::bindings().cube.sift_scope_meta_close)(meta_p);
            }
            (crate::host::bindings().crt.sift_horizon_vacuum_read_end)(owner_p);
        })
    }
}
pub(super) unsafe fn pairs_unchanged(
    owner: &HostRel,
    meta: &SiftScopeMetaC,
    snap: &HostSnap,
    ord: c_int,
) -> Result<bool, SiftError> {
    let (meta, snap) = (ptr::from_ref(meta), snap.as_ptr());
    unsafe { pg_try(move || (crate::host::bindings().scope.sift_f2s_pairs_unchanged)(owner.as_ptr(), ord, meta, snap)) }
}
pub(super) unsafe fn stamps_unchanged(
    summary: &HostRel,
    synopsis: &CScopePlanSynopsis,
    snap: &HostSnap,
    ord: c_int,
) -> Result<bool, SiftError> {
    let (synopsis, snap) = (ptr::from_ref(synopsis), snap.as_ptr());
    unsafe {
        pg_try(move || {
            let syn = &*synopsis;
            (crate::host::bindings().scope.sift_f2s_pairs_unchanged_stamps)(
                summary.as_ptr(),
                ord,
                syn.hdr.stamps.as_ptr().cast(),
                syn.hdr.summary_gen,
                snap,
            )
        })
    }
}
pub(super) unsafe fn read_synopsis(
    summary: &HostRel,
    synopsis: &mut CSiftScopePlanSynopsis,
) -> Result<bool, SiftError> {
    let (summary, synopsis) = (summary.as_ptr(), ptr::from_mut(synopsis));
    unsafe {
        pg_try(move || {
            let mut has = false;
            let _ =
                (crate::host::bindings().scope.sift_scope_plan_synopsis_read_meta)(summary, synopsis.cast(), &mut has);
            has
        })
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
pub(super) unsafe fn topk_reachable(
    meta: &SiftScopeMetaC,
    keys: &[i64],
    hi: i64,
    want: c_int,
) -> Result<bool, SiftError> {
    let (meta, keys_ptr, count) = (ptr::from_ref(meta), keys.as_ptr(), keys.len() as c_int);
    unsafe {
        pg_try(move || {
            (crate::host::bindings().scope.sift_f2_scope_meta_topk_in_reach)(meta, keys_ptr, count, hi, want)
        })
    }
}
pub(super) unsafe fn pair_edits(
    owner: &HostRel,
    meta: &SiftScopeMetaC,
    snap: &HostSnap,
    keys: &[i64],
    ord: c_int,
) -> Result<(bool, u64), SiftError> {
    let (owner_p, meta, snap, keys_ptr, count) =
        (owner.as_ptr(), ptr::from_ref(meta), snap.as_ptr(), keys.as_ptr(), keys.len() as u32);
    unsafe {
        pg_try(move || {
            let km = (crate::host::bindings().scope.sift_f2_scope_keymap)(owner_p, ord);
            let mut changed = ptr::null_mut();
            let mut nchanged: u32 = 0;
            let valid: bool = (crate::host::bindings().scope.sift_f2s_pair_edits)(
                owner_p,
                ord,
                meta,
                snap,
                keys_ptr,
                count,
                km,
                &mut changed,
                &mut nchanged,
            );
            if !changed.is_null() {
                crate::c::sift_host_free(changed);
            }
            (valid, u64::from(nchanged))
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn build_storage_router(
    index: &HostRel,
    summary: &HostRel,
    snap: &HostSnap,
    keys: &[i64],
    ord: c_int,
    context: McxtRef<'_>,
    member: bool,
) -> Result<*mut c_void, SiftError> {
    let (index_p, sum_p, snap, keys_ptr, count, context) =
        (index.as_ptr(), summary.as_ptr(), snap.as_ptr(), keys.as_ptr(), keys.len() as u32, context.as_ptr());
    unsafe {
        pg_try(move || {
            let storage = crate::host::CSiftScopeStorage::new(index_p, sum_p);
            if member {
                (crate::host::bindings().scope.sift_f2_scope_build_member_router_storage)(
                    &storage, ord, snap, keys_ptr, count, context,
                )
            } else {
                let span = CSiftScopeSpan { all: true, ..Default::default() };
                (crate::host::bindings().scope.sift_f2_scope_build_router_storage)(
                    &storage,
                    ord,
                    snap,
                    keys_ptr,
                    count,
                    ptr::null_mut(),
                    &raw const span,
                    context,
                )
            }
            .cast()
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn probe_members(
    index: &HostRel,
    summary: &HostRel,
    snap: &HostSnap,
    keys: &[i64],
    members: &[i64],
    keep: &mut [bool],
    ord: c_int,
) -> Result<bool, SiftError> {
    let (index_p, sum_p, snap, keys_ptr, nkeys, members_ptr, nmembers, keep_ptr) = (
        index.as_ptr(),
        summary.as_ptr(),
        snap.as_ptr(),
        keys.as_ptr(),
        keys.len() as u32,
        members.as_ptr(),
        members.len() as u32,
        keep.as_mut_ptr(),
    );
    unsafe {
        pg_try(move || {
            let storage = crate::host::CSiftScopeStorage::new(index_p, sum_p);
            (crate::host::bindings().scope.sift_f2_scope_probe_members)(
                &storage,
                ord,
                snap,
                keys_ptr,
                nkeys,
                members_ptr,
                nmembers,
                keep_ptr,
            )
        })
    }
}
pub(super) unsafe fn quals(list: &PgList, dst: &mut [CQualInfo]) -> Result<(bool, c_int), SiftError> {
    let (list, dst_ptr, cap) = (ptr::from_ref(list).cast_mut(), dst.as_mut_ptr(), dst.len() as c_int);
    unsafe {
        pg_try(move || {
            let mut count: c_int = 0;
            let valid: bool = super::types::sift_store_quals(list.cast(), dst_ptr.cast(), cap, &mut count);
            (valid, count)
        })
    }
}
pub(super) fn scoped(rel: &HostRel) -> Result<bool, SiftError> {
    unsafe { pg_try(move || super::types::sift_store_scoped(rel.as_ptr())) }
}

pub(super) unsafe fn windows(
    rel: &HostRel,
    store: &CSiftF2Store,
    quals: &[ScanKeyData],
    att: c_int,
    leaf: u64,
    los: &mut [i64],
    his: &mut [i64],
) -> Result<(bool, u64), SiftError> {
    let (store, quals_ptr, count, los_ptr, his_ptr) = (
        ptr::from_ref(store).cast_mut(),
        quals.as_ptr().cast_mut(),
        quals.len() as c_int,
        los.as_mut_ptr(),
        his.as_mut_ptr(),
    );
    unsafe {
        pg_try(move || {
            let mut windows: u64 = 0;
            let valid: bool = super::types::sift_store_windows(
                rel.as_ptr(),
                store.cast(),
                quals_ptr,
                att,
                count,
                leaf,
                los_ptr,
                his_ptr,
                &mut windows,
            );
            (valid, windows)
        })
    }
}
pub(super) fn join_stats(owner: &HostRel, ord: c_int) -> Result<(bool, f64, f64, i64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut via: i64 = 0;
            let mut rows: f64 = 0.0;
            let mut pages: f64 = 0.0;
            let joined: bool =
                super::types::sift_store_join_stats(owner.as_ptr(), ord, &mut pages, &mut rows, &mut via);
            (joined, pages, rows, via)
        })
    }
}
