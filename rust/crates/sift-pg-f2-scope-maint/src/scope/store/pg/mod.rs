pub mod abs;
mod access;
pub mod bridge;
pub mod lin;
pub mod pred;
pub mod probe;
pub(in crate::scope::store) mod reads;
mod storage;
pub use sift_pg_agg_abi::externs::sift_scope_am_pairs;
pub mod delta_keys;
pub mod derived_relations;
pub(crate) mod fact_table;
pub mod granule_reads;
pub(crate) mod header_patch;
pub mod memory_context;
pub mod page_patch;
pub mod part_manifest;
pub mod phase_stats;
pub mod store_metadata;
#[cfg(feature = "testing")]
pub mod test_sql;
pub(crate) use crate::scope::store::pg::abs::*;
pub(crate) use crate::scope::store::pg::bridge::*;
pub(crate) use crate::scope::store::pg::lin::*;
pub(crate) use crate::scope::store::pg::page_patch::*;
pub(crate) use crate::scope::store::pg::part_manifest::*;
pub(crate) use crate::scope::store::pg::phase_stats::*;
pub(crate) use crate::scope::store::pg::pred::*;
pub(crate) use crate::scope::store::pg::probe::*;
#[cfg(feature = "testing")]
pub(crate) use crate::scope::store::pg::test_sql::sift_pg_w6a_md5_hex;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
pub(crate) fn sift_f2s_phase_visit(id: u32) {
    #[cfg(feature = "testing")]
    {
        const F2S_DOMS: &str = "scope.refresh.incremental scope.read.overlay scope.refresh.absorb scope.refresh.part_local col.derived.inputs col.compact.transform_log scope.build.scan scope.build.capture scope.pair.ckpt_v2 scope.native.v3 scope.pair.probe scope.build.project scope.pair.join scope.members.lookup scope.bridge.capture scope.build.merge";
        const F2S_SPEC: &str = "0:span_index 0:scope_cow_read 1:f2s_exclude_absorbed 2:add_hit 2:f2s_absorb 2:fresh_rows 2:with_live_row 2:f2s_moved 1:f2s_parts_meta 2:f2s_absorbed_verify 2:verify_part_rows 1:f2s_patch_counted 1:f2s_gran_counted 2:plain_measure 2:counted_bloom 2:f2s_absorb_deltas 2:moved_rows 2:f2s_diff_deltas 2:plan_deltas_unread 2:f2s_diff_parts_with_mode 3:diff_partition_parts 3:f2s_diff_parts 1:f2s_without_absorbed 1:replace_rows 1:f2s_replacements 1:replace_part 1:selected_rows 2:read_part 2:slot_entry 2:countable_col 4:scope_attrs 0:finish_maps_pick 0:map_key 0:f2s_maps_append 2:f2s_lineage_map_holds 2:f2s_lineage_plan_remap 5:attach_prepared 5:lineage_attach_run 6:input_add 6:capture_entry 6:input_at 6:write_parts 3:write_owners 6:f2s_snapshot 7:f2s_capture 7:f2s_cursor_find 6:f2s_scan 8:ckpt_diff_cb 9:refresh_parts 9:refresh_manifest_part 9:add_v3_slots 10:write_block 10:read_block 10:member_at 10:key_at 10:ordinal_at 10:lower_bound 10:index_layout 10:close_pages 10:view 10:f2s_pair_attach 10:f2s_pair_share 10:new_pages 10:f2s_pair_pages 10:finish_pages 2:maps_hold 9:plan_handoff_map 9:handoff_produced 9:plan_handoff_v3 9:coalesce_runs 5:plan_handoff_map 11:int_dim_card 0:str_dim_scan 0:f2s_dims_append 3:seed_old_dict 0:canon_plan_of 11:batch_alloc 11:read_headers 11:f2s_build_view 11:f2s_project 11:f2s_slot_granule_cols 1:granule_excl_mode 11:f2s_slot_gdesc 1:f2s_project_want 1:decode_sel 11:decode_sel 1:f2s_added_rows 1:load_partitions 12:next_group 12:emit_keys 12:join_via 12:probe_via 13:f2s_read_members 0:f2s_merge_pairs 4:scope_delta_only 14:reap_dead_builds 14:min_build_serial 14:bridge_begin 14:build_exit_cb 14:build_subxact_cb 14:build_begin 14:build_end 6:infer_shapes 7:f2s_clustering 6:f2s_input_buildable 1:part_runs_rows 1:f2s_parts_rows 6:build_serial 3:merge_scope 11:fuse_close 15:f2s_par_begin 15:write_object 15:open_merge_readers 15:range_done 15:finish_ranges 15:collect_objects 2:find_absorbed_parts 2:f2s_deltas_unread 1:map_peak";
        static MAP: std::sync::OnceLock<Vec<usize>> = std::sync::OnceLock::new();
        let map = MAP.get_or_init(|| {
            let doms: Vec<&[u8]> = F2S_DOMS.split(' ').map(str::as_bytes).collect();
            F2S_SPEC
                .split_whitespace()
                .map(|tok| {
                    tok.split_once(':')
                        .and_then(|(d, name)| {
                            let dom = doms.get(d.parse::<usize>().ok()?)?;
                            (sift_pg_f2_storage::host::bindings().crt.sift_resolve_resource_id)(
                                dom,
                                format!("{name}.visits").as_bytes(),
                            )
                        })
                        .unwrap_or(usize::MAX)
                })
                .collect()
        });
        if let Some(&rid) = map.get(id as usize).filter(|&&r| r != usize::MAX) {
            (sift_pg_f2_storage::host::bindings().crt.sift_inc_resource_visit)(rid);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = id;
}
macro_rules! pg_safe_fns {
    ($($(#[$meta:meta])* $vis:vis $name:ident$(<$($g:ident),*>)?($($params:tt)*) $(-> $ret:ty)? => $body:expr;)*) => {$(
        $(#[$meta])*
        #[allow(unused_unsafe, unused_braces)]
        $vis fn $name$(<$($g),*>)?($($params)*) $(-> $ret)? {
            unsafe { $body }
        }
    )*};
}
macro_rules! pg_safe_methods {
    ($($(#[$meta:meta])* $vis:vis $name:ident$(<$($g:ident),*>)?($($params:tt)*) $(-> $ret:ty)? => $body:expr;)*) => {$(
        $(#[$meta])*
        #[allow(unused_unsafe, unused_braces)]
        $vis fn $name$(<$($g),*>)?($($params)*) $(-> $ret)? {
            unsafe { $body }
        }
    )*};
}
pub(crate) use crate::host::sift_col_meta_read;
pub(crate) use {pg_safe_fns, pg_safe_methods};
#[inline]
pub(crate) fn host_try_copy<F: FnOnce()>(err: &mut SiftErrBuf, f: F) -> SiftStatus {
    const { assert!(!core::mem::needs_drop::<F>()) };
    unsafe { sift_pg_base::pg::pg_try_eb(err, f) }
}
#[inline]
pub(crate) fn pg_try_copy<T, F: FnOnce() -> T>(f: F) -> Result<T, sift_host::SiftError> {
    const { assert!(!core::mem::needs_drop::<F>()) };
    sift_pg_base::pg::pg_try_call(f)
}
#[inline]
pub(crate) fn pg_cur_mcxt() -> *mut HostMemCtx {
    sift_pg_base::pg::mcxt::mcxt_current()
}
#[inline]
pub(crate) fn pg_catalog_ams() -> Result<(u32, u32), sift_host::SiftError> {
    let (mut u1, mut u2, mut u3, mut u4) = (0u64, 0u64, 0u64, 0u64);
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_catalog_ams(&raw mut u1, &raw mut u2, &raw mut u3, &raw mut u4, err)
    })?;
    Ok((u1 as u32, u2 as u32))
}
#[inline]
pub(crate) fn call_host_out<T>(
    mut val: T,
    f: impl FnOnce(&mut T, *mut SiftErrBuf) -> SiftStatus,
) -> Result<T, sift_host::SiftError> {
    crate::call_host_ptr(|err| f(&mut val, err))?;
    Ok(val)
}
#[inline]
pub(crate) fn pg_alloc_raw<T>(n: usize, zero: bool) -> Result<*mut T, sift_host::SiftError> {
    let bytes = n.max(1) * core::mem::size_of::<T>();
    let mut out = ptr::null_mut();
    sift_pg_base::guard::call_host(|err| unsafe {
        out = crate::c::sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, zero, err).cast::<T>();
        if out.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
    })?;
    Ok(out)
}
#[inline]
pub(crate) fn pg_alloc_copy<T: Copy>(src: &[T]) -> Result<*mut T, sift_host::SiftError> {
    unsafe {
        let out = pg_alloc_raw::<T>(src.len(), false)?;
        sift_pg_base::guard::write_slice(out, src.as_ref());
        Ok(out)
    }
}
#[inline]
pub(crate) fn pg_alloc_pair_copy<A: Copy, B: Copy>(
    a: &[A],
    b: &[B],
    a_out: &mut *mut A,
    b_out: &mut *mut B,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let pa = pg_alloc_copy(a)?;
    let pb = match pg_alloc_copy(b) {
        Ok(p) => p,
        Err(e) => {
            unsafe { crate::c::sift_host_free(pa) };
            return Err(e);
        }
    };
    *a_out = pa;
    *b_out = pb;
    *n_out = a.len() as u32;
    Ok(())
}
#[inline]
pub(crate) fn pg_open_keymap_rel(
    sub: u64,
    heap: &HostRel,
    ix: &sift_abi::HostRel,
    spec: Option<&sift_abi::handles::SiftAggSpec>,
    second_att: bool,
    write: bool,
    out: &mut *mut sift_pg_base::abi::engine::CSiftKeyMap,
    oid_out: Option<&mut u32>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        let spec_p = spec.map_or(ptr::null(), |s| ptr::from_ref(s).cast());
        let mut a_i1: i64 = 0;
        let mut a_i2: i64 = 0;
        let mut a_p3 = core::ptr::null_mut();
        let mut a_u1: u64 = 0;
        sift_pg_base::guard::call_host(|err| match sub {
            12 => crate::scope::store::pg::storage::sift_f2s_pg_scope_relation(
                heap.as_ptr(),
                ix.as_ptr(),
                spec_p,
                &raw mut a_i1,
                &raw mut a_i2,
                &raw mut a_p3,
                err,
            ),
            13 => crate::scope::store::pg::storage::sift_f2s_pg_scope_relation_index(
                heap.as_ptr(),
                ix.as_ptr(),
                spec_p,
                &raw mut a_i1,
                &raw mut a_i2,
                &raw mut a_p3,
                &raw mut a_u1,
                err,
            ),
            _ => SiftStatus::ErrInvalidParam,
        })?;
        let rel = a_p3;
        let att = if second_att { a_i2 } else { a_i1 } as i16;
        let res: Result<(), sift_host::SiftError> = (|| {
            crate::scope::store::pg::pg_try_copy(|| *out = crate::host::sift_keymap_open(rel.cast(), att, write))?;
            if let Some(oid_out) = oid_out {
                let mut ks_u1: u64 = 0;
                sift_pg_base::guard::call_host(|err| {
                    crate::scope::store::pg::storage::sift_f2s_pg_keystore_find(
                        i64::from(att),
                        rel,
                        &raw mut ks_u1,
                        err,
                    )
                })?;
                *oid_out = ks_u1 as u32;
            }
            Ok(())
        })();
        crate::scope::store::pg::phase_stats::sift_pg_w4_table_close_nolock(&*rel.cast());
        res
    }
}
#[inline]
pub(crate) fn pg_copy_val<T, D>(val: &T, dst: &mut D) {
    unsafe {
        sift_pg_base::guard::copy_opt(
            core::ptr::from_ref(val).cast::<u8>(),
            core::ptr::from_mut(dst).cast::<u8>(),
            core::mem::size_of::<T>(),
        );
    }
}
#[inline]
pub(crate) fn pg_copy_slice_out<T: Copy>(
    src: &[T],
    ptr_out: &mut *mut T,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    if src.is_empty() {
        return Ok(());
    }
    let out = pg_alloc_copy(src)?;
    *ptr_out = out;
    *n_out = src.len() as u32;
    Ok(())
}
#[inline]
pub(crate) fn pg_mcxt_enter(
    parent: &HostMemCtx,
    name: &'static core::ffi::CStr,
) -> Result<(*mut HostMemCtx, sift_pg_base::pg::PgMcxtGuard), sift_host::SiftError> {
    let mut scx = ptr::null_mut();
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::phase_stats::sift_pg_mcxt_create(parent, name.as_ptr(), false, &mut scx, err)
    })?;
    let prev = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(scx) };
    Ok((scx, prev))
}
