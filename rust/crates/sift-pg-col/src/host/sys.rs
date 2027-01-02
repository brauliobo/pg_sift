use core::ffi::c_char;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

host_group! { sys: SysHost {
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
    raw_c sift_col_marks_paid(index: *mut sift_abi::HostRel, meta: *const sift_abi::handles::SiftMetaPageData, loggen: u64) -> u64;
    #[cfg(feature = "host-pg")]
    raw_c sift_cwbuf_decoded(index: *mut sift_abi::HostRel, meta: *const sift_abi::handles::SiftMetaPageData, gen_id: u64) -> u64;
    #[cfg(feature = "host-pg")]
    safe listed_table(i: usize) -> Result<Option<(Vec<u8>, u64)>, sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    safe sift_cdict_cache_bytes() -> usize;
    #[cfg(feature = "host-pg")]
    safe_c sift_cseg_dict_peek(seg: Option<&sift_abi::handles::SiftColSegment>, col: i32) -> *mut sift_abi::handles::SiftCDict;
    #[cfg(feature = "host-pg")]
    raw sift_rs_cseg_dict_keep(
        seg: *const c_void,
        col: i32,
        cx: *mut HostMemCtx,
        d: *mut c_void
    ) -> *mut c_void;
    #[cfg(feature = "host-pg")]
    safe sift_col_present_attrs(index: &sift_abi::HostRel, which: i32) -> u32;
    #[cfg(feature = "host-pg")]
    safe sift_col_shred_drop_present(
        a: &mut crate::host::types::SiftColShredAdapter,
        attno: i32
    ) -> bool;
    #[cfg(feature = "host-pg")]
    safe sift_col_shred_keeps_image(
        a: &crate::host::types::SiftColShredAdapter,
        attno: i32
    ) -> bool;
    #[cfg(feature = "host-pg")]
    safe sift_col_shred_leaf(
        a: &crate::host::types::SiftColShredAdapter,
        attno: i32,
        i: i32,
        def: &mut sift_pg_core::abi::SiftColDef
    );
    #[cfg(feature = "host-pg")]
    safe sift_col_shred_nleaves(
        a: &crate::host::types::SiftColShredAdapter,
        attno: i32
    ) -> i32;
    #[cfg(feature = "host-pg")]
    safe sift_col_shred_set_base(
        a: &mut crate::host::types::SiftColShredAdapter,
        attno: i32,
        base: i32
    );
    #[cfg(feature = "host-pg")]
    safe sift_col_shred_strip_image_marks(paths: &[u8]) -> *mut c_char;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_shred_add_present(
        a: &mut crate::host::types::SiftColShredAdapter,
        present: u32
    );
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_shred_create_for(
        mcxt: &HostMemCtx,
        desc: &sift_abi::PgTupleDesc,
        natts: i32,
        paths: &core::ffi::CStr,
        bad_key_out: &mut [u8]
    ) -> Result<*mut crate::host::types::SiftColShredAdapter, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_shred_index_paths(
        index: &sift_abi::HostRel
    ) -> Option<(*const c_char, *const sift_abi::PgTupleDesc, i32)>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_shred_row_rc(
        a: *mut crate::host::types::SiftColShredAdapter,
        values: *const usize,
        isnull: *const bool,
        row: *mut sift_pg_core::sys::root::col::abi::SiftColRow,
        first: *const i32,
        mcxt: &HostMemCtx,
        rc: *mut c_void
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    safe_c sift_rs_names_before_clear();
    #[cfg(feature = "host-pg")]
    safe sift_rs_names_before_get(
        relid: u32
    ) -> Option<(*mut c_char, *mut c_char)>;
    #[cfg(feature = "host-pg")]
    safe sift_rs_names_before_set(relid: u32, schema: Option<&core::ffi::CStr>, name: Option<&core::ffi::CStr>);
    #[cfg(feature = "host-pg")]
    safe sift_rs_names_is_following() -> bool;
    #[cfg(feature = "host-pg")]
    safe sift_rs_names_splice_expr(
        sql: &core::ffi::CStr,
        prefix_len: usize,
        locs: &[i32],
        to: &core::ffi::CStr
    ) -> *mut c_char;
    #[cfg(feature = "host-pg")]
    safe sift_names_list_option(
        option: &str,
        text: &[u8],
        from: &[u8],
        to: &[u8]
    ) -> *mut c_char;
    #[cfg(feature = "host-pg")]
    safe sift_names_renamed_option(
        name: &str,
        text: &core::ffi::CStr,
        host: u32,
        c: &crate::host::types::SiftNameChange
    ) -> *mut c_char;
    #[cfg(feature = "host-pg")]
    safe sift_names_renamed_options(
        index: &sift_abi::HostRel,
        c: &crate::host::types::SiftNameChange
    ) -> *mut sift_abi::PgList;
    #[cfg(feature = "host-pg")]
    safe sift_rs_names_rewrite_option_for_am(
        option: &str,
        amname: Option<&str>,
        text: &core::ffi::CStr,
        host: u32,
        c: &crate::host::types::SiftNameChange
    ) -> *mut c_char;
    #[cfg(feature = "host-pg")]
    safe sift_col_range_span(d: usize) -> Option<(i64, i64)>;
    #[cfg(feature = "host-pg")]
    safe sift_col_att_leaves(
        att: &sift_pg_sys::pg::FormData_pg_attribute,
        defs: &mut [sift_pg_core::abi::SiftColDef; 3],
        arr: i32
    ) -> i32;
    #[cfg(feature = "host-pg")]
    safe sift_col_numeric_key_exact(scale: i32, value: usize) -> Option<i64>;
    #[cfg(feature = "host-pg")]
    safe_c sift_col_type_of_oid(typid: u32) -> u8;
    raw_c sift_shred_spec_parse(text: *const c_char) -> *mut crate::host::types::CSiftShredSpec;
} }
