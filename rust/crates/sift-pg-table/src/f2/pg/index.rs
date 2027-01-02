use super::SiftError;
use sift_pg_base::pg::server as pg_server;
use sift_pg_base::sys::pg::{Expr, HeapTupleData, MinimalTupleData, TableScanDescData, Var};

#[derive(Debug, Default)]
pub struct SplitNames {
    pub ok: bool,
    pub names: *mut sift_abi::PgList,
}
#[derive(Debug, Default)]
pub struct PackedData {
    pub data: *mut core::ffi::c_char,
    pub length: usize,
}
#[derive(Debug, Default)]
pub struct PackedValue {
    pub data: *mut core::ffi::c_char,
    pub length: usize,
}
#[derive(Debug, Default)]
pub struct DistinctStats {
    pub ok: bool,
    pub distinct: f64,
}

pg_try! {
    drop_slot(in_slot: *mut sift_abi::HostSlot) => pg_server::ExecDropSingleTupleTableSlot(in_slot);
    relation_release(in_relation: *mut sift_abi::HostRel) => sift_pg_base::pg::externs::RelationClose(in_relation);
    numeric_key(in_datum: usize, in_number: i32) -> i64 => sift_pg_col::types::sift_col_numeric_key(in_number, in_datum, 0);
    result_row(in_fc: *mut sift_abi::HostCallInfo, in_values: *mut u64, in_nulls: *mut bool) -> usize => pg_server::sift_result_row(in_fc, in_values, in_nulls) as usize;
    split_names(in_str: *mut core::ffi::c_char) -> SplitNames => {
        let mut names = core::ptr::null_mut();
        let ok = sift_pg_sys::pg::SplitIdentifierString(sift_pg_sys::pg::pstrdup(in_str), b',' as core::ffi::c_char, &mut names);
        SplitNames { ok, names: names.cast() }
    };
    less_operator(in_oid: u32) -> u32 => (*sift_pg_sys::pg::lookup_type_cache(in_oid, sift_pg_sys::pg::TYPECACHE_LT_OPR as i32)).lt_opr;
    quote_name(in_str: *mut core::ffi::c_char) -> *mut core::ffi::c_char => sift_pg_sys::pg::quote_identifier(in_str).cast_mut();
    virtual_sysattr(in_slot: *mut sift_abi::HostSlot, in_nulls: *mut bool, in_number: i32) -> usize => sift_pg_sys::pg::TTSOpsVirtual.getsysattr.map_or(0, |f| f(in_slot.cast(), in_number, in_nulls));
    virtual_materialize(in_slot: *mut sift_abi::HostSlot) => if let Some(f) = sift_pg_sys::pg::TTSOpsVirtual.materialize { f(in_slot.cast()); };
    virtual_copy(in_slot: *mut sift_abi::HostSlot, in_slot2: *mut sift_abi::HostSlot) => if let Some(f) = sift_pg_sys::pg::TTSOpsVirtual.copyslot { f(in_slot.cast(), in_slot2.cast()); };
    virtual_heap(in_slot: *mut sift_abi::HostSlot) -> *mut HeapTupleData => sift_pg_sys::pg::TTSOpsVirtual.copy_heap_tuple.map_or(core::ptr::null_mut(), |f| f(in_slot.cast()));
    virtual_clear(in_slot: *mut sift_abi::HostSlot) => if let Some(f) = sift_pg_sys::pg::TTSOpsVirtual.clear { f(in_slot.cast()); };
    packed_data(in_datum: usize) -> PackedData => {
        let tx = sift_pg_sys::pg::pg_detoast_datum_packed(in_datum as *mut sift_pg_sys::pg::varlena);
        PackedData { data: sift_pg_sys::pg::VARDATA_ANY(tx.cast()).cast_mut(), length: sift_pg_sys::pg::VARSIZE_ANY_EXHDR(tx.cast()) }
    };
    packed_value(in_datum: usize) -> PackedValue => {
        let tx = sift_pg_sys::pg::pg_detoast_datum_packed(in_datum as *mut sift_pg_sys::pg::varlena);
        PackedValue { data: tx.cast(), length: sift_pg_sys::pg::VARSIZE_ANY(tx.cast()) }
    };
    distinct_stats(in_oid: u32, in_int16: i16) -> DistinctStats => {
        let tp = sift_pg_sys::pg::SearchSysCache3(sift_pg_sys::pg::SysCacheIdentifier::STATRELATTINH, in_oid as usize, isize::from(in_int16) as usize, 0);
        if tp.is_null() { DistinctStats { ok: false, distinct: 0.0 } } else {
            let distinct = f64::from((*sift_pg_sys::pg::GETSTRUCT::<sift_pg_sys::pg::FormData_pg_statistic>(tp)).stadistinct);
            sift_pg_sys::pg::ReleaseSysCache(tp);
            DistinctStats { ok: true, distinct }
        }
    };
    serializable() -> bool => sift_pg_sys::pg::XactIsoLevel == sift_pg_sys::pg::XACT_SERIALIZABLE;
}
#[derive(Debug, Default)]
pub struct ColumnExpr {
    pub variable: *mut Var,
    pub expression: *mut Expr,
}
#[derive(Debug, Default)]
pub struct FiniteKey {
    pub ok: bool,
    pub key: i64,
}
#[derive(Debug, Default)]
pub struct BitmapNext {
    pub ok: bool,
    pub block: u32,
    pub lossy: bool,
    pub recheck: bool,
    pub count: i32,
}

