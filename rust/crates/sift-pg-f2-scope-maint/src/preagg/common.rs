pub(crate) use crate::f2::consts::{
    F2C_PV_ELIDE, F2C_PV_ELIDE_CHILDREN, F2C_PV_ELIDE_GRANULE, F2C_PV_ELIDE_GROUP_END, F2C_PV_ELIDE_SAME_REFS,
    F2C_PV_LDEP_BLOOM, F2C_PV_LDEP_GRAN_FINISH, F2C_PV_LDEP_INTERSECT, F2C_PV_LDEP_MAP_HASH, F2C_PV_LDEP_RANGE_OVERLAP,
    F2C_PV_LDEP_SORT_UNIQUE, F2C_PV_LDEP_V2_CONTAINS, F2C_PV_LDEP_VEC_PUSH, F2C_PV_SOA_BINS_PICK,
    F2C_PV_SOA_BINS_TRACK, F2C_PV_SOA_PACK_BINS, F2C_PV_SOA_PACK_FACT, F2C_PV_SOA_PUT_MEAS_HEAD,
};
#[cfg(feature = "testing")]
pub(crate) use crate::f2::consts::{F2C_PV_SOA_GET_MEAS_HEAD, F2C_PV_SOA_UNPACK_BINS, F2C_PV_SOA_UNPACK_FACT};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub use sift_f2_preagg::maint_common_consts::*;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) host_alloc_array<T>(n: usize, zeroed: bool) -> *mut T => { { callback_result(alloc_typed::<T>(n.max(1), zeroed)) } };
}
#[inline]
pub(crate) unsafe fn read_pod<T: Default>(src: *const u8) -> T {
    let mut out = T::default();
    unsafe { sift_pg_base::guard::copy_opt(src, (&raw mut out).cast::<u8>(), size_of::<T>()) };
    out
}
#[inline]
pub(crate) unsafe fn write_pod_and_tail<'a, H, T>(buf: *mut u8, hdr: &H, count: usize) -> &'a mut [T] {
    unsafe {
        sift_pg_base::guard::copy_opt(core::ptr::from_ref(hdr).cast::<u8>(), buf, size_of::<H>());
        {
            let ptr: *mut T = buf.add(size_of::<H>()).cast();
            sift_pg_base::guard::opt_slice_mut(ptr, count)
        }
    }
}
#[inline]
pub(crate) fn hash_insert_unique(seen: &mut [u64], mut h: u64) -> bool {
    h |= 1;
    let mask = seen.len() - 1;
    let mut at = (h as usize) & mask;
    while seen[at] != 0 && seen[at] != h {
        at = (at + 1) & mask;
    }
    if seen[at] == 0 {
        seen[at] = h;
        true
    } else {
        false
    }
}
#[inline]
pub(crate) unsafe fn read_sec_pod<T: Default>(sec: *const c_void, len: u64) -> Option<T> {
    if sec.is_null() || (len as usize) < size_of::<T>() {
        return None;
    }
    Some(unsafe { read_pod(sec.cast::<u8>()) })
}
#[cfg(feature = "testing")]
pub use sift_pg_f2_storage::host::{SiftPreaggReadStats, SiftPreaggRefreshStats};
#[cfg(feature = "testing")]
const _: () = assert!(core::mem::size_of::<SiftPreaggRefreshStats>() == 24 * 8);
#[cfg(feature = "testing")]
const _: () = assert!(core::mem::size_of::<SiftPreaggReadStats>() == 24 * 8);
unsafe extern "C" {
    pub(crate) static sift_format_24_compat: c_int;
}
pub fn sift_f2c_phase_visit(which: c_int) {
    #[cfg(feature = "testing")]
    {
        const F2C_DOMS: &str = "col.preagg.rollup_elide col.preagg.soa_codec col.lookup.deps col.lookup.deps_v2 col.compact.hosts col.compact.plan col.preagg.null_patterns col.preagg.overlay scope.read.overlay col.derived.stream col.derived.inputs col.preagg.compact_merge col.derived.lineage col.preagg.refresh col.derived.fair_cursor col.derived.inspect col.derived.locality col.derived.refresh col.derived.schedule col.derived.seek col.derived.v3 col.granule.refresh col.lookup.raw_copy col.preagg.part_stream col.derived.demand col.journal.update col.lookup.alter";
        const F2C_SPEC: &str = "1:0:children 2:0:elide_granule 3:0:group_end 4:0:same_refs 5:0:elide 6:0:fill 7:0:read_filled 10:1:unpack_bins 11:1:get_meas_head 12:1:put_meas_head 13:1:pack_fact_cols 14:1:unpack_fact_cols 15:1:bins_pick_elide 16:1:bins_track_elide 17:1:pack_bins 20:2:bloom_may_match 21:2:deps_vec_push 22:2:range_overlaps_sorted 23:2:gran_deps_finish 24:2:i64_sets_intersect 25:2:map_key_hash 26:2:sort_unique_i64 30:3:deps_sec_validate 31:3:sorted_i64_contains 32:3:deps_pool_parse 33:3:deps_pooled_refs_validate 34:3:deps_ref_iter_next 35:3:varint_put 36:3:varint_get 40:4:add_group_ex 41:4:plan_strays 42:4:strays_of 43:4:match_hosts 44:5:epoch_end 45:5:epoch_ordered 46:5:plan_groups 47:5:compact_plan_all_cut 48:5:attach_l2_overlaps 49:5:plan_overlap 50:6:assemble 51:6:cube_nulls 52:6:gran_nulls_add 53:7:patch_open 54:8:patch_next 55:7:patch_changes 56:7:patch_close 57:9:preagg_index_finish 58:10:mark_inputs 60:11:derived_list_assemble 61:11:serialize_dict_enc 62:11:open_list_merge_sources 63:11:merge_lookup_parts 64:11:rewrite_granule_run 65:12:relink_granules 66:13:granule_digest 67:13:apply_rowbuf 68:9:derived_sources 70:14:derived_carry_records 71:14:derived_copy_granule_prefix 72:14:derived_copy_granule_suffix 73:10:source_current 74:15:derived_dirty_summary 75:15:derived_status 76:15:ledger_gens 77:12:derived_list_refs_match 78:12:preagg_validate_lookup 79:16:merge_settled_epochs 80:16:range_clean_in_plan 81:17:derived_refresh 82:17:live_tail_part 83:17:move_idle_tail 84:18:derived_output_end 85:18:fill_node 86:19:derived_cursor_find 87:19:derived_cursor_open 88:19:probe_leaf 89:9:build_parts 90:9:capture_epochs 91:9:contrib_tree_finish 92:9:derived_dir_write 93:9:derived_lower 94:9:derived_note_prev_tail 95:9:derived_same_records 96:9:derived_source_current 97:9:global_merge 98:9:layout 99:9:merge_opened_parts 100:9:preagg_mark_global_members 101:9:read_epochs 102:9:read_ledger 103:9:read_node 104:9:read_run 105:9:record_at 106:9:retire_records 107:9:retirement_diff 108:9:source_record 109:9:unchanged_sources 110:9:write_epochs 111:20:cursor_leaf_bsearch 112:20:v3_cursor_find 113:20:v3_read_root_branches 114:21:cd_read 115:21:folded_matches 116:2:derived_list_load_deps 117:2:derived_list_open_plan 118:2:lookup_plan_part 119:2:validate_part_records 120:3:deps_copy_slot 121:3:deps_encode_refs 122:3:deps_replay_refs 123:3:deps_sec_serialize 124:22:copy_granule 125:22:order_copied_dims 126:11:preagg_index_merge 127:11:retain_superseded 128:23:read_run 129:23:spill_run 130:13:begin 131:13:dicts_match 132:13:dirty_granules 133:13:image_deletes 134:13:part_dv 135:13:record_current 136:13:same_dictionary 137:13:serialize 138:13:slot 139:13:source_current 140:20:v3_check_branch 141:20:v3_branch_summary 142:18:execute_claims 143:18:flush_claims 144:18:least_loaded 145:18:assign_split 146:18:visit_parts 147:18:dispatch 148:18:derived_parallel_build 149:18:preagg_span_worker 150:18:run_schedule 151:18:derived_schedule 152:24:aborted_rows 153:12:derived_queue_change 154:9:derived_request_for_base_part 155:9:visit_derived_deps 156:9:derived_flush_requests 157:2:deps_base_part_pruned 158:2:dirty_view 159:2:lookup_attrs_mask 160:25:mvcc_lock 161:26:old_lookup_dependency 162:26:clear_lookup_columns 163:26:depend_on_lookup 164:26:list_lookup_reset 165:26:list_lookup_journal_alter 166:26:list_lookup_check_type 167:9:preagg_verdict 168:12:preagg_request_lookup 169:7:pending_mask 170:13:load_part";
        static MAP: std::sync::OnceLock<[usize; 172]> = std::sync::OnceLock::new();
        let map = MAP.get_or_init(|| {
            let doms: Vec<&[u8]> = F2C_DOMS.split(' ').map(str::as_bytes).collect();
            let mut tbl = [usize::MAX; 172];
            for tok in F2C_SPEC.split_whitespace() {
                let mut it = tok.split(':');
                if let (Some(id), Some(d), Some(name)) = (
                    it.next().and_then(|s| s.parse::<usize>().ok()),
                    it.next().and_then(|s| s.parse::<usize>().ok()),
                    it.next(),
                ) && id < tbl.len()
                    && let Some(&dom) = doms.get(d)
                {
                    tbl[id] = (sift_pg_f2_storage::host::bindings().crt.sift_resolve_resource_id)(
                        dom,
                        format!("{name}.visits").as_bytes(),
                    )
                    .unwrap_or(usize::MAX);
                }
            }
            tbl
        });
        if let Some(&rid) = usize::try_from(which).ok().and_then(|i| map.get(i)).filter(|&&r| r != usize::MAX) {
            (sift_pg_f2_storage::host::bindings().crt.sift_inc_resource_visit)(rid);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = which;
}
#[cfg(feature = "testing")]
#[inline]
pub fn f2c_phase_visit(which: c_int) {
    sift_f2c_phase_visit(which);
}
#[cfg(not(feature = "testing"))]
#[inline]
pub fn f2c_phase_visit(_which: c_int) {}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub format_24_ext_write_allowed() -> bool => { { sift_format_version >= 4 && sift_format_write_ceiling >= 4 && sift_format_24_compat >= 1 } };
}
crate::scope::store::pg::pg_safe_fns! {
    /// Converts between two identical-size `#[repr(C)]` mirrors of the same C struct without `transmute`.
    #[inline]
    pub(crate) pod_cast<A, B>(v: A) -> B => { const { assert!(size_of::<A>() == size_of::<B>()) }; let md = core::mem::ManuallyDrop::new(v); { ptr::read(ptr::from_ref(&*md).cast::<B>()) } };
}
pub use crate::pg::server::{MemoryContextAlloc, MemoryContextAllocZero, bms_add_member};
unsafe extern "C" {
    pub fn sift_manifest_read_parts(
        a0: *mut sift_abi::HostRel,
        a1: *const sift_abi::handles::SiftPartitionEntry,
        a2: *mut core::ffi::c_int,
    ) -> *mut core::ffi::c_void;
}
pub unsafe fn sift_col_delta_part_map_free(source: *mut sift_abi::handles::SiftColDeltaPartMap) {
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |eb| {
            crate::host::sift_rs_col_delta_part_map_free(source.cast(), eb)
        });
    }
}
pub use crate::abi::externs::MemoryContextDelete;
#[cfg(feature = "testing")]
pub use crate::host::sift_part_read_granule;
pub use crate::host::{
    sift_granule_chunk_len, sift_granule_f8, sift_granule_ints, sift_granule_strs, sift_part_dict_load,
};
pub use crate::pg::externs::{
    MemoryContextMemAllocated, MemoryContextRegisterResetCallback, MemoryContextReset, UnregisterSnapshot,
    bms_is_member, index_close, sift_crc32c, sift_manifest_new_gen,
};
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub sift_part_granule_dir(a0: &sift_abi::HostRel, a1: &sift_pg_col::host::types::CSiftPart,) -> *const sift_abi::ffi::CSiftGranuleDesc => { { crate::host::sift_part_granule_dir(a0.as_ptr(), a1).cast_const().cast() } };
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_part_open_desc(rel: *mut sift_abi::HostRel, desc: *const crate::shared::SiftPartDesc, part_id: u32,) -> *mut sift_pg_col::host::types::CSiftPart => { { crate::host::sift_part_open_desc(rel, desc.cast(), part_id) } };
}
#[cfg(feature = "testing")]
#[inline]
pub(crate) fn part_deletes(
    rel: &sift_abi::HostRel,
    desc: &crate::shared::SiftPartDesc,
    part_id: u32,
    part: &sift_pg_col::host::types::CSiftPart,
) -> *mut crate::shared::CDv {
    if desc.dv_blk == sift_abi::pg::INVALID_BLOCK_NUMBER {
        return core::ptr::null_mut();
    }
    unsafe {
        let rows = crate::host::f2t_dir_rows(rel, part);
        crate::host::sift_dv_read(rel, &*core::ptr::from_ref(desc).cast(), part_id, &rows).into_raw()
    }
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_bsort_begin_raw(cx: *mut c_void, budget: usize, limit: i64, dedup: bool, in_mem: bool, cmp: unsafe extern "C" fn(*const u8, u32, u64, *const u8, u32, u64, *mut c_void) -> c_int,
    arg: *mut c_void,
) -> *mut c_void => { { crate::host::sift_bsort_begin_raw(cx.cast(), budget as _, limit, dedup, in_mem, Some(cmp), arg).cast() } };
}
pub(crate) use crate::host::{sift_bsort_finish, sift_bsort_put_raw};

