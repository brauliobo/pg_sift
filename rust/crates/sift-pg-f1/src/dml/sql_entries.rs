//! F1 table SQL entrypoints and parallel load workers ported from `postgres/am/table/dml.c`.

use core::ffi::c_void;
use sift_abi::HostCallInfo;
use sift_pg_base::pg::{PgError, SqlCall, pg_entry};
#[cfg(feature = "testing")]
use sift_pg_sys::pg as pg_sys;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_bitmap_no_visible: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_bitmap_bulk_rows: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(50);

#[inline]
fn fc_ref<'a>(call: &'a SqlCall<'a>) -> &'a HostCallInfo {
    call.host()
}

#[pg_entry(sql)]
pub fn sift_table_verify(call: SqlCall<'_>) -> Result<i64, PgError> {
    let oid = call.value::<u32>(0);
    Ok(crate::dml::aux_bulk::sift_table_verify_rs(oid))
}

#[pg_entry(sql)]
pub fn sift_table_segments(call: SqlCall<'_>) -> Result<u64, PgError> {
    let oid = call.value::<u32>(0);
    crate::dml::aux_bulk::sift_table_segments_rs(fc_ref(&call), oid);
    Ok(0)
}

#[pg_entry(sql)]
pub fn sift_table_space(call: SqlCall<'_>) -> Result<u64, PgError> {
    let oid = call.value::<u32>(0);
    Ok(crate::dml::aux_bulk::sift_table_space_rs(fc_ref(&call), oid) as u64)
}

#[pg_entry(sql)]
pub fn sift_table_layouts(call: SqlCall<'_>) -> Result<u64, PgError> {
    let oid = call.value::<u32>(0);
    crate::dml::aux_bulk::sift_table_layouts_rs(fc_ref(&call), oid);
    Ok(0)
}

#[pg_entry(sql)]
pub fn sift_table_maintain(call: SqlCall<'_>) -> Result<u64, PgError> {
    let oid = call.value::<u32>(0);
    Ok(crate::dml::aux_bulk::sift_table_maintain_rs(fc_ref(&call), oid) as u64)
}

#[pg_entry(sql)]
pub fn sift_table_paths_check(call: SqlCall<'_>) -> Result<(), PgError> {
    crate::dml::seg_layout::sift_table_paths_check_rs(fc_ref(&call));
    Ok(())
}

#[pg_entry(sql)]
pub fn sift_table_ddl_check(call: SqlCall<'_>) -> Result<Option<u64>, PgError> {
    crate::dml::seg_layout::sift_table_ddl_check_rs(fc_ref(&call));
    Ok(None)
}

#[unsafe(export_name = "sift.export.sift_tbl_load_worker")]
#[used]
static EXPORT_SIFT_TBL_LOAD_WORKER: u8 = 0;

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_tbl_load_worker(seg: *mut c_void, toc: *mut c_void) {
    unsafe {
        crate::dml::load_exec::sift_tbl_load_worker_rs(
            seg.cast::<sift_abi::handles::DsmSegment>().as_ref(),
            toc.cast::<crate::dml::load_ring::F1WorkerToc>().as_ref(),
        );
    }
}

#[unsafe(export_name = "sift.export.sift_tbl_load_ring_worker")]
#[used]
static EXPORT_SIFT_TBL_LOAD_RING_WORKER: u8 = 0;

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_tbl_load_ring_worker(seg: *mut c_void, toc: *mut c_void) {
    unsafe {
        crate::dml::load_exec::sift_tbl_load_ring_worker_rs(
            seg.cast::<sift_abi::handles::DsmSegment>().as_ref(),
            toc.cast::<crate::dml::load_ring::F1WorkerToc>().as_ref(),
        );
    }
}

#[cfg(feature = "testing")]
fn test_sql_i64(w: i32, call: &SqlCall<'_>, o: u32, a0: i32, a1: i32) -> i64 {
    let mut r = core::mem::MaybeUninit::new(0i64);
    crate::dml::am_slot::sift_test_tbl_sql_dispatch(w, call.host(), o, a0, a1, Some(&mut r), None);
    unsafe { r.assume_init() }
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tbl_bulk_refusal(call: SqlCall<'_>) -> Result<Option<u64>, PgError> {
    let oid = call.value::<u32>(0);
    let mut why = core::mem::MaybeUninit::new(None);
    crate::dml::am_slot::sift_test_tbl_sql_dispatch(0, call.host(), oid, 0, 0, None, Some(&mut why));
    let Some(why) = (unsafe { why.assume_init() }) else {
        return Ok(None);
    };
    Ok(Some(sift_pg_base::pg::guard(|| unsafe { pg_sys::cstring_to_text(why.as_ptr().cast()) })? as u64))
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tbl_hold_maint(call: SqlCall<'_>) -> Result<(), PgError> {
    let _ = test_sql_i64(1, &call, call.value::<u32>(0), 0, 0);
    Ok(())
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tbl_promote_held(call: SqlCall<'_>) -> Result<(), PgError> {
    let _ = test_sql_i64(2, &call, call.value::<u32>(0), 0, 0);
    Ok(())
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tbl_cube_damage(call: SqlCall<'_>) -> Result<u64, PgError> {
    Ok(test_sql_i64(3, &call, call.value::<u32>(0), call.value::<i32>(1), 0) as u64)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tbl_cal_grains(call: SqlCall<'_>) -> Result<u64, PgError> {
    Ok(test_sql_i64(4, &call, call.value::<u32>(0), 0, 0) as u64)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tbl_preagg_bytes(call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(test_sql_i64(5, &call, call.value::<u32>(0), 0, 0))
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tbl_tagged(call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(test_sql_i64(6, &call, call.value::<u32>(0), 0, 0))
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tbl_hot_probes(call: SqlCall<'_>) -> Result<i64, PgError> {
    let reset = call.value::<bool>(0);
    let v = if reset {
        crate::tomb::tomb::sift_tomb_hot_probes.swap(0, core::sync::atomic::Ordering::Relaxed)
    } else {
        crate::tomb::tomb::sift_tomb_hot_probes.load(core::sync::atomic::Ordering::Relaxed)
    };
    Ok(v as i64)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_tbl_ovf_piece(call: SqlCall<'_>) -> Result<i32, PgError> {
    Ok(test_sql_i64(7, &call, 0, call.value::<i32>(0), call.value::<i32>(1)) as i32)
}
