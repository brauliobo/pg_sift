//! Tiering, TTL, drop-parts, and testing SQL entrypoints ported from `postgres/buf/tier/compact.c`.

use core::ffi::c_char;
#[cfg(feature = "testing")]
use core::ffi::c_int;
use core::ptr;

#[cfg(feature = "testing")]
use sift_abi::format::SIFT_BOUND_BYTES;
#[cfg(feature = "testing")]
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::sql_call::{Row, SqlCall};
use sift_pg_base::pg::{PgError, guard, pg_entry};
use sift_pg_sys::pg;

use crate::f2::storage::compact::core::SiftDropResult;
use crate::f2::storage::compact::runner::vac::pg_leaves::sift_rs_drop_parts_before;
use crate::storage::tier::policy::sql::{sift_rs_tier_sql_set_policy, sift_rs_tier_sql_set_ttl};

#[cfg(feature = "testing")]
use crate::f2::manifest::mf::io::sift_test_manifest_partlist_reads;
#[cfg(feature = "testing")]
use crate::storage::compact::runner::vac::pg_leaves_test::{
    sift_rs_test_f2_claim_route, sift_rs_test_f2_compact_step, sift_rs_test_f2_maint_enqueue_part,
    sift_rs_test_f2_policy, sift_rs_test_transform_log_stats,
};
#[cfg(feature = "testing")]
use crate::storage::test_sql::common_capi::{f2t_arg_bound, f2t_open_index};
#[cfg(feature = "testing")]
use crate::storage::tier::policy::sql::{
    sift_rs_tier_test_batch, sift_rs_tier_test_evict_cache, sift_rs_tier_test_plan_ranges,
    sift_rs_tier_test_point_pages, sift_rs_tier_test_ref_info,
};

#[cfg(feature = "testing")]
use super::tier_pg::rel_must_exist;

fn require_arg(call: &SqlCall<'_>, idx: usize, name: &str) -> Result<pg::Datum, PgError> {
    call.arg::<i64>(idx).map(|v| v as pg::Datum).ok_or_else(|| {
        PgError::from(sift_host::SiftError::host_sqlstate(
            pg::ERRCODE_NULL_VALUE_NOT_ALLOWED as u32,
            format!("{name} must not be null"),
        ))
    })
}

unsafe fn text_datum_to_cstr(d: pg::Datum) -> Result<*mut c_char, PgError> {
    // SAFETY: `d` is a non-null PostgreSQL `text` datum.
    guard(|| unsafe { pg::text_to_cstring(pg::pg_detoast_datum_packed(d as *mut pg::varlena)) })
}

#[pg_entry(sql)]
pub fn sift_set_tier_policy(call: SqlCall<'_>) -> Result<bool, PgError> {
    let relid = require_arg(&call, 0, "rel")? as u32;
    let uri_raw = unsafe { text_datum_to_cstr(require_arg(&call, 1, "uri")?)? };
    let move_after_raw = require_arg(&call, 2, "move_after")? as *const pg::Interval;
    let ep_raw = match call.arg::<i64>(3) {
        None => ptr::null_mut(),
        Some(v) => unsafe { text_datum_to_cstr(v as pg::Datum)? },
    };
    // SAFETY: non-null text/interval pointers live in the current call's memory context.
    unsafe {
        Ok(sift_rs_tier_sql_set_policy(
            relid,
            PgRef::from_raw(uri_raw),
            move_after_raw.as_ref(),
            PgRef::from_raw(ep_raw),
        ))
    }
}

#[pg_entry(sql)]
pub fn sift_set_ttl(call: SqlCall<'_>) -> Result<bool, PgError> {
    let relid = require_arg(&call, 0, "rel")? as u32;
    let col_raw = unsafe { text_datum_to_cstr(require_arg(&call, 1, "col")?)? };
    let ret_arg = call.arg::<i64>(2);
    let clear = ret_arg.is_none();
    let ret_raw = ret_arg.map_or(ptr::null(), |v| v as *const pg::Interval);
    // SAFETY: `col_raw` and optional `ret_raw` live in the current call's memory context.
    unsafe { Ok(sift_rs_tier_sql_set_ttl(relid, PgRef::from_raw(col_raw), clear, ret_raw.as_ref())) }
}