use super::sorted::sorted_record;

pub(crate) fn next_sorted<T: Copy>(
    sort: core::ptr::NonNull<sift_abi::handles::SiftBlockSort>,
) -> Result<Option<T>, sift_host::SiftError> {
    unsafe {
        let (mut data, mut len) = (core::ptr::null(), 0);
        if !crate::host::sift_bsort_next_raw(sort.as_ptr().cast(), &mut data, &mut len) {
            return Ok(None);
        }
        sorted_record(sift_pg_base::guard::opt_slice(data.cast(), len as usize)).map(Some)
    }
}

crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_plan_cache_get<T>(rel: *mut sift_abi::HostRel, cx: *mut sift_abi::HostMemCtx) -> *const T => { { crate::host::sift_plan_cache_get(rel, cx).cast() } };
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub sift_part_read_granule_into(a0: Option<&sift_abi::HostRel>, a1: *const sift_abi::handles::SiftPart, a2: u32, a3: *const bool, a4: *const core::ffi::c_void, a5: *mut core::ffi::c_char,) => { { crate::host::sift_part_read_granule_into( a0.map_or(ptr::null_mut(), |r| r.as_ptr()), a1.cast(), a2, a3, a4.cast(), a5.cast(), ) }; };
}
pub use crate::abi::consts::ACCESS_SHARE_LOCK;
pub use crate::abi::consts::NO_LOCK;
pub use crate::abi::pg_types::PgMemoryContextCallback as PgMcxtCallback;
pub use crate::f2::consts::DERIVED_DICT_BYTES;
pub use crate::f2::consts::FIRST_LOW_INVALID_HEAP_ATTNUM;
pub use crate::f2::consts::SIFT_AM_PREAGG;
pub use crate::f2::consts::SIFT_CLNG_GRAN_EXACT;
pub use crate::f2::consts::SIFT_F2_HOST_TABLE;
pub use crate::f2::consts::SIFT_MEM_MAX_BLOCK;
#[cfg(feature = "testing")]
pub use crate::f2::consts::SIFT_PAG_NBINS;
pub use crate::f2::consts::{SIFT_AM_SCOPE, SIFT_CLNG_GRANULE_CONCAT};
pub use crate::f2::consts::{SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BUILDING};
pub use crate::f2::consts::{
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_LIST_BYPASS_ONLY,
};
pub use crate::f2::consts::{
    SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_READY, SIFT_DERIVED_RETAINED, SIFT_DERIVED_SRC_PATCHED,
    SIFT_DERIVED_UNSETTLED_DV, SIFT_DICT_KIND_STR,
};
pub use crate::f2::consts::{SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE, SIFT_MSTEP_MORE};
pub use crate::f2::consts::{
    SIFT_PDIM_MONTH, SIFT_PMEAS_F4, SIFT_PMEAS_F8, SIFT_PMEAS_INT64, SIFT_PMEAS_NUM64, SIFT_PREAGG_GRANULE,
    SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS, SIFT_PREAGG_PART, SIFT_ROCOMPAT_SCOPE_BASE_ROWS,
    SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED,
};
pub use sift_pg_f2_storage::host::SIFT_PREAGG_MAX_SKETCHES;
pub use sift_pg_f2_storage::host::SiftPreaggSketchSpec;
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDerivedLeafInput {
    pub pruned: bool,
    pub has_derived: bool,
    pub live_enabled: bool,
    pub has_prior_cd: bool,
    pub cd_matches: bool,
    pub prior_cd_ready: bool,
    pub has_col_delta: bool,
    pub has_dv_delta: bool,
    pub baseline_valid: bool,
    pub has_rel_edit: bool,
    pub delta_bounded: bool,
}
#[inline]
pub const fn sift_derived_classify_leaf(inp: &CSiftDerivedLeafInput) -> u32 {
    if inp.pruned {
        return 4;
    }
    if !inp.has_derived {
        return 3;
    }
    if !inp.has_col_delta && !inp.has_dv_delta && !inp.has_rel_edit && (!inp.has_prior_cd || inp.cd_matches) {
        return crate::f2::consts::SIFT_COV_DIRECT;
    }
    if !inp.live_enabled || !inp.baseline_valid || !inp.delta_bounded {
        return crate::f2::consts::SIFT_COV_REFOLD;
    }
    if inp.has_prior_cd && (!inp.cd_matches || inp.has_dv_delta) && !inp.prior_cd_ready {
        return crate::f2::consts::SIFT_COV_REFOLD;
    }
    crate::f2::consts::SIFT_COV_CORRECT
}
pub(crate) use sift_pg_f2_storage::host::{sift_format_version, sift_format_write_ceiling};
#[cfg(feature = "testing")]
pub(crate) use sift_pg_f2_storage::host::{sift_preagg_read_stats, sift_preagg_refresh_stats};
pub const SIFT_AM_PROJ: core::ffi::c_int = 5;
pub const SIFT_DTRIG_MANUAL: core::ffi::c_int = 5;
pub const SIFT_LOOKUP_BUSY: core::ffi::c_int = 1;
pub const SIFT_LOOKUP_OK: core::ffi::c_int = 0;
pub const SIFT_LOOKUP_SNAPSHOT: core::ffi::c_int = 5;
pub const SIFT_STAT_PREAGG_DICT_SORT_VALUES: core::ffi::c_int = 34;
pub const SPM_COUNT: core::ffi::c_int = 1;
pub const SPM_COUNT_DISTINCT: core::ffi::c_int = 6;
pub const SPM_COUNT_STAR: core::ffi::c_int = 0;
pub const SPM_MAX: core::ffi::c_int = 5;
pub const SPM_MIN: core::ffi::c_int = 4;
