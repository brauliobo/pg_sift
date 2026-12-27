//! Core SQL test harness dispatcher and PG leaf helpers (`#[cfg(feature = "testing")]`),
//! replacing all 7 `core_test_*_pg.c` files plus F1 test SQL functions.

pub mod f1_dir;
pub mod f1_dir_live;
pub mod f1_store;
pub mod f1_store_ops;
pub mod gucs;
pub mod maint;
pub mod mem_leak;
pub mod par_shm;
pub mod root;
pub mod store;
pub mod store_ops_live;

use crate::f1::store::host::StoreInterrupts;
use core::ffi::{CStr, c_char, c_void};
use sift_pg_base::pg_leaf;
use std::ffi::CString;

use sift_abi::pg::{BOOLOID, INT4OID, INT8OID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

pub(crate) use crate::f1::store::host::make_sqlstate;
use crate::f1::store::host::{PG_ELEVEL_ERROR, raise_ereport};

pub(crate) type CtResult<T> = Result<T, SiftStatus>;

sift_pg_base::pg_leaf!(TestArgument, sift_test_pg_argument, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut c_void, in n1: u32, in n0: u32, out n2: u32, out b0: bool, out u0: u64, out p1: *mut c_void, out i0: i64, in i1: i64, out p2: *mut c_void, out i2: i64);

sift_pg_base::pg_leaf!(TestRelation, sift_test_pg_relation, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out n1: u32, out b0: bool, out p1: *mut c_void, out p0: *mut c_void, out i0: i64, out n2: u32, out u0: u64, out p2: *mut c_void, in p3: *mut c_void, in n3: u32, in u1: u64);

sift_pg_base::pg_leaf!(TestMaintenance, sift_test_pg_maintenance, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out i0: i64, out i1: i64, out b0: bool, out u0: u64, out u1: u64, out p0: *mut c_void, out n1: u32, out n2: u32, out n3: u32, out p1: *mut c_void, out b1: bool, out i2: i64);

sift_pg_base::pg_leaf!(TestParallel, sift_test_pg_parallel, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out p0: *mut c_void, out i0: i64, out u0: u64, out p1: *mut c_void, out p2: *mut c_void, out b0: bool, in n1: u32, out n2: u32, out n3: u32, out b1: bool);

sift_pg_base::pg_leaf!(TestMemory, sift_test_pg_memory, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, in n1: u32, in p0: *mut c_void, out p1: *mut c_void, out p2: *mut c_void, out p3: *mut c_void, out b0: bool, out u0: u64, out b1: bool, out p4: *mut c_void, in n2: u32, out u1: u64, out u2: u64, out u3: u64, out i0: i64, in i1: i64, in i2: i64, in n3: u32);

sift_pg_base::pg_leaf!(TestRoot, sift_test_pg_root, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out u0: u64, out u1: u64, out u2: u64, out u3: u64, out n1: u32, out b0: bool, out i0: i64, in i1: i64, in p1: *mut c_void, in p0: *mut c_void, out p2: *mut c_void, in i2: i64, in n2: u32, in n3: u32);

unsafe extern "C" {
    pub(crate) fn sift_core_test_guc_var(id: u32) -> *mut c_void;
    pub(crate) static mut sift_ring_test_start: u32;
    pub(crate) static mut sift_lease_block0_x_locks: [u64; 4];
}

pub(crate) fn ct_err(msg: &str, err: *mut SiftErrBuf) -> SiftStatus {
    raise_ereport(PG_ELEVEL_ERROR, 0, msg, None, None, err)
}

pub(crate) fn ct_err_code(
    sqlstate: u32,
    msg: &str,
    hint: Option<&str>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    raise_ereport(PG_ELEVEL_ERROR, sqlstate, msg, None, hint, err)
}

pub(crate) fn fc_arg(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<(u64, bool, u32)> {
    let mut a = pg_leaf!(TestArgument; p0: fcinfo, n1: idx, n0: 0);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    Ok((a.u0, a.b0, a.n2))
}

pub(crate) fn fc_i32(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<i32> {
    Ok(fc_arg(fcinfo, idx, err)?.0 as i32)
}

pub(crate) fn fc_i64(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<i64> {
    Ok(fc_arg(fcinfo, idx, err)?.0 as i64)
}

pub(crate) fn fc_oid(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<u32> {
    Ok(fc_arg(fcinfo, idx, err)?.0 as u32)
}

pub(crate) fn fc_bool(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<bool> {
    Ok(fc_arg(fcinfo, idx, err)?.0 != 0)
}

pub(crate) fn fc_fxid(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<u64> {
    let mut a = pg_leaf!(TestArgument; p0: fcinfo, n1: idx, n0: 5);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    Ok(a.u0)
}

pub(crate) fn fc_text(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<String> {
    let mut a = pg_leaf!(TestArgument; p0: fcinfo, n1: idx, n0: 1);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    // SAFETY: PG `text_to_cstring` returns a valid NUL-terminated palloc'd C string.
    let s = unsafe { CStr::from_ptr(a.p1.cast::<c_char>()) }
        .to_string_lossy()
        .into_owned();
    Ok(s)
}

pub(crate) fn fc_array_raw(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<(*const u8, usize)> {
    let mut a = pg_leaf!(TestArgument; p0: fcinfo, n1: idx, n0: 2);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    Ok((a.p1.cast(), a.i0.max(0) as usize))
}

pub(crate) fn fc_jsonb(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<*mut c_void> {
    let mut a = pg_leaf!(TestArgument; p0: fcinfo, n1: idx, n0: 4);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    Ok(a.p1)
}

pub(crate) fn text_datum(s: &str, err: *mut SiftErrBuf) -> CtResult<u64> {
    let c = CString::new(
        s.as_bytes()
            .iter()
            .copied()
            .filter(|&b| b != 0)
            .collect::<Vec<u8>>(),
    )
    .unwrap_or_default();
    let mut a = pg_leaf!(TestArgument; n0: 6, p1: c.as_ptr().cast_mut());
    crate::crt::test::checked(unsafe { a.call(err) })?;
    Ok(a.u0)
}

pub(crate) fn srf_init(fcinfo: *mut sift_abi::HostCallInfo, err: *mut SiftErrBuf) -> CtResult<()> {
    let mut a = pg_leaf!(TestArgument; p0: fcinfo, n0: 8);
    crate::crt::test::checked(unsafe { a.call(err) })
}

pub(crate) fn srf_put(
    fcinfo: *mut sift_abi::HostCallInfo,
    vals: &[u64],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> CtResult<()> {
    let mut a = pg_leaf!(TestArgument; p2: nulls.as_ptr().cast_mut(), p1: vals.as_ptr().cast_mut(), p0: fcinfo, n0: 9);
    crate::crt::test::checked(unsafe { a.call(err) })
}

pub(crate) fn res_row(
    fcinfo: *mut sift_abi::HostCallInfo,
    vals: &[u64],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> CtResult<u64> {
    let mut a = pg_leaf!(TestArgument; p2: nulls.as_ptr().cast_mut(), p1: vals.as_ptr().cast_mut(), p0: fcinfo, n0: 10);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    Ok(a.u0)
}

pub(crate) fn tuple_row(
    fcinfo: *mut sift_abi::HostCallInfo,
    vals: &[u64],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> CtResult<u64> {
    let mut a = pg_leaf!(TestArgument; p2: nulls.as_ptr().cast_mut(), p1: vals.as_ptr().cast_mut(), p0: fcinfo, n0: 11);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    Ok(a.u0)
}

pub(crate) fn make_array(
    elems: &[u64],
    elem_oid: u32,
    typlen: i64,
    typalign: u8,
    err: *mut SiftErrBuf,
) -> CtResult<u64> {
    let mut a = pg_leaf!(TestArgument; n2: elem_oid, n1: 0, n0: 12, p1: elems.as_ptr().cast_mut(), i2: i64::from(typalign), i1: typlen, i0: elems.len() as i64);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    Ok(a.u0)
}

pub(crate) fn make_i64_array(elems: &[i64], err: *mut SiftErrBuf) -> CtResult<u64> {
    let d: Vec<u64> = elems.iter().map(|&v| v as u64).collect();
    make_array(&d, INT8OID, 8, b'd', err)
}

pub(crate) fn make_bool_array(elems: &[bool], err: *mut SiftErrBuf) -> CtResult<u64> {
    let d: Vec<u64> = elems.iter().map(|&b| u64::from(b)).collect();
    make_array(&d, BOOLOID, 1, b'c', err)
}

pub(crate) fn srf_per_query_mcxt(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> CtResult<*mut c_void> {
    let mut a = pg_leaf!(TestArgument; p0: fcinfo, n0: 13);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    Ok(a.p1)
}

pub(crate) fn deconstruct_i32_arr(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<Vec<Option<i32>>> {
    let mut a =
        pg_leaf!(TestArgument; p0: fcinfo, n2: INT4OID, n1: idx, n0: 3, i1: i64::from(b'i'), i0: 4);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    let n = a.i2.max(0) as usize;
    let mut out = Vec::with_capacity(n);
    // SAFETY: PG `deconstruct_array` allocated `n` Datum + bool entries.
    unsafe {
        let dp = a.p1.cast::<u64>();
        let np = a.p2.cast::<bool>();
        for i in 0..n {
            out.push(if *np.add(i) {
                None
            } else {
                Some(*dp.add(i) as i32)
            });
        }
    }
    Ok(out)
}

pub(crate) fn deconstruct_i64_arr(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: u32,
    err: *mut SiftErrBuf,
) -> CtResult<Vec<Option<i64>>> {
    let mut a =
        pg_leaf!(TestArgument; p0: fcinfo, n2: INT8OID, n1: idx, n0: 3, i1: i64::from(b'd'), i0: 8);
    crate::crt::test::checked(unsafe { a.call(err) })?;
    let n = a.i2.max(0) as usize;
    let mut out = Vec::with_capacity(n);
    // SAFETY: PG `deconstruct_array` allocated `n` Datum + bool entries.
    unsafe {
        let dp = a.p1.cast::<u64>();
        let np = a.p2.cast::<bool>();
        for i in 0..n {
            out.push(if *np.add(i) {
                None
            } else {
                Some(*dp.add(i) as i64)
            });
        }
    }
    Ok(out)
}

#[inline]
pub(crate) fn sift_mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

pub(crate) fn pg_f1_check_int(err: *mut SiftErrBuf) -> CtResult<()> {
    let mut a = StoreInterrupts::default();
    let st = unsafe { a.call(err) };
    if st.is_ok() { Ok(()) } else { Err(st) }
}

/// Unified SQL test entrypoint dispatched from `core_test_pg.c`.
///
/// # Safety
/// `fcinfo`, `res_out`, `is_null_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_core_test_dispatch(
    id: u32,
    fcinfo: *mut sift_abi::HostCallInfo,
    res_out: *mut u64,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = match id {
            1..=12 => crate::crt::test::f1_dir::dispatch(id, fcinfo.cast(), err),
            14..=22 => crate::crt::test::f1_store::dispatch(id, fcinfo.cast(), err),
            23..=48 => crate::crt::test::maint::dispatch(id, fcinfo.cast(), err),
            49..=60 => crate::crt::test::mem_leak::dispatch(id, fcinfo.cast(), err),
            61..=76 => crate::crt::test::par_shm::dispatch(id, fcinfo.cast(), err),
            77..=95 => crate::crt::test::root::dispatch(id, fcinfo.cast(), err),
            96..=122 => crate::crt::test::store::dispatch(id, fcinfo.cast(), err),
            _ => Err(ct_err("unknown core_test dispatch id", err)),
        };
        match r {
            Ok(Some(v)) => {
                *res_out = v;
                *is_null_out = false;

                SiftStatus::Ok
            }
            Ok(None) => {
                *res_out = 0;
                *is_null_out = true;

                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// Dispatches worker entrypoints (`0=maint_pg_worker_main`, `1=morsel`, `2=par_barrier`).
pub unsafe extern "C" fn sift_rs_core_test_worker(
    which: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = match which {
        0 => crate::crt::test::maint::run_pg_worker_main(p0 as usize as u64, err),
        1 => crate::crt::test::par_shm::run_morsel_worker(p1, err),
        2 => crate::crt::test::par_shm::run_barrier_worker(p1, err),
        _ => Ok(()),
    };
    r.err().unwrap_or(SiftStatus::Ok)
}

pub unsafe extern "C" fn sift_rs_core_test_am_build(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
    res_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match crate::crt::test::f1_dir::run_test_ambuild(heap, index, info, err) {
        Ok(p) => {
            unsafe { *res_out = p };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub unsafe extern "C" fn sift_rs_core_test_am_buildempty(
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::crt::test::f1_dir::run_test_ambuildempty(index, err)
        .err()
        .unwrap_or(SiftStatus::Ok)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_core_test_cb(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    i0: i64,
    u0: u64,
) {
    match id {
        0 => crate::crt::test::par_shm::layout_probe_init_cb(p0),
        1 => crate::crt::test::mem_leak::leaked_contexts_exit_cb(),
        2 => crate::crt::test::mem_leak::log_marks_exit_cb(),
        3 => crate::crt::test::par_shm::release_test_claim_cb(u0 as i32),
        4 => crate::crt::test::mem_leak::serial_release_cb(p0),
        5 => crate::crt::test::par_shm::par_emit_cb(p0, i0 as i32, p1),
        6 => crate::crt::test::f1_dir::build_cb_push(p0, i0 as i32),
        _ => {}
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_core_test_bool_cb(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    i0: i64,
    u0: u64,
) -> bool {
    match id {
        0 => crate::crt::test::par_shm::par_fill_cb(
            p0,
            u0 as i32,
            (i0 >> 32) as u32,
            (i0 & 0xFFFF_FFFF) as u32,
            p1,
        ),
        1 => crate::crt::test::f1_store::ahead_next_cb(p0, p1.cast(), u0 as usize as *mut u64),
        _ => false,
    }
}

pub unsafe extern "C" fn sift_rs_core_test_guc_check(
    newval: *mut *mut c_char,
    extra: *mut *mut c_void,
) -> bool {
    unsafe { crate::crt::test::gucs::crash_point_check_cb(newval, extra) }
}

pub unsafe extern "C" fn sift_rs_core_test_guc_assign(
    which: u32,
    _newval: i32,
    extra: *const c_void,
) {
    unsafe { crate::crt::test::gucs::guc_assign_cb(which, extra) };
}

pub(crate) fn checked(status: SiftStatus) -> CtResult<()> {
    if status.is_ok() { Ok(()) } else { Err(status) }
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl15C([*const core::ffi::c_void; 6]);
unsafe impl Sync for SiftFnTbl15C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_15_mod: SiftFnTbl15C = SiftFnTbl15C([
    sift_rs_core_test_dispatch as *const core::ffi::c_void,
    sift_rs_core_test_worker as *const core::ffi::c_void,
    sift_rs_core_test_am_build as *const core::ffi::c_void,
    sift_rs_core_test_am_buildempty as *const core::ffi::c_void,
    sift_rs_core_test_guc_check as *const core::ffi::c_void,
    sift_rs_core_test_guc_assign as *const core::ffi::c_void,
]);
