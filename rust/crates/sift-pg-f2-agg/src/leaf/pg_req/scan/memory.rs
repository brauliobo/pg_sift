use core::ffi::c_void;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::pg::mcxt_current;
use sift_pg_base::pg_try_status_fns;

sift_pg_base::pg_status! {
    pub(crate) fn sift_pg_f2scan_memory_context_mem_allocated(p_0: *mut *mut sift_abi::HostMemCtx, u64_0: *mut u64);
    pub(crate) fn sift_pg_f2scan_relation_get_descr(p_0: *mut sift_abi::HostRel, p_1: *mut *mut sift_abi::PgTupleDesc, p_2: *mut *mut sift_abi::PgList, p_3: *mut *mut core::ffi::c_char, p_4: *mut *mut c_void, p_5: *mut *mut i16, b_0: bool, u32_0: *mut u32, u32_1: *mut u32, u32_2: *mut u32, u32_3: *mut u32, u64_0: *mut u64, i32_1: *mut i32);
    pub(crate) fn sift_pg_f2scan_agg_preagg_try_granule(p_0: *mut *mut c_void, p_1: *mut *mut c_void, p_2: *mut *mut c_void, p_3: *mut *mut c_void, p_4: *mut *mut c_void, p_5: *mut *mut c_void, p_6: *mut *mut c_void, p_7: *mut *mut c_void, p_8: *mut *mut c_void, p_9: *mut *mut c_void);
    pub(crate) fn sift_pg_f2scan_value(p_0: *mut *mut c_void, p_1: *mut *mut c_void);
    pub(crate) fn sift_pg_f2scan_col_amcanreturn(p_0: *mut sift_abi::HostRel, b_0: *mut bool, i32_1: i32);
    pub(crate) fn sift_pg_f2scan_rel_must_exist(u32_0: *mut u32);
    pub(crate) fn sift_pg_f2scan_col_plan_memo(p_0: *mut *mut sift_abi::HostMemCtx, p_1: *mut *mut sift_pg_sys::pg::HTAB, u64_0: u64);
    pub(crate) fn sift_pg_f2scan_col_plan_memo_find_rel(p_0: *mut sift_pg_sys::pg::HTAB, p_1: *mut *mut c_void, b_0: bool, u32_0: u32, u32_1: *mut u32, u64_0: *mut u64);
    pub(crate) fn sift_pg_f2scan_col_plan_rel_key(p_0: *mut sift_pg_sys::pg::HTAB, p_1: *mut *mut c_void, p_2: *mut *mut sift_abi::handles::SiftPlanRelKey, b_0: bool, u32_0: u32);
    pub(crate) fn sift_pg_f2scan_pdel_lookup(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut *mut sift_abi::handles::SiftPendDelIndex);
    pub(crate) fn sift_pg_f2scan_f2_pin_slot_attach(p_0: *mut sift_abi::handles::SiftF2PartPin, p_1: *mut sift_abi::handles::SiftF2PinSlot, p_2: *mut sift_abi::handles::SiftF2PartPin);
    pub(crate) fn sift_pg_f2scan_f2_view_part_open(p_0: *mut sift_abi::HostRel, p_1: *mut sift_pg_base::abi::CSiftPartDesc, p_2: *mut sift_abi::handles::SiftF2Store, p_3: *mut *mut sift_abi::handles::SiftPart, b_0: bool, u32_0: u32);
}

