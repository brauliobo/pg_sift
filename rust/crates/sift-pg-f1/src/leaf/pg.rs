pub(crate) use super::pg_direct::*;
pub(crate) use super::pg_maint::*;
pub(crate) use super::pg_store::{
    index_state, is_parallel_worker, maint_relation_get_index_list, maint_requested_at, maintenance_settings,
    note_drop, object_address_set, parent, quarantine_skips, report_invariant, shm_wake, spin_acquire, spin_release,
    trk_naptime_ms, undepend, worker_env, worker_nap, worker_register,
};
pub(crate) use super::pg_track::*;
pub(crate) use super::scan_build_pg::*;
pub(crate) use super::scan_index_pg::*;
pub(crate) use super::scan_plan_pg::*;
use crate::scan::SiftColVisibilityC;
use core::ffi::{c_char, c_void};
use sift_abi::ffi::{CSiftColDef, CSiftExtent};
use sift_abi::handles::{
    B3ArenaHead, B3RefFetchEnv, DictLook, F1ParScan, ScopeSrcC, SiftAggBatch, SiftAggFuseCohort, SiftAggGroup,
    SiftAggJsonValue, SiftAggScanArm, SiftAggStarRun, SiftCDict, SiftCUnitView, SiftCWbufHint, SiftColDict,
    SiftColLeafMemo, SiftColRel, SiftColRow, SiftColSchema, SiftColSegment, SiftColVisibility, SiftColWTest,
    SiftConnSpecs, SiftDirSnapshot, SiftF1Scan, SiftF1Src, SiftKeyMap, SiftMetaPageData, SiftScopeFillHead,
    SiftScopeSpec, SiftScopeSpecs, SiftSegHeaderData, SiftSrcDict, SiftStarPush, SiftStoreQuals, SiftStreamWriter,
};
use sift_abi::{
    HostBufFile, HostMemCtx, HostRel, HostSnap, HostWriteTarget, PgList, PgTupleDesc, SiftErrBuf, SiftStatus,
};
use sift_host::SiftError;
use sift_pg_base::abi::engine::{CSiftKeyMap, CSiftVis};
use sift_pg_sys::pg::ScanKeyData;
pub(crate) fn run<T: Default>(call: impl FnOnce(&mut SiftErrBuf) -> (SiftStatus, T)) -> Result<T, SiftError> {
    crate::common::host_out(T::default(), |out, err| {
        let (status, value) = call(err);
        *out = value;
        status
    })
}
macro_rules! value_type {
    ($only:ty) => { $only };
    ($($ty:ty),*) => { ($($ty),*) };
}
/// A `safe_` kind has no precondition: any argument values are sound.
macro_rules! leaves {
    (@fn [$($unsafety:tt)?] $name:ident = $symbol:ident($($arg:ident: $ty:ty),*) -> ($($out:ident: $ret:ty),*)) => {
        pub(crate) $($unsafety)? fn $name($($arg:$ty),*) -> Result<value_type!($($ret),*), SiftError> {
            unsafe extern "C" {
                fn $symbol($($arg:$ty,)* $($out:*mut $ret,)* err: *mut SiftErrBuf) -> SiftStatus;
            }
            $(let mut $out: $ret = Default::default();)*
            sift_pg_base::guard::call_host(|err| unsafe { $symbol($($arg,)* $(&mut $out,)* err) })?;
            Ok(($($out),*))
        }
    };
    (@result $($entry:tt)*) => { leaves!(@fn [unsafe] $($entry)*); };
    (@safe_result $($entry:tt)*) => { leaves!(@fn [] $($entry)*); };
    (@status $($entry:tt)*) => {};
    (@raw status $name:ident = $symbol:ident($($arg:ident: $ty:ty),*) -> ($($out:ident: $ret:ty),*)) => {
        pub(crate) unsafe fn $name($($arg:$ty,)* err: *mut SiftErrBuf) -> (SiftStatus, value_type!($($ret),*)) {
            unsafe extern "C" {
                fn $symbol($($arg:$ty,)* $($out:*mut $ret,)* err: *mut SiftErrBuf) -> SiftStatus;
            }
            $(let mut $out: $ret = Default::default();)*
            let status = unsafe { $symbol($($arg,)* $(&mut $out,)* err) };
            (status, ($($out),*))
        }
    };
    (@raw $kind:ident $($entry:tt)*) => {};
    ($($(#[$attr:meta])* $kind:ident $name:ident = $symbol:ident($($arg:ident: $ty:ty),*) -> ($($out:ident: $ret:ty),*);)*) => {
        $( $(#[$attr])* leaves!(@$kind $name = $symbol($($arg: $ty),*) -> ($($out: $ret),*));)*
        pub(crate) mod raw {
            pub(crate) use super::super::pg_direct::raw::*;
            pub(crate) use super::super::pg_store::raw::*;
            pub(crate) use super::super::pg_maint::raw::*;
            pub(crate) use super::super::pg_track::raw::*;
            use super::*;
            $( $(#[$attr])* leaves!(@raw $kind $name = $symbol($($arg: $ty),*) -> ($($out: $ret),*));)*
        }
    }
}
macro_rules! queries {
    (@fn [$($unsafety:tt)?] $(#[$attr:meta])* $name:ident = $symbol:ident($($arg:ident: $ty:ty),*)
        -> ($($out:ident: $ret:ty),*)) => {
        $(#[$attr])*
        pub(crate) $($unsafety)? fn $name($($arg:$ty),*) -> value_type!($($ret),*) {
            unsafe extern "C" {
                fn $symbol($($arg:$ty,)* $($out:*mut $ret),*);
            }
            $(let mut $out: $ret = Default::default();)*
            unsafe { $symbol($($arg,)* $(&mut $out),*) };
            ($($out),*)
        }
    };
    (@query $($entry:tt)*) => { queries!(@fn [unsafe] $($entry)*); };
    (@safe_query $($entry:tt)*) => { queries!(@fn [] $($entry)*); };
    ($($(#[$attr:meta])* $kind:ident $name:ident = $symbol:ident($($arg:ident: $ty:ty),*)
        -> ($($out:ident: $ret:ty),*);)*) => {$(
        queries!(@$kind $(#[$attr])* $name = $symbol($($arg: $ty),*) -> ($($out: $ret),*));
    )*}
}
pub(crate) type AttributeInfo = (u64, i64, i64, bool, *mut c_void, u64, i64, i64);
pub(crate) type MaintenanceSettings = (u64, u64, u64, u64, i64, i64, i64, i64, bool, bool);
leaves! {
    safe_result table_relation_estimate_size = sift_pg_f1_table_relation_estimate_size(ptr: &HostRel, flag2: bool) -> (out_result: u64, out_flag: bool, out_value: f64);
    result col_set_option = sift_pg_f1_col_set_option(ptr: &HostRel, name: *const c_char, value: *const c_char) -> ();
    result keycols_error = sift_pg_f1_keycols_error(ptr: &HostRel, ptr2: *const c_char) -> ();
    result col_rel = sift_pg_f1_col_rel(ptr: &HostRel, cut_out: *mut c_void) -> (out_result: u64);
    safe_result mem_rebase = sift_pg_f1_mem_rebase(ptr: &mut crate::abi::bm::SiftMemTrackerC) -> ();
    safe_result sw_begin = sift_pg_f1_sw_begin(wt: Option<&HostWriteTarget>, seg_gen: u64) -> (out_result: *mut SiftStreamWriter);
    safe_result sw_write_file = sift_pg_f1_sw_write_file(sw: &mut SiftStreamWriter, file: &HostBufFile, len: u64) -> ();
    safe_result live_write = sift_pg_f1_live_write(wt: Option<&HostWriteTarget>, seg_gen: u64, nsb_span: u64, rows: u64) -> (out_result: u64, out_nsb_span: u64);
    result wt_write_seghdr = sift_pg_f1_wt_write_seghdr(wt: *mut HostWriteTarget, hdr: *const SiftSegHeaderData, ext: *const CSiftExtent, value: u64, extra: *const c_void, extralen: u64) -> (out_result: u64);
    safe_result scope_info = sift_pg_f1_scope_info(ptr: Option<&HostRel>, mcxt: &HostMemCtx) -> (out_result: u64, out_num: i64, out_ptr2: *mut SiftScopeSpecs, out_ptr3: *mut SiftColRel, out_value: u64);
    safe_result scope_relation = sift_pg_f1_scope_relation(ptr: Option<&HostRel>, specs: &SiftScopeSpecs, num: i64, src0: &mut ScopeSrcC, num2: i64, rel_p: Option<&SiftColRel>, heap: &HostRel, mcxt: Option<&HostMemCtx>) -> (out_result: u64, out_num: i64);
    safe_result scope_config = sift_pg_f1_scope_config(ptr: &HostRel, nj_out: &mut [i32; sift_host::pg_consts_shared::SIFT_SCOPE_MAX]) -> (out_result: u64);
    safe_result scope_count = sift_pg_f1_scope_count(ptr: Option<&HostRel>, heap: Option<&HostRel>) -> (out_result: u64, out_num: i64);
    safe_result scope_attribute = sift_pg_f1_scope_attribute(ptr: Option<&HostRel>, heap: Option<&HostRel>, scope: i64) -> (out_result: u64, out_num: i64);
    safe_result scope_journal = sift_pg_f1_scope_journal(ptr: &HostRel, scope: i64, value: u64, value2: u64, ratio: f64, se: f64, num: i64, run_blocks: u64, nblocks: u64) -> (out_value: u64, out_value2: u64);
    safe_result scope_limit_error = sift_pg_f1_scope_limit_error(max_entries: u64, ptr: Option<&HostRel>) -> ();
    safe_result scope_index_error = sift_pg_f1_scope_index_error(ptr: Option<&HostRel>) -> ();
    safe_result keymap_collect_begin = sift_pg_f1_keymap_collect_begin(ptr: &mut CSiftKeyMap) -> ();
    safe_result keymap_collect_end = sift_pg_f1_keymap_collect_end(ptr: &mut CSiftKeyMap) -> ();
    safe_result keymap_code = sift_pg_f1_keymap_code(km: &CSiftKeyMap, datum: u64) -> (out_result: u64, out_num: i64);
    safe_result keymap_datum = sift_pg_f1_keymap_datum(ptr: &CSiftKeyMap, num: i64) -> (out_result: u64);
    result lower_directory = sift_pg_f1_lower_directory(ptr: &HostRel, mine: *const c_void) -> ();
    result put_directory = sift_pg_f1_put_directory(ptr: *mut HostRel, fs: *const c_void) -> ();
    safe_result keymap_type = sift_pg_f1_keymap_type(typid: u64, datum: u64) -> (out_result: u64, out_num: i64);
    safe_result col_is_index = sift_pg_f1_col_is_index(ptr: &HostRel, mcxt: &HostMemCtx) -> (out_result: u64, out_ptr2: *mut SiftColRel, out_ptr3: *mut SiftConnSpecs, out_value: u64);
    safe_result conn_index_column = sift_pg_f1_conn_index_column(ptr: &HostRel, ptr2: &HostRel, rel_p: &SiftColRel, specs: &SiftConnSpecs, num: i64) -> (out_result: u64, out_ptr3: *mut HostRel, out_num2: i64, out_num: i64, out_num3: i64, out_value: f64);
    safe_result conn_route_serving = sift_pg_f1_conn_route_serving(ptr: &HostRel, heap: &HostRel, specs: &SiftConnSpecs, num: i64, snap: &HostSnap) -> (out_result: u64, out_ptr2: *mut HostRel, out_ptr3: *mut HostRel, out_value: u64, out_value2: u64, out_value3: f64);
    result damage_index = sift_pg_f1_damage_index(ptr: *const SiftColSegment, detail: *const c_char) -> ();
    safe_result seg_mark_dirty = sift_pg_f1_seg_mark_dirty(ptr: &crate::seg::SiftColSegmentC) -> ();
    safe_result unit_cache_create = sift_pg_f1_unit_cache_create() -> (out_result: *mut HostMemCtx);
    safe_result dead_cache_create = sift_pg_f1_dead_cache_create() -> (out_result: *mut HostMemCtx);

    safe_result cseg_dict_cached = sift_pg_f1_cseg_dict_cached(seg: &crate::seg::SiftColSegmentC, col: i64) -> (out_result: *mut SiftCDict);
    safe_result relation_get = sift_pg_f1_relation_get(hrel: u64, hatt: i64) -> (out_result: u64, out_ptr: *mut HostRel, out_flag: bool, out_num: i64, out_flag2: bool, out_value: u64);
    safe_result read_buffer = sift_pg_f1_read_buffer(ptr: &HostRel, value: u64, blk: u64, att: i64, wide: bool, two: bool) -> (out_result: u64, out_num: i64);
    safe_result command_counter_increment = sift_pg_command_counter_increment() -> ();
    result dict_get = sift_pg_f1_dict_get(dict: *const SiftSrcDict, code: u64, len: *mut u32, buf: *mut c_char) -> (out_result: *mut c_char);
    result numeric_input = sift_pg_f1_numeric_input(txt: *const c_char, ptr: *mut c_void) -> (out_result: u64);
    result col_lanes_interval = sift_pg_f1_col_lanes_interval(l0: i64, l1: i64, l2: i64, ptr: *mut c_void) -> ();
    result colw_alts = sift_pg_f1_colw_alts(ptr: *const SiftColWTest, alt: *mut c_void, npred: *mut c_void) -> (out_result: u64);
    safe_result col_numeric_wide_key = sift_pg_f1_col_numeric_wide_key(scale: i64, value: u64, round: i64, hi: &mut i64, lo: &mut i64) -> (out_result: u64);
    safe_result col_datum_values = sift_pg_f1_col_datum_values(def: &crate::table::col::api::SiftColDef, value: u64, lanes: *mut crate::table::col::dict::SiftColValueC) -> ();
    safe_result col_numeric_image = sift_pg_f1_col_numeric_image(value: u64, len: &mut u32, dscale: &mut i32) -> (out_result: *mut u8);
    status col_shape_test = sift_pg_f1_col_shape_test(def: *const CSiftColDef, typid: u64, op: i64, value: u64, mcxt: &HostMemCtx, ptr: *mut SiftColWTest) -> ();
    safe_result col_shape_apply = sift_pg_f1_col_shape_apply(unit: &crate::abi::ws::SiftColUnitC, ptr: &crate::abi::ws::SiftColWTestC, sel: &mut crate::abi::ws::SiftColSelC) -> (out_result: u64);
    result col_index_meta = sift_pg_f1_col_index_meta(ptr: &HostRel, memo: *mut SiftColLeafMemo, stats_out: *mut c_void) -> (out_num: i64, out_ptr2: *mut CSiftColDef);
    safe_result get_rel_relkind = sift_pg_f1_get_rel_relkind(value: u64, is_table: bool) -> (out_result: u64);
    safe_result table_relation_size = sift_pg_f1_table_relation_size(heap: &HostRel) -> (out_result: u64);
    safe_result agg_vexpr_cover = sift_pg_f1_agg_vexpr_cover(ptr: &mut SiftF1Src, ptr2: &mut SiftAggBatch) -> (out_result: u64);
    status f1_src_fetch_row = sift_pg_f1_f1_src_fetch_row(ptr: *mut SiftF1Src, tag: u64, num: i64, values: *mut u64, attnos: *const i16, isnull: *mut bool) -> (out_result: u64);
    safe_result source_close = sift_pg_f1_source_close(ptr: &mut SiftF1Src) -> ();
    safe_result agg_vexpr_dup = sift_pg_f1_agg_vexpr_dup(ptr: &mut SiftF1Src, ptr2: Option<&sift_pg_agg_exec::abi::agg::CSiftAggVexpr>) -> (out_result: u64);
    safe_result source_bind = sift_pg_f1_source_bind(ptr: &mut SiftF1Src, ptr2: &crate::abi::ws::SiftF1ScanC) -> ();
    safe_result col_nan_numeric = sift_pg_f1_col_nan_numeric(is_nan: bool, scale: i64, num: i64) -> (out_result: u64);
    safe_result srcfold_range = sift_pg_f1_srcfold_range(flag: bool, quals: &sift_abi::PgList, set: i64, idx: i64, bound: &mut [crate::abi::ws::SiftSrcBoundC; crate::abi::ws::SIFT_SRC_MAX_BOUNDS]) -> (out_result: u64);
    result datum_get_jsonb_p = sift_pg_f1_datum_get_jsonb_p(doc: u64, path: *const PgList, cx: &HostMemCtx, pay: *mut c_char, plen: *mut u32) -> (out_result: u64);
    result agg_json_exception_raise = sift_pg_f1_agg_json_exception_raise(flag: bool, typid: u64, jsonb_cast: bool, pay: *const c_char, plen: u64, cx: &HostMemCtx, ptr: *mut SiftAggJsonValue) -> (out_result: u64);
    safe_result fold_begin = sift_pg_f1_fold_begin(ptr: &mut F1ParScan, nview: u64, ptr2: *const c_void) -> ();
    safe_result fold_range = sift_pg_f1_fold_range(ptr: &mut F1ParScan, first: u64, value: u64, into: &mut SiftAggGroup) -> ();
    safe_result fold_unmatched = sift_pg_f1_fold_unmatched(ptr: &mut F1ParScan) -> ();
    safe_result fold_close = sift_pg_f1_fold_close(ptr: &mut F1ParScan) -> ();
    safe_result parallel_open = sift_pg_f1_parallel_open(cx: &HostMemCtx, heap: &HostRel, indexqual: Option<&PgList>) -> (out_result: *mut SiftStoreQuals);
    result parallel_context = sift_pg_f1_parallel_context(args: *mut c_void, flag: bool) -> ();
    result parallel_scan = sift_pg_f1_parallel_scan(ptr: *mut sift_abi::HostSnap, ptr2: *const SiftF1Scan, cohort: *mut SiftAggFuseCohort, ptr3: *const SiftAggScanArm, ptr4: *mut HostRel, heap: *mut HostRel, keys: *mut ScanKeyData, nkeys: i64) -> ();
    result key_leaf = sift_pg_f1_key_leaf(indexoid: u64, attno: i64, name: *mut c_char) -> (out_result: u64);
    result agg_star_attr_pushes = sift_pg_f1_agg_star_attr_pushes(star: *const SiftAggStarRun, att: *mut i32, push: *mut SiftStarPush) -> (out_result: u64);
    safe_result default_btree_opclass = sift_pg_f1_default_btree_opclass(typid: u64) -> (out_result: u64);
    result delta_open = sift_pg_f1_delta_open(ptr: *mut SiftF1Src, range: *const c_void) -> ();
    safe_result delta_next = sift_pg_f1_delta_next(ptr: &mut SiftF1Src) -> (out_result: u64);
    safe_result delta_changes = sift_pg_f1_delta_changes(ptr: &mut SiftF1Src, sb: u64) -> (out_result: *mut c_void);
    safe_result delta_close = sift_pg_f1_delta_close(ptr: &mut SiftF1Src) -> ();
    safe_result rollup_register = sift_pg_f1_rollup_register(size_of: u64) -> (out_result: *mut c_void, out_value: u64);
    safe_result dsm_join = sift_pg_f1_dsm_join(size_of: u64) -> (out_result: *mut c_void);
    result rollup_transaction = sift_pg_f1_rollup_transaction(value: u64, ptr: *const c_void) -> (out_result: u64, out_flag: bool, out_flag2: bool, out_value2: u64);
    status cstring_to_text = sift_pg_f1_cstring_to_text(ptr: *const c_char) -> (out_result: u64);
    safe_result check_maintain = sift_pg_f1_check_maintain(relid: u64) -> ();
    safe_result sb_mask = sift_pg_f1_sb_mask(vis: &SiftColVisibilityC, sb: u64, mask: &mut u64) -> ();
    safe_result filter_page = sift_pg_f1_filter_page(ptr: &SiftColVisibility, blk: u64, om: &mut u64) -> (out_result: u64);
    result stream = sift_pg_f1_stream(ptr: *const SiftColVisibility, next: *mut c_void, nextarg: *mut c_void, whole: bool) -> (out_result: u64);
    status counters = sift_pg_f1_counters(ptr: *const SiftColVisibility, hp: *mut i64) -> (out_result: u64);
    safe_result vis_end = sift_pg_f1_vis_end(vis: &mut CSiftVis) -> ();
    result cache_create_context_in = sift_pg_f1_cache_create_context_in(parent: *mut HostMemCtx, name: *const c_char) -> (out_result: *mut HostMemCtx);
    safe_result pg_class_aclcheck = sift_pg_f1_pg_class_aclcheck(ptr: &HostRel, flags: u64) -> ();
    safe_result test_read_fail = sift_pg_f1_test_read_fail(col: i64) -> ();
    safe_result test_order_fail = sift_pg_f1_test_order_fail() -> ();
    #[cfg(feature = "testing")]
    safe_result open_gate = sift_pg_f1_open_gate() -> ();
    #[cfg(feature = "testing")]
    status paranoid_read = sift_pg_f1_paranoid_read(heap: &HostRel, snap: *mut sift_abi::HostSnap, unit: *const c_char, blk: u64, off: u64) -> ();
    status lane_layout_error = sift_pg_f1_lane_layout_error(flag: bool, src: *mut c_void, value: u64) -> (out_result: u64);
    safe_result scope_relation_index = sift_pg_f1_scope_relation_index(hop: i64, heap: &HostRel, idx: &HostRel, spec: &mut SiftScopeSpec) -> (out_result: u64, out_ptr: *mut HostRel, out_num: i64, out_num2: i64);
    safe_result keymap_transient = sift_pg_f1_keymap_transient(ps: &HostRel, num: i64) -> (out_result: *mut SiftKeyMap);
    safe_result scope_specs = sift_pg_f1_scope_specs(ptr: &HostRel) -> (out_result: *mut SiftScopeSpecs);
    safe_result quarantine_net = sift_pg_f1_quarantine_net(ptr: &HostRel, meta_flags: u64) -> ();
    result cache_create_context = sift_pg_f1_cache_create_context(name: *const c_char) -> (out_result: *mut HostMemCtx);
    safe_result reader_search_sys_cache_exists1 = sift_pg_f1_reader_search_sys_cache_exists1(db: u64) -> (out_result: u64);
    status invariant = sift_pg_f1_invariant(msg: *const c_char) -> ();
    status corrupt = sift_pg_f1_corrupt(msg: *const c_char) -> ();
    status damage_data = sift_pg_f1_damage_data(msg: *const c_char, index: *mut HostRel) -> ();
    status damage_relation = sift_pg_f1_damage_relation(msg: *const c_char, index: &HostRel, hint: *const c_char) -> ();
    safe_result buffer_relation = sift_pg_f1_buffer_relation(ptr: &HostRel, hint_out: &mut crate::wbuf::SiftCWbufHintC) -> (out_result: u64, out_ptr2: *mut SiftColSchema, out_hint_out: *mut SiftCWbufHint);
    safe_result cache_invalidate_relcache_by_relid = sift_pg_f1_cache_invalidate_relcache_by_relid(value: u64) -> ();
    safe_result lane_update = sift_pg_f1_lane_update(ptr: &HostRel, ptr2: &mut crate::leaf::write_buffer_hooks::OvfArgC) -> ();
    safe_result lane_publish = sift_pg_f1_lane_publish(ptr: &HostRel, ptr2: &mut u64) -> ();
    result page_edit_begin = sift_pg_f1_page_edit_begin(index: &HostRel, buf: i32, hs: usize, pieces: *const c_void, count: usize) -> (tail: u32);
    result lane_grow = sift_pg_f1_lane_grow(ptr: *mut HostRel, hr: u64, value: u64, lane: i64, cur_buf: i64, hs: u64, limit: u64, place: bool, pa: *const c_void) -> (out_result: u64, out_flag: bool);
    safe_result lane_seal = sift_pg_f1_lane_seal(ptr: &HostRel, force: bool, hs: u64, format: u64, limit: u64, quarter: bool) -> (out_result: u64);
    safe_result lane_rotate = sift_pg_f1_lane_rotate(ptr: &HostRel, hs: u64, format: u64) -> (out_result: u64);
    result lane_read_locked = sift_pg_f1_lane_read_locked(ptr: &HostRel, blk: u64, seg_gen: u64, page_copy: *mut c_void) -> (out_value: u64);
    safe_result fetch_begin = sift_pg_f1_fetch_begin(index: &HostRel) -> (env: *mut B3RefFetchEnv, schema: *const crate::table::col::api::SiftColSchema);
    result fetch_tuple = sift_pg_f1_fetch_tuple(env: *mut B3RefFetchEnv, ptr: *const sift_abi::ffi::CItemPointerData, value: u64, row: *mut SiftColRow) -> (out_result: u64);
    safe_result fetch_reset = sift_pg_f1_fetch_reset(env: &mut B3RefFetchEnv) -> ();
    safe_result fetch_end = sift_pg_f1_fetch_end(env: &mut B3RefFetchEnv) -> ();
    safe_result arena_open = sift_pg_f1_arena_open(size_of: u64) -> (out_result: *mut c_void);
    safe_result arena_segment = sift_pg_f1_arena_segment(idx: i64, value: u64) -> (out_result: u64);
    safe_result arena_sleep = sift_pg_f1_arena_sleep(ptr: &B3ArenaHead) -> ();
}
queries! {
    safe_query cube_group_limit = sift_pg_f1_cube_group_limit() -> (out_result: u64);
    safe_query keymap_typid = sift_pg_f1_keymap_typid(km: &CSiftKeyMap) -> (out_result: u64);
    safe_query keymap_collation = sift_pg_f1_keymap_collation(pr: &CSiftKeyMap) -> (out_result: u64);
    safe_query hook = sift_pg_f1_hook(head: &mut SiftScopeFillHead) -> ();
    query fill_u = sift_pg_f1_fill_u(ptr: *mut SiftCUnitView, seg: *mut c_void, value: u64) -> ();
    safe_query look = sift_pg_f1_look(ptr: &mut DictLook, kind: i64) -> ();
    query dict_count = sift_pg_f1_dict_count(view: *mut c_void, ptr: *mut DictLook) -> (out_result: u64, out_view: *mut SiftColDict);
    safe_query col_interval_lanes = sift_pg_f1_col_interval_lanes(value: u64, l0: &mut i64, l1: &mut i64, l2: &mut i64) -> ();
    safe_query col_def_typid = sift_pg_f1_col_def_typid(desc: &PgTupleDesc, def: &crate::table::col::api::SiftColDef) -> (out_result: u64);
    safe_query a_dict_full_cb = sift_pg_f1_a_dict_full_cb() -> (out_result: *mut c_void);
    safe_query base = sift_pg_f1_base(ptr: &mut SiftF1Src) -> ();
    safe_query store_ops_register = sift_pg_f1_store_ops_register() -> ();
    safe_query col_jitter = sift_pg_f1_col_jitter() -> ();
    safe_query register_kept = sift_pg_f1_register_kept() -> ();
    safe_query register_lookup = sift_pg_f1_register_lookup() -> ();
    safe_query register_sets = sift_pg_f1_register_sets() -> ();
    safe_query isolation_flags = sift_pg_f1_isolation_flags() -> (out_result: u64, out_no_heapfree: bool, out_ignore_tombs: bool, out_ignore_stamp: bool, out_open_all: bool);
    safe_query vis = sift_pg_f1_vis(vis: &mut CSiftVis, visibility: &mut SiftColVisibilityC) -> ();
    safe_query rollup_shared_ptr = sift_pg_f1_rollup_shared_ptr() -> (out_result: *mut c_void);
    #[cfg(feature = "testing")]
    query rollup_test_flags = sift_pg_f1_rollup_test_flags(ptr: *mut c_void) -> (out_result: u64, out_panic_flag: i64, out_sleep_ms: i64);
    safe_query write_buffer_key = sift_pg_f1_write_buffer_key(ptr: &HostRel) -> (out_result: u64);
    safe_query set_buffer_hint = sift_pg_f1_set_buffer_hint(ptr: &HostRel, ptr2: &crate::wbuf::SiftCWbufHintC) -> ();
    safe_query reader_shm_register_before_exit = sift_pg_f1_reader_shm_register_before_exit() -> ();
    safe_query ring_slot = sift_pg_f1_ring_slot() -> (out_result: u64);
}

pub(crate) fn segment_error(ptr: &HostRel, fmt: i64) -> Result<(), SiftError> {
    let relname = unsafe {
        let rel = ptr.as_ptr().cast::<sift_pg_sys::pg::RelationData>();
        sift_pg_base::cstr::cstr_lossy((*(*rel).rd_rel).relname.data.as_ptr())
    };
    let max_read = i64::from(crate::abi::consts_shared::SIFT_COL_FORMAT_MAX_READ);
    let hint = if fmt > max_read {
        "Use a newer pg_sift, or REINDEX."
    } else {
        "REINDEX; segments of a pre-release column format are not read."
    };
    Err(SiftError::host_sqlstate(
        325, // ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE ("55000")
        format!("index \"{relname}\" has a segment of column format 1.{fmt}, this build reads 1.1 to 1.{max_read}"),
    )
    .with_hint(hint))
}

pub(crate) fn dir_copy(dir: &SiftDirSnapshot) -> Result<*mut SiftDirSnapshot, SiftError> {
    sift_pg_base::pg::pg_try_call(|| unsafe {
        crate::store::directory_exports::sift_dir_copy(core::ptr::from_ref(dir).cast()).cast()
    })
}

pub(crate) fn attno(ptr: &CSiftColDef, ptr2: &HostRel) -> u64 {
    if !ptr.path.is_null() && unsafe { *ptr.path } != 0 {
        return 0;
    }
    unsafe {
        let rel = ptr2.as_ptr().cast::<sift_pg_sys::pg::RelationData>();
        i64::from(*(*(*rel).rd_index).indkey.values.as_ptr().add((ptr.attno - 1) as usize)) as u64
    }
}

pub(crate) fn index_options(ptr: &HostRel) -> (u64, bool, bool, bool, bool, i64) {
    unsafe {
        let idx = ptr.as_ptr();
        let f1 = sift_pg_col::am::tramps::sift_col_options_key_order_auto(idx);
        let f2 = sift_pg_col::am::tramps::sift_col_options_key_cut_auto(Some(ptr));
        let opts = sift_pg_col::am::relation_access::sift_col_options(idx).cast::<u8>();
        // `array_lengths` and `dict_lookup` are at fixed offsets in `SiftColOptions` (checked via `sift_pg_col`).
        let (arr_len, dict_lkp) = if opts.is_null() {
            (0i32, 0i32)
        } else {
            (
                core::ptr::read_unaligned(opts.add(144).cast::<i32>()),
                core::ptr::read_unaligned(opts.add(148).cast::<i32>()),
            )
        };
        let f3 = dict_lkp == 0;
        let f4 = crate::root::rowkey::sift_col_row_key_on(idx);
        let has_scope = crate::host::sift_scope_specs_present(ptr);
        (u64::from(has_scope), f1, f2, f3, f4, i64::from(arr_len))
    }
}

pub(crate) unsafe fn index_attribute(ptr: *mut c_void, position: i64) -> AttributeInfo {
    unsafe {
        let idx = ptr.cast::<sift_pg_sys::pg::RelationData>();
        let a = sift_pg_sys::pg::TupleDescAttr((*idx).rd_att, position as usize);
        let ind = &*(*idx).rd_index;
        let pos = i64::from(*ind.indkey.values.as_ptr().add(position as usize));
        (
            u64::from((*a).atttypid),
            pos,
            i64::from((*a).attlen),
            (*a).attbyval,
            (*a).attname.data.as_ptr().cast_mut().cast(),
            u64::from(ind.indrelid),
            i64::from(ind.indnatts),
            i64::from(ind.indnkeyatts),
        )
    }
}

pub(crate) fn scope_time_leaf(ptr: &SiftColRel, scope: i64) -> (u64, i64) {
    unsafe {
        let r = &*core::ptr::from_ref(ptr).cast::<sift_pg_col::am::index_options::CSiftColRel>();
        let sc = &*r.schema.cast::<crate::table::col::api::SiftColSchema>();
        let leaf = r.scope_leaf[scope as usize];
        let tl = sift_pg_col::scope::tramps::sift_scope_time_leaf(sc.cols().as_ptr().cast(), sc.ncols() as i32);
        (i64::from(tl) as u64, i64::from(leaf))
    }
}

const META_SCOPE_FLOOR_OFF: usize = 400;
const META_SCOPE_PAID_OFF: usize = 592;
const SCOPE_FLOOR_BYTES: usize = 3 * 16;

pub(crate) unsafe fn meta_floor_get(ptr: *mut c_void, meta: *const SiftMetaPageData, scope: i64) -> *mut c_void {
    unsafe {
        let src = meta.cast::<u8>().add(META_SCOPE_FLOOR_OFF + (scope as usize) * SCOPE_FLOOR_BYTES);
        sift_pg_base::guard::copy_opt(src, ptr.cast::<u8>(), SCOPE_FLOOR_BYTES);
        ptr
    }
}

pub(crate) unsafe fn meta_floor_set(meta: *mut SiftMetaPageData, scope: i64, stamp: *const c_void) {
    unsafe {
        let dst = meta.cast::<u8>().add(META_SCOPE_FLOOR_OFF + (scope as usize) * SCOPE_FLOOR_BYTES);
        let cur = sift_pg_base::guard::opt_slice(dst, SCOPE_FLOOR_BYTES);
        let next = sift_pg_base::guard::opt_slice(stamp.cast::<u8>(), SCOPE_FLOOR_BYTES);
        if cur != next {
            core::ptr::write_unaligned(
                meta.cast::<u8>().add(META_SCOPE_PAID_OFF + (scope as usize) * 8).cast::<u64>(),
                0,
            );
        }
        sift_pg_base::guard::copy_opt(stamp.cast::<u8>(), dst, SCOPE_FLOOR_BYTES);
    }
}

pub(crate) fn rd_locator(seg: &crate::seg::SiftColSegmentC) -> (u64, u64) {
    unsafe {
        let idx = seg.index.cast::<sift_pg_sys::pg::RelationData>();
        (u64::from((*idx).rd_locator.dbOid), u64::from((*idx).rd_locator.relNumber))
    }
}
