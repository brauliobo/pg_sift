use core::ffi::c_char;
#[cfg(all(feature = "host-pg", feature = "testing"))]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

host_group! { f1: F1Host {
    #[cfg(feature = "host-pg")]
    safe sift_col_returns_str(desc: &sift_abi::PgTupleDesc, a: i32, nleaves: i32, json: bool) -> bool;
    #[cfg(feature = "host-pg")]
    safe sift_r3_meta_floor_get(meta: &sift_abi::handles::SiftMetaPageData, scope: i32, out: &mut crate::scope::journal::ScopeStamps) -> ();
    #[cfg(feature = "host-pg")]
    safe sift_rs_conn_enable(heap:&sift_abi::HostRel,index:&sift_abi::HostRel,read_after:bool,tag_att:i16) -> Result<u64,sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_conn_inserted_rows(index:&sift_abi::HostRel,stamp:&crate::scope::journal::SiftConnStampC) -> Result<u64,sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe_c sift_conn_integer_type(typid: u32) -> bool;
    #[cfg(feature = "host-pg")]
    safe sift_conn_parse(text:&core::ffi::CStr) -> Result<&mut crate::host::types::SiftConnSpecsC,&core::ffi::CStr>;
    #[cfg(feature = "host-pg")]
    raw_c sift_conn_specs_free(all: *mut crate::host::types::SiftConnSpecsC);
    #[cfg(feature = "host-pg")]
    safe sift_conn_keys_free(k: &mut crate::scope::journal::SiftConnKeysC);
    #[cfg(feature = "host-pg")]
    safe sift_conn_tags_add(t: &mut crate::host::types::SiftConnTagsC, keys: &[i64]);
    #[cfg(feature = "host-pg")]
    safe sift_conn_why_name(why: i32) -> *const c_char;
    #[cfg(feature = "host-pg")]
    safe sift_rs_conn_changed(
        heap:&sift_abi::HostRel, index:&sift_abi::HostRel, stamp:&crate::scope::journal::SiftConnStampC,
        snap:Option<&sift_abi::HostSnap>, cap:u32, adds:bool, mode:i32, tags:Option<&mut crate::host::types::SiftConnTagsC>,
        keys_out:&mut crate::scope::journal::SiftConnKeysC) -> Result<i32,sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_conn_gen(index:&sift_abi::HostRel) -> Result<(crate::host::types::SiftConnGenC,bool),sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_conn_take(heap:&sift_abi::HostRel,index:&sift_abi::HostRel,resolve:Option<&sift_abi::HostSnap>,
        stamp:&mut crate::scope::journal::SiftConnStampC) -> Result<i32,sift_host::SiftError>;
    safe sift_colk_cut_near(held: u64, due_at: u64, slack_pct: u32, open: bool) -> bool;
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
    safe sift_rs_ks_ensure_all(needs: &[crate::host::types::CKeystoreNeed], index: &sift_abi::HostRel) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_find(heapoid: u32, attno: i16) -> Result<u32, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_finish_drops() -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_finish_layout(rel: &sift_abi::HostRel) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_follow_names(heapoid: u32) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_follow_owner(heapoid: u32) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_note_drop(heapoid: u32) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_close(ks: Option<&mut sift_abi::handles::SiftKeyStore>) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_find_code(ks: &mut sift_abi::handles::SiftKeyStore, key: &[u8]) -> Result<i64, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_name_matches(was_nsp: u32, target_nsp: u32, cand: &core::ffi::CStr, cur_name: &core::ffi::CStr) -> bool;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_open_epoch(store: u32, lock: i32, epoch: u64) -> Result<crate::ks_catalog::OpenKeyStore, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_refresh(ks: &mut sift_abi::handles::SiftKeyStore) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_string(ks: &mut sift_abi::handles::SiftKeyStore, code: u32) -> Result<&[u8], sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_ks_word_codes(
        ks_ptr: &mut sift_abi::handles::SiftKeyStore,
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
    safe sift_rs_ks_collect_old_extents(rel: &sift_abi::HostRel, old: &[crate::host::types::CSiftSegEntry], ext_out: &mut [sift_abi::ffi::CSiftExtent]) -> Result<usize, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_intern(ks: &mut sift_abi::handles::SiftKeyStore, batch: &sift_abi::handles::SiftCDict, pol: Option<&sift_abi::handles::SiftCcPolicy>, map: &mut [u32]) -> Result<u32, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_ks_merge_current_check(segs: &[crate::host::types::CSiftSegEntry], old: &[u64]) -> bool;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_fold_due(index: &sift_abi::HostRel) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_fold_marks(index: &sift_abi::HostRel) -> Result<u64, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_maint_wbuf_read_due_idx(index: &sift_abi::HostRel) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_adopt_partitions(index: &sift_abi::HostRel) -> Result<bool, sift_host::SiftError>;
    safe sift_cpagg_auto_list(opt: Option<&core::ffi::CStr>) -> (&core::ffi::CStr, bool);
    safe sift_cpagg_calendar_syntax(opt: Option<&str>) -> Result<(), String>;
    safe sift_cpagg_rollup_syntax(opt: Option<&str>) -> Result<(), String>;
    safe sift_cpagg_rows_syntax(opt: Option<&str>) -> Result<(), String>;
    safe sift_cpagg_syntax(opt: Option<&str>) -> Result<(), String>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe col_leaf_fold_check_impl(
        index: &sift_abi::HostRel
    ) -> core::result::Result<(i32, i32, bool), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe col_pre_stats_impl(
        index: &sift_abi::HostRel,
        scope: bool
    ) -> core::result::Result<&crate::host::types::SiftColPreStatsC, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe row_key_attno_impl(
        index: &sift_abi::HostRel,
        rel: &sift_abi::HostRel
    ) -> core::result::Result<i16, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_col_row_key_check(index: &sift_abi::HostRel);
    #[cfg(feature = "host-pg")]
    raw_c sift_col_row_key_on(index: *mut sift_abi::HostRel) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_track_on(index: *mut sift_abi::HostRel) -> bool;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe unit_room_after_failure() -> Result<bool, sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe unit_room_at_exit() -> Result<bool, sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_changed_emit(rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo, why: i32, keys: &[i64]) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_i64_contains(members: &[i64], fk: i64) -> bool;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_scope_expand_emit(rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo, rows: &[u32], keys: &[i64]) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_scope_floor_emit(rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo, njournals: &[i32], floors: &[crate::scope::journal::SiftConnStampC]) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_scope_legs_emit(rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo, legs: &[crate::scope::decl::SiftScopeLegC]) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_scope_price_sql(fcinfo: &mut sift_abi::HostCallInfo, is_refresh: bool, out: &mut usize) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_scope_stamps_emit(rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo, why: i32, st: &[crate::scope::journal::SiftConnStampC]) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_take_or_gen_tuple(
        fcinfo: &sift_abi::HostCallInfo,
        mode: i32,
        a_i64: i64,
        b_u64: u64,
        c_u32: u32,
        b_f64: f64,
        flag: bool,
        why: i32,
        out: &mut usize) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_page_tombs(a: &[crate::host::types::SiftTombC], lo: u64, offmask: &[u64], any_io: &mut u32, own_io: &mut u32);
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_part_bounds(rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo, index: &sift_abi::HostRel, mcxt: &HostMemCtx, segs: &[crate::host::types::agg::SiftSegEntry], parts: &[crate::host::types::SiftDirPartC]) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_seg_inspect(
        which: i32,
        rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
        index: &sift_abi::HostRel,
        mcxt: &HostMemCtx,
        segs: &[crate::host::types::CSiftSegEntry],
        leaf: i32,
        arg_i64: i64,
        needle: &[u8],
        op_code: i32) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_sort_tombs_by_seq(all: &mut [crate::host::types::SiftTombC]);
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_log(index: &sift_abi::HostRel, entries: bool) -> Result<Option<&sift_abi::HostF1Log>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_log_cache_stats() -> (i64, i64);
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_log_create(index: &sift_abi::HostRel) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_filter_group(
        unit: &crate::host::types::SiftColUnitC,
        gp: &crate::host::types::SiftColGroupPredC,
        sel: &mut crate::host::types::SiftColSelC
    ) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_filter_points(
        unit: &crate::host::types::SiftColUnitC,
        preds: &[crate::host::types::SiftColPredC],
        sel: &mut crate::host::types::SiftColSelC
    ) -> Result<(bool,bool),sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_vet(
        unit: &crate::host::types::SiftColUnitC,
        sel: &mut crate::host::types::SiftColSelC
    ) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_read(
        unit: &crate::host::types::SiftColUnitC,
        col: i32,
        sel: Option<&crate::host::types::SiftColSelC>,
        vec: &mut crate::host::types::SiftColVecC
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_tids(
        unit: &crate::host::types::SiftColUnitC,
        sel: &crate::host::types::SiftColSelC,
        tids: &mut [sift_pg_core::abi::CItemPointerData]
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_col_counters(src: &sift_abi::HostColSource) -> crate::host::types::SiftColCountersFullC;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_def(src: *const sift_abi::HostColSource, col: i32) -> *const sift_pg_core::abi::SiftColDef;
    #[cfg(feature = "host-pg")]
    safe sift_col_ncols(src: &sift_abi::HostColSource) -> i32;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_sel_count(sel: *mut crate::host::types::SiftColSelC) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_sel_idx(sel: *const crate::host::types::SiftColSelC, idx: *mut u32) -> u32;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_begin_zones(
        src: core::ptr::NonNull<sift_abi::HostColSource>,
        preds: &[crate::host::types::SiftColPredC],
        zones: &[crate::host::types::SiftColPruneC],
        sb_lo: u32,
        sb_hi: u32
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_col_close(src: *mut sift_abi::HostColSource, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_next(
        src: core::ptr::NonNull<sift_abi::HostColSource>,
        unit: &mut crate::host::types::SiftColUnitC
    ) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_open(
        heap: &sift_abi::HostRel,
        index: &sift_abi::HostRel,
        snapshot: &sift_abi::HostSnap,
        mcxt: &HostMemCtx,
        flags: u32,
        keys: Option<&crate::host::types::SiftKeyRangeC>
    ) -> Result<core::ptr::NonNull<sift_abi::HostColSource>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_sel_all(
        unit: &crate::host::types::SiftColUnitC,
        sel: &mut crate::host::types::SiftColSelC
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_col_unit_stored(unit:&crate::host::types::SiftColUnitC) -> Option<(&crate::host::types::SiftColSegmentC,u32)>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    fallible sift_rs_scope_fill_begin_rel(
        mcxt: &HostMemCtx,
        rel: &sift_abi::HostRel,
        btree: u32,
        member: i16,
        key: i16,
        rows: u64,
        out: *mut *mut crate::host::types::SiftScopeFillHeadC);
    #[cfg(feature = "host-pg")]
    safe sift_rs_scope_fill_end(
        f: Option<&mut crate::host::types::SiftScopeFillHeadC>);
    #[cfg(feature = "host-pg")]
    safe sift_rs_scope_fill_expand(
        f: *mut crate::host::types::SiftScopeFillHeadC,
        scope: i32,
        fk: *const i64,
        nulls: Option<&[u64]>,
        nrows: u32,
        row_out: *mut *mut u32,
        key_out: *mut *mut i64,
        cap_io: *mut u32,
        out_n: *mut u32) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe conn_depend(child_oid: u32, parent_oid: u32) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe conn_resolve(heap: &sift_abi::HostRel, index: &sift_abi::HostRel) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe conn_tags(att: i16, keys: &[i64], km: Option<&sift_abi::handles::SiftKeyMap>) -> Result<Option<crate::host::types::SiftConnTagsC>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe conn_text(spec: &crate::host::types::SiftConnSpecC) -> Result<String, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe open_inspect(oid: u32) -> Result<sift_pg_base::pg::OpenRel, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe journal_tagatt(index: &sift_abi::HostRel) -> Result<i16, sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe conn_connect(child: &sift_abi::HostRel, heap: &sift_abi::HostRel, parent: &sift_abi::HostRel) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe with_test_segment(
        index: &sift_abi::HostRel,
        entry: &crate::host::types::agg::SiftSegEntry,
        mcxt: &HostMemCtx,
        run: &mut dyn FnMut(&crate::host::types::SiftColSegmentC) -> Result<(), sift_host::SiftError>
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_cseg_unit_view(
        seg: &crate::host::types::SiftColSegmentC,
        u: u32,
        v: &mut crate::host::types::SiftCUnitViewC
    ) -> Result<bool, sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    fallible sift_rs_test_seg_span(
        which: i32,
        seg: *mut crate::host::types::SiftColSegmentC,
        off: *mut u64,
        len: *mut u64,
        used: *mut *mut u8,
        out: *mut bool);
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_unit_run_damage(
        seg: *mut crate::host::types::SiftColSegmentC,
        u: u32,
        max_blobs: i64,
        d: *mut crate::host::types::CBlobDamage,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_unit_set_damage(
        seg: *mut crate::host::types::SiftColSegmentC,
        u: u32,
        max_blobs: i64,
        d: *mut crate::host::types::CBlobDamage,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_col_damage_step(
        section: i32,
        sc: *const crate::host::types::SiftColSchema,
        seg: *mut crate::host::types::SiftColSegmentC,
        u: u32,
        tally_io: *mut i64,
        flags_io: *mut u32) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_unit_cube_damage(
        seg: *mut crate::host::types::SiftColSegmentC,
        u: u32,
        rows: bool,
        spec: *const crate::host::types::SiftCPaggSpecC,
        cx: &HostMemCtx,
        r: *mut crate::host::types::SiftTestDamageC) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw_c sift_scope_paid(_index: *mut sift_abi::HostRel, meta: *const u8, ord: i32) -> u64;
    #[cfg(feature = "host-pg")]
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_col_pagg_fold(
        src: *mut sift_abi::HostColSource,
        sc: *const crate::host::types::SiftColSchema,
        dim: i32,
        meas: i32,
        unitcx: &HostMemCtx,
        units_out: *mut i64,
        answered_out: *mut i64,
        ng_out: *mut i32,
        rows_out: *mut i64,
        total_out: *mut i64,
        cbs: *const crate::host::types::QueryTestCbs) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_col_tids(
        rsi: *mut c_void,
        src: *mut sift_abi::HostColSource,
        top: *const crate::host::types::SiftColPredC,
        ntop: i32,
        grp: *const crate::host::types::SiftColGroupPredC,
        ngrp: i32,
        flags: i32,
        sb_shift: u32,
        cbs: *const crate::host::types::QueryTestCbs) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_col_types(
        rsi: *mut c_void,
        src: *mut sift_abi::HostColSource,
        ncols: i32,
        leaf: i32,
        tagmask: u32,
        deftag: i32,
        mixed: bool,
        cbs: *const crate::host::types::QueryTestCbs) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_col_zone_flags(
        src: &mut sift_abi::HostColSource,
        ncols: i32,
        cbs: &crate::host::types::QueryTestCbs
    ) -> Result<(i64,i64),sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_col_zones(
        rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
        src: &mut sift_abi::HostColSource,
        leaf: i32,
        cbs: &crate::host::types::QueryTestCbs
    ) -> Result<(),sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_parse_query(
        sc: *const crate::host::types::SiftColSchema,
        text: *const c_char,
        mcxt: &HostMemCtx,
        cbs: *const crate::host::types::QueryTestCbs,
        out_top: *mut *mut crate::host::types::SiftColPredC,
        out_ntop: *mut i32,
        out_grp: *mut *mut crate::host::types::SiftColGroupPredC,
        out_ngrp: *mut i32,
        out_gpreds: *mut *mut crate::host::types::SiftColPredC) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_colw_test(def: *const sift_pg_core::abi::SiftColDef,
        typid: u32,
        op: i32,
        nvals: i32,
        vals: *const usize,
        isnull: *const bool,
        mcxt: &HostMemCtx,
        t: *mut crate::host::types::SiftColWTestC) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_cwbuf_arena_gc() -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_wbuf_arena_test_slots(n: i32) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_cwbuf_key_reads_reset();
    #[cfg(feature = "host-pg")]
    safe sift_cwbuf_last_set() -> crate::host::types::SiftWbufSetStatsC;
    #[cfg(feature = "host-pg")]
    safe sift_cwbuf_key_leaf(index: &sift_abi::HostRel) -> i32;
    #[cfg(feature = "host-pg")]
    safe sift_rs_cwbuf_summary(index: &sift_abi::HostRel, entry: &crate::host::types::SiftSegEntryC) -> Result<(u64, u64), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_cwbuf_seal(index: &sift_abi::HostRel, force: bool) -> Result<u64, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_col_open_index(oid: u32, mode: i32) -> *mut sift_abi::HostRel;
    #[cfg(feature = "host-pg")]
    raw sift_tomb_append(
        rel: &sift_abi::HostRel,
        log: &mut sift_abi::handles::SiftTombLog,
        key: u64,
        xid: u32,
        cid: u32,
        kind: u8,
        flags: u16,
        val: u32
    );
    #[cfg(feature = "host-pg")]
    raw sift_tomb_set_chan(
        rel: &sift_abi::HostRel,
        log: &mut sift_abi::handles::SiftTombLog,
        ch: &sift_abi::handles::SiftTombChan
    );
    #[cfg(feature = "host-pg")]
    raw_c sift_conn_specs(index: Option<&sift_abi::HostRel>) -> *mut crate::host::types::SiftConnSpecsC;
    #[cfg(feature = "host-pg")]
    raw_c sift_col_final_name(index: &sift_abi::HostRel) -> *const c_char;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_wbuf_append(index: &sift_abi::HostRel, sc: &crate::host::types::SiftColSchema, seed: u64, first: i64, n: i64, busy: bool, cb: &crate::host::types::WbufTestCbs) -> Result<i64, sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_wbuf_batches(scan: crate::host::types::WbufTestScan<'_>, seed: u64, shared: bool, dirver: i64) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_wbuf_delete(index: &sift_abi::HostRel, segs: &[crate::host::types::SiftSegEntryC], modulus: i32, stats: Option<&sift_abi::handles::SiftAggScanStats>) -> Result<i64, sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_wbuf_inspect(scan: crate::host::types::WbufTestScan<'_>, want_pages: bool, cb: &crate::host::types::WbufTestCbs) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_wbuf_keyed(scan: crate::host::types::WbufTestScan<'_>, seed: u64, key_leaf: i32, any_range: bool, lo: i64, hi: i64) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_wbuf_rows(scan: crate::host::types::WbufTestScan<'_>, seed: u64) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_wbuf_set_small(small: bool);
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_rs_test_wbuf_special(index: &sift_abi::HostRel, sc: &crate::host::types::SiftColSchema, is_long: bool, seed: u64, id: i64, fail_after: i32, cbs: &crate::host::types::WbufTestCbs) -> Result<(), sift_host::SiftError>;
} }
