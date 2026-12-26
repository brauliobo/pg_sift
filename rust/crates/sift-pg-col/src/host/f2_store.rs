use core::ffi::c_char;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
use sift_abi::{SiftErrBuf, SiftStatus};

host_group! { f2_store: F2StoreHost {
    #[cfg(feature = "host-pg")]
    raw sift_f2d_current_mcxt() -> *mut HostMemCtx;
    #[cfg(feature = "host-pg")]
    raw sift_f2d_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx;
    raw sift_rs_cc_buf_free(ptr: *mut u8, len: usize, cap: usize);
    #[cfg(feature = "host-pg")]
    raw sift_dyn_skip_may_match_i64(z: *const crate::host::types::CSiftDynZone, val: i64) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_dyn_skip_may_match_str(
        z: *const crate::host::types::CSiftDynZone,
        s: *const c_char,
        slen: u32
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_dyn_zone_may_match_i64(
        z: *const crate::host::types::CSiftDynZone,
        lo: i64,
        hi: i64
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_builder_add_jsonb_bytes(
        b: *mut c_void,
        jb_bytes: *const u8,
        jb_len: usize,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_builder_begin_row(b: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_builder_create(cfg: *const crate::host::types::CSiftDynConfig) -> *mut c_void;
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_builder_drop(b: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_builder_end_row(b: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_builder_finish(b: *mut c_void) -> *mut c_void;
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_deserialize(buf: *const u8, len: u64) -> *mut c_void;
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_find_subcol(p: *const c_void, key: *const c_char, klen: u32) -> i32;
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_part_drop(p: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_part_stats(p: *const c_void) -> crate::host::types::CSiftDynStats;
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_reconstruct_jsonb(
        p: *const c_void,
        row: u32,
        found_out: *mut bool,
        out_ptr: *mut *mut u8,
        out_len: *mut usize,
        out_cap: *mut usize,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_serialize(
        p: *const c_void,
        zones_only: bool,
        out_ptr: *mut *mut u8,
        out_len: *mut usize,
        out_cap: *mut usize
    );
    #[cfg(feature = "host-pg")]
    raw sift_rs_dyn_subcol_zone(
        p: *const c_void,
        subcol: i32,
        g: u32
    ) -> *const crate::host::types::CSiftDynZone;
    raw_c find_member(
        n: *const crate::host::types::CSiftShredNode,
        key: *const c_char,
        len: i32,
        pos: *mut i32
    ) -> *mut crate::host::types::CSiftShredMember;
    raw sift_rs_shred_spec_parse(
        text: *const c_char,
        one_level: bool,
        out_spec: *mut *mut crate::host::types::CSiftShredSpec,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw pg_mcxt_delete(cx: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw pg_mcxt_reset(cx: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw_c sift_epoch_parse(spec: *const c_char, kind: *mut u32, mult: *mut u32) -> *const c_char;
    #[cfg(feature = "host-pg")]
    raw_c sift_r3_dv_mask64(
        g: *const crate::host::types::CDvGran,
        snap: *mut c_void,
        words128: *mut u64,
        out: *mut u16,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_uniq_filter_add_cols(
        b: *mut c_void,
        cols: *const c_void,
        ncols: i32,
        nrows: u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_uniq_filter_begin(
        rel: *mut c_void,
        est_rows: u64,
        cx: *mut HostMemCtx,
        out_ptr: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_uniq_filter_finish(b: *mut c_void, len_out: *mut u64) -> *mut c_void;
    #[cfg(feature = "host-pg")]
    raw_c sift_stage_has_pending(rel: *mut c_void) -> bool;
    raw_c sift_daymask_add_section(
        bp: *mut *mut crate::host::types::SiftDaymaskBuilder,
        secs: *mut crate::host::types::SiftSecInputC,
        nsec: *mut i32
    );
    raw_c sift_mstats_set_ndv_exact(
        b: *mut crate::host::types::SiftMStatsBuilder,
        c: i32,
        ndv: u32
    );
    #[cfg(feature = "host-pg")]
    raw resolve_identity(
        heap: *mut c_void,
        index: *mut c_void,
        referenced_key: i16,
        inspect_header: bool
    ) -> core::result::Result<crate::host::types::CJournalIdentity, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_admit_part_pg(
        walk_p: *mut c_void,
        part_idx: i32,
        d: *const crate::host::types::CPartDesc,
        _cls: i32,
        _xmin_val: u64,
        plan_cx: *mut HostMemCtx,
        out: *mut crate::f2::gpu_plan::CR3AdmittedPart,
        why_out: *mut *const c_char,
        ok_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_init_stringinfo(si: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_key_prune_begin(
        q_raw: *const c_void,
        plan_cx: *mut HostMemCtx,
        kp_out: *mut *mut c_void,
        possible_out: *mut bool,
        has_in_vals_out: *mut bool,
        nkey_out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_needs_heap_vet(
        q_raw: *const c_void,
        vet_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_part_spans(
        q_raw: *const c_void,
        part: *const c_void,
        kp_p: *const c_void,
        plan_cx: *mut HostMemCtx,
        spans_out: *mut *mut [u32; 2],
        nspans_out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_plan_begin_walk(
        q_raw: *const c_void,
        mcxt: *mut HostMemCtx,
        plan_cx: *mut HostMemCtx,
        vet: bool,
        walk_out: *mut *mut c_void,
        manifest_out: *mut u64,
        npartitions_out: *mut i32,
        xmin_out: *mut u64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_plan_cx_create(
        mcxt: *mut HostMemCtx,
        priv_ptr: *mut c_void,
        plan_cx_out: *mut *mut HostMemCtx,
        load_cx_out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_plan_desc_at(
        walk_p: *mut c_void,
        part_idx: i32,
        j: i32,
        kp_p: *const c_void,
        has_in_vals: bool,
        has_cd: bool,
        desc_out: *mut *const crate::host::types::CPartDesc,
        skip_out: *mut bool,
        _err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_plan_part_begin(
        walk_p: *mut c_void,
        part_idx: i32,
        nparts_out: *mut i32,
        has_l0_out: *mut bool,
        has_cd_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_plan_part_end(walk_p: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_plan_walk_end(walk_p: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_query_view(
        q_raw: *const c_void,
        out: *mut crate::f2::gpu_plan::CR3GpuQueryView
    );
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_release_pin(slot_ptr: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_f2d_prefetch_blocks_try(
        rel: *mut c_void,
        blks: *const u32,
        n: u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_damage_data(
        rel: *mut c_void,
        part_gen: u64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_parse_sketch_cols(
        sketches: *const c_char,
        cols: *mut sift_pg_core::kll::SiftKllSpecCol,
        n_out: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_resolve_index_col(
        index: *mut c_void,
        r_ptr: *const c_void,
        c: *const sift_pg_core::kll::SiftKllSpecCol,
        typid_out: *mut u32,
        leaf_out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_can_sketch(heap: u32, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_exec_exact(
        sql: *const c_char,
        scalar: bool,
        ps_datum: usize,
        out_datum: *mut usize,
        found_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_heap_qualname(
        heap: u32,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_index_sketch(
        t_ptr: *const crate::f2::kll_sql::CR3KllTarget,
        sk: *mut sift_pg_core::kll::SiftKll,
        ok_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_out_of_range(p: f64, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_quote_ident(
        ident: *const c_char,
        out: *mut *const c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_resolve_target(
        relid: u32,
        col: *const c_char,
        t_ptr: *mut crate::f2::kll_sql::CR3KllTarget,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_type_mismatch(col: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
} }