pg_try! {
    virtual_minimal(in_slot: *mut sift_abi::HostSlot, in_number: u32) -> *mut MinimalTupleData => sift_pg_sys::pg::copy_virtual_minimal_tuple(in_slot.cast(), in_number);
    column_expr(in_relation: *mut sift_abi::HostRel, in_number: i32) -> ColumnExpr => {
        let rel = in_relation.cast::<sift_pg_sys::pg::RelationData>();
        let att = sift_pg_sys::pg::TupleDescAttr((*rel).rd_att, (in_number - 1) as usize);
        let variable = if (*att).attisdropped {
            core::ptr::null_mut()
        } else {
            sift_pg_sys::pg::makeVar(1, in_number as i16, (*att).atttypid, (*att).atttypmod, (*att).attcollation, 0)
        };
        let expression = if (*att).attgenerated == sift_pg_sys::pg::ATTRIBUTE_GENERATED_STORED as core::ffi::c_char {
            sift_pg_sys::pg::expression_planner(sift_pg_sys::pg::build_column_default(rel, i32::from((*att).attnum)).cast())
        } else {
            core::ptr::null_mut()
        };
        ColumnExpr { variable, expression }
    };
    wide_type(in_oid: u32) -> bool => {
        matches!(
            in_oid,
            sift_abi::pg::NUMERICOID
                | sift_abi::pg::INTERVALOID
                | sift_abi::pg::UUIDOID
                | sift_abi::pg::BYTEAOID
                | 869 // INETOID
                | 650 // CIDROID
                | 829 // MACADDROID
                | 774 // MACADDR8OID
                | sift_abi::pg::TIMETZOID
                | sift_abi::pg::BITOID
                | sift_abi::pg::VARBITOID
        ) || sift_pg_sys::pg::get_element_type(in_oid) != 0
            || sift_pg_sys::pg::type_is_range(in_oid)
            || sift_pg_sys::pg::type_is_multirange(in_oid)
    };
    finite_key(in_datum: usize, in_number: i32) -> FiniteKey => {
        let nm = sift_pg_sys::pg::pg_detoast_datum(in_datum as *mut sift_pg_sys::pg::varlena).cast();
        if sift_pg_sys::pg::numeric_is_nan(nm) || sift_pg_sys::pg::numeric_is_inf(nm) {
            FiniteKey { ok: false, key: 0 }
        } else {
            FiniteKey { ok: true, key: sift_pg_col::types::sift_col_numeric_key(in_number, in_datum, 0) }
        }
    };
    bitmap_next(in_scan: *mut TableScanDescData, offsetnumber: *mut u16) -> BitmapNext => {
        match sift_pg_sys::pg::tbm_scan_next(in_scan, offsetnumber) {
            Some((block, lossy, recheck, count)) => BitmapNext { ok: true, block, lossy, recheck, count },
            None => BitmapNext::default(),
        }
    };
}
#[inline]
pub fn relation_get(in_oid: u32) -> Result<*mut sift_abi::HostRel, SiftError> {
    let rel = sift_pg_base::pg::pg_try_call(|| unsafe { sift_pg_sys::pg::RelationIdGetRelation(in_oid) })?;
    if rel.is_null() {
        return Err(SiftError::invalid(format!("relation with OID {in_oid} does not exist")));
    }
    Ok(rel.cast())
}
#[inline]
pub fn chunk_context<T>(chunk: &T) -> sift_pg_base::pg::McxtRef<'_> {
    unsafe { &*sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(core::ptr::from_ref(chunk).cast_mut().cast()) }
}
