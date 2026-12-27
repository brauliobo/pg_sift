use super::{ErrorBuf, Handle, Status};

unsafe extern "C" {

    pub fn sift_cm_alter_base(p0: Handle, heap: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_alter_check(p0: Handle, p1: Handle, before: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_am_oid() -> u64;
    pub fn sift_cm_attribute_expr(
        b0: bool,
        i1: i64,
        aq: u64,
        i2: i64,
        u1: u64,
        idx: Handle,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_auto_parents(
        u0: u64,
        stmt: Handle,
        out_p1: *mut Handle,
        out_i1: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_base_type(aq: u64, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_cache_stats_init(fcinfo: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_call_info(fcinfo: Handle, i0: i64) -> CmCallInfo;
    pub fn sift_cm_check_acl(
        u0: u64,
        sift_rs_col_sql_requires_maintain: bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_check_relation(
        indexoid: u64,
        p1: Handle,
        b1: bool,
        p0: Handle,
        heapallindexed: bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_children(
        heap: Handle,
        p1: Handle,
        out_p2: *mut Handle,
        out_i1: *mut i64,
        out_u0: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_close_relation(oc: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_compare_key(
        func: Handle,
        arg: Handle,
        attno: i64,
        key: Handle,
        len: i64,
        out: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_connection_text(p0: Handle, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_derived_am(
        indexoid: u64,
        out_u1: *mut u64,
        out_b0: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_derived_leaves(
        p0: Handle,
        p1: Handle,
        r_ptr: Handle,
        defs: Handle,
        i1: i64,
        out: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_estimate_cost(
        p1: Handle,
        startup: Handle,
        total: Handle,
        selectivity: Handle,
        correlation: Handle,
        u0: u64,
        root: Handle,
        loop_count: f64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_file_view(idx: Handle, p1: Handle, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_foreign_key(heap: Handle, attno: i64, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_foreign_probe(eb: ErrorBuf) -> Status;
    pub fn sift_cm_format_flags(p0: Handle) -> CmFormatFlags;
    pub fn sift_cm_free_view(p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_get_relation(child: u64, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_has_predicate(p0: Handle, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_index_column(idx: Handle, out: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_index_flags(
        oid: u32,
        attno: i16,
        flags: *mut CmIndexFlags,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_index_oids(
        rel: Handle,
        out_p1: *mut Handle,
        out_i1: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_index_statement(parse: Handle) -> CmIndexStatement;
    pub fn sift_cm_init_relation(
        p0: Handle,
        p1: Handle,
        r_ptr: Handle,
        defs: Handle,
        names: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_invalidate(p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_is_table(rel: Handle, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_ix_att_pos_pg(ix: Handle, i0: i64, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_journal_changed(
        p1: Handle,
        heap: Handle,
        stamp: Handle,
        snap: Handle,
        cap: u64,
        heap_rows: bool,
        out_keys: Handle,
        out: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_journal_ready(
        p0: Handle,
        parent: Handle,
        idx: Handle,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_journal_state(
        u0: u64,
        idx: Handle,
        b0: bool,
        heap: Handle,
        out_u1: *mut u64,
        out_b1: *mut bool,
        out_i1: *mut i64,
        out_u2: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_lock(parent: Handle, SHARE_LOCK: i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_lock_conflicts(
        relid: u64,
        ROW_EXCLUSIVE_LOCK: i64,
        out_p0: *mut Handle,
        out_i2: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_lock_oid(relid: u64, SHARE_ROW_EXCLUSIVE_LOCK: i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_diagnostic_major(idx: Handle, major: *mut u16, eb: ErrorBuf) -> Status;
    pub fn sift_cm_major(p0: Handle, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_max_leaves(p0: Handle, out: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_memo_context(b0: bool, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_names_am_name(info: u64, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_names_append_option(
        p1: Handle,
        text: Handle,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_before_ddl(
        fcinfo: Handle,
        out_u0: *mut u64,
        out_p1: *mut Handle,
        out_p2: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_capture_identity(
        heap: Handle,
        p1: Handle,
        out_b0: *mut bool,
        out_u0: *mut u64,
        out_u1: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_catalog_exists(p0: Handle, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_names_change_info(
        p0: Handle,
        u0: u64,
        out_i0: *mut i64,
        out_p1: *mut Handle,
        out_p2: *mut Handle,
        out_p3: *mut Handle,
        out_u1: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_check_rename(
        p0: Handle,
        sift_rs_names_set_following: Handle,
        sift_rs_col_names_follow_ddl: Handle,
        sift_rs_names_before_clear: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_expression_refs(
        p1: Handle,
        text: Handle,
        out_p2: *mut Handle,
        out_p3: *mut Handle,
        out_i0: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_inheritors(
        relid: u64,
        out_p0: *mut Handle,
        out_i1: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_lookup_list(text: Handle, p1: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_names_namespace(host: u64, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_names_parse_options(
        p0: Handle,
        from: Handle,
        to: Handle,
        out: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_positions(
        indexoid: u64,
        attno: i64,
        p0: Handle,
        out_p1: *mut Handle,
        out_i1: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_qualified_names(
        ch: Handle,
        p1: Handle,
        p2: Handle,
        p3: Handle,
        out_p4: *mut Handle,
        out_p5: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_rekey(
        heap: Handle,
        p1: Handle,
        bhash: u64,
        shash: u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_rename_attribute(
        indexoid: u64,
        pos: i64,
        p0: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_sample(
        p0: Handle,
        p1: Handle,
        p2: Handle,
        sift_rs_suggest_walk_doc: Handle,
        sift_rs_suggest_docs: Handle,
        i0: i64,
        i1: i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_set_options(p0: Handle, renamed: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_names_spi_oids(
        sql: Handle,
        err_msg: Handle,
        out_p2: *mut Handle,
        out_i0: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_suggest_info(
        p0: Handle,
        col: Handle,
        out_i0: *mut i64,
        out_u0: *mut u64,
        out_b0: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_table_options(
        out_p0: *mut Handle,
        out_p1: *mut Handle,
        out_p2: *mut Handle,
        out_i0: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_update_oid_text_text(
        relid: u64,
        p1: Handle,
        p2: Handle,
        sql: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_update_text_oid_text(
        p1: Handle,
        relid: u64,
        p2: Handle,
        sql: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_names_update_text_text(
        p1: Handle,
        p2: Handle,
        sql: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_not_null(u0: u64, key: i64, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_open_inspect(oid: u64, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_option_fields(p0: Handle) -> CmOptionFields;
    pub fn sift_cm_option_notice(new_name: Handle, old_name: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_option_pairs(
        rc: u64,
        out_p0: *mut Handle,
        out_i1: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_option_string(p0: Handle, field_id: i64) -> CmOptionString;
    pub fn sift_cm_or_constant(
        p0: Handle,
        out_p2: *mut Handle,
        out_b0: *mut bool,
        out_u0: *mut u64,
        out_u1: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_payload(u0: u64, out_p0: *mut Handle, out_i1: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_peek_format(
        idx: Handle,
        out_u0: *mut u64,
        out_u1: *mut u64,
        out_u2: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_proj_filter_served_pg(
        p0: Handle,
        p1: Handle,
        filter: Handle,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_proj_quote_ident(
        b0: bool,
        source: u64,
        p0: Handle,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_reconcile(p0: Handle, p1: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_refuse_alter(p0: Handle, p1: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_register_option(
        b1: bool,
        u0: u64,
        i1: i64,
        p0: Handle,
        p1: Handle,
        i2: i64,
        i3: i64,
        i4: i64,
        d0: f64,
        d1: f64,
        d2: f64,
        b0: bool,
        p2: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_register_reset(eb: ErrorBuf) -> Status;
    pub fn sift_cm_reindex_heap(copy: u64, u1: u64, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_reindexing(p0: Handle) -> bool;
    pub fn sift_cm_rekey_layout(
        p0: Handle,
        p1: Handle,
        s_ptr: Handle,
        hash: u64,
        attno: i64,
        from: Handle,
        to: Handle,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_relation_am(oid: u64, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_relation_oid(
        hoid: u64,
        schema: Handle,
        name: Handle,
        lockmode: i64,
        missing_ok: bool,
        out: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_relation_options(
        p0: Handle,
        out_b0: *mut bool,
        out_u0: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_set_cache(rel: Handle, cache: Handle);
    pub fn sift_cm_partial(rel: Handle) -> bool;
    pub fn sift_cm_backend_pid(number: i32) -> i32;
    pub fn sift_cm_root_tuples(p0: Handle, blk: u64, p1: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_scan_keys(scan: Handle) -> CmScanKeys;
    pub fn sift_cm_lock_held(oid: u32, mode: i32) -> bool;
    pub fn sift_cm_snapshot(p0: Handle) -> CmSnapshot;
    pub fn sift_cm_sql_callback(
        b2: bool,
        relid: u64,
        u1: u64,
        sql_fn: i64,
        fcinfo: Handle,
        out: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_storage_info(
        p0: Handle,
        out_b0: *mut bool,
        out_b1: *mut bool,
        out_b2: *mut bool,
        out_p1: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_stored_layout(
        p0: Handle,
        p1: Handle,
        out_b0: *mut bool,
        out_u0: *mut u32,
        out_u1: *mut u32,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_take_leaves(p0: Handle, p1: Handle, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_text_length(p0: Handle, i1: i64, out: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_th_direct_parents(
        u0: u64,
        out_p0: *mut Handle,
        out_i0: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_th_list_to_ptr_array(
        p0: Handle,
        out_p1: *mut Handle,
        out_i0: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_th_register_swap_xact(b0: bool);
    pub fn sift_cm_track_context(out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_track_trigger(p0: Handle, fcinfo: Handle, out: *mut u64, eb: ErrorBuf)
    -> Status;
    pub fn sift_cm_trigger_info(fcinfo: Handle) -> CmTriggerInfo;
    pub fn sift_cm_try_lock(
        parent: Handle,
        SHARE_LOCK: i64,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_try_open(relid: u64, lockmode: i64, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_unchanged(
        p1: Handle,
        heap: Handle,
        stamp: Handle,
        snap: Handle,
        out_b1: *mut bool,
        out_b0: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_writer_lock(oid: u64) -> bool;
}

#[repr(C)]
pub struct CmFormatFlags {
    pub phase: i64,
    pub major: u64,
    pub journal_ready: bool,
    pub tracks_addresses: bool,
    pub infer_paths: bool,
    pub auto_key: bool,
}
#[repr(C)]
pub struct CmSnapshot {
    pub invalidation: u64,
    pub command: u64,
    pub xmin: u64,
    pub xmax: u64,
    pub count: u64,
}
#[repr(C)]
pub struct CmTriggerInfo {
    pub event_trigger: bool,
    pub statement: Handle,
    pub trigger: bool,
    pub trigger_oid: u64,
    pub row: bool,
    pub format_one: Handle,
}
#[repr(C)]
pub struct CmIndexStatement {
    pub statement: Handle,
    pub name: Handle,
}
#[repr(C)]
pub struct CmCallInfo {
    pub result_info: Handle,
    pub argument: u64,
}
#[repr(C)]
pub struct CmScanKeys {
    pub keys: Handle,
    pub count: i64,
}
#[repr(C)]
pub struct CmOptionFields {
    pub threshold: i64,
    pub scale: f64,
    pub superunit: i64,
    pub order: Handle,
    pub changes: Handle,
}
#[repr(C)]
pub struct CmOptionString {
    pub offset: i64,
    pub value: Handle,
}

#[repr(C)]
#[derive(Default)]
pub struct CmIndexFlags {
    pub live: bool,
    pub unique: bool,
    pub pair: bool,
}