#[pg_entry(sql)]
pub fn sift_drop_parts_before(call: SqlCall<'_>) -> Result<Row, PgError> {
    let relid = require_arg(&call, 0, "rel")? as u32;
    let cutoff = require_arg(&call, 1, "cutoff")? as i64;
    let col_raw = match call.arg::<i64>(2) {
        None => ptr::null_mut(),
        Some(v) => unsafe { text_datum_to_cstr(v as pg::Datum)? },
    };
    let mut r = SiftDropResult::default();
    // SAFETY: `col_raw` is null or a valid C string; `r` is a valid output struct.
    unsafe { sift_rs_drop_parts_before(relid, cutoff, col_raw, &mut r) };
    let vals: [u64; 5] = [
        r.parts_dropped as i64 as u64,
        r.rows_dropped as u64,
        r.bytes_reclaimed as u64,
        r.parts_partial as i64 as u64,
        r.parts_unsettled as i64 as u64,
    ];
    let nulls = [false; 5];
    call.row(vals, nulls).map_err(PgError::from)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tier_evict_cache(call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_rs_tier_test_evict_cache(call.value::<u32>(0)))
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tier_batch(call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_rs_tier_test_batch(call.value::<u32>(0), call.value::<bool>(1)))
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tier_point_pages(call: SqlCall<'_>) -> Result<i32, PgError> {
    Ok(sift_rs_tier_test_point_pages(call.value::<u32>(0), call.value::<i64>(1) as u64))
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tier_ref_info(call: SqlCall<'_>) -> Result<u64, PgError> {
    let s = sift_rs_tier_test_ref_info(call.value::<u32>(0), call.value::<i64>(1) as u64);
    // SAFETY: `s` is a valid NUL-terminated C string returned by `sift_rs_tier_test_ref_info`.
    guard(|| unsafe { pg::cstring_to_text(s) as u64 })
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_partlist_reads(_call: SqlCall<'_>) -> Result<i64, PgError> {
    // SAFETY: single-backend test counter.
    Ok(unsafe { sift_test_manifest_partlist_reads as i64 })
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tier_plan_ranges(call: SqlCall<'_>) -> Result<u64, PgError> {
    let d0 = call.value::<i64>(0) as *mut pg::varlena;
    let d1 = call.value::<i64>(1) as *mut pg::varlena;
    let (od, ld, no) = guard(|| unsafe {
        let mut od: *mut pg::Datum = ptr::null_mut();
        let mut ld: *mut pg::Datum = ptr::null_mut();
        let mut no: c_int = 0;
        let mut nl: c_int = 0;
        let a0 = pg::pg_detoast_datum(d0).cast::<pg::ArrayType>();
        let a1 = pg::pg_detoast_datum(d1).cast::<pg::ArrayType>();
        pg::deconstruct_array(a0, pg::INT8OID, 8, true, b'd' as c_char, &mut od, ptr::null_mut(), &mut no);
        pg::deconstruct_array(a1, pg::INT8OID, 8, true, b'd' as c_char, &mut ld, ptr::null_mut(), &mut nl);
        if no != nl {
            return Err(SiftError::invariant("sift: offs and lens length mismatch"));
        }
        Ok((od, ld, no))
    })??;
    // SAFETY: `od` and `ld` are arrays of `no` 64-bit datums in the current memory context.
    let s = unsafe { sift_rs_tier_test_plan_ranges(PgRef::from_raw(od.cast()), PgRef::from_raw(ld.cast()), no) };
    // SAFETY: `s` is a valid C string.
    guard(|| unsafe { pg::cstring_to_text(s) as u64 })
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_transform_log_stats(call: SqlCall<'_>) -> Result<u64, PgError> {
    let relid = match call.arg::<u32>(0) {
        None => pg::InvalidOid,
        Some(oid) => guard(|| unsafe { rel_must_exist(oid) })?,
    };
    let reset = call.value::<bool>(1);
    let mut buf = [0 as c_char; 128];
    // SAFETY: `buf` is a live 128-byte buffer.
    unsafe { sift_rs_test_transform_log_stats(relid, reset, PgRef::from_raw(buf.as_mut_ptr()), buf.len()) };
    // SAFETY: `buf` is NUL-terminated.
    guard(|| unsafe { pg::cstring_to_text(buf.as_ptr()) as u64 })
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_policy(call: SqlCall<'_>) -> Result<i32, PgError> {
    // SAFETY: opens the index, runs policy test, and closes the relation.
    let call_mut = ptr::from_ref(call.host_call()).cast_mut();
    let rel = unsafe { f2t_open_index(&mut *call_mut, pg::AccessShareLock as pg::LOCKMODE) };
    let relid = unsafe { (*rel.cast::<pg::RelationData>()).rd_id };
    let n = sift_rs_test_f2_policy(unsafe { rel.as_ref() }, relid, call.value::<i32>(1), call.value::<bool>(2));
    guard(|| unsafe { pg::relation_close(rel.cast(), pg::AccessShareLock as pg::LOCKMODE) })?;
    Ok(n)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_maint_enqueue_part(call: SqlCall<'_>) -> Result<u64, PgError> {
    // SAFETY: opens the index, extracts key bound, and enqueues the part.
    let call_mut = ptr::from_ref(call.host_call()).cast_mut();
    let rel = unsafe { f2t_open_index(&mut *call_mut, pg::AccessShareLock as pg::LOCKMODE) };
    let mut key_lo = [0u8; SIFT_BOUND_BYTES];
    let _ = f2t_arg_bound(unsafe { call_mut.as_mut() }, 3, Some(&mut key_lo));
    let relid = unsafe { (*rel.cast::<pg::RelationData>()).rd_id };
    let db = unsafe { pg::MyDatabaseId };
    let s = sift_rs_test_f2_maint_enqueue_part(
        unsafe { rel.as_ref() },
        db,
        relid,
        call.value::<i32>(1),
        call.value::<i64>(2) as u64,
        Some(&key_lo),
        call.value::<i32>(4),
    );
    // SAFETY: `s` is a valid C string.
    guard(|| unsafe { pg::cstring_to_text(s) as u64 })
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_claim_route(call: SqlCall<'_>) -> Result<u64, PgError> {
    // SAFETY: opens the index, claims route, closes relation, and returns 3-element int8[].
    let call_mut = ptr::from_ref(call.host_call()).cast_mut();
    let rel = unsafe { f2t_open_index(&mut *call_mut, pg::ShareUpdateExclusiveLock as pg::LOCKMODE) };
    let mut key_lo = [0u8; SIFT_BOUND_BYTES];
    let _ = f2t_arg_bound(unsafe { call_mut.as_mut() }, 3, Some(&mut key_lo));
    let mut res = [0i64; 3];
    let relid = unsafe { (*rel.cast::<pg::RelationData>()).rd_id };
    let db = unsafe { pg::MyDatabaseId };
    sift_rs_test_f2_claim_route(
        unsafe { rel.as_ref() },
        db,
        relid,
        call.value::<i32>(1),
        call.value::<i64>(2) as u64,
        Some(&key_lo),
        Some(&mut res),
    );
    guard(|| unsafe {
        pg::relation_close(rel.cast(), pg::NoLock as pg::LOCKMODE);
        let mut out: [pg::Datum; 3] = [res[0] as pg::Datum, res[1] as pg::Datum, res[2] as pg::Datum];
        pg::construct_array_builtin(out.as_mut_ptr(), 3, pg::INT8OID) as u64
    })
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_compact_step(call: SqlCall<'_>) -> Result<u64, PgError> {
    let relid = guard(|| unsafe { rel_must_exist(call.value::<u32>(0)) })?;
    let rel = guard(|| unsafe {
        pg::relation_open(relid, pg::ShareUpdateExclusiveLock as pg::LOCKMODE).cast::<sift_abi::HostRel>()
    })?;
    let db = unsafe { pg::MyDatabaseId };
    let name = sift_rs_test_f2_compact_step(
        unsafe { rel.as_ref() },
        db,
        relid,
        call.value::<i64>(1) as u64,
        call.value::<i32>(2),
    );
    guard(|| unsafe {
        pg::relation_close(rel.cast(), pg::ShareUpdateExclusiveLock as pg::LOCKMODE);
        pg::cstring_to_text(name) as u64
    })
}