pg_try_status_fns! {
    pub(crate) sift_pg_f2scan_mem_allocset_create(p_0: *mut c_void, p_1: *mut core::ffi::c_char, p_2: *mut *mut sift_abi::HostMemCtx) => {
        let cx = if p_0.is_null() { mcxt_current() } else { p_0.cast() };
        *p_2 = sift_pg_agg_exec::host::sift_mem_allocset_create(cx, p_1);
    };
    pub(crate) sift_pg_f2scan_mem_allocset_exact_create(p_0: *mut c_void, p_1: *mut core::ffi::c_char, p_2: *mut *mut sift_abi::HostMemCtx) => {
        let cx = if p_0.is_null() { mcxt_current() } else { p_0.cast() };
        *p_2 = sift_pg_agg_exec::host::sift_mem_allocset_exact_create(cx, p_1);
    };
    pub(crate) sift_pg_f2scan_f2_rel(p_0: *mut sift_abi::HostRel, p_1: *mut *mut sift_abi::handles::SiftF2Rel) => *p_1 = sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel(p_0).cast();
    pub(crate) sift_pg_f2scan_f2_store_open(p_0: *mut sift_abi::HostRel, p_1: *mut *mut sift_abi::handles::SiftF2Store) => *p_1 = sift_pg_f2_storage::storage::store::sift_f2_store_open(p_0).cast();
    pub(crate) sift_pg_f2scan_f2_store_from_oid(p_1: *mut *mut sift_abi::handles::SiftF2Store, u32_0: u32) => *p_1 = sift_pg_f2_storage::storage::store::sift_f2_store_from_oid(u32_0).as_ptr().cast();
    pub(crate) sift_pg_f2scan_col_plan_rel(p_0: *mut sift_abi::HostRel, p_1: *mut *mut sift_abi::handles::SiftColRel) => *p_1 = crate::common::host_arg(sift_pg_col::am::index_api::sift_col_plan_rel(p_0));
    pub(crate) sift_pg_f2scan_f2_store_rel(p_0: *mut sift_abi::handles::SiftF2Store, p_1: *mut sift_abi::handles::SiftF2Rel) => {
        let v = sift_pg_f2_storage::storage::part::marks::sift_f2_store_rel(p_0.cast());
        ptr::write(p_1.cast(), v);
    };
    pub(crate) sift_pg_f2scan_col_index_oid_engine(u32_0: u32, i32_1: *mut i32) => *i32_1 = sift_pg_col::am::index_api::sift_col_index_oid_engine(u32_0) as i32;
    pub(crate) sift_pg_f2scan_tbl_f2_paths_ready(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftF2Store, b_0: *mut bool) => *b_0 = sift_pg_table::f2::api_ddl::sift_tbl_f2_paths_ready(&*p_0, &*p_1.cast());
    pub(crate) sift_pg_f2scan_stage_dead(p_0: *mut sift_abi::HostRel, p_1: *mut *mut u64, p_2: *mut sift_abi::HostSnap, i32_1: *mut i32) => *p_1 = sift_pg_f2_storage::storage::l0::ops::stage::api::sift_stage_dead(p_0, p_2, i32_1);
    pub(crate) sift_pg_f2scan_stage_has_pending(p_0: *mut sift_abi::HostRel, b_0: *mut bool) => *b_0 = sift_pg_f2_storage::storage::l0::ops::stage::stage_exports::sift_stage_has_pending(p_0);
    pub(crate) sift_pg_f2scan_f2_staged_index(p_0: *mut u64, p_1: *mut *mut sift_abi::handles::SiftPendDelIndex, i32_1: i32) => *p_1 = sift_pg_f2_storage::storage::root::entry::sift_f2_staged_index(sift_pg_base::guard::opt_slice(p_0, i32_1.max(0) as usize)).map_or(core::ptr::null_mut(), |px| px.as_ptr().cast());
    pub(crate) sift_pg_f2scan_plan_cache_get(p_0: *mut sift_abi::HostRel, p_2: *mut c_void, p_3: *mut *mut sift_abi::handles::SiftPlanSnapshot) => {
        let cx = if p_2.is_null() { mcxt_current() } else { p_2.cast() };
        *p_3 = crate::common::host_arg(sift_pg_f2_storage::storage::root::cache::sift_plan_cache_get(p_0, cx));
    };
    pub(crate) sift_pg_f2scan_plan_cache_get_plan(p_0: *mut sift_abi::HostRel, p_3: *mut *mut sift_abi::handles::SiftPlanSnapshot) => *p_3 = crate::common::host_arg(sift_pg_f2_storage::storage::root::cache::sift_plan_cache_get_plan(&*p_0).map_or(core::ptr::null(), core::ptr::from_ref));
    pub(crate) sift_pg_f2scan_plan_ensure_hydrated(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPlanSnapshot, p_2: *mut c_void) => {
        let cx = if p_2.is_null() { mcxt_current() } else { p_2.cast() };
        sift_pg_f2_storage::manifest::mf::rt_tail::sift_plan_ensure_hydrated(p_0, p_1.cast(), cx);
    };
    pub(crate) sift_pg_f2scan_plan_hydrate_tails(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPlanSnapshot, p_2: *mut c_void, p_3: *mut *mut sift_abi::handles::SiftPartTailView) => {
        let cx = if p_2.is_null() { mcxt_current() } else { p_2.cast() };
        *p_3 = sift_pg_f2_storage::manifest::mf::rt_tail::sift_plan_hydrate_tails(&*p_0, &mut *p_1.cast(), <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx)).into_raw().cast::<sift_pg_table::types::CSiftPartTailView>().cast();
    };
    pub(crate) sift_pg_f2scan_plan_tail_stats(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPlanSnapshot, p_2: *mut c_void, f64_0: *mut f64) => {
        let cx = if p_2.is_null() { mcxt_current() } else { p_2.cast() };
        *f64_0 = sift_pg_f2_storage::manifest::mf::rt_tail::sift_plan_tail_stats(&*p_0, &mut *p_1.cast(), <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx)).addr_frac;
    };
    pub(crate) sift_pg_f2scan_plan_cache_open_cached(p_0: *mut sift_abi::HostRel, b_0: *mut bool) => *b_0 = sift_pg_f2_storage::storage::root::cache::sift_plan_cache_open_cached(&*p_0);
    pub(crate) sift_pg_f2scan_f2_slab_view(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftF2Store, p_2: *mut c_void, p_3: *mut *mut sift_abi::handles::SiftPlanSnapshot, p_4: *mut sift_abi::handles::SiftPlanSnapshot, b_0: bool) => {
        let cx = if p_2.is_null() { mcxt_current() } else { p_2.cast() };
        *p_3 = if b_0 {
            sift_pg_f2_storage::storage::root::scan::slab_view::sift_f2_slab_view(&*p_0, &*p_1.cast(), &*p_4.cast(), &*cx).map_or(core::ptr::null(), core::ptr::from_ref)
        } else {
            sift_pg_f2_storage::storage::root::scan::slab_view::sift_f2_parallel_view(&*p_0, &*p_1.cast(), &*cx).map_or(core::ptr::null(), core::ptr::from_ref)
        }.cast::<sift_abi::handles::SiftPlanSnapshot>().cast_mut();
    };
    pub(crate) sift_pg_f2scan_f2_manifest_meta(p_0: *mut sift_abi::HostRel, b_0: bool, u64_0: *mut u64) => {
        *u64_0 = if b_0 {
            sift_pg_f2_storage::storage::root::cache::sift_f2_manifest_meta(&*p_0).manifest_version
        } else {
            sift_pg_f2_storage::manifest::fm_entry::sift_vis_f2_manifest_now(&*p_0)
        };
    };
    pub(crate) sift_pg_f2scan_tbl_f2_pending_index_head(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap, p_2: *mut sift_abi::handles::SiftPendDelIndex, p_3: *mut *mut sift_abi::handles::SiftPendDelIndex, b_0: bool, u32_0: u32, u64_0: u64) => {
        *p_3 = if b_0 {
            sift_pg_table::f2::api_cache::sift_tbl_f2_pending_index_head(p_0, u64_0, u32_0, p_1).cast()
        } else {
            sift_pg_f2_storage::storage::root::entry::sift_f2_pending_index_head(p_0, u64_0, u32_0, p_1, p_2.cast()).cast()
        };
    };
    pub(crate) sift_pg_f2scan_pdel_idx_release(p_0: *mut sift_abi::handles::SiftPendDelIndex, p_1: *mut sift_abi::handles::SiftPendDelIndex) => sift_pg_f2_storage::storage::l0::del::pend::stamp::sift_pdel_idx_release(core::ptr::NonNull::new(p_0.cast()),core::ptr::NonNull::new(p_1.cast()));
    pub(crate) sift_pg_f2scan_f2_scan_pin(p_0: *mut sift_abi::HostRel, p_1: *mut sift_pg_base::abi::CSiftPartDesc, p_2: *mut c_void, p_3: *mut *mut sift_abi::handles::SiftF2PartPin, b_0: bool, b_1: bool, u32_0: u32) => {
        let p = if b_0 {
            sift_pg_f2_storage::storage::root::trampolines::sift_f2_scan_pin(p_0, p_1.cast(), u32_0)
        } else {
            let st = if p_2.is_null() { sift_pg_f2_storage::storage::store::sift_f2_store_open(p_0) } else { p_2.cast() };
            sift_pg_f2_storage::storage::l0::gbuf::pin_cache::sift_f2_pin_open(p_0, st.cast(), p_1.cast(), u32_0).cast()
        };
        *p_3 = if b_1 && !p.is_null() {
            sift_pg_f2_storage::storage::root::stor::gbuf::sift_f2_pin_hold(&*p).cast()
        } else {
            p.cast()
        };
    };
    pub(crate) sift_pg_f2scan_part_granule_dir(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPart, p_2: *mut *mut sift_abi::ffi::CSiftGranuleDesc) => *p_2 = sift_pg_col::gran::chunk_api::sift_part_granule_dir(p_0, p_1.cast());
    pub(crate) sift_pg_f2scan_part_read_tids(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPart, p_2: *mut sift_abi::ffi::CSiftGranuleDesc, p_3: *mut *mut u64, u32_0: u32) => *p_3 = sift_pg_col::gran::chunk_api::sift_part_read_tids(p_0, p_1.cast(), p_2, u32_0);
    pub(crate) sift_pg_f2scan_part_tail_read_ver(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPartitionEntry, p_2: *mut sift_abi::handles::SiftPartTailView, b_0: *mut bool, u64_0: u64) => *b_0 = sift_pg_f2_storage::manifest::mf::rt_tail::sift_part_tail_read_ver(&*p_0,&*p_1.cast(),u64_0,&mut *p_2.cast());
    pub(crate) sift_pg_f2scan_part_key_marks(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPart, p_2: *mut sift_abi::handles::SiftF2Rel, p_3: *mut *mut sift_abi::handles::SiftKeyMarks) => *p_3 = crate::common::host_arg(sift_pg_f2_storage::storage::part::marks::sift_part_key_marks(&*p_0, &*p_1.cast(), &*p_2.cast()).map_or(core::ptr::null(),core::ptr::from_ref));
    pub(crate) sift_pg_f2scan_part_read_tstride(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPart, p_2: *mut *mut sift_abi::ffi::CSiftTimeStride, u32_0: u32, i32_1: *mut i32) => *p_2 = sift_pg_col::gran::chunk_api::sift_part_read_tstride(p_0, p_1.cast(), u32_0, i32_1);
    pub(crate) sift_pg_f2scan_stage_flush(p_0: *mut sift_abi::HostRel) => sift_pg_f2_storage::storage::l0::ops::stage::api::sift_stage_flush(p_0);
    pub(crate) sift_pg_f2scan_f2_pin_unhold(p_0: *mut sift_abi::handles::SiftF2PartPin) => sift_pg_f2_storage::storage::root::stor::gbuf::sift_f2_pin_unhold(p_0.cast());
    pub(crate) sift_pg_f2scan_cache_delete_context(p_0: *mut sift_abi::HostMemCtx) => (crate::host().sift_cache_delete_context)(p_0);
    pub(crate) sift_pg_f2scan_pgstat_count_index_scan(p_0: *mut sift_abi::HostRel) => sift_pg_sys::pg::pgstat_count_index_scan(p_0.cast());
    pub(crate) sift_pg_f2scan_f2_key_trusted_gen(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftF2Store, u64_0: *mut u64) => {
        let sig = sift_pg_f2_storage::storage::root::entry::sift_f2_spec_key_sig(&(*p_1.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftF2Store>()).spec);
        *u64_0 = sift_pg_f2_storage::storage::root::entry::sift_f2_key_trusted_gen(&*p_0, sig);
    };
    pub(crate) sift_pg_f2scan_part_dict_load(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPart, p_2: *mut *mut sift_pg_base::abi::SiftGranuleDict, i32_1: i32) => {
        let pd = sift_pg_col::gran::chunk_api::sift_part_dict_load(p_0, p_1.cast(), i32_1, sift_pg_f2_storage::storage::abi::SIFT_DICT_KIND_STR as i32)
            .cast::<sift_pg_f2_storage::storage::abi::base::CPartDict>();
        if !pd.is_null() {
            let pd = &*pd;
            **p_2 = sift_pg_base::abi::SiftGranuleDict { n: pd.n, off: pd.off, bytes: pd.bytes, part: true, ..sift_pg_base::zero::FromZeros::new_zeroed() };
        }
    };
    pub(crate) sift_pg_f2scan_part_l0_head(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPartitionEntry, u32_0: *mut u32) => {
        let e = &*p_1.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPartitionEntry>();
        *u32_0 = if (e.flags & sift_pg_f2_storage::storage::abi::SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            e.l0_slab_blk
        } else {
            let mut tv: sift_pg_f2_storage::manifest::common::CSiftPartTailView = sift_pg_base::zero::FromZeros::new_zeroed();
            let _ = sift_pg_f2_storage::manifest::mf::rt_tail::sift_part_tail_read_ver(&*p_0, &*p_1.cast(), 0, &mut tv);
            tv.l0_head
        };
    };
}

#[inline]
pub(crate) unsafe fn sift_pg_f2scan_col_rel_private(
    p_0: *mut sift_abi::HostRel,
    p_1: *mut *mut sift_abi::handles::SiftColRel,
    p_2: *mut sift_abi::HostMemCtx,
    b_0: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !b_0 {
            // SAFETY: Caller passes valid relation and output slot.
            *p_1 = sift_pg_col::am::index_api::sift_col_rel(p_0).cast();
            return SiftStatus::Ok;
        }
        // SAFETY: Caller passes valid relation, context, and output slot.

        sift_pg_base::pg::pg_try_eb(err, || {
            *p_1 = sift_pg_col::am::index_api::sift_col_rel_private(p_0, p_2).cast();
        })
    }
}
