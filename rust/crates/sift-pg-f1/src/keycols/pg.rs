use crate::keycols::gorder_point::GORD_AUTO_ROWS;
use crate::leaf::helpers::index_attribute;
use crate::leaf::pg;
use crate::table::col::api::SiftColDef;
use crate::table::col::gorder::meta::{sift_cgord_leaf_ok, sift_cgord_leaf_time};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::cstr::cstr_lossy;
use sift_pg_base::pg::externs::sift_catalog_write_ok;
use sift_pg_base::pg::{ColumnStats, guard};
use sift_pg_col::types::sift_flip7_types_is_array;
use sift_pg_sys::pg::{
    AccessShareLock, ActiveSnapshotSet, BTREE_AM_OID, CommandCounterIncrement, ConditionalLockRelationOid,
    FormData_pg_index, GETSTRUCT, GetTransactionSnapshot, NoLock, ObjectIdGetDatum, PopActiveSnapshot,
    PushActiveSnapshot, ReindexIsProcessingHeap, ReindexIsProcessingIndex, Relation, RelationGetDescr,
    RelationGetIndexList, RelationGetRelationName, ReleaseSysCache, SPI_OK_CONNECT, SPI_connect, SPI_execute,
    SPI_finish, SearchSysCache1, ShareUpdateExclusiveLock, SysCacheIdentifier, TupleDescAttr, foreach_oid, get_attname,
    get_namespace_name, get_rel_name, get_rel_relam, quote_identifier, table_close, table_open, varstr_cmp,
};
use std::ffi::CString;
const SIFT_COL_AUTO_PATHS_SAMPLE: i64 = 2000;
use sift_abi::pg::{DATEOID, FLOAT4OID, FLOAT8OID, JSONBOID, TIMESTAMPOID, TIMESTAMPTZOID};
pub(crate) unsafe fn sift_r3_kc_leaf_name(index: *mut sift_abi::HostRel, attno: i16) -> *const c_char {
    unsafe { pg::attname(index.cast(), i64::from(attno)) as *const c_char }
}
pub(crate) unsafe fn sift_r3_kc_heap_attno(index: *mut sift_abi::HostRel, d: *const SiftColDef) -> i16 {
    unsafe { pg::attno(d.cast(), index.cast()) as i64 as i16 }
}
pub(crate) use self::sift_r3_kc_leaf_name as sift_r3_kc_attr_name;
pub(crate) unsafe fn sift_r3_kc_attr_type(index: *mut sift_abi::HostRel, attno: i16) -> u32 {
    unsafe { pg::atttypid(index.cast(), i64::from(attno)) as u32 }
}
pub(crate) unsafe fn sift_r3_kc_is_fk(heap: *mut HostRel, hatt: i16) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::attr_is_unique(false, heap, i64::from(hatt)) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn sift_r3_kc_is_unique(heap: *mut HostRel, hatt: i16) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::attr_is_unique(true, heap, i64::from(hatt)) }?;
    Ok(c != 0)
}
unsafe fn sampled_density(heap: *mut HostRel, nblocks: u32) -> Result<f64, SiftError> {
    unsafe {
        let strat = pg::bulk_strategy()?;
        let step = (nblocks / 32).max(1) as usize;
        let (mut rows, mut pages) = (0.0f64, 0u32);
        let res = (|| -> Result<(), SiftError> {
            for blkno in (0..nblocks).step_by(step).take(32) {
                rows += pg::run(|eb| pg::raw::count_page_rows(heap, u64::from(blkno), strat, eb))? as f64;
                pages += 1;
            }
            Ok(())
        })();
        pg::release_strategy(strat);
        res?;
        Ok(if pages > 0 { rows / f64::from(pages) } else { 0.0 })
    }
}
pub(crate) unsafe fn sift_r3_kc_heap_rows(heap: *mut HostRel) -> Result<f64, SiftError> {
    unsafe {
        let c = pg::table_relation_estimate_size(heap.cast(), false)?;
        let nblocks = c.0 as u32;
        Ok(if c.1 { f64::from(nblocks) * sampled_density(heap, nblocks)? } else { c.2 })
    }
}
unsafe fn column_stats(heap: *mut HostRel, hatt: i16) -> Result<Option<ColumnStats>, SiftError> {
    Ok(unsafe { ColumnStats::read(heap.cast(), hatt) }?)
}
/// The number of distinct values, the correlation and the width of a column.
pub(crate) unsafe fn sift_r3_kc_col_stats(heap: *mut HostRel, hatt: i16) -> Result<Option<(f64, f64, i32)>, SiftError> {
    let Some(stats) = (unsafe { column_stats(heap, hatt)? }) else { return Ok(None) };
    let distinct =
        if stats.distinct < 0.0 { -stats.distinct * unsafe { sift_r3_kc_heap_rows(heap)? } } else { stats.distinct };
    Ok(Some((distinct, stats.correlation.unwrap_or(1.0), stats.width)))
}
pub(crate) unsafe fn sift_r3_kc_col_nullfrac(heap: *mut HostRel, hatt: i16) -> Result<f64, SiftError> {
    Ok(unsafe { column_stats(heap, hatt)? }.map_or(0.0, |stats| stats.null_fraction))
}
fn est_col_bytes_calc(heap_rows: f64, attbyval: bool, d: f64, width: i32) -> f64 {
    let w = f64::from(width);
    let var_part = if attbyval { 0.0 } else { w * d / heap_rows.max(1.0) };
    w.min(d.max(2.0).log2() / 8.0 + var_part)
}
unsafe fn kc_col_stats_or_none(heap: *mut HostRel, hatt: i16) -> Result<Option<(f64, f64, i32)>, SiftError> {
    if hatt != 0 { unsafe { sift_r3_kc_col_stats(heap, hatt) } } else { Ok(None) }
}
pub(crate) unsafe fn sift_r3_kc_est_index_bytes(heap: *mut HostRel, index: *mut HostRel) -> Result<f64, SiftError> {
    unsafe {
        let info = pg::keycols_info(index)?;
        let mut bytes = 0.0f64;
        for i in 0..info.indnatts {
            let (_, q) = index_attribute(index, i64::from(i));
            let (hatt, attlen, attbyval) = (q.1 as i16, q.2 as i16, q.3);
            if let Some((d, _corr, width)) = kc_col_stats_or_none(heap, hatt)? {
                let hr = sift_r3_kc_heap_rows(heap)?;
                bytes += est_col_bytes_calc(hr, attbyval, d, width);
            } else {
                bytes += if attlen > 0 { f64::from(attlen) } else { 32.0 };
            }
        }
        Ok(bytes)
    }
}
/// Whether an ANALYZE can run now and the first column has no statistics yet.
unsafe fn can_analyze(heap: Relation, index: Relation, hatt: i16) -> Result<bool, SiftError> {
    Ok(guard(|| unsafe {
        sift_catalog_write_ok() && !ReindexIsProcessingIndex((*index).rd_id) && !ReindexIsProcessingHeap((*heap).rd_id)
    })? && unsafe { ColumnStats::read(heap, hatt)? }.is_none())
}
/// The name that `lookup` finds, as SQL text needs it. The lookup runs under the guard.
unsafe fn quoted(lookup: impl FnOnce() -> *const c_char) -> Result<String, SiftError> {
    let name = guard(|| unsafe {
        let name = lookup();
        if name.is_null() { name } else { quote_identifier(name) }
    })?;
    if name.is_null() {
        return Err(SiftError::invariant("the catalog has no name for an open table"));
    }
    // SAFETY: the catalog names end in a zero byte.
    Ok(unsafe { cstr_lossy(name) }.into_owned())
}
pub(crate) unsafe fn sift_r3_kc_analyze_if_unknown(heap: *mut HostRel, index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let (_, q) = index_attribute(index, 0);
        let (hatt0, indnatts) = (q.1 as i16, q.6 as i32);
        if hatt0 == 0 || !can_analyze(heap.cast(), index.cast(), hatt0)? || sift_r3_kc_heap_rows(heap)? < GORD_AUTO_ROWS
        {
            return Ok(());
        }
        let table: Relation = heap.cast();
        let ns = quoted(|| get_namespace_name((*(*table).rd_rel).relnamespace).cast_const())?;
        let rel = quoted(|| RelationGetRelationName(table))?;
        let mut cmd = format!("ANALYZE {ns}.{rel} (");
        let mut sep = "";
        for i in 0..indnatts {
            let (_, qi) = index_attribute(index, i64::from(i));
            let att = qi.1 as i16;
            if att == 0 {
                continue;
            }
            let aname = quoted(|| get_attname((*table).rd_id, att, false).cast_const())?;
            cmd.push_str(sep);
            cmd.push_str(&aname);
            sep = ", ";
        }
        cmd.push(')');
        let Ok(cs) = CString::new(cmd) else {
            return Ok(());
        };
        Ok(guard(|| {
            if SPI_connect() == SPI_OK_CONNECT {
                SPI_execute(cs.as_ptr(), false, 0);
                SPI_finish();
                CommandCounterIncrement();
            }
        })?)
    }
}
pub(crate) unsafe fn sift_r3_kc_set_option(
    index: *mut HostRel,
    name: *const c_char,
    value: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::col_set_option(index.cast(), name.cast(), value.cast()) }
}
pub(crate) unsafe fn sift_r3_kc_opt_flags(
    index: *mut HostRel,
    key_order_auto: &mut bool,
    key_cut_auto: &mut bool,
    dict_lookup_auto: &mut bool,
    row_key_on: &mut bool,
    arrlen_mode: &mut c_int,
    has_scope: &mut bool,
) {
    let (sc, c) = {
        let value = unsafe { pg::index_options(index.cast()) };
        (value.0, value)
    };
    *key_order_auto = c.1;
    *key_cut_auto = c.2;
    *dict_lookup_auto = c.3;
    *row_key_on = c.4;
    *arrlen_mode = c.5 as i32;
    *has_scope = sc != 0;
}
#[inline]
pub(crate) fn sift_r3_kc_is_time_oid(ty: u32) -> bool {
    ty == DATEOID || ty == TIMESTAMPOID || ty == TIMESTAMPTZOID
}
pub(crate) unsafe fn sift_r3_kc_try_lock_heap(index: *mut HostRel) -> Result<bool, sift_host::SiftError> {
    let index: Relation = index.cast();
    Ok(guard(|| unsafe { ConditionalLockRelationOid((*(*index).rd_index).indrelid, ShareUpdateExclusiveLock) })?)
}
pub(crate) unsafe fn sift_r3_kc_open_heap(
    index: *mut HostRel,
    push_snap: bool,
) -> Result<(*mut HostRel, bool), SiftError> {
    let index: Relation = index.cast();
    Ok(guard(|| unsafe {
        let heap = table_open((*(*index).rd_index).indrelid, AccessShareLock);
        let push = push_snap && !ActiveSnapshotSet();
        if push {
            PushActiveSnapshot(GetTransactionSnapshot());
        }
        (heap.cast(), push)
    })?)
}
pub(crate) unsafe fn sift_r3_kc_close_heap(heap: *mut HostRel, pop_snap: bool) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        if pop_snap {
            PopActiveSnapshot();
        }
        table_close(heap.cast(), NoLock);
    })?)
}
pub(crate) unsafe fn sift_r3_kc_redecide_notice(index: *mut HostRel, what: *const c_char) -> Result<(), SiftError> {
    unsafe { pg::keycols_error(index.cast(), what.cast()) }
}
pub(crate) unsafe fn sift_r3_kc_auto_paths_jsonb(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const c_void,
    buf: *mut c_char,
    cap: usize,
) -> Result<usize, SiftError> {
    unsafe {
        let (_, q0) = index_attribute(index, 0);
        let indnkeyatts = q0.7 as i32;
        let mut spec = Vec::<u8>::new();
        let (mut ncols, mut ngroups) = (0, 0);
        for i in 0..indnkeyatts {
            let (typid, q) = index_attribute(index, i64::from(i));
            let hatt = q.1 as i16;
            if typid != JSONBOID || hatt == 0 {
                continue;
            }
            let c = pg::run(|eb| {
                pg::raw::col_suggest_spec(
                    heap,
                    i64::from(hatt),
                    q.4.cast(),
                    SIFT_COL_AUTO_PATHS_SAMPLE,
                    (&raw mut ncols).cast(),
                    (&raw mut ngroups).cast(),
                    sample.cast(),
                    eb,
                )
            })?;
            let one_p = c as *const c_char;
            if !one_p.is_null() {
                let one = CStr::from_ptr(one_p).to_bytes();
                let sep_len = if spec.is_empty() { 0 } else { 2 };
                if spec.len() + sep_len + one.len() <= cap {
                    if sep_len > 0 {
                        spec.extend_from_slice(b", ");
                    }
                    spec.extend_from_slice(one);
                }
            }
        }
        let n = spec.len().min(cap);
        if n > 0 {
            sift_pg_base::guard::copy_opt(spec.as_ptr(), buf.cast::<u8>(), n);
        }
        Ok(n)
    }
}
pub(crate) unsafe fn sift_r3_kc_unique_corr(heap: *mut HostRel, hatt: i16) -> Result<bool, SiftError> {
    Ok(unsafe { column_stats(heap, hatt)? }.and_then(|stats| stats.correlation).is_none_or(|value| value >= 0.9))
}
pub(crate) unsafe fn sift_r3_kc_heap_nblocks(heap: *mut HostRel) -> Result<u32, SiftError> {
    Ok(unsafe { pg::table_relation_estimate_size(heap.cast(), false)? }.0 as u32)
}
pub(crate) unsafe fn sift_r3_kc_arrlen_has_array(index: *mut HostRel) -> Result<bool, SiftError> {
    unsafe {
        let (_, q0) = index_attribute(index, 0);
        for i in 0..(q0.7 as i32) {
            if guard(|| sift_flip7_types_is_array(index_attribute(index, i64::from(i)).0))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
/// The first two columns and the name of a valid B-tree index that is not unique. Only under a guard.
unsafe fn two_key_btree(oid: u32) -> Option<(i16, i16, *const c_char)> {
    unsafe {
        let tuple = SearchSysCache1(SysCacheIdentifier::INDEXRELID, ObjectIdGetDatum(oid));
        if tuple.is_null() {
            return None;
        }
        let row = &*GETSTRUCT::<FormData_pg_index>(tuple);
        let usable = row.indisvalid && !row.indisunique && row.indnkeyatts >= 2 && get_rel_relam(oid) == BTREE_AM_OID;
        let keys = (&raw const row.indkey.values).cast::<i16>();
        let found = usable.then(|| (*keys, *keys.add(1), get_rel_name(oid).cast_const()));
        ReleaseSysCache(tuple);
        found
    }
}
pub(crate) unsafe fn sift_r3_kc_group_btree(
    heap: *mut HostRel,
    index: *mut HostRel,
    hatt: i16,
) -> Result<(u32, *const c_char), SiftError> {
    unsafe {
        let info = pg::keycols_info(index)?;
        let mut orders = Vec::<i16>::new();
        let sr = &*info.schema;
        for d in sift_pg_base::guard::opt_slice(sr.cols, sr.ncols.max(0) as usize) {
            let att = sift_r3_kc_heap_attno(index, d);
            if d.parent < 0 && att != 0 && sift_cgord_leaf_ok(info.schema, d) && sift_cgord_leaf_time(d) {
                orders.push(att);
            }
        }
        Ok(guard(|| {
            let orders = &orders;
            let found = foreach_oid(RelationGetIndexList(heap.cast())).find_map(|oid| {
                let (first, second, name) = two_key_btree(oid)?;
                let pairs = (first == hatt && orders.contains(&second)) || (second == hatt && orders.contains(&first));
                pairs.then_some((oid, name))
            });
            found.unwrap_or((0, ptr::null()))
        })?)
    }
}
pub(crate) unsafe fn sift_r3_kc_text_loc_cmp(index: *mut HostRel, attno: i16) -> Result<bool, SiftError> {
    let index: Relation = index.cast();
    Ok(guard(|| unsafe {
        let collation = (*TupleDescAttr(RelationGetDescr(index), attno as usize - 1)).attcollation;
        varstr_cmp(c"a".as_ptr(), 1, c"B".as_ptr(), 1, collation) < 0
    })?)
}
pub(crate) unsafe fn sift_r3_kc_int_range_bits(heap: *mut HostRel, hatt: i16) -> Result<(i16, f64), SiftError> {
    let heap: Relation = heap.cast();
    let attlen = unsafe { (*TupleDescAttr(RelationGetDescr(heap), hatt as usize - 1)).attlen };
    let mut bits = f64::from(attlen) * 8.0;
    if let Some((low, high)) = unsafe { ColumnStats::read(heap, hatt)? }.and_then(|stats| stats.range) {
        bits = bits.min((high as f64 - low as f64 + 2.0).log2());
    }
    Ok((attlen, bits))
}
pub(crate) unsafe fn sift_r3_kc_point_base_bytes(heap: *mut HostRel, index: *mut HostRel) -> Result<f64, SiftError> {
    unsafe {
        let info = pg::keycols_info(index)?;
        let (sr, mut bytes) = (&*info.schema, 0.4f64);
        for i in 0..info.indnatts {
            let (typid, q) = index_attribute(index, i64::from(i));
            let (hatt, attlen, attbyval, mut paths) = (q.1 as i16, q.2 as i16, q.3, 0i32);
            if typid == JSONBOID {
                for c_idx in 0..(sr.ncols.max(0) as usize) {
                    let col = &*sr.cols.add(c_idx);
                    if col.attno == (i + 1) as i16 && col.kind == 2 {
                        paths += 1;
                    }
                }
            }
            if paths > 0 {
                bytes += f64::from(paths);
                continue;
            }
            let Some((d, corr, width)) = kc_col_stats_or_none(heap, hatt)? else {
                bytes += if attlen > 0 { f64::from(attlen) } else { 16.0 };
                continue;
            };
            if attbyval && attlen > 0 && typid != FLOAT4OID && typid != FLOAT8OID {
                if corr >= 0.9 {
                    bytes += 1.5;
                } else {
                    let (_, bits) = sift_r3_kc_int_range_bits(heap, hatt)?;
                    bytes += (bits / 8.0).min(f64::from(attlen));
                }
            } else {
                let hr = sift_r3_kc_heap_rows(heap)?;
                bytes += est_col_bytes_calc(hr, attbyval, d, width).max(1.0);
            }
        }
        Ok(bytes)
    }
}
pub(crate) unsafe fn sift_r3_kc_heap_tuples_est(heap: *mut HostRel) -> Result<f64, sift_host::SiftError> {
    let c = unsafe { pg::table_relation_estimate_size(heap.cast(), true) }?;
    Ok(c.2)
}
