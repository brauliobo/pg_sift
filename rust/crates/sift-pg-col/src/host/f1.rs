use core::ffi::c_char;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

host_group! { f1: F1Host {
    #[cfg(feature = "host-pg")]
    raw_c sift_col_returns_str(desc: *const c_void, a: i32, nleaves: i32, json: bool) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_conn_enable(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        read_after: bool,
        tag_att: i16,
        out_lineage: *mut u64,
        eb: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_conn_inserted_rows(
        index: *mut sift_abi::HostRel,
        stamp: *const crate::scope::journal::SiftConnStampC,
        out_rows: *mut u64,
        eb: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    safe_c sift_conn_integer_type(typid: u32) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_conn_parse(
        text: *const c_char,
        err: *mut *const c_char
    ) -> *mut crate::host::types::SiftConnSpecsC;
    #[cfg(feature = "host-pg")]
    raw_c sift_conn_specs_free(all: *mut crate::host::types::SiftConnSpecsC);
    #[cfg(feature = "host-pg")]
    raw_c sift_conn_keys_free(k: *mut crate::scope::journal::SiftConnKeysC);
    #[cfg(feature = "host-pg")]
    raw_c sift_conn_tags_add(t: *mut crate::host::types::SiftConnTagsC, keys: *const i64, nkeys: u32);
    #[cfg(feature = "host-pg")]
    safe_c sift_conn_why_name(why: i32) -> *const c_char;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_conn_changed(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        stamp: *const crate::scope::journal::SiftConnStampC,
        snap: *mut c_void,
        cap: u32,
        adds: bool,
        mode: i32,
        tags: *mut crate::host::types::SiftConnTagsC,
        keys_out: *mut crate::scope::journal::SiftConnKeysC,
        out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_conn_gen(
        index: *mut sift_abi::HostRel,
        gen_out: *mut crate::host::types::SiftConnGenC,
        out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_conn_take(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        resolve: *mut c_void,
        stamp: *mut crate::scope::journal::SiftConnStampC,
        gen_out: *mut crate::host::types::SiftConnGenC,
        out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    safe_c sift_colk_cut_near(held: u64, due_at: u64, slack_pct: u32, open: bool) -> bool;
    raw_c sift_col_decimal_to_w128(
        txt: *const c_char,
        scale: i32,
        out: *mut crate::host::types::SiftW128C
    ) -> i32;
    raw_c sift_col_numimg_from_text(txt: *const c_char, out: *mut u8, dscale: *mut i32) -> u32;
    raw_c sift_col_numimg_to_text(
        img: *const u8,
        len: u32,
        dscale: i32,
        buf: *mut c_char,
        cap: u32
    ) -> u32;
    raw_c sift_col_w128_to_decimal(
        v: crate::host::types::SiftW128C,
        scale: i32,
        buf: *mut c_char
    ) -> i32;
    raw_c sift_dv_slots_of(e: *const sift_abi::ffi::CSiftTomb, avail: u32) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_ensure_all(
        needs: *const crate::host::types::CKeystoreNeed,
        nneeds: usize,
        index: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_find(
        heapoid: u32,
        attno: i16,
        out_oid: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_finish_drops(deleted_out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_finish_layout(rel: *mut sift_abi::HostRel, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_follow_names(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_follow_owner(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_note_drop(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_close(ks_ptr: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_find_code(
        ks_ptr: *mut c_void,
        s: *const c_char,
        len: u32,
        code_out: *mut i64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_name_matches(
        was_nsp: u32,
        target_nsp: u32,
        cand: *const c_char,
        cur_name: *const c_char
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_open_epoch(
        store: u32,
        lock: i32,
        epoch: u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_refresh(ks_ptr: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_string(
        ks_ptr: *mut c_void,
        code: u32,
        len_out: *mut u32,
        str_out: *mut *const c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_word_codes(
        ks_ptr: *mut c_void,
        words: *const i64,
        nwords: u32,
        out_ptr: *mut *mut i64,
        nout_ptr: *mut u32,
        cap_ptr: *mut u32,
        all_matched_out: *mut bool,
        limit: u32,
        room_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_collect_old_extents(
        rel: *mut sift_abi::HostRel,
        old: *const crate::host::types::CSiftSegEntry,
        nold: i32,
        ext_out: *mut sift_abi::ffi::CSiftExtent,
        nrel_out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_intern(
        ks_ptr: *mut c_void,
        batch: *const c_void,
        pol: *const c_void,
        map_ptr: *mut u32,
        appended_out: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_ks_merge_current_check(
        segs: *const crate::host::types::CSiftSegEntry,
        nsegs: i32,
        old: *const u64,
        nold: i32
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_fold_due(
        index: *mut sift_abi::HostRel,
        out_due: *mut bool,
        eb: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_fold_marks(
        index: *mut sift_abi::HostRel,
        out_rem: *mut u64,
        eb: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_maint_wbuf_read_due_idx(
        index: *mut sift_abi::HostRel,
        out_due: *mut bool,
        eb: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_adopt_partitions(
        index: *mut sift_abi::HostRel,
        out_ok: *mut bool,
        eb: *mut SiftErrBuf
    ) -> SiftStatus;
    raw_c sift_cpagg_auto_list(opt: *const c_char, autolist: *mut bool) -> *const c_char;
    raw_c sift_cpagg_leaf_list(
        opt: *const c_char,
        s: *const crate::host::types::SiftColSchema,
        names: *const *const c_char,
        leaf: *mut bool,
        ok: Option<unsafe extern "C" fn(*const crate::host::types::SiftColSchema, *const sift_pg_core::abi::SiftColDef) -> bool>,
        bad: *const c_char
    ) -> *const c_char;
    raw_c sift_cpagg_calendar_syntax(opt: *const c_char) -> *const c_char;
    raw_c sift_cpagg_rollup_syntax(opt: *const c_char) -> *const c_char;
    raw_c sift_cpagg_rows_syntax(opt: *const c_char) -> *const c_char;
    raw_c sift_cpagg_syntax(opt: *const c_char) -> *const c_char;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw col_leaf_fold_check_impl(
        index: *mut sift_abi::HostRel
    ) -> core::result::Result<(i32, i32, bool), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw col_pre_stats_impl(
        index: *mut sift_abi::HostRel,
        scope: bool
    ) -> core::result::Result<*const c_void, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw row_key_attno_impl(
        index: *mut sift_abi::HostRel,
        rel: *mut sift_abi::HostRel
    ) -> core::result::Result<i16, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_row_key_check(index: *mut sift_abi::HostRel);
    #[cfg(feature = "host-pg")]
    raw_c sift_col_row_key_on(index: *mut sift_abi::HostRel) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_track_on(index: *mut sift_abi::HostRel) -> bool;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_changed_emit(
        rsi: *mut c_void,
        why: i32,
        keys: *const i64,
        nkeys: u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_i64_contains(members: *const i64, n: u32, fk: i64) -> bool;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_scope_expand_emit(
        rsi: *mut c_void,
        rows: *const u32,
        keys: *const i64,
        entries: u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_scope_floor_emit(
        rsi: *mut c_void,
        nscopes: i32,
        njournals: *const i32,
        floors: *const crate::scope::journal::SiftConnStampC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_scope_legs_emit(
        rsi: *mut c_void,
        legs: *const crate::scope::decl::SiftScopeLegC,
        n: i32,
        pred_text_cb: unsafe extern "C" fn(u32, *mut c_void, *mut bool, *mut usize, *mut SiftErrBuf) -> SiftStatus,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw sift_rs_test_scope_price_sql(
        fcinfo: *mut sift_abi::HostCallInfo,
        is_refresh: bool,
        out: *mut usize,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_scope_stamps_emit(
        rsi: *mut c_void,
        why: i32,
        nj: i32,
        st: *const crate::scope::journal::SiftConnStampC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_take_or_gen_tuple(
        fcinfo: *mut sift_abi::HostCallInfo,
        mode: i32,
        a_i64: i64,
        b_u64: u64,
        c_u32: u32,
        b_f64: f64,
        flag: bool,
        why: i32,
        out: *mut usize,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_page_tombs(
        a: *const crate::host::types::SiftTombC,
        na: u32,
        lo: u64,
        offmask: *const u64,
        any_io: *mut u32,
        own_io: *mut u32
    );
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw sift_rs_test_part_bounds(
        rsi: *mut c_void,
        index: *mut sift_abi::HostRel,
        mcxt: *mut HostMemCtx,
        segs: *const crate::host::types::agg::SiftSegEntry,
        parts: *const crate::host::types::SiftDirPartC,
        np: i32,
        rows_within: unsafe extern "C" fn(*mut crate::host::types::SiftColSegmentC, *const sift_col_am::range::SiftBound, *const sift_col_am::range::SiftBound, *mut bool, *mut SiftErrBuf) -> SiftStatus,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw sift_rs_test_seg_inspect(
        which: i32,
        rsi: *mut c_void,
        index: *mut sift_abi::HostRel,
        mcxt: *mut HostMemCtx,
        segs: *const crate::host::types::agg::SiftSegEntry,
        nsegs: i32,
        leaf: i32,
        arg_i64: i64,
        s_ptr: *const c_char,
        s_len: u32,
        op_code: i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_sort_tombs_by_seq(all: *mut crate::host::types::SiftTombC, n: u32);
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_log(
        index: *mut sift_abi::HostRel,
        entries: bool,
        out_log: *mut *mut c_void,
        eb: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_log_cache_stats(entries_out: *mut i64, bytes_out: *mut i64);
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_log_create(index: *mut sift_abi::HostRel, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_filter_group(
        unit: *const crate::host::types::SiftColUnitC,
        gp: *const crate::host::types::SiftColGroupPredC,
        sel: *mut crate::host::types::SiftColSelC,
        out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_filter_points(
        unit: *const crate::host::types::SiftColUnitC,
        preds: *const crate::host::types::SiftColPredC,
        npreds: i32,
        sel: *mut crate::host::types::SiftColSelC,
        used: *mut bool,
        out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_vet(
        unit: *const crate::host::types::SiftColUnitC,
        sel: *mut crate::host::types::SiftColSelC,
        out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_read(
        unit: *const crate::host::types::SiftColUnitC,
        col: i32,
        sel: *const crate::host::types::SiftColSelC,
        vec: *mut crate::host::types::SiftColVecC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_tids(
        unit: *const crate::host::types::SiftColUnitC,
        sel: *const crate::host::types::SiftColSelC,
        tids: *mut sift_pg_core::abi::CItemPointerData,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_counters(src: *const c_void) -> *const crate::host::types::SiftColCountersFullC;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_def(src: *const c_void, col: i32) -> *const sift_pg_core::abi::SiftColDef;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_ncols(src: *const c_void) -> i32;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_sel_count(sel: *mut crate::host::types::SiftColSelC) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_sel_idx(sel: *const crate::host::types::SiftColSelC, idx: *mut u32) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_begin_zones(
        src: *mut c_void,
        preds: *const crate::host::types::SiftColPredC,
        npreds: i32,
        zones: *const crate::host::types::SiftColPruneC,
        nzones: i32,
        sb_lo: u32,
        sb_hi: u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_close(src: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_next(
        src: *mut c_void,
        unit: *mut crate::host::types::SiftColUnitC,
        out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_open(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        snapshot: *mut c_void,
        mcxt: *mut HostMemCtx,
        flags: u32,
        view: *const c_void,
        keys: *const crate::host::types::SiftKeyRangeC,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_sel_all(
        unit: *const crate::host::types::SiftColUnitC,
        sel: *mut crate::host::types::SiftColSelC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_unit_stored(
        unit: *const crate::host::types::SiftColUnitC,
        seg: *mut *mut c_void,
        u: *mut u32
    ) -> bool;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_scope_fill_begin_rel(
        mcxt: *mut HostMemCtx,
        rel: *mut sift_abi::HostRel,
        btree: u32,
        member: i16,
        key: i16,
        rows: u64,
        out: *mut *mut crate::host::types::SiftScopeFillHeadC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_scope_fill_end(
        f: *mut crate::host::types::SiftScopeFillHeadC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_scope_fill_expand(
        f: *mut crate::host::types::SiftScopeFillHeadC,
        scope: i32,
        fk: *const i64,
        nulls: *const u64,
        nrows: u32,
        row_out: *mut *mut u32,
        key_out: *mut *mut i64,
        cap_io: *mut u32,
        out_n: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_cseg_close(
        seg: *mut crate::host::types::SiftColSegmentC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_cseg_open(
        index: *mut sift_abi::HostRel,
        entry: *const crate::host::types::agg::SiftSegEntry,
        mcxt: *mut HostMemCtx,
        out: *mut *mut crate::host::types::SiftColSegmentC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_cseg_unit_view(
        seg: *mut crate::host::types::SiftColSegmentC,
        u: u32,
        v: *mut crate::host::types::SiftCUnitViewC,
        out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_seg_span(
        which: i32,
        seg: *mut crate::host::types::SiftColSegmentC,
        off: *mut u64,
        len: *mut u64,
        used: *mut *mut u8,
        out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_unit_run_damage(
        seg: *mut crate::host::types::SiftColSegmentC,
        u: u32,
        max_blobs: i64,
        d: *mut crate::host::types::CBlobDamage,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_unit_set_damage(
        seg: *mut crate::host::types::SiftColSegmentC,
        u: u32,
        max_blobs: i64,
        d: *mut crate::host::types::CBlobDamage,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_col_damage_step(
        section: i32,
        sc: *const crate::host::types::SiftColSchema,
        seg: *mut crate::host::types::SiftColSegmentC,
        u: u32,
        tally_io: *mut i64,
        flags_io: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_unit_cube_damage(
        seg: *mut crate::host::types::SiftColSegmentC,
        u: u32,
        rows: bool,
        spec: *const crate::host::types::SiftCPaggSpecC,
        cx: *mut HostMemCtx,
        r: *mut crate::host::types::SiftTestDamageC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_scope_paid(_index: *mut c_void, meta: *const u8, ord: i32) -> u64;
    #[cfg(feature = "host-pg")]
    safe_c sift_scope_paid_flush(_index: *mut c_void);
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_col_pagg_fold(
        src: *mut c_void,
        sc: *const crate::host::types::SiftColSchema,
        dim: i32,
        meas: i32,
        unitcx: *mut HostMemCtx,
        units_out: *mut i64,
        answered_out: *mut i64,
        ng_out: *mut i32,
        rows_out: *mut i64,
        total_out: *mut i64,
        cbs: *const crate::host::types::QueryTestCbs,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_col_tids(
        rsi: *mut c_void,
        src: *mut c_void,
        top: *const crate::host::types::SiftColPredC,
        ntop: i32,
        grp: *const crate::host::types::SiftColGroupPredC,
        ngrp: i32,
        flags: i32,
        sb_shift: u32,
        cbs: *const crate::host::types::QueryTestCbs,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_col_types(
        rsi: *mut c_void,
        src: *mut c_void,
        ncols: i32,
        leaf: i32,
        tagmask: u32,
        deftag: i32,
        mixed: bool,
        cbs: *const crate::host::types::QueryTestCbs,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_col_zone_flags(
        src: *mut c_void,
        ncols: i32,
        units_out: *mut i64,
        jnull_out: *mut i64,
        cbs: *const crate::host::types::QueryTestCbs,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_col_zones(
        rsi: *mut c_void,
        src: *mut c_void,
        leaf: i32,
        cbs: *const crate::host::types::QueryTestCbs,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw sift_rs_test_parse_query(
        sc: *const crate::host::types::SiftColSchema,
        text: *const c_char,
        mcxt: *mut HostMemCtx,
        cbs: *const crate::host::types::QueryTestCbs,
        out_top: *mut *mut crate::host::types::SiftColPredC,
        out_ntop: *mut i32,
        out_grp: *mut *mut crate::host::types::SiftColGroupPredC,
        out_ngrp: *mut i32,
        out_gpreds: *mut *mut crate::host::types::SiftColPredC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_read_lanes(
        unit: *const crate::host::types::SiftColUnitC,
        col: i32,
        sel: *const crate::host::types::SiftColSelC,
        vecs: *mut crate::host::types::SiftColVecC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_colw_test(
        def: *const sift_pg_core::abi::SiftColDef,
        typid: u32,
        op: i32,
        nvals: i32,
        vals: *const usize,
        isnull: *const bool,
        mcxt: *mut HostMemCtx,
        t: *mut crate::host::types::SiftColWTestC,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_cwbuf_arena_gc(err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_wbuf_arena_test_slots(n: i32, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    safe_c sift_cwbuf_key_reads_reset();
    #[cfg(feature = "host-pg")]
    raw_c sift_cwbuf_last_set(out: *mut crate::host::types::SiftWbufSetStatsC);
    #[cfg(feature = "host-pg")]
    raw_c sift_cwbuf_key_leaf(index: *mut sift_abi::HostRel) -> i32;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_cwbuf_summary(
        index: *mut sift_abi::HostRel,
        entry: *const crate::host::types::SiftSegEntryC,
        nrows: *mut u64,
        npages: *mut u64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_cwbuf_seal(
        index: *mut sift_abi::HostRel,
        force: bool,
        out: *mut u64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_wbuf_append(
        index: *mut sift_abi::HostRel,
        sc: *const crate::host::types::SiftColSchema,
        seed: u64,
        first: i64,
        n: i64,
        busy: bool,
        cbs: *const crate::host::types::WbufTestCbs,
        crossed_out: *mut i64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_wbuf_batches(
        rsinfo: *mut c_void,
        index: *mut sift_abi::HostRel,
        sc: *const crate::host::types::SiftColSchema,
        mcxt: *mut HostMemCtx,
        segs: *const crate::host::types::SiftSegEntryC,
        nsegs: i32,
        snap_ver: u32,
        seed: u64,
        shared: bool,
        dirver: i64,
        cbs: *const crate::host::types::WbufTestCbs,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_wbuf_delete(
        index: *mut sift_abi::HostRel,
        segs: *const crate::host::types::SiftSegEntryC,
        nsegs: i32,
        modulus: i32,
        stats: *mut c_void,
        removed_out: *mut i64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_wbuf_inspect(
        rsinfo: *mut c_void,
        index: *mut sift_abi::HostRel,
        sc: *const crate::host::types::SiftColSchema,
        segs: *const crate::host::types::SiftSegEntryC,
        nsegs: i32,
        want_pages: bool,
        cbs: *const crate::host::types::WbufTestCbs,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_wbuf_keyed(
        rsinfo: *mut c_void,
        index: *mut sift_abi::HostRel,
        sc: *const crate::host::types::SiftColSchema,
        mcxt: *mut HostMemCtx,
        segs: *const crate::host::types::SiftSegEntryC,
        nsegs: i32,
        snap_ver: u32,
        seed: u64,
        key_leaf: i32,
        any_range: bool,
        lo: i64,
        hi: i64,
        cbs: *const crate::host::types::WbufTestCbs,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_wbuf_rows(
        rsinfo: *mut c_void,
        index: *mut sift_abi::HostRel,
        sc: *const crate::host::types::SiftColSchema,
        mcxt: *mut HostMemCtx,
        segs: *const crate::host::types::SiftSegEntryC,
        nsegs: i32,
        seed: u64,
        cbs: *const crate::host::types::WbufTestCbs,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe_c sift_rs_test_wbuf_set_small(small: bool);
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw_c sift_rs_test_wbuf_special(
        index: *mut sift_abi::HostRel,
        sc: *const crate::host::types::SiftColSchema,
        is_long: bool,
        seed: u64,
        id: i64,
        fail_after: i32,
        cbs: *const crate::host::types::WbufTestCbs,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
} }
