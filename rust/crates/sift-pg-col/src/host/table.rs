use core::ffi::c_char;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::SiftStatus;
use sift_abi::{HostMemCtx, SiftErrBuf};

host_group! { table: TableHost {
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_key_cut_strip(v: *const c_char) -> *const c_char;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_paths_strip(opt: *const c_char) -> *const c_char;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_sketch_validate(
        n: u32,
        kll_flags: *const bool,
        k_vals: *const u16,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_sql_requires_maintain(sql_fn: i32) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_key_order_parse(
        text: *const c_char,
        items: *mut crate::host::types::CSiftKeyOrderItem,
        n_out: *mut i32,
        table: bool,
        syntax_err_out: *mut *const c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_skip_index_syntax(value: *const c_char) -> *const c_char;
    raw_c sift_rs_cschema_create(
        mcxt: *mut HostMemCtx,
        defs: *const sift_pg_core::abi::SiftColDef,
        n: i32,
        err: *mut SiftErrBuf
    ) -> *mut crate::host::types::SiftColSchema;
    raw_c sift_cdict_create(mcxt: *mut HostMemCtx) -> *mut crate::host::types::SiftCDictC;
    raw_c sift_cdict_find(d: *mut crate::host::types::SiftCDictC, s: *const c_char, len: u32) -> i64;
    raw_c sift_rs_cdict_intern(
        d: *mut crate::host::types::SiftCDictC,
        s: *const c_char,
        len: u32,
        err: *mut SiftErrBuf
    ) -> u32;
    raw_c sift_cdict_str(
        d: *const crate::host::types::SiftCDictC,
        code: u32,
        len: *mut u32
    ) -> *const c_char;
    raw sift_cgord_layout_parse(
        opt: *const c_char,
        s: *const crate::host::types::SiftColSchema,
        names: *const *const c_char,
        want: *mut u8
    ) -> *const c_char;
    raw sift_cpoint_syntax(opt: *const c_char) -> *const c_char;
    raw sift_crun_syntax(opt: *const c_char) -> *const c_char;
    raw sift_cset_keys_syntax(opt: *const c_char) -> *const c_char;
    #[cfg(feature = "host-pg")]
    raw sift_col_repack_index_oid(name: *const c_char) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_conn_parents(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        specs: *const crate::host::types::CSiftConnSpecs,
        out: *mut crate::host::types::CSiftConnParent,
        out_n: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_conn_route_alter(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_conn_route_check_parents(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        major: u16,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_conn_route_format1(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        out_f1: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_conn_route_serving(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        spec: *const crate::host::types::CSiftConnSpec,
        parent_out: *mut *mut c_void,
        out_oid: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_conn_serving_index(
        parent: *mut c_void,
        key: i16,
        want_major: u16,
        out_oid: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_jrnl_changed(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        stamp: *const sift_abi::ffi::CSiftConnStamp,
        snap: *mut c_void,
        cap: u32,
        heap_rows: bool,
        out_keys: *mut c_void,
        out_why: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_jrnl_covers_rows(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_jrnl_inserted_rows(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        stamp: *const sift_abi::ffi::CSiftConnStamp,
        snap: *mut c_void,
        out_rows: *mut u64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_jrnl_on(index: *mut sift_abi::HostRel, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_jrnl_take(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        snap: *mut c_void,
        stamp: *mut sift_abi::ffi::CSiftConnStamp,
        out_why: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_jrnl_unchanged(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        stamp: *const sift_abi::ffi::CSiftConnStamp,
        snap: *mut c_void,
        out_ok: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_jrnl_vouches(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        stamp: *const sift_abi::ffi::CSiftConnStamp,
        snap: *mut c_void,
        out_why: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_scope_journal_read_stamp(
        rel: *mut sift_abi::HostRel,
        stamp: *const sift_abi::ffi::CSiftConnStamp,
        snap: *mut c_void,
        out: *mut sift_abi::ffi::CSiftConnStamp,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_build_lock(fcinfo: *mut sift_abi::HostCallInfo, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_drain_writers(relid: u32, mode: i32, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_am_return_walk(
        opt: *const c_char,
        r: *mut c_void,
        desc: *mut c_void,
        out_err: *mut *const c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_amoptions(
        reloptions: usize,
        validate: bool,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_option_error(
        option: *const c_char,
        value: *const c_char,
        reason: *const c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_validate_opt(
        validator_id: i32,
        value: *const c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_warn_f2_build_relopts(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_warn_f2_deprecated_relopts(
        index: *mut sift_abi::HostRel,
        before: usize,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_eq_pred(
        leaf: i32,
        eq: *const c_void,
        p: *mut crate::host::types::SiftColPred,
        v: *mut sift_pg_core::sys::root::col::abi::SiftColValue,
        out_ok: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_handed_sel(
        root: *mut c_void,
        path: *const c_void,
        infix: bool,
        out_sel: *mut f64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_key_preds(
        keys: *const c_void,
        nkeys: i32,
        k_ptr: *mut crate::host::types::CColKeys,
        preds_ptr: *mut crate::host::types::SiftColPred,
        out_ok: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_key_value(
        argtype: u32,
        typmod: i32,
        d: usize,
        v: *mut sift_pg_core::sys::root::col::abi::SiftColValue,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_or_consts(
        q: *const c_void,
        opno: *mut u32,
        vals: *mut *mut usize,
        nvals: *mut i32,
        out_var: *mut *const c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_xtime_bound(
        coltype: u32,
        argtype: u32,
        d: usize,
        strat: *mut i32,
        v: *mut i64,
        out_rc: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_build_rel(
        index: *mut sift_abi::HostRel,
        mcxt: *mut HostMemCtx,
        out_rel: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_oid_format(
        indexoid: u32,
        serving: bool,
        out_major: *mut u16,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_plan_cache_memo(
        epoch_out: *mut u64,
        cx_out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_plan_end(started: bool, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_plan_memo(
        plan_out: *mut u64,
        cx_out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_plan_rel(
        index: *mut sift_abi::HostRel,
        out_rel: *mut *const c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_rekey(
        index: *mut sift_abi::HostRel,
        attno: i32,
        from: *const c_char,
        to: *const c_char,
        out_rekeyed: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_flush_held(err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_ops_for_build(out: *mut *const c_void, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_ops_of_major(
        major: u16,
        out: *mut *const c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_route_ambeginscan(
        index: *mut sift_abi::HostRel,
        nkeys: i32,
        norderbys: i32,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_route_ambuild(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        info: *mut c_void,
        out_res: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_route_ambuildempty(index: *mut sift_abi::HostRel, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_route_ambuildphasename(
        phase: i64,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_route_ambulkdelete(
        index: *mut sift_abi::HostRel,
        info: *mut c_void,
        stats: *mut c_void,
        cb: *mut c_void,
        cb_state: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_route_amcanreturn(
        index: *mut sift_abi::HostRel,
        attno: i32,
        out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_route_amcostestimate(
        root: *mut c_void,
        path: *mut c_void,
        loop_count: f64,
        startup: *mut f64,
        total: *mut f64,
        selectivity: *mut f64,
        correlation: *mut f64,
        pages: *mut f64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_route_aminsert(
        index: *mut sift_abi::HostRel,
        values: *mut c_void,
        isnull: *mut bool,
        heap_tid: *mut c_void,
        heap: *mut sift_abi::HostRel,
        check_unique: i32,
        index_unchanged: bool,
        index_info: *mut c_void,
        out_inserted: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_route_amvacuumcleanup(
        index: *mut sift_abi::HostRel,
        info: *mut c_void,
        stats: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_r3_raise_err_try(
        code_tag: i32,
        msg: *const c_char,
        detail: *const c_char,
        hint: *const c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_row_pack_build(
        rows: *const crate::host::types::SiftRowsHeadC,
        granules_len: u64,
        out: *mut c_void,
        built_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
} }
