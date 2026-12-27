use core::ffi::{c_char, c_void};
use sift_abi::{
    HostF1Log, HostIndexScan, HostMemCtx, HostPlannerInfo, HostRel, HostSnap, PgExecutorState,
    PgIndexInfo, PgList, SiftErrBuf, SiftStatus,
};
use sift_host::SiftError;

#[inline]
pub(crate) fn checked<T>((status, value): (SiftStatus, T)) -> Result<T, SiftStatus> {
    if status == SiftStatus::Ok {
        Ok(value)
    } else {
        Err(status)
    }
}

#[inline]
pub(crate) fn run<T: Default>(
    call: impl FnOnce(*mut SiftErrBuf) -> (SiftStatus, T),
) -> Result<T, SiftError> {
    crate::common::host_out(T::default(), |out, err| {
        let (status, value) = call(err);
        *out = value;
        status
    })
}

#[macro_export]
macro_rules! pg_value {
    ($pair:expr) => {{
        let (status, value) = $pair;
        $crate::try_status!(status);
        value
    }};
}

macro_rules! value_type {
    ($only:ty) => { $only };
    ($($ty:ty),*) => { ($($ty),*) };
}

macro_rules! leaves {
    (@result $name:ident($($arg:ident: $ty:ty),*) -> ($($out:ident: $ret:ty),*)) => {
        #[inline]
        pub(crate) unsafe fn $name($($arg:$ty),*) -> Result<value_type!($($ret),*), SiftError> {
            run(|err| unsafe { raw::$name($($arg,)* err) })
        }
    };
    (@status $name:ident($($arg:ident: $ty:ty),*) -> ($($out:ident: $ret:ty),*)) => {};

    ($($(#[$attr:meta])* $kind:ident $name:ident = $symbol:ident($($arg:ident: $ty:ty),*) -> ($($out:ident: $ret:ty),*);)*) => {
        $( $(#[$attr])* leaves!(@$kind $name($($arg: $ty),*) -> ($($out: $ret),*));)*
        pub(crate) mod raw {
        use super::*;
        $(
        $(#[$attr])*
        #[inline]
        pub(crate) unsafe fn $name($($arg:$ty,)* err: *mut SiftErrBuf) -> (SiftStatus, value_type!($($ret),*)) {
            unsafe extern "C" {
                fn $symbol($($arg:$ty,)* $($out:*mut $ret,)* err: *mut SiftErrBuf) -> SiftStatus;
            }
            $(let mut $out: $ret = Default::default();)*
            let status = unsafe { $symbol($($arg,)* $(&mut $out,)* err) };
            (status, ($($out),*))
        }
    )*}}
}

macro_rules! queries {
    ($($(#[$attr:meta])* $name:ident = $symbol:ident($($arg:ident: $ty:ty),*) -> ($($out:ident: $ret:ty),*);)*) => {$(
        $(#[$attr])*
        #[inline]
        pub(crate) unsafe fn $name($($arg:$ty),*) -> value_type!($($ret),*) {
            unsafe extern "C" {
                fn $symbol($($arg:$ty,)* $($out:*mut $ret),*);
            }
            $(let mut $out: $ret = Default::default();)*
            unsafe { $symbol($($arg,)* $(&mut $out),*) };
            ($($out),*)
        }
    )*}
}

pub(crate) type IndexInfo = (
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut i32,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    u32,
    u32,
    i32,
    i32,
    f64,
    bool,
    bool,
);
pub(crate) type RelationInfo = (
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    u32,
    i32,
    f64,
    f64,
    f64,
);
pub(crate) type PlannerInfo = (
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    bool,
    bool,
    bool,
    bool,
    bool,
);
pub(crate) type NodeInfo = (i32, u32, u32, *mut c_void, bool, bool, u64, i32, i32, i32);
pub(crate) type AttributeInfo = (u64, i64, i64, bool, *mut c_void, u64, i64, i64);
pub(crate) type MaintenanceSettings = (u64, u64, u64, u64, i64, i64, i64, i64, bool, bool);

leaves! {
    status buffer_schema = sift_pg_f1_buffer_schema(index: *mut HostRel) -> (schema: *mut c_void);
    result col_unit_net_rows = sift_pg_f1_col_unit_net_rows(unit: *mut c_void) -> (out_result: u64);
    result scan_preds = sift_pg_f1_scan_preds(ptr: *mut c_void, ncols: i32, ptr2: *mut c_void, idx: *mut c_void, scan: *mut HostIndexScan, ptr3: *mut c_void) -> (out_flag: bool, out_flag2: bool);
    result keycols_info = sift_pg_f1_keycols_info(index: *mut HostRel) -> (info: crate::keycols::KeycolsRelInfoC);
    result attr_is_unique = sift_pg_f1_attr_is_unique(flag: bool, heap: *mut HostRel, hatt: i64) -> (out_result: u64);
    result attribute_stats = sift_pg_f1_attribute_stats(ptr: *mut c_void, hatt: i64) -> (out_result: u64, out_num: i64, out_flag: bool, out_flag2: bool, out_flag3: bool, out_value: f64, out_num2: i64, out_value2: f64, out_value3: u64, out_num3: i64, out_num4: i64);
    status count_page_rows = sift_pg_f1_count_page_rows(heap: *mut HostRel, blkno: u64, strat: *mut c_void) -> (out_result: u64);
    result table_relation_estimate_size = sift_pg_f1_table_relation_estimate_size(ptr: *mut c_void, flag2: bool) -> (out_result: u64, out_flag: bool, out_value: f64);
    status catalog_write_ok = sift_pg_f1_catalog_write_ok(ptr: *mut c_void, ptr2: *mut c_void, hatt0: i64) -> (out_result: u64, out_ptr3: *mut c_void, out_ptr4: *mut c_void);
    status quote_identifier = sift_pg_f1_quote_identifier(heap: *mut HostRel, att: i64) -> (out_result: *mut c_void);
    status spi_connect = sift_pg_f1_spi_connect(cs: *mut c_void) -> ();
    result col_set_option = sift_pg_f1_col_set_option(ptr: *mut c_void, name: *mut c_void, value: *mut c_void) -> ();
    result lock_heap = sift_pg_f1_lock_heap(ptr: *mut c_void) -> (out_result: u64);
    status sample_open = sift_pg_f1_sample_open(ptr: *mut c_void, push_snap: bool) -> (out_ptr: *mut c_void, out_push_snap: bool);
    status sample_close = sift_pg_f1_sample_close(pop_snap: bool, heap: *mut HostRel) -> ();
    result keycols_error = sift_pg_f1_keycols_error(ptr: *mut c_void, ptr2: *mut c_void) -> ();
    result ktab_spec = sift_pg_f1_ktab_spec(schema: *mut c_void, spec: *mut c_void) -> ();
    status col_suggest_spec = sift_pg_f1_col_suggest_spec(heap: *mut HostRel, hatt: i64, ptr: *mut c_void, num: i64, ncols: *mut c_void, ngroups: *mut c_void, sample: *mut c_void) -> (out_result: *mut c_void);
    status relation_get_index_list = sift_pg_f1_relation_get_index_list(heap: *mut HostRel, oids: *mut c_void, num: i64) -> (out_result: u64);
    status search_sys_cache1 = sift_pg_f1_search_sys_cache1(oid: u64) -> (out_result: u64, out_num: i64, out_num2: i64, out_ptr: *mut c_void);
    result varstr_cmp = sift_pg_f1_varstr_cmp(ptr: *mut c_void, attno: i64) -> (out_result: u64);
    status col_is_array_type = sift_pg_f1_col_is_array_type(value: u64, ptr: *mut c_void) -> (out_result: u64, out_flag: bool, out_flag2: bool, out_flag3: bool);
    status heap_scan_begin = sift_pg_f1_heap_scan_begin(heap: *mut HostRel, snap: *mut HostSnap, start: u64, len: u64, flag: bool) -> (out_result: *mut c_void, out_snap: *mut c_void);
    status heap_scan_next = sift_pg_f1_heap_scan_next(scan: *mut c_void, slot: *mut c_void) -> (out_result: u64);
    status heap_scan_end = sift_pg_f1_heap_scan_end(slot: *mut c_void, scan: *mut c_void) -> ();
    status slot_new = sift_pg_f1_slot_new(heap: *mut HostRel) -> (out_result: *mut c_void);
    status slot_store = sift_pg_f1_slot_store(sample: *mut c_void, idx: u64, slot: *mut c_void) -> ();
    status slot_drop = sift_pg_f1_slot_drop(slot: *mut c_void) -> ();
    status slot_value = sift_pg_f1_slot_value(slot: *mut c_void, hatt: i64, heap: *mut HostRel) -> (out_result: u64);
    status slot_values = sift_pg_f1_slot_values(slot: *mut c_void, num: i64, arr_el_add_cb: *mut c_void, ptr: *mut c_void, value2: u64, el_ctx: *mut c_void, byvals: bool) -> (out_result: u64, out_flag: bool, out_value: u64, out_value2: u64);
    result cbatch_add_from = sift_pg_f1_cbatch_add_from(dst: *mut c_void, src: *mut c_void, value: u64) -> ();
    result colk_first_unit = sift_pg_f1_colk_first_unit(ctx: *mut c_void, seg: *mut c_void, lo: *mut c_void) -> (out_result: u64);
    result colk_unit_head = sift_pg_f1_colk_unit_head(ctx: *mut c_void, seg: *mut c_void, value: u64, bk: *mut c_void) -> ();
    status colk_slice_bounds = sift_pg_f1_colk_slice_bounds(ctx: *mut c_void, seg: *mut c_void, nseg: i64) -> (out_result: *mut c_void, out_value: u64);
    result col_rel = sift_pg_f1_col_rel(ptr: *mut c_void, cut_out: *mut c_void) -> (out_result: u64);
    result sort_create = sift_pg_f1_sort_create(ptr: *mut c_void, num: i64, num2: i64) -> (out_result: u64);
    result sort_start = sift_pg_f1_sort_start(pg_ts: *mut c_void) -> ();
    status sort_end = sift_pg_f1_sort_end(pg_ts: *mut c_void, count_stats: bool) -> ();
    status sort_put = sift_pg_f1_sort_put(pg_ts: *mut c_void, ptr: *mut c_void, ptr2: *mut c_void) -> ();
    result sort_perform = sift_pg_f1_sort_perform(pg_ts: *mut c_void, value: u64) -> ();
    status sort_next = sift_pg_f1_sort_next(pg_ts: *mut c_void) -> (out_result: u64);
    status sort_drop = sift_pg_f1_sort_drop(pg_ts: *mut c_void) -> ();
    result spill_gate = sift_pg_f1_spill_gate(value: u64, nranges: i64) -> ();
    status mem_allocset_create = sift_pg_f1_mem_allocset_create(parent: *mut c_void, name: *mut c_void) -> (out_result: *mut c_void);
    status rs_own = sift_pg_f1_rs_own(cx: *mut c_void, ptr_v: *mut c_void, drop_fn: *mut c_void) -> (out_result: *mut c_void);
    result memory_context_switch_to = sift_pg_f1_memory_context_switch_to(cx: *mut c_void, si: *mut c_void) -> ();
    status mem_init_sub = sift_pg_f1_mem_init_sub(ptr: *mut c_void, name: *mut c_void, cx: *mut c_void, budget: u64) -> ();
    result mem_rebase = sift_pg_f1_mem_rebase(ptr: *mut c_void) -> ();
    status mem_assert_within = sift_pg_f1_mem_assert_within(ptr: *mut c_void) -> ();
    status sw_begin = sift_pg_f1_sw_begin(wt: *mut c_void, seg_gen: u64) -> (out_result: *mut c_void);
    status sw_write_file = sift_pg_f1_sw_write_file(sw: *mut c_void, file: *mut c_void, len: u64) -> ();
    status live_write = sift_pg_f1_live_write(wt: *mut c_void, seg_gen: u64, nsb_span: u64, rows: u64) -> (out_result: u64, out_nsb_span: u64);
    status wt_write_seghdr = sift_pg_f1_wt_write_seghdr(wt: *mut c_void, hdr: *mut c_void, ext: *mut c_void, value: u64, extra: *mut c_void, extralen: u64) -> (out_result: u64);
    result batch = sift_pg_f1_batch(fill: *mut c_void, ptr: *mut c_void) -> ();
    result stamp = sift_pg_f1_stamp(ptr: *mut c_void, fill: *mut c_void, idx: i64) -> (out_ptr: *mut c_void);
    result scope_journals = sift_pg_f1_scope_journals(fill: *mut c_void, scope: i64) -> (out_result: u64);
    result scope_stamp = sift_pg_f1_scope_stamp(ptr: *mut c_void, fill: *mut c_void, scope: i64, journal: i64) -> (out_ptr: *mut c_void);
    status first_unit_cb = sift_pg_f1_first_unit_cb(ptr: *mut c_void, arg: *mut c_void, batch: *mut c_void) -> ();
    status latest_snapshot = sift_pg_f1_latest_snapshot() -> (out_result: u64, out_flag: bool);
    status unregister_snapshot = sift_pg_f1_unregister_snapshot(src: *mut HostSnap) -> ();
    status snapshot_slot_create = sift_pg_f1_snapshot_slot_create(rel: *mut HostRel) -> (out_result: u64, out_rel: *mut c_void);
    status snapshot_slot_drop = sift_pg_f1_snapshot_slot_drop(slot: *mut c_void, tmp_snap: *mut c_void) -> ();
    status register_transaction_snapshot = sift_pg_f1_register_transaction_snapshot() -> (out_result: *mut c_void, out_flag: bool);
    status transaction_snapshot = sift_pg_f1_transaction_snapshot() -> (out_result: *mut c_void);
    status scope_info = sift_pg_f1_scope_info(ptr: *mut c_void, mcxt: *mut HostMemCtx) -> (out_result: u64, out_num: i64, out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_value: u64);
    status scope_relation = sift_pg_f1_scope_relation(ptr: *mut HostRel, specs: *mut c_void, num: i64, src0: *mut c_void, num2: i64, rel_p: *mut c_void, heap: *mut HostRel, mcxt: *mut HostMemCtx) -> (out_result: u64, out_num: i64);
    status scope_take = sift_pg_f1_scope_take(ptr: *mut c_void, num: i64, snap: *mut HostSnap, stamp0: *mut c_void) -> (out_result: u64);
    status scope_config = sift_pg_f1_scope_config(ptr: *mut c_void, nj_out: *mut c_void) -> (out_result: u64);
    status scope_count = sift_pg_f1_scope_count(ptr: *mut c_void, heap: *mut HostRel) -> (out_result: u64, out_num: i64);
    status scope_attribute = sift_pg_f1_scope_attribute(ptr: *mut c_void, heap: *mut HostRel, scope: i64) -> (out_result: u64, out_num: i64);
    result scope_journal = sift_pg_f1_scope_journal(ptr: *mut c_void, scope: i64, value: u64, value2: u64, ratio: f64, se: f64, num: i64, run_blocks: u64, nblocks: u64) -> (out_value: u64, out_value2: u64);
    status table_open = sift_pg_f1_table_open(relid: u64) -> (out_result: *mut c_void);
    result table_close = sift_pg_f1_table_close(heap: *mut HostRel) -> ();
    status index_open = sift_pg_f1_index_open(pred_index: u64) -> (out_result: *mut c_void);
    status index_close = sift_pg_f1_index_close(idx: *mut c_void) -> ();
    result scope_limit_error = sift_pg_f1_scope_limit_error(max_entries: u64, ptr: *mut c_void) -> ();
    result scope_index_error = sift_pg_f1_scope_index_error(ptr: *mut c_void) -> ();
    status keymap_collect_begin = sift_pg_f1_keymap_collect_begin(ptr: *mut sift_pg_base::abi::engine::CSiftKeyMap) -> ();
    status keymap_collect_end = sift_pg_f1_keymap_collect_end(ptr: *mut sift_pg_base::abi::engine::CSiftKeyMap) -> ();
    status keymap_hold = sift_pg_f1_keymap_hold(km: *mut sift_pg_base::abi::engine::CSiftKeyMap) -> ();
    status keymap_release = sift_pg_f1_keymap_release(km: *mut sift_pg_base::abi::engine::CSiftKeyMap) -> ();
    status keymap_code = sift_pg_f1_keymap_code(km: *mut sift_pg_base::abi::engine::CSiftKeyMap, datum: u64) -> (out_result: u64, out_num: i64);
    result keymap_batch_codes = sift_pg_f1_keymap_batch_codes(kma: *mut sift_pg_base::abi::engine::CSiftKeyMap, ptr: *mut c_void, fk_leaf: i64, ptr2: *mut c_void) -> ();
    status keymap_datum = sift_pg_f1_keymap_datum(ptr: *mut sift_pg_base::abi::engine::CSiftKeyMap, num: i64) -> (out_result: u64);
    result lower_directory = sift_pg_f1_lower_directory(ptr: *mut c_void, mine: *mut c_void) -> ();
    result put_directory = sift_pg_f1_put_directory(ptr: *mut c_void, fs: *mut c_void) -> ();
    status slot_getattr = sift_pg_f1_slot_getattr(slot: *mut c_void, att: i64) -> (out_result: u64, out_value: u64, out_flag: bool);
    status col_int_datum = sift_pg_f1_col_int_datum(typid: u64, datum: u64) -> (out_result: u64, out_num: i64);
    status keymap_type = sift_pg_f1_keymap_type(typid: u64, datum: u64) -> (out_result: u64, out_num: i64);
    status ixscan_init = sift_pg_f1_ixscan_init(ix: *mut c_void, rel: *mut HostRel, idx: *mut c_void, snap: *mut HostSnap, num: i64, atts: *mut c_void, natts: i64) -> ();
    status ixscan_rescan = sift_pg_f1_ixscan_rescan(ix: *mut c_void, ptr: *mut c_void) -> ();
    status ixscan_next_slot = sift_pg_f1_ixscan_next_slot(ix: *mut c_void) -> (out_result: *mut c_void);
    status ixscan_end = sift_pg_f1_ixscan_end(ix: *mut c_void) -> ();
    status table_beginscan = sift_pg_f1_table_beginscan(rel: *mut HostRel, snap: *mut HostSnap) -> (out_result: *mut c_void);
    status scan_key_entry_initialize = sift_pg_f1_scan_key_entry_initialize(flag: bool, pr: i64, collation: u64, eq: u64, value: u64, value2: u64, ptr: *mut c_void, num: i64, ix: *mut c_void) -> ();
    status seg_index_open = sift_pg_f1_seg_index_open(ptr: *mut c_void, btree: u64, key: i64) -> (out_result: u64, out_num: i64, out_value: u64);
    status expression_index_open = sift_pg_f1_expression_index_open(ptr: *mut c_void, btree: u64) -> ();
    status get_per_tuple_expr_context = sift_pg_f1_get_per_tuple_expr_context(ptr: *mut c_void, slot: *mut c_void) -> (out_result: u64);
    status free_executor_state = sift_pg_f1_free_executor_state(ptr: *mut c_void) -> ();
    status col_is_index = sift_pg_f1_col_is_index(ptr: *mut c_void, mcxt: *mut HostMemCtx) -> (out_result: u64, out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_value: u64);
    status conn_index_column = sift_pg_f1_conn_index_column(ptr: *mut c_void, ptr2: *mut c_void, rel_p: *mut c_void, specs: *mut c_void, num: i64) -> (out_result: u64, out_ptr3: *mut c_void, out_num2: i64, out_num: i64, out_num3: i64, out_value: f64);
    status col_row_key_unique = sift_pg_f1_col_row_key_unique(parent: *mut c_void, key: i64) -> (out_result: u64);
    status cfound_put = sift_pg_f1_cfound_put(view: *mut c_void, fc: i64, flag: bool) -> ();
    status conn_keyset_has_one = sift_pg_f1_conn_keyset_has_one(fc: *mut c_void, num: i64) -> (out_result: u64);
    status conn_route_serving = sift_pg_f1_conn_route_serving(ptr: *mut HostRel, heap: *mut HostRel, specs: *mut c_void, num: i64, snap: *mut HostSnap) -> (out_result: u64, out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_value: u64, out_value2: u64, out_value3: f64);
    status col_test_inval = sift_pg_f1_col_test_inval(ptr: *mut c_void) -> (out_result: u64);
    result damage_index = sift_pg_f1_damage_index(ptr: *mut c_void, detail: *mut c_void) -> ();
    result live_ndead = sift_pg_f1_live_ndead(ptr: *mut c_void) -> (out_result: u64);
    result live_check = sift_pg_f1_live_check(ptr: *mut c_void) -> ();
    result release_buffer = sift_pg_f1_release_buffer(ptr: *mut c_void) -> ();
    status unlock_release_buffer = sift_pg_f1_unlock_release_buffer(buf: i64) -> ();
    result live_bits = sift_pg_f1_live_bits(ptr: *mut c_void, rank_base: u64, nrows: u64, bits: *mut c_void, nw: u64) -> ();
    status seg_mark_dirty = sift_pg_f1_seg_mark_dirty(ptr: *mut c_void) -> ();
    result make_string_info = sift_pg_f1_make_string_info() -> (out_result: *mut c_void);
    result unit_cache_create = sift_pg_f1_unit_cache_create() -> (out_result: *mut c_void);
    result dead_cache_create = sift_pg_f1_dead_cache_create() -> (out_result: *mut c_void);
    status dead_entry_create = sift_pg_f1_dead_entry_create(parent: *mut c_void, value: u64) -> (out_result: u64, out_ptr: *mut c_void);
    result cseg_dict_cached = sift_pg_f1_cseg_dict_cached(seg: *mut c_void, col: i64) -> (out_result: *mut c_void);
    status relation_get = sift_pg_f1_relation_get(hrel: u64, hatt: i64) -> (out_result: u64, out_ptr: *mut c_void, out_flag: bool, out_num: i64, out_flag2: bool, out_value: u64);
    result relation_close = sift_pg_f1_relation_close(rel: *mut HostRel) -> ();
    status read_buffer = sift_pg_f1_read_buffer(ptr: *mut c_void, value: u64, blk: u64, att: i64, wide: bool, two: bool) -> (out_result: u64, out_num: i64);
    result segment_error = sift_pg_f1_segment_error(ptr: *mut c_void, fmt: i64) -> ();
    result dir_copy = sift_pg_f1_dir_copy(dir: *mut c_void) -> (out_result: *mut c_void);
    result call_tid_cb = sift_pg_f1_call_tid_cb(fn_ptr: *mut c_void, arg: *mut c_void, tid: u64) -> ();
    result call_freeze_cb = sift_pg_f1_call_freeze_cb(fn_ptr: *mut c_void, arg: *mut c_void, xmin: u64, cmin: u64) -> (out_result: u64);
    result key_to_tid = sift_pg_f1_key_to_tid(key: u64, fn_ptr: *mut c_void, arg: *mut c_void) -> (out_result: u64);
    result call_found_cb = sift_pg_f1_call_found_cb(fn_ptr: *mut c_void, value: u64, rows: *mut c_void, at: *mut c_void, nl: u64, arg: *mut c_void) -> ();
    status dir_parts_read = sift_pg_f1_dir_parts_read(ptr: *mut c_void, snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot) -> (out_result: u64, out_ptr: *mut c_void, out_snap: *mut c_void);
    status dir_part_replace = sift_pg_f1_dir_part_replace(ptr: *mut c_void, num: i64, ptr2: *mut c_void, num2: i64, ptr3: *mut c_void) -> ();
    status dir_alloc = sift_pg_f1_dir_alloc(ansegs: i64) -> (out_result: *mut c_void);
    status directory_change = sift_pg_f1_directory_change(ptr: *mut c_void, ma: *mut c_void, ic: *mut c_void, num: i64, num2: i64, flag: bool) -> ();
    status col_log_header = sift_pg_f1_col_log_header(flag: bool, ptr: *mut c_void) -> (out_result: *mut HostF1Log);
    result col_log_create = sift_pg_f1_col_log_create(ptr: *mut c_void) -> ();
    status tomb_sync_all = sift_pg_f1_tomb_sync_all(ptr: *mut c_void, log: *mut HostF1Log) -> ();
    status tomb_walk_begin = sift_pg_f1_tomb_walk_begin(ptr: *mut c_void, log: *mut HostF1Log) -> ();
    status tomb_walk_next = sift_pg_f1_tomb_walk_next(ptr: *mut c_void) -> (out_result: *mut c_void);
    status tomb_walk_next_rec = sift_pg_f1_tomb_walk_next_rec(ws: *mut c_void, ptr: *mut c_void) -> (out_result: u64, out_value: u64);
    status tomb_walk_end = sift_pg_f1_tomb_walk_end(ptr: *mut c_void) -> ();
    status tomb_each_begin = sift_pg_f1_tomb_each_begin(ptr: *mut c_void, log: *mut HostF1Log) -> ();
    status tomb_each_next = sift_pg_f1_tomb_each_next(ptr: *mut c_void) -> (out_result: u64, out_value: u64);
    status tomb_each_end = sift_pg_f1_tomb_each_end(ptr: *mut c_void) -> ();
    result tomb_append_many = sift_pg_f1_tomb_append_many(ws: *mut c_void, ptr: *mut HostF1Log, ents: *mut c_void, num: i64) -> ();
    status tomb_find_seg = sift_pg_f1_tomb_find_seg(snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot, ptr: *mut c_void) -> (out_result: u64);
    status tomb_set_format = sift_pg_f1_tomb_set_format(ptr: *mut c_void, fmt: u64) -> ();
    status col_marks_paid = sift_pg_f1_col_marks_paid(ptr: *mut c_void, snap: *mut HostSnap, value: u64) -> (out_result: u64);
    status maint_bulkdelete_tomb = sift_pg_f1_maint_bulkdelete_tomb(ptr: *mut c_void, ptr2: *mut c_void, ptr3: *mut c_void, ptr4: *mut c_void) -> ();
    status conditional_lock_relation_oid = sift_pg_f1_conditional_lock_relation_oid(heapoid: u64, num: i64) -> (out_result: u64);
    status lock_relation_oid = sift_pg_f1_lock_relation_oid(value: u64, num: i64) -> ();
    status set_locktag_advisory = sift_pg_f1_set_locktag_advisory(flag: bool) -> (out_result: u64);
    status lock_release = sift_pg_f1_lock_release() -> (out_result: u64);
    status wal_snapshot_conflict = sift_pg_f1_wal_snapshot_conflict(ptr: *mut c_void, newest: u64) -> (out_result: u64);
    status get_oldest_non_removable_transaction_id = sift_pg_f1_get_oldest_non_removable_transaction_id() -> (out_result: u64);
    result get_top_transaction_id = sift_pg_f1_get_top_transaction_id() -> (out_result: u64);
    status col_stmt_cid = sift_pg_f1_col_stmt_cid() -> (out_result: u64);
    status maint_promote_n = sift_pg_f1_maint_promote_n(ps: *mut c_void, value: u64, value2: u64, ptr: *mut c_void, num: i64, pages: *mut c_void, npages: i64, num2: i64, value3: u64) -> ();
    status maint_inputs = sift_pg_f1_maint_inputs(ptr: *mut c_void, ptr2: *mut c_void, num: i64, ptr3: *mut c_void, num2: i64, num3: i64, value: u64, num4: i64, num5: i64, ptr4: *mut c_void) -> ();
    status maint_inputs_read = sift_pg_f1_maint_inputs_read(ptr: *mut c_void, ptr2: *mut c_void, num: i64) -> (out_result: u64, out_ptr: *mut c_void, out_ptr2: *mut c_void, out_num2: i64);
    status maint_request_worker = sift_pg_f1_maint_request_worker(ptr: *mut c_void, work_kind: i64) -> (out_result: u64);
    status maint_register_worker = sift_pg_f1_maint_register_worker(ptr: *mut c_void, num: i64) -> (out_result: u64);
    status maint_worker_connect = sift_pg_f1_maint_worker_connect(value: u64, errctx: *mut c_void) -> (out_result: u64);
    status maint_stay_begin = sift_pg_f1_maint_stay_begin(indexoid: u64, num: i64) -> (out_result: u64);
    status maint_worker_stay = sift_pg_f1_maint_worker_stay(indexoid: u64, start: i64) -> ();
    status maint_orphan_sweep = sift_pg_f1_maint_orphan_sweep(ptr: *mut c_void) -> (out_result: u64);
    status col_options = sift_pg_f1_col_options(ptr: *mut c_void) -> (out_result: u64);
    status maint_shrink_target = sift_pg_f1_maint_shrink_target(ptr: *mut c_void) -> (out_result: u64, out_num: i64);
    status maintenance_busy = sift_pg_f1_maintenance_busy(ptr: *mut c_void) -> (out_result: u64);
    status recycle = sift_pg_f1_recycle(ptr: *mut c_void) -> (out_result: u64);
    status worker_ok = sift_pg_f1_worker_ok(ptr: *mut c_void, num: i64, start: i64) -> ();
    status maint_enqueue_here = sift_pg_f1_maint_enqueue_here(ptr: *mut c_void) -> ();
    status mops_open = sift_pg_f1_mops_open(indexoid: u64, lock: i64) -> (out_result: *mut c_void);
    status mops_open_maintain = sift_pg_f1_mops_open_maintain(value: u64) -> (out_result: *mut c_void);
    status mops_after_seal = sift_pg_f1_mops_after_seal(ptr: *mut c_void) -> ();
    status rs_f1_set_made_ring_fn = sift_pg_f1_rs_f1_set_made_ring_fn() -> ();
    status mops_bulkdelete = sift_pg_f1_mops_bulkdelete(info: *mut c_void, stats: *mut c_void, cb: *mut c_void, st: *mut c_void) -> (out_result: *mut c_void);
    status mops_vacuumcleanup = sift_pg_f1_mops_vacuumcleanup(info: *mut c_void, stats: *mut c_void) -> (out_result: *mut c_void);
    status mops_promote = sift_pg_f1_mops_promote(ptr: *mut c_void) -> (out_result: u64);
    status mops_merge_step = sift_pg_f1_mops_merge_step(idx: *mut c_void) -> (out_result: u64);
    status mops_cut_free_end = sift_pg_f1_mops_cut_free_end(idx: *mut c_void) -> ();
    status mops_rewrite = sift_pg_f1_mops_rewrite(idx: *mut c_void) -> (out_result: u64);
    status merge_transaction = sift_pg_f1_merge_transaction(workers: i64, ptr: *mut c_void) -> (out_result: u64);
    status set_current_statement_start_timestamp = sift_pg_f1_set_current_statement_start_timestamp() -> ();
    status commit_transaction_command = sift_pg_f1_commit_transaction_command() -> ();
    status command_counter_increment = sift_pg_f1_command_counter_increment() -> ();
    status active_snapshot_set = sift_pg_f1_active_snapshot_set(flag: bool) -> (out_result: u64);
    status pop_active_snapshot = sift_pg_f1_pop_active_snapshot() -> ();
    status prevent_command_if_read_only = sift_pg_f1_prevent_command_if_read_only(ptr: *mut c_void) -> ();
    status worker_transaction = sift_pg_f1_worker_transaction(indexoid: u64, ptr: *mut c_void, name: *mut c_void, ws: *mut c_void, kind: i64) -> (out_result: u64);
    status try_open_index = sift_pg_f1_try_open_index(oid: u64, lockmode: i64) -> (out_result: *mut c_void);
    status try_index_open = sift_pg_f1_try_index_open(indexoid: u64, num: i64) -> (out_result: *mut c_void);
    status try_relation_open = sift_pg_f1_try_relation_open(oindex: u64, num: i64) -> (out_result: *mut c_void);
    result index_get_relation = sift_pg_f1_index_get_relation(indexoid: u64, flag: bool) -> (out_result: u64);
    result col_open_heap_briefly = sift_pg_f1_col_open_heap_briefly(ptr: *mut c_void, lockmode: i64, what: *mut c_void) -> (out_result: *mut c_void);
    status wt_publish = sift_pg_f1_wt_publish(ptr: *mut c_void, fresh: *mut c_void, wt: *mut c_void, rel_p: *mut c_void, nrel: i64) -> ();
    status wt_pace_worker = sift_pg_f1_wt_pace_worker(ptr: *mut c_void) -> ();
    status colk_segment_bound = sift_pg_f1_colk_segment_bound(seg: *mut c_void, hi: bool, ptr: *mut c_void) -> (out_result: u64);
    status colk_aim_rows = sift_pg_f1_colk_aim_rows(ptr: *mut c_void) -> (out_result: u64);
    status colk_heap_sbs = sift_pg_f1_colk_heap_sbs(idx: *mut c_void) -> (out_result: u64);
    status scope_report = sift_pg_f1_scope_report(ptr: *mut c_void, ptr2: *mut c_void, num: i64, value: u64, value2: u64, value3: u64, value4: u64) -> ();
    status scope_journals_validate = sift_pg_f1_scope_journals_validate() -> ();
    status scope_stale_begin = sift_pg_f1_scope_stale_begin(ptr: *mut c_void, cx: *mut c_void) -> (out_result: *mut c_void);
    status scope_stale = sift_pg_f1_scope_stale(ptr: *mut c_void, seg: *mut c_void) -> (out_result: u64);
    status scope_floor_stale = sift_pg_f1_scope_floor_stale(st_p: *mut c_void) -> (out_result: u64);
    status scope_stale_end = sift_pg_f1_scope_stale_end(scope: *mut c_void) -> ();
    status store_free_stats = sift_pg_f1_store_free_stats(ptr: *mut c_void) -> (out_result: u64, out_num: i64, out_num2: i64, out_num3: i64, out_num4: i64);
    status store_extent_map = sift_pg_f1_store_extent_map(ptr: *mut c_void, flag: bool, rs: *mut c_void) -> ();
    status col_leaf_path = sift_pg_f1_col_leaf_path(ptr2: *mut c_void, ptr3: *mut c_void) -> (out_ptr: *mut c_void, out_ptr4: *mut c_void);
    status col_leaf_stats = sift_pg_f1_col_leaf_stats(ptr: *mut c_void) -> (out_result: u64);
    status inspect_expect = sift_pg_f1_inspect_expect(relid: u64, bm25_use: *mut c_void) -> (out_result: u64);
    status col_index_ref = sift_pg_f1_col_index_ref(ptr: *mut c_void) -> (out_result: *mut c_void);
    status col_final_name = sift_pg_f1_col_final_name(ptr: *mut c_void) -> (out_result: *mut c_void);
    status require_writable = sift_pg_f1_require_writable(ptr: *mut c_void) -> ();
    status pgstat_fetch_stat_tabentry = sift_pg_f1_pgstat_fetch_stat_tabentry(ptr: *mut c_void) -> (out_result: u64, out_num: i64, out_num2: i64, out_num3: i64);
    status construct_array = sift_pg_f1_construct_array(ptr: *mut c_void, num: i64) -> (out_result: u64);
    status merge_pick = sift_pg_f1_merge_pick(ptr: *mut c_void, ptr2: *mut c_void, flag: bool, ptr3: *mut c_void) -> (out_result: u64);
    status merge_pick_dead = sift_pg_f1_merge_pick_dead(ptr: *mut c_void, ptr2: *mut c_void, ptr3: *mut c_void) -> (out_result: u64);
    status merge_policy = sift_pg_f1_merge_policy(ptr: *mut c_void) -> (out_result: *mut c_void);
    status cschema_same_leaves = sift_pg_f1_cschema_same_leaves(ptr: *mut c_void, ptr2: *mut c_void, idx: *mut c_void) -> (out_result: u64);
    status cwbuf_decoded = sift_pg_f1_cwbuf_decoded(idx: *mut c_void, meta: *mut c_void, seg_gen: u64) -> (out_result: u64);
    status scans_paid = sift_pg_f1_scans_paid(ptr: *mut c_void, ptr2: *mut c_void) -> (out_result: u64);
    status scans_note = sift_pg_f1_scans_note(ptr: *mut c_void, src: *mut crate::abi::src::SiftColSourceC) -> ();
    status reads_flush = sift_pg_f1_reads_flush(ptr: *mut c_void) -> ();
    status colp_merge = sift_pg_f1_colp_merge(ptr: *mut c_void, ptr2: *mut c_void, num: i64, num2: i64, num3: i64, flag: bool) -> (out_result: u64);
    status cseg_mirror_for = sift_pg_f1_cseg_mirror_for(seg: *mut c_void, nlist: i64) -> (out_result: *mut c_void, out_value: u64);
    status maint_segment_cx = sift_pg_f1_maint_segment_cx() -> (out_result: *mut c_void);
    status memory_context_strdup = sift_pg_f1_memory_context_strdup(cx: *mut c_void, qc: *mut c_void) -> (out_result: *mut c_void);
    status buffer_get_block_number = sift_pg_f1_buffer_get_block_number(num: i64, value: u64, value2: u64, ptr: *mut c_void) -> (out_result: u64, out_num: i64);
    status maint_release_buffer = sift_pg_f1_maint_release_buffer(vmbuf: i64) -> ();
    status run_in_subxact = sift_pg_f1_run_in_subxact(ptr: *mut c_void, heap: *mut HostRel) -> (out_result: u64);
    status table_index_fetch_begin = sift_pg_f1_table_index_fetch_begin(heap: *mut HostRel) -> (out_result: u64, out_ptr: *mut c_void);
    status table_index_fetch_end = sift_pg_f1_table_index_fetch_end(ptr: *mut c_void) -> ();
    status run_step = sift_pg_f1_run_step(idx: *mut c_void, step: *mut c_void) -> (out_result: u64);
    status repair_gate = sift_pg_f1_repair_gate(num: i64) -> ();
    status fill_wait = sift_pg_f1_fill_wait() -> ();
    #[cfg(feature = "testing")]
    status test_inval = sift_pg_f1_test_inval(ptr: *mut c_void) -> ();
    #[cfg(feature = "testing")]
    status merge_panic = sift_pg_f1_merge_panic() -> ();
    #[cfg(feature = "testing")]
    status refresh_gate = sift_pg_f1_refresh_gate(flag: bool) -> ();
    #[cfg(feature = "testing")]
    status rollup_gate = sift_pg_f1_rollup_gate() -> ();
    status clear_point = sift_pg_f1_clear_point() -> ();
    result track_gate = sift_pg_f1_track_gate(gate_kind: i64) -> ();
    status delete_wait = sift_pg_f1_delete_wait() -> ();
    result orphan_gate = sift_pg_f1_orphan_gate() -> (out_result: u64);
    status track_wait = sift_pg_f1_track_wait() -> ();
    status private_relation = sift_pg_f1_private_relation(ptr: *mut c_void, flag: bool, cx: *mut c_void) -> (out_result: u64, out_ptr: *mut c_void, out_cx: *mut sift_pg_col::host::types::SiftColSchema, out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_ptr4: *mut c_void, out_ptr5: *mut c_void, out_num: i64, out_num2: i64, out_num3: i64, out_flag: bool, out_flag2: bool);
    status relation_info = sift_pg_f1_relation_info(ptr: *mut c_void, old_rel: *mut c_void) -> (out_num: i64, out_ptr2: *mut c_void, out_flag: bool, out_num2: i64);
    status track_info = sift_pg_f1_track_info(ptr: *mut c_void, heap: *mut HostRel) -> (out_result: u64);
    status col_ric_origin = sift_pg_f1_col_ric_origin(ptr: *mut c_void) -> (out_result: u64);
    status quote_literal_cstr = sift_pg_f1_quote_literal_cstr(ptr: *mut c_void) -> (out_result: *mut c_void);
    status list_free_deep = sift_pg_f1_list_free_deep(trigs: *mut c_void) -> ();
    status col_track_made_before = sift_pg_f1_col_track_made_before(snap: *mut HostSnap, own: bool, indexoid: u64, base_xid: u64) -> (out_result: u64);
    status slot_getsomeattrs = sift_pg_f1_slot_getsomeattrs(slot: *mut c_void, upto: i64, cut_att: i64, cut_def: *mut c_void, cut_name: bool) -> (out_flag: bool, out_num: i64);
    status col_key_range_by = sift_pg_f1_col_key_range_by(num: i64, has_val: bool, has_null: bool, lo: i64, hi: i64, ptr: *mut c_void) -> (out_result: *mut c_void);
    result maint_memory_context_switch_to = sift_pg_f1_maint_memory_context_switch_to(mcxt: *mut HostMemCtx, keys: *mut c_void, value: u64) -> (out_result: *mut c_void);
    status track_hash = sift_pg_f1_track_hash(idx: u64) -> (out_result: u64, out_value: u64, out_value2: u64);
    result col_track_index_live = sift_pg_f1_col_track_index_live(indexoid: u64) -> (out_result: u64);
    result item_pointer_set = sift_pg_f1_item_pointer_set(ptr: *mut c_void, tg_rel: *mut c_void, hot: bool, blk: u64, off: u64, trig_is_heap_only: bool, tg_tuple: *mut c_void) -> (out_result: u64);
    result col_row_key_attno = sift_pg_f1_col_row_key_attno(ptr: *mut c_void, ptr2: *mut c_void, old_rel: *mut c_void, updatedcols: *mut c_void, fired_by_update: bool) -> (out_result: u64);
    result col_track_old_keys = sift_pg_f1_col_track_old_keys(ptr: *mut c_void, heap: *mut HostRel, old_rel: *mut c_void, old_rows: *mut c_void, tombstone: bool) -> ();
    status check_for_interrupts = sift_pg_f1_check_for_interrupts(ptr: *mut c_void, num: i64, value: u64, offs: *mut c_void) -> (out_result: u64, out_num: i64);
    status maint_relation_get_index_list = sift_pg_f1_maint_relation_get_index_list(flag: bool, heap: *mut HostRel, relid: u64, tbls: *mut c_void, num: i64) -> (out_result: u64);
    status rowmemo_reset = sift_pg_f1_rowmemo_reset() -> ();
    status object_address_set = sift_pg_f1_object_address_set(trigger: u64) -> ();
    status phase_visit = sift_pg_f1_phase_visit(concurrent: bool, heapoid: u64) -> ();
    result search_sys_cache_exists1 = sift_pg_f1_search_sys_cache_exists1(oid: u64) -> (out_result: u64);
    result note_drop = sift_pg_f1_note_drop(heapoid: u64) -> ();
    result keystore_finish_drops = sift_pg_f1_keystore_finish_drops() -> (out_result: u64);
    status xact_callback = sift_pg_f1_xact_callback() -> (out_result: u64, out_num: i64);
    status worker_register = sift_pg_f1_worker_register(xid: u64) -> (out_result: u64);
    result worker_nap = sift_pg_f1_worker_nap(nap_ms: i64) -> ();
    status shm_register_before_exit = sift_pg_f1_shm_register_before_exit() -> ();
    status shm_wake = sift_pg_f1_shm_wake(wake_procno: i64) -> ();
    status xact_lock_table_wait = sift_pg_f1_xact_lock_table_wait(value: u64) -> ();
    status reset_latch = sift_pg_f1_reset_latch() -> ();
    result drop_worker_drop_one_inner = sift_pg_f1_drop_worker_drop_one_inner(trig_oid: u64, relid: u64, funcoid: u64) -> (out_result: u64);
    status host_oid_scan_begin = sift_pg_f1_host_oid_scan_begin(value: u64, heapoid_filter: u64, flag: bool, wcx: *mut c_void) -> (out_result: u64, out_ptr: *mut c_void);
    status undepend = sift_pg_f1_undepend(value: u64, idx: u64) -> ();
    status superuser = sift_pg_f1_superuser() -> (out_result: u64);
    status report = sift_pg_f1_report(elevel: i64, num: i64, msg: *mut c_void, ptr: *mut c_void, ptr2: *mut c_void) -> ();
    status report_invariant = sift_pg_f1_report_invariant(value: u64) -> ();
    result dict_get = sift_pg_f1_dict_get(dict: *mut c_void, code: u64, len: *mut c_void, buf: *mut c_void) -> (out_result: *mut c_void);
    result numeric_input = sift_pg_f1_numeric_input(txt: *mut c_void, ptr: *mut c_void) -> (out_result: u64);
    result col_lanes_interval = sift_pg_f1_col_lanes_interval(l0: i64, l1: i64, l2: i64, ptr: *mut c_void) -> ();
    status ctest_make = sift_pg_f1_ctest_make(def: *mut c_void, dict: *mut c_void, ptr: *mut c_void, ptr2: *mut c_void) -> ();
    status colw_alts = sift_pg_f1_colw_alts(ptr: *mut c_void, alt: *mut c_void, npred: *mut c_void) -> (out_result: u64);
    result datum_get_numeric = sift_pg_f1_datum_get_numeric(value: u64) -> (out_result: u64);
    result col_numeric_wide_key = sift_pg_f1_col_numeric_wide_key(scale: i64, value: u64, round: i64, hi: *mut c_void, lo: *mut c_void) -> (out_result: u64);
    result col_datum_values = sift_pg_f1_col_datum_values(def: *mut c_void, value: u64, lanes: *mut c_void) -> ();
    result col_numeric_image = sift_pg_f1_col_numeric_image(value: u64, len: *mut c_void, dscale: *mut c_void) -> (out_result: *mut c_void);
    status col_shape_test = sift_pg_f1_col_shape_test(def: *mut c_void, typid: u64, op: i64, value: u64, mcxt: *mut HostMemCtx, ptr: *mut c_void) -> ();
    result col_shape_apply = sift_pg_f1_col_shape_apply(unit: *mut c_void, ptr: *mut c_void, sel: *mut c_void) -> (out_result: u64);
    result lappend = sift_pg_f1_lappend(list: *mut PgList, flag: bool, ptr: *mut c_void, len: u64) -> (out_result: *mut c_void);
    status col_index_defs = sift_pg_f1_col_index_defs(ptr: *mut c_void) -> (out_value: u64, out_num: i64, out_num2: i64, out_ptr2: *mut c_void, out_ptr3: *mut c_void);
    result col_att_expr = sift_pg_f1_col_att_expr(ptr: *mut c_void, attno: i64) -> (out_result: *mut c_void);
    status col_index_meta = sift_pg_f1_col_index_meta(ptr: *mut c_void, memo: *mut c_void, stats_out: *mut c_void) -> (out_num: i64, out_ptr2: *mut c_void);
    result col_maint_tick = sift_pg_f1_col_maint_tick(indexoid: u64, dirty_rows: i64) -> ();
    result srczone_preds = sift_pg_f1_srczone_preds(zones: *mut c_void, mcxt: *mut HostMemCtx, prune: *mut c_void, nprune: i64, preds: *mut c_void) -> (out_result: u64);
    result col_unit_split = sift_pg_f1_col_unit_split(cs: *mut crate::abi::src::SiftColSourceC, unit: *mut c_void) -> ();
    status get_rel_relkind = sift_pg_f1_get_rel_relkind(value: u64, is_table: bool) -> (out_result: u64);
    result f1_rel_close = sift_pg_f1_f1_rel_close(flag: bool, ptr: *mut c_void, relid: u64, is_table: bool) -> (out_result: u64, out_ptr: *mut c_void);
    result table_relation_size = sift_pg_f1_table_relation_size(heap: *mut HostRel) -> (out_result: u64);
    result f1_found_leaf = sift_pg_f1_f1_found_leaf(rel: *mut HostRel, lay: *mut c_void, attno: i64) -> (out_result: *mut c_void);
    result offer = sift_pg_f1_offer(cube: *mut c_void, rd: *mut c_void, src: *mut c_void, unit: *mut c_void) -> (out_result: u64);
    result f1_src_bridge_unit = sift_pg_f1_f1_src_bridge_unit(ptr: *mut c_void) -> (out_result: u64);
    status f1_src_filter_key = sift_pg_f1_f1_src_filter_key(ptr: *mut c_void, ptr2: *mut c_void, bits: *mut c_void) -> (out_result: u64);
    status f1_src_filter_types = sift_pg_f1_f1_src_filter_types(ptr: *mut c_void, ptr2: *mut c_void, types: u64, bits: *mut c_void) -> (out_result: u64);
    result f1_src_text_pass = sift_pg_f1_f1_src_text_pass(ptr: *mut c_void) -> (out_result: u64);
    result f1_src_read_types = sift_pg_f1_f1_src_read_types(ptr: *mut c_void, num: i64) -> ();
    result f1_src_read_presence = sift_pg_f1_f1_src_read_presence(ptr: *mut c_void, num: i64) -> ();
    result f1_src_put_num_match = sift_pg_f1_f1_src_put_num_match(ptr: *mut c_void, num: i64, value: u64, num2: i64) -> ();
    status f1_src_put_f8_int = sift_pg_f1_f1_src_put_f8_int(ptr: *mut c_void, num: i64, num2: i64, value: f64) -> ();
    result f1_src_fill_docs = sift_pg_f1_f1_src_fill_docs(ptr: *mut c_void, ptr2: *mut c_void) -> ();
    result agg_vexpr_cover = sift_pg_f1_agg_vexpr_cover(ptr: *mut c_void, ptr2: *mut c_void) -> (out_result: u64);
    result f1_src_tid_narrow = sift_pg_f1_f1_src_tid_narrow(ptr: *mut c_void, ptr2: *mut c_void) -> (out_result: u64);
    status f1_src_fetch_row = sift_pg_f1_f1_src_fetch_row(ptr: *mut c_void, tag: u64, num: i64, values: *mut c_void, attnos: *mut c_void, isnull: *mut c_void) -> (out_result: u64);
    result source_close = sift_pg_f1_source_close(ptr: *mut c_void) -> ();
    result f1_src_bridge_begin = sift_pg_f1_f1_src_bridge_begin(ptr: *mut c_void, bridge: *mut c_void) -> ();
    result agg_vexpr_dup = sift_pg_f1_agg_vexpr_dup(ptr: *mut c_void, ptr2: *mut c_void) -> (out_result: u64);
    result source_bind = sift_pg_f1_source_bind(ptr: *mut c_void, ptr2: *mut c_void) -> ();
    result col_nan_numeric = sift_pg_f1_col_nan_numeric(is_nan: bool, scale: i64, num: i64) -> (out_result: u64);
    result cstring_to_text_with_len = sift_pg_f1_cstring_to_text_with_len(ptr: *mut c_void, len: u64) -> (out_result: u64);
    result srcfold_range = sift_pg_f1_srcfold_range(flag: bool, quals: *mut c_void, set: i64, idx: i64, bound: *mut c_void) -> (out_result: u64);
    status reader_open = sift_pg_f1_reader_open(ptr: *mut c_void, heap: *mut HostRel, ptr2: *mut c_void, snap: *mut HostSnap, cx: *mut c_void, view: *mut c_void) -> (out_result: *mut c_void);
    result reader_view_export = sift_pg_f1_reader_view_export(ptr: *mut c_void, src: *mut c_void, buf: *mut c_void) -> ();
    result reader_close = sift_pg_f1_reader_close(ptr: *mut c_void, src: *mut c_void) -> ();
    result reader_nsb = sift_pg_f1_reader_nsb(ptr: *mut c_void, src: *mut c_void) -> (out_result: u64);
    result reader_begin = sift_pg_f1_reader_begin(ptr: *mut c_void, src: *mut c_void, sb_lo: u64, sb_hi: u64, prune: *mut c_void, nprune: i64) -> ();
    result reader_next = sift_pg_f1_reader_next(ptr: *mut c_void, src: *mut c_void, unit: *mut c_void) -> (out_result: u64);
    status reader_zone = sift_pg_f1_reader_zone(ptr: *mut c_void, src: *mut c_void, unit: *mut c_void, leaf: i64, ptr2: *mut c_void) -> ();
    result reader_layout = sift_pg_f1_reader_layout(ptr: *mut c_void, rel: *mut HostRel) -> (out_result: *mut c_void);
    result reader_stats = sift_pg_f1_reader_stats(ptr: *mut c_void, rel: *mut HostRel, st_out: *mut c_void) -> ();
    result reader_pruned = sift_pg_f1_reader_pruned(ptr: *mut c_void, src: *mut c_void, ptr2: *mut c_void) -> ();
    result reader_split = sift_pg_f1_reader_split(ptr: *mut c_void, src: *mut c_void, unit: *mut c_void) -> ();
    result reader_vet_needed = sift_pg_f1_reader_vet_needed(ptr: *mut c_void, src: *mut c_void, unit: *mut c_void) -> (out_result: u64);
    status reader_read = sift_pg_f1_reader_read(ptr: *mut c_void, src: *mut c_void, unit: *mut c_void, leaf: i64, vec: *mut c_void) -> ();
    result reader_tids = sift_pg_f1_reader_tids(ptr: *mut c_void, src: *mut c_void, unit: *mut c_void, ords: *mut c_void, num: i64, ptr2: *mut c_void) -> ();
    result reader_filter_types = sift_pg_f1_reader_filter_types(ptr: *mut c_void, src: *mut c_void, unit: *mut c_void, leaf: i64, types: u64, bits: *mut c_void, known: *mut c_void) -> ();
    result equal = sift_pg_f1_equal(path: *mut c_void, lpath: *mut c_void) -> (out_result: u64);
    result datum_get_jsonb_p = sift_pg_f1_datum_get_jsonb_p(doc: u64, path: *mut c_void, cx: *mut c_void, pay: *mut c_void, plen: *mut c_void) -> (out_result: u64);
    result agg_json_exception_raise = sift_pg_f1_agg_json_exception_raise(flag: bool, typid: u64, jsonb_cast: bool, pay: *mut c_void, plen: u64, cx: *mut c_void, ptr: *mut c_void) -> (out_result: u64);
    status fold_begin = sift_pg_f1_fold_begin(ptr: *mut c_void, nview: u64, ptr2: *mut c_void) -> ();
    status fold_range = sift_pg_f1_fold_range(ptr: *mut c_void, first: u64, value: u64, into: *mut c_void) -> ();
    status fold_unmatched = sift_pg_f1_fold_unmatched(ptr: *mut c_void) -> ();
    status fold_close = sift_pg_f1_fold_close(ptr: *mut c_void) -> ();
    status parallel_open = sift_pg_f1_parallel_open(cx: *mut c_void, heap: *mut HostRel, indexqual: *mut c_void) -> (out_result: *mut c_void);
    status parallel_context = sift_pg_f1_parallel_context(args: *mut c_void, flag: bool) -> ();
    result parallel_quals = sift_pg_f1_parallel_quals(ptr: *mut c_void, keys: *mut c_void, nkeys: i64) -> (out_result: *mut c_void);
    result parallel_scan = sift_pg_f1_parallel_scan(ptr: *mut c_void, ptr2: *mut c_void, cohort: *mut c_void, ptr3: *mut c_void, ptr4: *mut c_void, heap: *mut HostRel, keys: u64, nkeys: i64) -> ();
    result get_collation_isdeterministic = sift_pg_f1_get_collation_isdeterministic(collid: u64) -> (out_result: u64);
    result deconstruct_array_builtin = sift_pg_f1_deconstruct_array_builtin(arg: u64, vals: *mut c_void, nulls: *mut c_void, ptr: *mut c_void) -> ();
    status datum_get_text_pp = sift_pg_f1_datum_get_text_pp(value: u64) -> (out_ptr: *mut c_void, out_value2: u64);
    result text_datum_get_cstring = sift_pg_f1_text_datum_get_cstring(value: u64) -> (out_result: *mut c_void);
    result key_leaf = sift_pg_f1_key_leaf(indexoid: u64, attno: i64, name: *mut c_void) -> (out_result: u64);
    result agg_star_attr_pushes = sift_pg_f1_agg_star_attr_pushes(star: *mut c_void, att: *mut c_void, push: *mut c_void) -> (out_result: u64);
    status expr_type_info = sift_pg_f1_expr_type_info(ptr: *mut c_void) -> (out_value: u64, out_num: i64);
    result get_base_type = sift_pg_f1_get_base_type(typid: u64) -> (out_result: u64);
    result get_typtype = sift_pg_f1_get_typtype(typid: u64) -> (out_result: u64);
    result get_typlenbyval = sift_pg_f1_get_typlenbyval(typid: u64, typlen: *mut c_void, typbyval: *mut c_void) -> ();
    result get_attname = sift_pg_f1_get_attname(relid: u64, attno: i64) -> (out_result: *mut c_void);
    result default_btree_opclass = sift_pg_f1_default_btree_opclass(typid: u64) -> (out_result: u64);
    result delta_open = sift_pg_f1_delta_open(ptr: *mut c_void, range: *mut c_void) -> ();
    result delta_next = sift_pg_f1_delta_next(ptr: *mut c_void) -> (out_result: u64);
    result delta_changes = sift_pg_f1_delta_changes(ptr: *mut c_void, sb: u64) -> (out_result: *mut c_void);
    result delta_close = sift_pg_f1_delta_close(ptr: *mut c_void) -> ();
    status reader_col_key_range_by = sift_pg_f1_reader_col_key_range_by(ptr: *mut c_void, ptr2: *mut c_void, keys_out: *mut c_void) -> (out_result: u64);
    status col_or_consts = sift_pg_f1_col_or_consts(ptr: *mut c_void) -> (out_result: u64, out_value: u64, out_ptr2: *mut c_void, out_num: i64, out_num2: i64, out_value2: u64);
    status f1_att_leaf = sift_pg_f1_f1_att_leaf(lay: *mut c_void, col: i64) -> (out_result: *mut c_void);
    status col_shape_op = sift_pg_f1_col_shape_strategy(def: *mut c_void, opno: u64, ptr: *mut c_void, col: i64) -> (out_result: u64);
    status rollup_register = sift_pg_f1_rollup_register(size_of: u64) -> (out_result: *mut c_void, out_value: u64);
    status dsm_join = sift_pg_f1_dsm_join(size_of: u64) -> (out_result: *mut c_void);
    status rollup_transaction = sift_pg_f1_rollup_transaction(value: u64, ptr: *mut c_void) -> (out_result: u64, out_flag: bool, out_flag2: bool, out_value2: u64);
    status col_choices_say = sift_pg_f1_col_choices_say(ptr: *mut c_void) -> ();
    status col_pagg_hash = sift_pg_f1_col_pagg_hash(ptr: *mut c_void) -> (out_result: u64);
    status cstring_to_text = sift_pg_f1_cstring_to_text(ptr: *mut c_void) -> (out_result: u64);
    status check_maintain = sift_pg_f1_check_maintain(relid: u64) -> ();
    status reader_check_for_interrupts = sift_pg_f1_reader_check_for_interrupts() -> ();
    status col_log = sift_pg_f1_col_log(src: *mut c_void) -> (out_result: *mut HostF1Log);
    status sb_mask = sift_pg_f1_sb_mask(vis: *mut c_void, sb: u64, mask: *mut c_void) -> ();
    result filter_page = sift_pg_f1_filter_page(ptr: *mut c_void, blk: u64, om: *mut c_void) -> (out_result: u64);
    result stream = sift_pg_f1_stream(ptr: *mut c_void, next: *mut c_void, nextarg: *mut c_void, whole: bool) -> (out_result: u64);
    status counters = sift_pg_f1_counters(ptr: *mut c_void, hp: *mut c_void) -> (out_result: u64);
    status vis_end = sift_pg_f1_vis_end(src_p: *mut crate::abi::src::SiftColSourceC) -> ();
    status bitmap_insert = sift_pg_f1_bitmap_insert(cx: *mut c_void, ptr: *mut c_void, num: i64) -> (out_result: *mut c_void);
    status ccodes_below = sift_pg_f1_ccodes_below(codes: *mut c_void, value: u64, limit: u64) -> ();
    status cdict_match = sift_pg_f1_cdict_match(ptr: *mut c_void, op: i64, c_val: *mut c_void, lut: *mut c_void) -> ();
    status cgord_str_order = sift_pg_f1_cgord_str_order(ptr: *mut c_void, alen: u64, ptr2: *mut c_void, blen: u64, collid: u64) -> (out_result: u64);
    status cseg_decode_unit_leaves = sift_pg_f1_cseg_decode_unit_leaves(seg: *mut sift_pg_col::host::types::SiftColSegmentC, value: u64, want: *mut c_void, ptr: *mut c_void) -> ();
    status cache_create_context_in = sift_pg_f1_cache_create_context_in(parent: *mut c_void, name: *mut c_void) -> (out_result: *mut c_void);
    status pg_class_aclcheck = sift_pg_f1_pg_class_aclcheck(ptr: *mut c_void, flags: u64) -> ();
    status test_read_fail = sift_pg_f1_test_read_fail(col: i64) -> ();
    status test_order_fail = sift_pg_f1_test_order_fail() -> ();
    #[cfg(feature = "testing")]
    result open_gate = sift_pg_f1_open_gate() -> ();
    #[cfg(feature = "testing")]
    status paranoid_read = sift_pg_f1_paranoid_read(ptr: *mut crate::abi::src::SiftColSourceC, ptr2: *mut c_void, blk: u64, off: u64) -> ();
    status memory_context_alloc_aligned = sift_pg_f1_memory_context_alloc_aligned(ptr: *mut c_void, ptr2: *mut c_void, store: *mut c_void, value: u64, ptr3: *mut c_void) -> (out_result: u64);
    status predicate_lock_relation = sift_pg_f1_predicate_lock_relation(heap: *mut HostRel, snapshot: *mut HostSnap) -> ();
    status lane_layout_error = sift_pg_f1_lane_layout_error(flag: bool, src: *mut c_void, value: u64) -> (out_result: u64);
    status scope_relation_index = sift_pg_f1_scope_relation_index(hop: i64, heap: *mut HostRel, idx: *mut c_void, spec: *mut c_void) -> (out_result: u64, out_ptr: *mut c_void, out_num: i64, out_num2: i64);
    status keymap_transient = sift_pg_f1_keymap_transient(ps: *mut c_void, num: i64) -> (out_result: *mut c_void);
    status reader_keymap_release = sift_pg_f1_reader_keymap_release(flag: bool, ps: *mut sift_pg_base::abi::engine::CSiftKeyMap) -> ();
    status scope_specs = sift_pg_f1_scope_specs(ptr: *mut c_void) -> (out_result: *mut c_void);
    status register_snapshot = sift_pg_f1_register_snapshot(snapshot: *mut HostSnap) -> (out_result: *mut HostSnap);
    status quarantine_net = sift_pg_f1_quarantine_net(ptr: *mut c_void, meta_flags: u64) -> ();
    status cache_create_context = sift_pg_f1_cache_create_context(name: *mut c_void) -> (out_result: *mut c_void);
    status reader_search_sys_cache_exists1 = sift_pg_f1_reader_search_sys_cache_exists1(db: u64) -> (out_result: u64);
    status invariant = sift_pg_f1_invariant(msg: *const c_char) -> ();
    status corrupt = sift_pg_f1_corrupt(msg: *const c_char) -> ();
    status damage_data = sift_pg_f1_damage_data(msg: *const c_char, index: *mut HostRel) -> ();
    status damage_relation = sift_pg_f1_damage_relation(msg: *const c_char, index: *mut HostRel, hint: *const c_char) -> ();
    status buffer_relation = sift_pg_f1_buffer_relation(ptr: *mut c_void, hint_out: *mut c_void) -> (out_result: u64, out_ptr2: *mut c_void, out_hint_out: *mut c_void);
    status cache_invalidate_relcache_by_relid = sift_pg_f1_cache_invalidate_relcache_by_relid(value: u64) -> ();
    status lane_update = sift_pg_f1_lane_update(ptr: *mut c_void, ptr2: *mut c_void) -> ();
    status lane_publish = sift_pg_f1_lane_publish(ptr: *mut c_void, ptr2: *mut c_void) -> ();
    status lane_lock_tail = sift_pg_f1_lane_lock_tail(ptr: *mut c_void, seg_gen: u64, tails: *mut c_void) -> (out_result: u64, out_num: i64);
    result page_edit_begin = sift_pg_f1_page_edit_begin(cur_buf: i64, hs: u64, flag: bool, ptr: *mut c_void, ptr2: *mut c_void, payloads: *mut c_void, ptr3: *mut c_void, ptr4: *mut c_void, num: i64, has_keys: bool, ptr5: *mut c_void) -> (out_value: u64);
    status lane_grow = sift_pg_f1_lane_grow(ptr: *mut c_void, hr: u64, value: u64, lane: i64, cur_buf: i64, hs: u64, limit: u64, place: bool, pa: *mut c_void) -> (out_result: u64, out_flag: bool);
    status lane_seal = sift_pg_f1_lane_seal(ptr: *mut c_void, force: bool, hs: u64, format: u64, limit: u64, quarter: bool) -> (out_result: u64);
    status lane_rotate = sift_pg_f1_lane_rotate(ptr: *mut c_void, hs: u64, format: u64) -> (out_result: u64);
    result lane_read_locked = sift_pg_f1_lane_read_locked(ptr: *mut c_void, blk: u64, seg_gen: u64, page_copy: *mut c_void) -> (out_value: u64);
    status fetch_begin = sift_pg_f1_fetch_begin(ptr: *mut c_void, env: *mut c_void) -> (out_result: u64);
    status fetch_tuple = sift_pg_f1_fetch_tuple(env: *mut c_void, ptr: *mut c_void, value: u64, row: *mut c_void) -> (out_result: u64);
    status fetch_reset = sift_pg_f1_fetch_reset(env: *mut c_void) -> ();
    status fetch_end = sift_pg_f1_fetch_end(env: *mut c_void) -> ();
    status tuplesort_begin_datum = sift_pg_f1_tuplesort_begin_datum(budget_kb: i64) -> (out_result: *mut c_void);
    result sort_datum_put = sift_pg_f1_sort_datum_put(len: u64, rec: *mut c_void, ts: *mut c_void) -> ();
    result tuplesort_performsort = sift_pg_f1_tuplesort_performsort(ts: *mut c_void) -> ();
    status tuplesort_getdatum = sift_pg_f1_tuplesort_getdatum(ts: *mut c_void) -> (out_result: u64, out_ptr: *mut c_void, out_value: u64);
    result tuplesort_rescan = sift_pg_f1_tuplesort_rescan(ts: *mut c_void) -> ();
    status tuplesort_end = sift_pg_f1_tuplesort_end(ts: *mut c_void) -> ();
    status cbatch_create = sift_pg_f1_cbatch_create(cx: *mut c_void, schema: *mut c_void) -> (out_result: *mut c_void);
    result cbatch_reset = sift_pg_f1_cbatch_reset(ptr: *mut c_void, sb: u64) -> ();
    status cbatch_add = sift_pg_f1_cbatch_add(ptr: *mut c_void, row: *mut c_void) -> ();
    result cbatch_mark_dead = sift_pg_f1_cbatch_mark_dead(ptr: *mut c_void, keys: *mut c_void, num: i64) -> ();
    status cache_commit = sift_pg_f1_cache_commit() -> (out_result: u64);
    result generation_context_create = sift_pg_f1_generation_context_create() -> (out_result: *mut c_void);
    status test_gate = sift_pg_f1_test_gate() -> ();
    result check_pending_slots = sift_pg_f1_check_pending_slots(idx: *mut c_void, records: *mut c_void, length: u64) -> ();
    result relid_by_number = sift_pg_f1_relid_by_number(spc: u64, relnum: u64) -> (out_result: u64);
    result arena_open = sift_pg_f1_arena_open(size_of: u64) -> (out_result: *mut c_void);
    result arena_segment = sift_pg_f1_arena_segment(idx: i64, value: u64) -> (out_result: u64);
    status arena_sleep = sift_pg_f1_arena_sleep(ptr: *mut c_void) -> ();
    status arena_relation = sift_pg_f1_arena_relation(indexoid: u64, relnum: u64) -> (out_result: u64);
    result arena_try_open = sift_pg_f1_arena_try_open(indexoid: u64) -> ();
    status arena_failure = sift_pg_f1_arena_failure() -> ();
    result col_am_oid = sift_pg_f1_col_am_oid() -> (out_value: u64, out_value2: f64, out_value3: f64, out_value4: f64, out_value5: f64, out_flag: bool, out_flag2: bool, out_value6: u32);
    result invalidate = sift_pg_f1_invalidate(idx: *mut c_void) -> (out_flag: bool);
    result wait_phase = sift_pg_f1_wait_phase(phase: i32) -> (out_flag: bool);
    result scan_begin = sift_pg_f1_scan_begin(ptr: *mut c_void, nkeys: i32, norderbys: i32) -> (out_ptr2: *mut c_void);
    result index_form_tuple = sift_pg_f1_index_form_tuple(desc: *mut c_void, vals: *mut c_void, nulls: *mut c_void) -> (out_ptr: *mut c_void, out_value: u64, out_value2: u64);
    result tbm_add_tuples = sift_pg_f1_tbm_add_tuples(tbm: *mut c_void, tids: *mut c_void, ntids: i32, recheck: bool) -> ();
    result pgstat_count_index_scan = sift_pg_f1_pgstat_count_index_scan(idx: *mut c_void, ptr: *mut crate::abi::src::SiftColSourceC, scan: *mut HostIndexScan) -> ();
    result int_key = sift_pg_f1_int_key(ki: u32, rg: u64) -> (out_num: i64);
    result f4_datum = sift_pg_f1_f4_datum(rg: u64, flag: bool, value: f64, flag2: bool, rt: *mut c_void, slen: u32, byval: bool, attlen: i32) -> (out_rg: u64);
    result col_begin = sift_pg_f1_col_begin(ptr: *mut crate::abi::src::SiftColSourceC, ptr2: *mut c_void, num: i32) -> ();
    result tomb_verdict = sift_pg_f1_tomb_verdict(snap: *mut HostSnap, ptr: *mut c_void) -> (out_num: i32);
    result ord_sort_create = sift_pg_f1_ord_sort_create(desc: bool, pair: bool, cxt: *mut c_void, mem_kb: u64) -> (out_ptr: *mut c_void, out_ptr2: *mut c_void, out_ptr3: *mut c_void);
    result ord_sort_put = sift_pg_f1_ord_sort_put(sput: *mut c_void, num: i64, num2: i64, tid: u64, knull: bool, sort: *mut c_void) -> ();
    result ord_sort_next = sift_pg_f1_ord_sort_next(sget: *mut c_void, sort: *mut c_void) -> (out_flag: bool, out_num: i64, out_flag2: bool, out_num2: i64, out_value: u64);
    result ord_sort_end = sift_pg_f1_ord_sort_end(sort: *mut c_void) -> ();
    result ord_sort_perform = sift_pg_f1_ord_sort_perform(sort: *mut c_void) -> ();
    result genericcostestimate = sift_pg_f1_genericcostestimate(root: *mut HostPlannerInfo, path: *mut c_void, loop_count: f64) -> (out_value: f64, out_value2: f64, out_value3: f64);
    result clauselist_selectivity = sift_pg_f1_clauselist_selectivity(root: *mut HostPlannerInfo, clauses: *mut PgList, relid: u32) -> (value: f64);
    result clause_selectivity = sift_pg_f1_clause_selectivity(root: *mut HostPlannerInfo, clause: *mut c_void, relid: u32) -> (value: f64);
    result array_length = sift_pg_f1_array_length(root: *mut HostPlannerInfo, expr: *mut c_void) -> (value: f64);
    result group_count = sift_pg_f1_group_count(root: *mut HostPlannerInfo, expr: *mut c_void, rows: f64) -> (value: f64);
    result has_useful_pathkeys = sift_pg_f1_has_useful_pathkeys(ptr: *mut HostPlannerInfo, ptr2: *mut c_void) -> (out_flag: bool);
    result agg_rel_security_ok = sift_pg_f1_agg_rel_security_ok(ptr: *mut HostPlannerInfo, ptr2: *mut c_void) -> (out_flag: bool);
    result contain_volatile_functions = sift_pg_f1_contain_volatile_functions(clause: *mut c_void) -> (out_flag: bool);
    result agg_unplanned_node_may_raise = sift_pg_f1_agg_unplanned_node_may_raise(ptr: *mut c_void) -> (out_flag: bool);
    result contain_vars_of_level = sift_pg_f1_contain_vars_of_level(ptr: *mut c_void) -> (out_flag: bool);
    result scan_equal = sift_pg_f1_scan_equal(rom: *mut c_void, path: *mut c_void) -> (out_flag: bool);
    result f1a1_exec_param_of_parent = sift_pg_f1_f1a1_exec_param_of_parent(ptr: *mut c_void, ptr2: *mut HostPlannerInfo) -> (out_flag: bool);
    result col_index_oid_engine = sift_pg_f1_col_index_oid_engine(value2: u32) -> (out_value: u32);
    result expr_type = sift_pg_f1_expr_type(clause: *mut c_void) -> (out_value: u32);
    result get_element_type = sift_pg_f1_get_element_type(rtd: u32) -> (out_value: u32);
    result scan_default_btree_opclass = sift_pg_f1_scan_default_btree_opclass(var_type: u32) -> (out_value: u32);
    result get_opclass_family = sift_pg_f1_get_opclass_family(ropc: u32) -> (out_value: u32);
    result get_opfamily_member = sift_pg_f1_get_opfamily_member(value2: u32, value3: u32, num: i32) -> (out_value: u32);
    result get_op_opfamily_strategy = sift_pg_f1_get_op_opfamily_strategy(opno: u32, ropf: u32) -> (out_value: u32);
    result estimate_expression_value = sift_pg_f1_estimate_expression_value(root: *mut HostPlannerInfo, expr: *mut c_void) -> (value: *mut c_void);
    result operator_name = sift_pg_f1_operator_name(operator_oid: u32) -> (value: *mut c_void);
    result xtime_pair = sift_pg_f1_xtime_pair(ltype: u32, rtype: u32, flag2: bool, cval: u64, strat: i32) -> (out_flag: bool, out_num: i32, out_strat: i32, out_num2: i64);
    result inspect_node = sift_pg_f1_inspect_node(ptr: *mut c_void) -> (out_num: i32, out_value: u32, out_value2: u32, out_ptr2: *mut c_void, out_flag: bool, out_flag2: bool, out_value3: u64, out_num2: i32, out_num3: i32, out_num4: i32);
    result datum_get_array_type_p = sift_pg_f1_datum_get_array_type_p(ki: u64, flag: bool) -> (out_ptr: *mut c_void, out_value: u32, out_value2: u32, out_num: i32, out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_num2: i32);
    result scan_datum_get_text_pp = sift_pg_f1_scan_datum_get_text_pp(ki: u64) -> (out_ptr: *mut c_void, out_value: u32);
    result pull_varattnos = sift_pg_f1_pull_varattnos(ptr: *mut c_void, rest: *mut c_void, sh: u32) -> (out_ptr: *mut c_void);
    result bms_copy = sift_pg_f1_bms_copy(ptr2: *mut c_void) -> (out_ptr: *mut c_void);
    result bms_del_member = sift_pg_f1_bms_del_member(fk: *mut c_void, num: i32) -> (out_ptr: *mut c_void);
    result bms_union = sift_pg_f1_bms_union(ptr2: *mut c_void, ptr3: *mut c_void) -> (out_ptr: *mut c_void);
    result scan_lappend = sift_pg_f1_scan_lappend(stored: *mut c_void, ptr2: *mut c_void) -> (out_ptr: *mut c_void);
    result list_concat = sift_pg_f1_list_concat(rhq: *mut c_void, rsq: *mut c_void) -> (out_ptr: *mut c_void);
    result list_make1 = sift_pg_f1_list_make1(ptr2: *mut c_void) -> (out_ptr: *mut c_void);
    result list_delete_nth_cell = sift_pg_f1_list_delete_nth_cell(ptr2: *mut c_void, num: i32) -> (out_ptr: *mut c_void);
    result lappend_oid = sift_pg_f1_lappend_oid(lst: *mut c_void, value: u32) -> (out_ptr: *mut c_void);
    result copy_index = sift_pg_f1_copy_index(ptr: *mut c_void, ptr2: *mut c_void) -> (out_ptr3: *mut c_void);
    result create_path = sift_pg_f1_create_path(eq: *mut c_void) -> (out_ptr: *mut c_void);
    result build_expression_pathkey = sift_pg_f1_build_expression_pathkey(root: *mut HostPlannerInfo, expr: *mut c_void, operator_oid: u32, relids: *mut sift_abi::PgBitmapset) -> (value: *mut c_void);
    result truncate_pathkeys = sift_pg_f1_truncate_pathkeys(root: *mut HostPlannerInfo, rel: *mut HostRel, keys: *mut PgList) -> (value: *mut c_void);
    result index_path = sift_pg_f1_index_path(root: *mut HostPlannerInfo, idx: *mut c_void, clauses: *mut PgList, order: *mut c_void, cols: *mut c_void, keys: *mut PgList, dir: i32, only: bool, outer: *mut c_void, loops: f64) -> (value: *mut c_void);
    result bitmap_heap_path = sift_pg_f1_bitmap_heap_path(root: *mut HostPlannerInfo, rel: *mut HostRel, path: *mut c_void, outer: *mut c_void) -> (value: *mut c_void);
    result add_path = sift_pg_f1_add_path(rel: *mut HostRel, ptr: *mut c_void) -> ();
    result wt_begin = sift_pg_f1_wt_begin(ptr2: *mut c_void, mode: i32) -> (out_ptr: *mut c_void);
    result col_merge_from = sift_pg_f1_col_merge_from(ptr2: *mut c_void, ptr3: *mut c_void, in_arr: *mut c_void, nin: i32, n_base: i32) -> (out_ptr: *mut c_void, out_num: i32);
    result conn_fill_begin = sift_pg_f1_conn_fill_begin(ptr2: *mut c_void, cx: *mut c_void, br: u64) -> (out_ptr: *mut c_void);
    result scan_scope_specs = sift_pg_f1_scan_scope_specs(rel: *mut HostRel) -> (out_ptr: *mut c_void);
    result wt_finish = sift_pg_f1_wt_finish(wt: *mut c_void) -> ();
    result wt_release = sift_pg_f1_wt_release(wt: *mut c_void, rel: *mut HostRel, nrel: i32) -> ();
    result store_init_meta_ex = sift_pg_f1_store_init_meta_ex(wt: *mut c_void, hash: u32) -> ();
    result conn_fill_end = sift_pg_f1_conn_fill_end(fl: *mut c_void) -> ();
    result scan_cbatch_add = sift_pg_f1_scan_cbatch_add(batch: *mut c_void, row: *mut c_void) -> ();
    result cbatch_add_scoped = sift_pg_f1_cbatch_add_scoped(sb: *mut c_void, src: *mut c_void, value: u32, num: i32, num2: i64, scols: *mut c_void) -> ();
    result list_lookup_format1 = sift_pg_f1_list_lookup_format1(ptr: *mut c_void) -> ();
    result col_track_reconcile = sift_pg_f1_col_track_reconcile(ptr: *mut c_void) -> ();
    result publish_segments = sift_pg_f1_publish_segments(segs: *mut c_void, nsegs: i32, ptr: *mut c_void) -> ();
    result col_merge_slice = sift_pg_f1_col_merge_part(idx: *mut c_void, inputs: *mut c_void, n: i32, slice: u32, nslices: i32, npart: i32, nmax: i32, dst: *mut c_void) -> ();
    result col_merge_switch = sift_pg_f1_col_merge_switch(idx: *mut c_void, inputs: *mut c_void, n: i32, dst: *mut c_void, nout: i32, start: i64, npart: i32) -> ();
    result col_merge_writer_budget = sift_pg_f1_col_merge_writer_budget(workers: i32) -> (value: u64);
    result maint_budget = sift_pg_f1_maint_budget(parts: i32, divisor: i32) -> (value: u64);
    result scope_multiplicity = sift_pg_f1_scope_multiplicity(ptr: *mut c_void, num: i32) -> (out_ptr2: *mut c_void, out_value: f64);
    result build_scan = sift_pg_f1_build_scan(heap: *mut HostRel, idx: *mut c_void, info: *mut PgIndexInfo, state: *mut c_void) -> (value: f64);
    result build_range = sift_pg_f1_build_range(heap: *mut HostRel, idx: *mut c_void, info: *mut PgIndexInfo, state: *mut c_void, scan: *mut c_void, first: u32, count: u32) -> (value: f64);
    result price_scan = sift_pg_f1_price_scan(heap: *mut HostRel, idx: *mut c_void, info: *mut PgIndexInfo, state: *mut c_void, first: u32, count: u32) -> (value: f64);
    result sample_scan = sift_pg_f1_sample_scan(heap: *mut HostRel, idx: *mut c_void, info: *mut PgIndexInfo, state: *mut c_void, first: u32, count: u32) -> (value: f64);
    result table_beginscan_strat = sift_pg_f1_table_beginscan_strat(heap: *mut HostRel, snapshot: *mut HostSnap, st: u32, cnt: u32) -> (out_ptr: *mut c_void);
    result scan_table_relation_estimate_size = sift_pg_f1_scan_table_relation_estimate_size(heap: *mut HostRel) -> (out_value: u32, out_value2: f64, out_value3: f64);
    result scan_read_buffer = sift_pg_f1_scan_read_buffer(heap: *mut HostRel, blk: u32) -> (out_value: u64);
    result progress_increment = sift_pg_f1_progress_increment(param: i32, delta: i64) -> ();
    result progress_update = sift_pg_f1_progress_update(param: i32, value: i64) -> ();
    result build_heap_total = sift_pg_f1_build_heap_total(heap: *mut HostRel) -> ();
    result push_latest = sift_pg_f1_push_latest() -> ();
    result pop_snapshot = sift_pg_f1_pop_snapshot() -> ();
    result scan_register_snapshot = sift_pg_f1_scan_register_snapshot(transaction: bool) -> (value: *mut c_void);
    result scan_unregister_snapshot = sift_pg_f1_scan_unregister_snapshot(snap: *mut HostSnap) -> ();
    result build_log = sift_pg_f1_build_log(flag: bool, cm: *mut c_void) -> ();
    result prepare_temp_tablespaces = sift_pg_f1_prepare_temp_tablespaces() -> (out_value: f64, out_num: i32, out_num2: i32);
    result scan_mem_init_sub = sift_pg_f1_scan_mem_init_sub(mt: *mut c_void, name: *mut c_void, cx: *mut c_void, budget: u64) -> ();
    result scan_mem_assert_within = sift_pg_f1_scan_mem_assert_within(mt: *mut c_void) -> ();
    result build_alloc = sift_pg_f1_build_alloc(value: f64, value2: f64) -> (out_ptr: *mut c_void);
    result define_custom_enum_variable = sift_pg_f1_define_custom_enum_variable() -> ();
    result scan_get_access_strategy = sift_pg_f1_scan_get_access_strategy(flag: bool, rel: *mut HostRel, flag2: bool, feed: *mut c_void, btrun_sz: u64) -> (out_ptr: *mut c_void, out_ptr2: *mut c_void);
    result read_stream_next_buffer = sift_pg_f1_read_stream_next_buffer(st: *mut c_void, flag: bool) -> (out_num: i32, out_flag2: bool, out_ptr: *mut c_void, out_value: u32);
    result read_stream_end = sift_pg_f1_read_stream_end(flag: bool, flag2: bool, rn: i32, st: *mut c_void, strat: *mut c_void) -> ();
    result bt_get_endpoint = sift_pg_f1_bt_get_endpoint(flag: bool, bt: *mut c_void, next_blk: u32, strat: *mut c_void) -> (out_num: i32, out_flag2: bool, out_ptr: *mut c_void, out_value: u32, out_flag3: bool, out_value2: u32, out_value3: u32);
    result index_getprocinfo = sift_pg_f1_index_getprocinfo(bt: *mut c_void) -> (value: *mut c_void);
    result bulk_strategy = sift_pg_f1_bulk_strategy() -> (value: *mut c_void);
    result scan_item_pointer_set = sift_pg_f1_scan_item_pointer_set(num: i32, blk: u32, off: u32, heap: *mut HostRel, snap: *mut HostSnap, slot: *mut c_void, info: *mut PgIndexInfo, estate: *mut PgExecutorState, vals: *mut c_void, isnull: *mut c_void) -> (out_flag: bool);
    result create_executor_state = sift_pg_f1_create_executor_state(slot: *mut c_void) -> (out_ptr: *mut c_void, out_ptr2: *mut sift_abi::PgExprContext);
    result reset_expr_context = sift_pg_f1_reset_expr_context(ec: *mut sift_abi::PgExprContext) -> ();
    result scan_free_executor_state = sift_pg_f1_scan_free_executor_state(estate: *mut PgExecutorState) -> ();
    result exec_clear_tuple = sift_pg_f1_exec_clear_tuple(slot: *mut c_void) -> ();
    result scan_check_for_interrupts = sift_pg_f1_scan_check_for_interrupts() -> ();
    result datum_estimate_space = sift_pg_f1_datum_estimate_space(bd: u64, attbyval: bool, attlen: i32) -> (out_value: u64, out_ptr: *mut c_void);
    result datum_serialize = sift_pg_f1_datum_serialize(kp: *mut c_void, bd: u64, attbyval: bool, attlen: i32) -> (out_kp: *mut c_void);
    result datum_restore = sift_pg_f1_datum_restore(ptr: *mut c_void) -> (out_value: u64, out_ptr: *mut c_void);
    result scan_get_base_type = sift_pg_f1_scan_get_base_type(ptr: *mut c_void, rtd: u32, flag: bool) -> (out_value: u32, out_value2: u32, out_flag2: bool, out_num: i32, out_num2: i32, out_value3: u32, out_flag3: bool);
    result scan_scan_key_entry_initialize = sift_pg_f1_scan_scan_key_entry_initialize(ptr: *mut c_void, rg: bool, flag: bool, value: u64, flag2: bool, value2: u64, heap: *mut HostRel, snap: *mut HostSnap) -> (out_ptr2: *mut c_void);
    result reindex_is_processing_index = sift_pg_f1_reindex_is_processing_index(ptr: *mut c_void, flag2: bool, vers: *mut c_void) -> (out_flag: bool, out_value: u32, out_value2: u32);
    result col_rel_file_view = sift_pg_f1_col_rel_file_view(ptr: *mut c_void, spc: u32, db: u32, relnum: u32) -> (out_ptr2: *mut c_void);
    result col_rel_file_view_close = sift_pg_f1_col_rel_file_view_close(ptr: *mut c_void) -> ();
    result meta_peek_format = sift_pg_f1_meta_peek_format(view: *mut c_void) -> (out_num: i32, out_value: u32);
    result seg_set_xstamp = sift_pg_f1_seg_set_xstamp(ptr: *mut c_void, next: u32) -> ();
}

queries! {
    release_strategy = sift_pg_f1_release_strategy(strategy: *mut c_void) -> ();
    test_mutant = sift_pg_f1_test_mutant() -> (armed: bool);
    get_heapam_table_am_routine = sift_pg_f1_get_heapam_table_am_routine(heap: *mut HostRel) -> (out_num: i64, out_flag: bool, out_flag2: bool, out_value: f64, out_value2: u32);
    build_env_info = sift_pg_f1_build_env_info() -> (out_num: i32, out_num2: i32, out_num3: i32, out_flag: bool, out_value: u32, out_value2: u64, out_value3: u64, out_ptr: *mut c_void);
    batch_rows = sift_pg_f1_batch_rows(sample: *mut c_void) -> (out_result: u64);
    cube_group_limit = sift_pg_f1_cube_group_limit() -> (out_result: u64);
    keymap_typid = sift_pg_f1_keymap_typid(km: *mut sift_pg_base::abi::engine::CSiftKeyMap) -> (out_result: u64);
    keymap_collation = sift_pg_f1_keymap_collation(pr: *mut sift_pg_base::abi::engine::CSiftKeyMap) -> (out_result: u64);
    datum_get_int16 = sift_pg_f1_datum_get_int16(ty: u64, datum: u64) -> (out_result: u64);
    attname = sift_pg_f1_attname(ptr: *mut c_void, attno: i64) -> (out_result: *mut c_void);
    attno = sift_pg_f1_attno(ptr: *mut c_void, ptr2: *mut c_void) -> (out_result: u64);
    atttypid = sift_pg_f1_atttypid(ptr: *mut c_void, attno: i64) -> (out_result: u64);
    index_options = sift_pg_f1_index_options(ptr: *mut c_void) -> (out_result: u64, out_flag: bool, out_flag2: bool, out_flag3: bool, out_flag4: bool, out_num: i64);
    index_attribute = sift_pg_f1_index_attribute(ptr: *mut c_void, position: i64) -> (out_result: u64, out_position: i64, out_num: i64, out_flag: bool, out_ptr: *mut c_void, out_value: u64, out_num2: i64, out_num3: i64);
    scope_time_leaf = sift_pg_f1_scope_time_leaf(ptr: *mut c_void, scope: i64) -> (out_result: u64, out_num: i64);
    hook = sift_pg_f1_hook(head: *mut c_void) -> ();
    xmin = sift_pg_f1_xmin(snap: *mut HostSnap) -> (out_result: u64);
    meta_floor_get = sift_pg_f1_meta_floor_get(ptr: *mut c_void, meta: *mut c_void, scope: i64) -> (out_result: *mut c_void);
    meta_floor_set = sift_pg_f1_meta_floor_set(meta: *mut c_void, scope: i64, stamp: *mut c_void) -> ();
    conn_fill_begin_rs = sift_pg_f1_conn_fill_begin_rs(ptr: *mut c_void) -> (out_result: u64, out_ptr: *mut c_void);
    zone_range = sift_pg_f1_zone_range(mn: *mut c_void, mx: *mut c_void, value: u64, lo: i64, hi: i64, ptr: *mut c_void) -> ();
    zone_notnull = sift_pg_f1_zone_notnull(nnull: *mut c_void, nvals: *mut c_void, value: u64, keep: *mut c_void) -> ();
    zone_set = sift_pg_f1_zone_set(set: *mut c_void, value: u64, fold: *mut c_void, keep: *mut c_void) -> ();
    rd_locator = sift_pg_f1_rd_locator(seg: *mut c_void) -> (out_result: u64, out_value: u64);
    unit = sift_pg_f1_unit(ptr: *mut c_void, value: u64) -> (out_result: *mut c_void);
    fill_u = sift_pg_f1_fill_u(ptr: *mut c_void, seg: *mut c_void, value: u64) -> ();
    look = sift_pg_f1_look(ptr: *mut c_void, kind: i64) -> ();
    dict_count = sift_pg_f1_dict_count(view: *mut c_void, ptr: *mut c_void) -> (out_result: u64, out_view: *mut c_void);
    pg_prng_seed = sift_pg_f1_pg_prng_seed(state: *mut c_void, seed: u64) -> ();
    pg_prng_uint64_range = sift_pg_f1_pg_prng_uint64_range(state: *mut c_void, lo: u64, hi: u64) -> (out_result: u64);
    shrink_block_name = sift_pg_f1_shrink_block_name(sb_blk: i64) -> (out_result: *mut c_void);
    merge_same_tier = sift_pg_f1_merge_same_tier(pol: *mut c_void, ptr: *mut c_void, num: i64) -> (out_result: u64);
    cseg_dir_units = sift_pg_f1_cseg_dir_units(plain: *mut c_void) -> (out_result: u64);
    recovery_in_progress = sift_pg_f1_recovery_in_progress() -> (out_result: u64);
    relam = sift_pg_f1_relam(rel: *mut HostRel) -> (out_result: u64);
    relpersistence = sift_pg_f1_relpersistence(ptr: *mut c_void) -> (out_result: u64);
    indisvalid = sift_pg_f1_indisvalid(ptr: *mut c_void) -> (out_result: u64);
    index_ready = sift_pg_f1_index_ready(ptr: *mut c_void) -> (out_result: u64);
    trk_naptime_ms = sift_pg_f1_trk_naptime_ms() -> (out_result: u64);
    is_parallel_worker = sift_pg_f1_is_parallel_worker(ptr: *mut c_void) -> (out_result: u64);
    transaction_id_is_current_transaction_id = sift_pg_f1_transaction_id_is_current_transaction_id(xid: u64) -> (out_result: u64);
    catmemo_begin = sift_pg_f1_catmemo_begin() -> (out_result: u64);
    catmemo_valid = sift_pg_f1_catmemo_valid(memo_gen: u64) -> (out_result: u64);
    catmemo_slot = sift_pg_f1_catmemo_slot() -> (out_result: u64);
    quarantine_skips = sift_pg_f1_quarantine_skips(ptr: *mut c_void) -> (out_result: u64);
    get_top_transaction_id_if_any = sift_pg_f1_get_top_transaction_id_if_any() -> (out_result: u64);
    get_current_statement_start_timestamp = sift_pg_f1_get_current_statement_start_timestamp() -> (out_result: u64);
    xact_is_pre_end = sift_pg_f1_xact_is_pre_end(event: i64) -> (out_result: u64);
    orphan_shm_get = sift_pg_f1_orphan_shm_get() -> (out_result: *mut c_void);
    spin_acquire = sift_pg_f1_spin_acquire(lock: *mut c_void) -> ();
    spin_release = sift_pg_f1_spin_release(lock: *mut c_void) -> ();
    worker_env = sift_pg_f1_worker_env() -> (out_result: u64, out_num: i64, out_num2: i64, out_flag: bool, out_flag2: bool, out_flag3: bool, out_flag4: bool);
    worker_slot = sift_pg_f1_worker_slot(flag: bool, idx: i64) -> ();
    worker_context = sift_pg_f1_worker_context(cur_cx: *mut HostMemCtx) -> ();
    worker_cleanup = sift_pg_f1_worker_cleanup() -> (out_result: *mut c_void);
    index_state = sift_pg_f1_index_state(ptr: *mut c_void) -> (out_result: u64, out_flag: bool, out_flag2: bool, out_ptr2: *mut c_void);
    maintenance_settings = sift_pg_f1_maintenance_settings(ptr: *mut c_void, num5: i64, num6: i64) -> (out_result: u64, out_value: u64, out_value2: u64, out_value3: u64, out_num: i64, out_num2: i64, out_num3: i64, out_num4: i64, out_flag: bool, out_flag2: bool);
    dvecs = sift_pg_f1_dvecs(log: *mut HostF1Log, ch: *mut c_void) -> (out_result: u64, out_ch: *mut c_void, out_value: u64, out_value2: u64, out_value3: u64, out_flag: bool);
    fold_due = sift_pg_f1_fold_due(log_p: *mut HostF1Log, value: u64, value2: u64, due: bool) -> ();
    maint_atttypid = sift_pg_f1_maint_atttypid(ptr: *mut c_void) -> (out_result: u64);
    isnull = sift_pg_f1_isnull(ptr: *mut c_void) -> ();
    rows_test_no_track = sift_pg_f1_rows_test_no_track() -> (out_result: u64, out_flag: bool, out_flag2: bool, out_flag3: bool, out_flag4: bool);
    maint_requested_at = sift_pg_f1_maint_requested_at(snap: *mut HostSnap) -> (out_result: u64, out_value: u64, out_value2: u64, out_num: i64, out_num2: i64);
    parent = sift_pg_f1_parent(m2: *mut c_void, m1: *mut c_void) -> ();
    col_interval_lanes = sift_pg_f1_col_interval_lanes(value: u64, l0: *mut c_void, l1: *mut c_void, l2: *mut c_void) -> ();
    col_def_typid = sift_pg_f1_col_def_typid(desc: *mut c_void, def: *mut c_void) -> (out_result: u64);
    col_unit_bridge_may = sift_pg_f1_col_unit_bridge_may(unit: *mut c_void, bridge: *mut c_void) -> (out_result: u64);
    reltuples = sift_pg_f1_reltuples(rel: *mut HostRel) -> (out_value: f64);
    a_dict_full_cb = sift_pg_f1_a_dict_full_cb() -> (out_result: *mut c_void);
    reader_attname = sift_pg_f1_reader_attname(desc: *mut c_void, attno: i64) -> (out_result: *mut c_void);
    a_inval_counter = sift_pg_f1_a_inval_counter() -> (out_result: u64);
    agg_in_vec = sift_pg_f1_agg_in_vec(ptr: *mut c_void, num: i64, value: u64) -> ();
    es_snapshot = sift_pg_f1_es_snapshot(estate: *mut PgExecutorState) -> (out_ptr: *mut c_void, out_ptr2: *mut HostSnap);
    str_val = sift_pg_f1_str_val(path: *mut c_void) -> (out_result: *mut c_void);
    constvalue = sift_pg_f1_constvalue(c_ptr: *mut c_void) -> (out_result: u64);
    a_f1_idx_reader_ptr = sift_pg_f1_a_f1_idx_reader_ptr() -> (out_result: *mut c_void);
    a_f1_tbl_reader_ptr = sift_pg_f1_a_f1_tbl_reader_ptr() -> (out_result: *mut c_void);
    reader_col_rel = sift_pg_f1_reader_col_rel(ptr: *mut c_void, attno: i64) -> (out_result: u64);
    ecxt_estate = sift_pg_f1_ecxt_estate(ptr: *mut c_void, econtext: *mut sift_abi::PgExprContext) -> ();
    estate = sift_pg_f1_estate(ptr2: *mut c_void) -> (out_result: u64, out_ptr: *mut c_void, out_ptr3: *mut c_void);
    varattno = sift_pg_f1_varattno(ptr: *mut c_void) -> (out_result: u64);
    base = sift_pg_f1_base(ptr: *mut c_void) -> ();
    store_ops_register = sift_pg_f1_store_ops_register() -> ();
    col_jitter = sift_pg_f1_col_jitter() -> ();
    bits_count = sift_pg_f1_bits_count(bits: *mut c_void, nw: u64) -> (out_result: u64);
    bits_to_idx = sift_pg_f1_bits_to_idx(bits: *mut c_void, nw: u64, base: u64, idx: *mut c_void) -> (out_result: u64);
    bits_to_flags = sift_pg_f1_bits_to_flags(nulls: *mut c_void, value: u64, dst: *mut c_void) -> ();
    get_memory_chunk_context = sift_pg_f1_get_memory_chunk_context(ptr: *mut c_void) -> (out_result: *mut c_void);
    reader_rd_locator = sift_pg_f1_reader_rd_locator(loc: *mut c_void, src: *mut crate::abi::src::SiftColSourceC) -> (out_result: u64, out_loc: *mut c_void);
    reader_parent = sift_pg_f1_reader_parent(cx: *mut c_void) -> (out_result: *mut c_void);
    sr_ahead = sift_pg_f1_sr_ahead(seg: *mut sift_pg_col::host::types::SiftColSegmentC, ptr: *mut c_void) -> ();
    register_kept = sift_pg_f1_register_kept() -> ();
    register_lookup = sift_pg_f1_register_lookup() -> ();
    register_sets = sift_pg_f1_register_sets() -> ();

    isolation_flags = sift_pg_f1_isolation_flags() -> (out_result: u64, out_no_heapfree: bool, out_ignore_tombs: bool, out_ignore_stamp: bool, out_open_all: bool);
    c_dvec_open_try = sift_pg_f1_c_dvec_open_try() -> (out_result: *mut c_void);
    vis = sift_pg_f1_vis(src_ptr: *mut c_void) -> ();
    dv_oldest = sift_pg_f1_dv_oldest(src: *mut HostF1Log) -> (out_result: u32);
    reader_xmin = sift_pg_f1_reader_xmin(src: *mut HostSnap) -> (out_result: u64, out_num: i64);
    cgord_free_cap = sift_pg_f1_cgord_free_cap(is_str: bool) -> (out_result: u64);
    cgord_mem_cap = sift_pg_f1_cgord_mem_cap(non_c_str: bool, rows: u64) -> (out_result: u64);
    rollup_shared_ptr = sift_pg_f1_rollup_shared_ptr() -> (out_result: *mut c_void);
    #[cfg(feature = "testing")]
    rollup_test_flags = sift_pg_f1_rollup_test_flags(ptr: *mut c_void) -> (out_result: u64, out_panic_flag: i64, out_sleep_ms: i64);
    write_buffer_limit = sift_pg_f1_write_buffer_limit(ptr: *mut c_void) -> (out_result: u64);
    write_buffer_key = sift_pg_f1_write_buffer_key(ptr: *mut c_void) -> (out_result: u64);
    relation_locator = sift_pg_f1_relation_locator(loc: *mut c_void, ptr: *mut c_void) -> (out_result: u64, out_loc: *mut c_void);
    reltablespace = sift_pg_f1_reltablespace(ptr: *mut c_void) -> (out_result: u64);
    relation_needs_wal = sift_pg_f1_relation_needs_wal(ptr: *mut c_void) -> (out_result: u64);
    relation_uses_local_buffers = sift_pg_f1_relation_uses_local_buffers(ptr: *mut c_void) -> (out_result: u64);
    set_buffer_hint = sift_pg_f1_set_buffer_hint(ptr: *mut c_void, ptr2: *mut c_void) -> ();
    lane_room = sift_pg_f1_lane_room(buf: i64) -> (out_result: u64);
    page_get_lsn = sift_pg_f1_page_get_lsn(page: *mut c_void) -> (out_result: u64);
    reader_shm_register_before_exit = sift_pg_f1_reader_shm_register_before_exit() -> ();
    ring_slot = sift_pg_f1_ring_slot() -> (out_result: u64);
    is_orclause = sift_pg_f1_is_orclause(ptr: *mut c_void) -> (out_result: u64);
    args = sift_pg_f1_args(ptr: *mut c_void) -> (out_result: *mut c_void);
    collate_is_c = sift_pg_f1_collate_is_c(collid: u64) -> (out_result: u64);
    scan_cache_register = sift_pg_f1_scan_cache_register() -> ();
    col_scan_install = sift_pg_f1_col_scan_install() -> ();
    scan_phase_visit = sift_pg_f1_scan_phase_visit() -> ();
    memory_context_register_reset_callback = sift_pg_f1_memory_context_register_reset_callback(ptr: *mut c_void, cxt: *mut c_void) -> ();
    no_skip = sift_pg_f1_no_skip() -> (out_flag: bool);
    count_dead = sift_pg_f1_count_dead(value: u64) -> (out_flag: bool);
    no_hide = sift_pg_f1_no_hide() -> (out_flag: bool);
    count_hidden = sift_pg_f1_count_hidden() -> (out_flag: bool);
    count_sorts = sift_pg_f1_count_sorts() -> (out_flag: bool);
    scan_fields = sift_pg_f1_scan_fields(scan: *mut HostIndexScan) -> (out_ptr: *mut c_void, out_ptr2: *mut c_void, out_ptr3: *mut HostSnap, out_ptr4: *mut c_void, out_ptr5: *mut c_void, out_num: i32, out_flag: bool, out_flag2: bool);
    scan_keys = sift_pg_f1_scan_keys(scan: *mut HostIndexScan, keys: *mut c_void) -> ();
    scan_tuple = sift_pg_f1_scan_tuple(scan: *mut HostIndexScan, blk: u32, tid: u32, flag: bool, want_itup: bool, itup_ptr: *mut c_void) -> ();
    att_align_nominal = sift_pg_f1_att_align_nominal(desc: *mut c_void, att_idx: i32, align_off: u64) -> (out_value: u32, out_num: i32, out_flag: bool, out_value2: u64);
    sk_argument = sift_pg_f1_sk_argument(scan: *mut HostIndexScan, num: i32) -> (out_num2: i32, out_num3: i32, out_num4: i32, out_value: u64);
    path_info = sift_pg_f1_path_info(ptr: *mut c_void) -> (out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_ptr4: *mut c_void, out_ptr5: *mut c_void, out_ptr6: *mut c_void, out_ptr7: *mut c_void, out_flag: bool, out_flag2: bool, out_num: i32, out_value: f64);
    index_info = sift_pg_f1_index_info(ptr: *mut c_void, flag3: bool, flag4: bool) -> (out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_ptr4: *mut c_void, out_ptr5: *mut i32, out_ptr6: *mut c_void, out_ptr7: *mut c_void, out_ptr8: *mut c_void, out_value: u32, out_value2: u32, out_num: i32, out_num2: i32, out_value3: f64, out_flag: bool, out_flag2: bool);
    scan_relation_info = sift_pg_f1_scan_relation_info(ptr: *mut c_void, flag: bool, list: *mut PgList) -> (out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_ptr4: *mut c_void, out_ptr5: *mut c_void, out_ptr6: *mut c_void, out_ptr7: *mut c_void, out_value: u32, out_num: i32, out_value2: f64, out_value3: f64, out_value4: f64);
    query_info = sift_pg_f1_query_info(ptr: *mut HostPlannerInfo) -> (out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_ptr4: *mut c_void, out_ptr5: *mut c_void, out_ptr6: *mut c_void, out_ptr7: *mut c_void, out_ptr8: *mut c_void, out_flag: bool, out_flag2: bool, out_flag3: bool, out_flag4: bool, out_flag5: bool);
    indexquals = sift_pg_f1_indexquals(ic: *mut c_void) -> (out_num: i32, out_ptr: *mut c_void);
    pseudoconstant = sift_pg_f1_pseudoconstant(ptr: *mut c_void) -> (out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_flag: bool);
    resname = sift_pg_f1_resname(te0: *mut c_void) -> (out_ptr: *mut c_void, out_ptr2: *mut c_void);
    planner_rt_fetch = sift_pg_f1_planner_rt_fetch(rel_r: u32, root: *mut HostPlannerInfo) -> (out_value: u32, out_flag: bool);
    bms_is_member = sift_pg_f1_bms_is_member(num: i32, sc: *mut c_void) -> (out_flag: bool);
    bms_is_empty = sift_pg_f1_bms_is_empty(ptr: *mut c_void) -> (out_flag: bool);
    bms_equal = sift_pg_f1_bms_equal(ptr: *mut c_void, ptr2: *mut c_void) -> (out_flag: bool);
    bms_next_member = sift_pg_f1_bms_next_member(atts: *mut c_void, an: i32) -> (out_num: i32);
    col_ambuild = sift_pg_f1_col_ambuild(rmeta: u32) -> ();
    colb_scan_watch = sift_pg_f1_colb_scan_watch(acc: *mut c_void) -> ();
    #[cfg(feature = "testing")]
    scan_get_current_statement_start_timestamp = sift_pg_f1_scan_get_current_statement_start_timestamp() -> (out_num: i64, out_ptr: *mut c_void, out_value: u64);
    #[cfg(feature = "testing")]
    memory_context_mem_allocated = sift_pg_f1_memory_context_mem_allocated(cx: *mut c_void) -> (out_ptr: *mut c_void, out_ptr2: *mut c_void, out_ptr3: *mut c_void, out_value: u64);
    ii_broken_hot_chain = sift_pg_f1_ii_broken_hot_chain(info: *mut PgIndexInfo, flag3: bool, flag4: bool) -> (out_flag: bool, out_flag2: bool, out_num: i32);
    instr_time_set_current = sift_pg_f1_instr_time_set_current(lo: u64, flag: bool, hi: u64) -> (out_value: u64, out_value2: f64, out_lo: u64);
    page_get_item_id = sift_pg_f1_page_get_item_id(pg: *mut c_void, off: u32, want_key: bool, bt: *mut c_void) -> (out_flag: bool, out_ptr: *mut c_void, out_flag2: bool, out_num: i32, out_value: u32, out_value2: u64, out_flag3: bool);
    item_pointer_get_block_number = sift_pg_f1_item_pointer_get_block_number(rit: *mut c_void, pi: i32) -> (out_value: u32);
}
