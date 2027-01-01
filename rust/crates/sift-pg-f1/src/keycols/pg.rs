use crate::keycols::gorder_point::GORD_AUTO_ROWS;
use crate::leaf::helpers::index_attribute;
use crate::leaf::pg;
use crate::table::col::api::SiftColDef;
use crate::table::col::gorder::meta::{sift_cgord_leaf_ok, sift_cgord_leaf_time};
use core::ffi::CStr;
use core::ops::Deref;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftColSample;
use sift_pg_base::cstr::cstr_lossy;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::pg::externs::sift_catalog_write_ok;
use sift_pg_base::pg::{ColumnStats, LockMode, OpenRel, RelFields, guard};
use sift_pg_col::types::sift_flip7_types_is_array;
use sift_pg_sys::pg::{
    ActiveSnapshotSet, BTREE_AM_OID, CommandCounterIncrement, ConditionalLockRelationOid, FormData_pg_index, GETSTRUCT,
    GetTransactionSnapshot, ObjectIdGetDatum, PopActiveSnapshot, PushActiveSnapshot, ReindexIsProcessingHeap,
    ReindexIsProcessingIndex, Relation, RelationGetDescr, RelationGetIndexList, RelationGetRelationName,
    ReleaseSysCache, SPI_OK_CONNECT, SPI_connect, SPI_execute, SPI_finish, SearchSysCache1, ShareUpdateExclusiveLock,
    SysCacheIdentifier, TupleDescAttr, foreach_oid, get_attname, get_namespace_name, get_rel_name, get_rel_relam,
    quote_identifier, varstr_cmp,
};
use std::ffi::CString;
const SIFT_COL_AUTO_PATHS_SAMPLE: i64 = 2000;
use sift_abi::pg::{DATEOID, FLOAT4OID, FLOAT8OID, JSONBOID, TIMESTAMPOID, TIMESTAMPTZOID};
pub(crate) unsafe fn sift_r3_kc_leaf_name(index: &sift_abi::HostRel, attno: i16) -> &str {
    unsafe { cstr_or_empty(pg::attname(index, attno).as_ptr()) }
}
pub(crate) unsafe fn sift_r3_kc_heap_attno(index: &sift_abi::HostRel, d: &SiftColDef) -> i16 {
    unsafe { pg::attno(ptr::from_ref(d).cast(), index.as_ptr().cast()) as i64 as i16 }
}
pub(crate) unsafe fn sift_r3_kc_attr_type(index: &sift_abi::HostRel, attno: i16) -> u32 {
    unsafe {
        sift_pg_base::sys::pg_att_type(sift_pg_base::sys::pg_tupdesc_full_attr(
            sift_pg_base::sys::pg_relation_desc(index.as_ptr().cast()),
            (attno - 1) as usize,
        )) as u32
    }
}
pub(crate) unsafe fn sift_r3_kc_is_fk(heap: &HostRel, hatt: i16) -> Result<bool, sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_col::am::connection_api::sift_attr_is_fk(heap.as_ptr(), hatt)) }
}
pub(crate) unsafe fn sift_r3_kc_is_unique(heap: &HostRel, hatt: i16) -> Result<bool, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| sift_pg_col::am::connection_api::sift_attr_is_unique(heap.as_ptr(), hatt))
    }
}
unsafe fn sampled_density(heap: &HostRel, nblocks: u32) -> Result<f64, SiftError> {
    unsafe {
        let strat = pg::bulk_strategy()?;
        let step = (nblocks / 32).max(1) as usize;
        let (mut rows, mut pages) = (0.0f64, 0u32);
        let res = (|| -> Result<(), SiftError> {
            for blkno in (0..nblocks).step_by(step).take(32) {
                rows += pg::run(|eb| pg::raw::count_page_rows(heap.as_ptr(), u64::from(blkno), strat, eb))? as f64;
                pages += 1;
            }
            Ok(())
        })();
        pg::release_strategy(strat);
        res?;
        Ok(if pages > 0 { rows / f64::from(pages) } else { 0.0 })
    }
}
pub(crate) unsafe fn sift_r3_kc_heap_rows(heap: &HostRel) -> Result<f64, SiftError> {
    unsafe {
        let c = pg::table_relation_estimate_size(heap.as_ptr().cast(), false)?;
        let nblocks = c.0 as u32;
        Ok(if c.1 { f64::from(nblocks) * sampled_density(heap, nblocks)? } else { c.2 })
    }
}
unsafe fn column_stats(heap: &HostRel, hatt: i16) -> Result<Option<ColumnStats>, SiftError> {
    Ok(unsafe { ColumnStats::read(heap.as_ptr().cast(), hatt) }?)
}
/// The number of distinct values, the correlation and the width of a column.
pub(crate) unsafe fn sift_r3_kc_col_stats(heap: &HostRel, hatt: i16) -> Result<Option<(f64, f64, i32)>, SiftError> {
    let Some(stats) = (unsafe { column_stats(heap, hatt)? }) else { return Ok(None) };
    let distinct =
        if stats.distinct < 0.0 { -stats.distinct * unsafe { sift_r3_kc_heap_rows(heap)? } } else { stats.distinct };
    Ok(Some((distinct, stats.correlation.unwrap_or(1.0), stats.width)))
}
pub(crate) unsafe fn sift_r3_kc_col_nullfrac(heap: &HostRel, hatt: i16) -> Result<f64, SiftError> {
    Ok(unsafe { column_stats(heap, hatt)? }.map_or(0.0, |stats| stats.null_fraction))
}
fn est_col_bytes_calc(heap_rows: f64, attbyval: bool, d: f64, width: i32) -> f64 {
    let w = f64::from(width);
    let var_part = if attbyval { 0.0 } else { w * d / heap_rows.max(1.0) };
    w.min(d.max(2.0).log2() / 8.0 + var_part)
}
unsafe fn kc_col_stats_or_none(heap: &HostRel, hatt: i16) -> Result<Option<(f64, f64, i32)>, SiftError> {
    if hatt != 0 { unsafe { sift_r3_kc_col_stats(heap, hatt) } } else { Ok(None) }
}
pub(crate) unsafe fn sift_r3_kc_est_index_bytes(heap: &HostRel, index: &HostRel) -> Result<f64, SiftError> {
    unsafe {
        let info = pg::keycols_info(index.as_ptr())?;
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
unsafe fn can_analyze(heap: &HostRel, index: &HostRel, hatt: i16) -> Result<bool, SiftError> {
    let table: Relation = heap.as_ptr().cast();
    let index: Relation = index.as_ptr().cast();
    Ok(guard(|| unsafe {
        sift_catalog_write_ok() && !ReindexIsProcessingIndex((*index).rd_id) && !ReindexIsProcessingHeap((*table).rd_id)
    })? && unsafe { column_stats(heap, hatt)? }.is_none())
}
enum CatalogName {
    Namespace,
    Table,
    Attribute(i16),
}
unsafe fn quoted(heap: &HostRel, part: CatalogName) -> Result<String, SiftError> {
    let table: Relation = heap.as_ptr().cast();
    let name = guard(|| unsafe {
        let name = match part {
            CatalogName::Namespace => get_namespace_name((*(*table).rd_rel).relnamespace).cast_const(),
            CatalogName::Table => RelationGetRelationName(table),
            CatalogName::Attribute(att) => get_attname((*table).rd_id, att, false).cast_const(),
        };
        if name.is_null() { name } else { quote_identifier(name) }
    })?;
    if name.is_null() {
        return Err(SiftError::invariant("the catalog has no name for an open table"));
    }
    // SAFETY: the catalog names end in a zero byte.
    Ok(unsafe { cstr_lossy(name) }.into_owned())
}
pub(crate) unsafe fn sift_r3_kc_analyze_if_unknown(heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let (_, q) = index_attribute(index, 0);
        let (hatt0, indnatts) = (q.1 as i16, q.6 as i32);
        if hatt0 == 0 || !can_analyze(heap, index, hatt0)? || sift_r3_kc_heap_rows(heap)? < GORD_AUTO_ROWS {
            return Ok(());
        }
        let ns = quoted(heap, CatalogName::Namespace)?;
        let rel = quoted(heap, CatalogName::Table)?;
        let mut cmd = format!("ANALYZE {ns}.{rel} (");
        let mut sep = "";
        for i in 0..indnatts {
            let (_, qi) = index_attribute(index, i64::from(i));
            let att = qi.1 as i16;
            if att == 0 {
                continue;
            }
            let aname = quoted(heap, CatalogName::Attribute(att))?;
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
#[inline]
pub(crate) fn sift_r3_kc_is_time_oid(ty: u32) -> bool {
    ty == DATEOID || ty == TIMESTAMPOID || ty == TIMESTAMPTZOID
}
pub(crate) unsafe fn sift_r3_kc_try_lock_heap(index: &HostRel) -> Result<bool, sift_host::SiftError> {
    let index: Relation = index.as_ptr().cast();
    Ok(guard(|| unsafe { ConditionalLockRelationOid((*(*index).rd_index).indrelid, ShareUpdateExclusiveLock) })?)
}
struct PushedSnapshot;
impl Drop for PushedSnapshot {
    fn drop(&mut self) {
        // SAFETY: this value stands for the one snapshot that `KcHeap::open` pushed.
        unsafe { PopActiveSnapshot() }
    }
}
/// The table of an index, closed on drop with its lock kept. `_pushed` comes first: it is popped before the close.
pub(crate) struct KcHeap {
    _pushed: Option<PushedSnapshot>,
    rel: OpenRel,
}
impl KcHeap {
    pub(crate) fn open(index: &HostRel, push_snap: bool) -> Result<Self, SiftError> {
        let table = index.index().ok_or_else(|| SiftError::invariant("sift: the relation is not an index"))?.table;
        let rel = OpenRel::<HostRel>::open(table, LockMode::ACCESS_SHARE)?.locked_to_commit();
        // SAFETY: the transaction snapshot is valid, and what is pushed here is popped by the drop.
        let pushed = guard(|| unsafe {
            (push_snap && !ActiveSnapshotSet()).then(|| {
                PushActiveSnapshot(GetTransactionSnapshot());
                PushedSnapshot
            })
        })?;
        Ok(Self { _pushed: pushed, rel })
    }
}
impl Deref for KcHeap {
    type Target = HostRel;
    fn deref(&self) -> &HostRel {
        &self.rel
    }
}
pub(crate) unsafe fn sift_r3_kc_auto_paths_jsonb(
    heap: &HostRel,
    index: &HostRel,
    sample: Option<&CSiftColSample>,
) -> Result<Vec<u8>, SiftError> {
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
            let name = NonNull::new(q.4).ok_or_else(|| SiftError::invariant("index column without a name"))?;
            let (text, nc, ng) = sift_pg_col::names::suggest_spec_try(
                heap,
                hatt,
                CStr::from_ptr(name.as_ptr().cast()),
                SIFT_COL_AUTO_PATHS_SAMPLE as i32,
                (ncols, ngroups),
                sample.map(|s| &*ptr::from_ref(s).cast()),
            )?;
            (ncols, ngroups) = (nc, ng);
            if !text.is_empty() {
                let one = text.as_bytes();
                let sep_len = if spec.is_empty() { 0 } else { 2 };
                if spec.len() + sep_len + one.len() <= super::SIFT_SHRED_MAX_SPEC_BYTES {
                    if sep_len > 0 {
                        spec.extend_from_slice(b", ");
                    }
                    spec.extend_from_slice(one);
                }
            }
        }
        Ok(spec)
    }
}
pub(crate) unsafe fn sift_r3_kc_unique_corr(heap: &HostRel, hatt: i16) -> Result<bool, SiftError> {
    Ok(unsafe { column_stats(heap, hatt)? }.and_then(|stats| stats.correlation).is_none_or(|value| value >= 0.9))
}
pub(crate) unsafe fn sift_r3_kc_heap_nblocks(heap: &HostRel) -> Result<u32, SiftError> {
    Ok(unsafe { pg::table_relation_estimate_size(heap.as_ptr().cast(), false)? }.0 as u32)
}
pub(crate) unsafe fn sift_r3_kc_arrlen_has_array(index: &HostRel) -> Result<bool, SiftError> {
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
/// The first two columns of a valid B-tree index that is not unique. Only under a guard.
unsafe fn two_key_btree(oid: u32) -> Option<(i16, i16)> {
    unsafe {
        let tuple = SearchSysCache1(SysCacheIdentifier::INDEXRELID, ObjectIdGetDatum(oid));
        if tuple.is_null() {
            return None;
        }
        let row = &*GETSTRUCT::<FormData_pg_index>(tuple);
        let usable = row.indisvalid && !row.indisunique && row.indnkeyatts >= 2 && get_rel_relam(oid) == BTREE_AM_OID;
        let keys = (&raw const row.indkey.values).cast::<i16>();
        let found = usable.then(|| (*keys, *keys.add(1)));
        ReleaseSysCache(tuple);
        found
    }
}
pub(crate) unsafe fn sift_r3_kc_group_btree(
    heap: &HostRel,
    index: &HostRel,
    hatt: i16,
) -> Result<Option<String>, SiftError> {
    unsafe {
        let info = pg::keycols_info(index.as_ptr())?;
        let mut orders = Vec::<i16>::new();
        let sr = &*info.schema;
        for d in sr.cols() {
            let att = sift_r3_kc_heap_attno(index, d);
            if d.parent < 0 && att != 0 && sift_cgord_leaf_ok(info.schema, d) && sift_cgord_leaf_time(d) {
                orders.push(att);
            }
        }
        let name = guard(|| {
            let orders = &orders;
            foreach_oid(RelationGetIndexList(heap.as_ptr().cast())).find_map(|oid| {
                let (first, second) = two_key_btree(oid)?;
                let pairs = (first == hatt && orders.contains(&second)) || (second == hatt && orders.contains(&first));
                pairs.then(|| get_rel_name(oid))
            })
        })?;
        Ok(name.map(|p| cstr_or_empty(p).to_owned()))
    }
}
pub(crate) unsafe fn sift_r3_kc_text_loc_cmp(index: &HostRel, attno: i16) -> Result<bool, SiftError> {
    let index: Relation = index.as_ptr().cast();
    Ok(guard(|| unsafe {
        let collation = (*TupleDescAttr(RelationGetDescr(index), attno as usize - 1)).attcollation;
        varstr_cmp(c"a".as_ptr(), 1, c"B".as_ptr(), 1, collation) < 0
    })?)
}
pub(crate) unsafe fn sift_r3_kc_int_range_bits(heap: &HostRel, hatt: i16) -> Result<(i16, f64), SiftError> {
    let attlen = unsafe { (*TupleDescAttr(RelationGetDescr(heap.as_ptr().cast()), hatt as usize - 1)).attlen };
    let mut bits = f64::from(attlen) * 8.0;
    if let Some((low, high)) = unsafe { column_stats(heap, hatt)? }.and_then(|stats| stats.range) {
        bits = bits.min((high as f64 - low as f64 + 2.0).log2());
    }
    Ok((attlen, bits))
}
pub(crate) unsafe fn sift_r3_kc_point_base_bytes(heap: &HostRel, index: &HostRel) -> Result<f64, SiftError> {
    unsafe {
        let info = pg::keycols_info(index.as_ptr())?;
        let (sr, mut bytes) = (&*info.schema, 0.4f64);
        for i in 0..info.indnatts {
            let (typid, q) = index_attribute(index, i64::from(i));
            let (hatt, attlen, attbyval, mut paths) = (q.1 as i16, q.2 as i16, q.3, 0i32);
            if typid == JSONBOID {
                for c_idx in 0..(sr.ncols()) {
                    let col = &sr.cols()[c_idx];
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
pub(crate) unsafe fn sift_r3_kc_heap_tuples_est(heap: &HostRel) -> Result<f64, sift_host::SiftError> {
    let c = unsafe { pg::table_relation_estimate_size(heap.as_ptr().cast(), true) }?;
    Ok(c.2)
}
