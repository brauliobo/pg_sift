use core::ffi::c_char;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

host_group! { sys: SysHost {
    #[cfg(feature = "host-pg")]
    raw decode_zstd_block(dctx: *mut c_void, src: &[u8], dst: *mut u8, raw: usize) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_cache_kind_at(i: i32, evicted: *mut u64) -> *const crate::host::types::CCacheKind;
    #[cfg(feature = "host-pg")]
    safe_c sift_cache_limit_bytes() -> usize;
    #[cfg(feature = "host-pg")]
    safe_c sift_cache_tick() -> u64;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_r3_cache_total_bytes(out_bytes: *mut usize, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_extension_unlock(rel: *mut sift_abi::HostRel);
    #[cfg(feature = "host-pg")]
    raw_c sift_col_marks_paid(index: *mut sift_abi::HostRel, meta: *const c_void, loggen: u64) -> u64;
    #[cfg(feature = "host-pg")]
    raw_c sift_cwbuf_decoded(index: *mut sift_abi::HostRel, meta: *const c_void, gen_id: u64) -> u64;
    #[cfg(feature = "host-pg")]
    raw sift_rs_srcfold_any_gated(st: *const c_void) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_srcfold_begin_batch(
        bs: *mut crate::host::types::agg::CSiftBatchSel,
        src_mask: *const u64,
        n_raw: u16
    ) -> u16;
    #[cfg(feature = "host-pg")]
    raw sift_rs_srcfold_get_raise(st: *const c_void, col_out: *mut i32, tag_out: *mut u64) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_srcfold_load_vecs(
        st: *const c_void,
        dst_vecs: *mut crate::host::types::agg::CSiftVec,
        src_vecs: *const crate::host::types::agg::CSiftVec,
        ctx: *mut c_void,
        cb: unsafe extern "C" fn(*mut c_void, u32, u64, u64, i64, *mut u64, *mut SiftErrBuf) -> SiftStatus) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_srcfold_merge_gran(st: *mut c_void, stats: *mut u64, cur: *const u64);
    #[cfg(feature = "host-pg")]
    raw sift_rs_srcfold_reset_seen(st: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_rs_srcfold_set_flags(st: *mut c_void, count_only: bool, has_bq: bool);
    #[cfg(feature = "host-pg")]
    raw sift_rs_srcfold_state_drop(ptr: *mut c_void);
    #[cfg(feature = "host-pg")]
    safe sift_rs_srcfold_state_new() -> *mut c_void;
    #[cfg(feature = "host-pg")]
    raw sift_rs_srcfold_take_raises(
        st: *mut c_void,
        bs: *mut crate::host::types::agg::CSiftBatchSel,
        raises: *const *const u64,
        ncols: i32,
        kind: i32,
        rows: *const u64,
        tags: *const u64,
        gated_scratch: *mut u64,
        ctx: *mut c_void,
        cb: unsafe extern "C" fn(*mut c_void, u32, u64, u64, i64, *mut u64, *mut SiftErrBuf) -> SiftStatus) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_dsm_list(i: i32, name: *mut c_char, size: *mut u64) -> bool;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_cdict_cache_bytes() -> usize;
    #[cfg(feature = "host-pg")]
    raw_c sift_cseg_dict_peek(seg: *const c_void, col: i32) -> *mut c_void;
    #[cfg(feature = "host-pg")]
    raw sift_rs_cseg_dict_keep(
        seg: *const c_void,
        col: i32,
        cx: *mut HostMemCtx,
        d: *mut c_void
    ) -> *mut c_void;
    #[cfg(feature = "host-pg")]
    raw sift_col_present_attrs(index: *const c_void, which: i32) -> u32;
    #[cfg(feature = "host-pg")]
    raw sift_col_shred_drop_present(
        a: *mut crate::host::types::SiftColShredAdapter,
        attno: i32
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_col_shred_keeps_image(
        a: *const crate::host::types::SiftColShredAdapter,
        attno: i32
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_col_shred_leaf(
        a: *const crate::host::types::SiftColShredAdapter,
        attno: i32,
        i: i32,
        def: *mut sift_pg_core::abi::SiftColDef
    );
    #[cfg(feature = "host-pg")]
    raw sift_col_shred_nleaves(
        a: *const crate::host::types::SiftColShredAdapter,
        attno: i32
    ) -> i32;
    #[cfg(feature = "host-pg")]
    raw sift_col_shred_set_base(
        a: *mut crate::host::types::SiftColShredAdapter,
        attno: i32,
        base: i32
    );
    #[cfg(feature = "host-pg")]
    raw sift_col_shred_strip_image_marks(paths: *const c_char) -> *mut c_char;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_shred_add_present(
        a: *mut crate::host::types::SiftColShredAdapter,
        present: u32
    );
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_shred_create_for(
        mcxt: *mut HostMemCtx,
        desc: *const c_void,
        natts: i32,
        paths: *const c_char,
        bad_key_out: *mut c_char,
        bad_key_cap: usize,
        eb: *mut SiftErrBuf
    ) -> Result<*mut crate::host::types::SiftColShredAdapter, SiftStatus>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_shred_index_paths(
        index: *const c_void,
        desc_out: *mut *const c_void,
        natts_out: *mut i32
    ) -> *const c_char;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_shred_row_rc(
        a: *mut crate::host::types::SiftColShredAdapter,
        values: *const usize,
        isnull: *const bool,
        row: *mut sift_pg_core::sys::root::col::abi::SiftColRow,
        first: *const i32,
        mcxt: *mut HostMemCtx,
        rc: *mut c_void
    ) -> bool;
    #[cfg(feature = "host-pg")]
    safe_c sift_rs_names_before_clear();
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_names_before_get(
        relid: u32,
        schema_out: *mut *mut c_char,
        name_out: *mut *mut c_char
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_names_before_set(relid: u32, schema: *const c_char, name: *const c_char);
    #[cfg(feature = "host-pg")]
    safe sift_rs_names_is_following() -> bool;
    #[cfg(feature = "host-pg")]
    safe_c sift_rs_names_set_following(val: bool);
    #[cfg(feature = "host-pg")]
    raw sift_rs_names_splice_expr(
        sql: *const c_char,
        prefix_len: usize,
        locs: *const i32,
        nlocs: i32,
        to: *const c_char
    ) -> *mut c_char;
    #[cfg(feature = "host-pg")]
    raw sift_names_list_option(
        option: *const c_char,
        text: *const c_char,
        from: *const c_char,
        to: *const c_char
    ) -> *mut c_char;
    #[cfg(feature = "host-pg")]
    raw sift_names_renamed_option(
        name: *const c_char,
        text: *const c_char,
        host: u32,
        c: *const crate::host::types::SiftNameChange
    ) -> *mut c_char;
    #[cfg(feature = "host-pg")]
    raw sift_names_renamed_options(
        index: *mut sift_abi::HostRel,
        c: *const crate::host::types::SiftNameChange
    ) -> *mut c_void;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_names_rewrite_option_for_am(
        option: *const c_char,
        amname: *const c_char,
        text: *const c_char,
        host: u32,
        c: *const crate::host::types::SiftNameChange
    ) -> *mut c_char;
    #[cfg(feature = "host-pg")]
    raw sift_col_range_span(d: usize, first: *mut i64, last: *mut i64) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_col_att_leaves(
        att: *const c_void,
        defs: *mut sift_pg_core::abi::SiftColDef,
        arr: i32
    ) -> i32;
    #[cfg(feature = "host-pg")]
    raw sift_col_numeric_key_exact(scale: i32, value: usize, key: *mut i64) -> bool;
    #[cfg(feature = "host-pg")]
    safe_c sift_col_type_of_oid(typid: u32) -> u8;
    raw_c sift_shred_spec_parse(text: *const c_char) -> *mut crate::host::types::CSiftShredSpec;
} }
