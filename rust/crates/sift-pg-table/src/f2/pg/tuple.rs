use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
unsafe extern "C" {
    #[link_name = "sift_pg_exec_clear_tuple"]
    pub fn sift_table_pg_clear_slot(in_slot: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_store_virtual(in_slot: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_copy_tuple(
        in_tuple: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_expand_tuple(
        minimaltuple: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_missing_attr(
        in_descriptor: *mut c_void,
        in_number: i32,
        out_datum: *mut usize,
        out_is_null: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_detoast(
        in_datum: usize,
        out_value: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_datum_bytes(
        in_descriptor: *mut c_void,
        in_datum: usize,
        in_number: i32,
        out_data: *mut *mut c_void,
        out_length: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_data_size(
        in_descriptor: *mut c_void,
        in_values: *mut c_void,
        in_nulls: *mut c_void,
        out_value: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_fill_tuple(
        in_descriptor: *mut c_void,
        in_values: *mut c_void,
        in_nulls: *mut c_void,
        heaptupleheader: *mut c_void,
        in_flags: u8,
        in_size: usize,
        in_bool: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_element_type(
        in_oid: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_base_type(
        in_oid: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_is_domain(
        in_oid: u32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_invalidate_relation(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_paths_scan(
        in_relation: *mut sift_abi::HostRel,
        in_snapshot: *mut sift_abi::HostSnap,
        in_oid: u32,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_paths_next(
        in_relation: *mut sift_abi::HostRel,
        sysscandesc: *mut c_void,
        out_ok: *mut bool,
        out_tuple: *mut *mut c_void,
        out_name: *mut *mut c_void,
        out_path: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_paths_args(
        in_fc: *mut sift_abi::HostCallInfo,
        out_relid: *mut u32,
        out_column: *mut *mut c_void,
        out_path: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_paths_check(
        in_relation: *mut sift_abi::HostRel,
        in_str: *mut c_void,
        attrnumber: i16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_hot_attrs(
        in_relation: *mut sift_abi::HostRel,
        out_ok: *mut bool,
        out_attrs: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_attr_equal(
        in_relation: *mut sift_abi::HostRel,
        in_tuple: *mut c_void,
        minimaltuple: *mut c_void,
        attrnumber: i16,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_init_srf(
        in_fc: *mut sift_abi::HostCallInfo,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_put_values(
        in_fc: *mut sift_abi::HostCallInfo,
        in_values: *mut c_void,
        in_nulls: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pg_call!(clear_slot(in_slot: *mut c_void) => sift_table_pg_clear_slot);
pg_call!(store_virtual(in_slot: *mut c_void) => sift_table_pg_store_virtual);
pg_call!(copy_tuple(in_tuple: *mut c_void) -> *mut c_void => sift_table_pg_copy_tuple);
pg_call!(expand_tuple(minimaltuple: *mut c_void) -> *mut c_void => sift_table_pg_expand_tuple);
pg_call!(missing_attr(
    in_descriptor: *mut c_void,
    in_number: i32
) -> MissingAttr { datum: usize, is_null: bool } => sift_table_pg_missing_attr);
pg_call!(detoast(in_datum: usize) -> usize => sift_table_pg_detoast);
pg_call!(datum_bytes(
    in_descriptor: *mut c_void,
    in_datum: usize,
    in_number: i32
) -> DatumBytes { data: *mut c_void, length: usize } => sift_table_pg_datum_bytes);
pg_call!(data_size(
    in_descriptor: *mut c_void,
    in_values: *mut c_void,
    in_nulls: *mut c_void
) -> usize => sift_table_pg_data_size);
pg_call!(fill_tuple(
    in_descriptor: *mut c_void,
    in_values: *mut c_void,
    in_nulls: *mut c_void,
    heaptupleheader: *mut c_void,
    in_flags: u8,
    in_size: usize,
    in_bool: bool
) => sift_table_pg_fill_tuple);
pg_call!(element_type(in_oid: u32) -> u32 => sift_table_pg_element_type);
pg_call!(base_type(in_oid: u32) -> u32 => sift_table_pg_base_type);
pg_call!(is_domain(in_oid: u32) -> bool => sift_table_pg_is_domain);
pg_call!(invalidate_relation(in_relation: *mut sift_abi::HostRel) => sift_table_pg_invalidate_relation);
pg_call!(paths_scan(
    in_relation: *mut sift_abi::HostRel,
    in_snapshot: *mut sift_abi::HostSnap,
    in_oid: u32
) -> *mut c_void => sift_table_pg_paths_scan);
pg_call!(paths_next(
    in_relation: *mut sift_abi::HostRel,
    sysscandesc: *mut c_void
) -> PathsNext {
    ok: bool,
    tuple: *mut c_void,
    name: *mut c_void,
    path: *mut c_void
} => sift_table_pg_paths_next);
pg_call!(paths_args(
    in_fc: *mut sift_abi::HostCallInfo
) -> PathsArgs { relid: u32, column: *mut c_void, path: *mut c_void } => sift_table_pg_paths_args);
pg_call!(paths_check(
    in_relation: *mut sift_abi::HostRel,
    in_str: *mut c_void,
    attrnumber: i16
) => sift_table_pg_paths_check);
pg_call!(hot_attrs(
    in_relation: *mut sift_abi::HostRel
) -> HotAttrs { ok: bool, attrs: *mut c_void } => sift_table_pg_hot_attrs);
pg_call!(attr_equal(
    in_relation: *mut sift_abi::HostRel,
    in_tuple: *mut c_void,
    minimaltuple: *mut c_void,
    attrnumber: i16
) -> bool => sift_table_pg_attr_equal);
pg_call!(init_srf(in_fc: *mut sift_abi::HostCallInfo) => sift_table_pg_init_srf);
pg_call!(put_values(
    in_fc: *mut sift_abi::HostCallInfo,
    in_values: *mut c_void,
    in_nulls: *mut c_void
) => sift_table_pg_put_values);
