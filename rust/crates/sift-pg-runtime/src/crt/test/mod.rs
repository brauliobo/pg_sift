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
use crate::crt::test;
use crate::f1::store::host::PG_ELEVEL_ERROR;
pub(crate) use crate::f1::store::host::make_sqlstate;
pub(crate) use crate::f1::store::host::try_raise_ereport as ct_ereport;
use core::ffi::{c_char, c_void};
use core::ptr::NonNull;
use sift_abi::pg::{BOOLOID, INT4OID, INT8OID};
use sift_abi::{HostCallInfo, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, write_error};
use sift_pg_base::pg::{McxtOps, McxtRef, check_interrupts, pg_try_call, server};
use sift_pg_base::pg_leaf;
pub(crate) type CtResult<T> = Result<T, SiftError>;
macro_rules! local_test_leaf {
    ($name:ident, $runner:path, $($field:ident: $ty:ty),* $(,)?) => {
        #[derive(Debug, Default, Copy, Clone)]
        pub struct $name {
            $(pub $field: $ty,)*
        }
        impl $name {
            #[inline]
            pub fn try_call(&mut self) -> Result<(), SiftError> {
                $runner(self)
            }
            #[inline]
            pub fn try_run(mut self) -> Result<Self, SiftError> {
                $runner(&mut self)?;
                Ok(self)
            }
            #[inline]
            pub unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
                // SAFETY: caller provides a valid `SiftErrBuf` pointer.
                unsafe { sift_pg_base::guard::run_ffi(err, || $runner(self)) }
            }
            #[inline]
            pub unsafe fn with_status(mut self, err: *mut SiftErrBuf) -> (SiftStatus, Self) {
                // SAFETY: caller provides a valid `SiftErrBuf` pointer.
                (unsafe { self.call(err) }, self)
            }
        }
    };
}
local_test_leaf!(TestArgument, crate::test::agg::run_test_argument, p0: *mut c_void, n1: u32, n0: u32, n2: u32, b0: bool, u0: u64, p1: *mut c_void, i0: i64, i1: i64, p2: *mut c_void, i2: i64);
local_test_leaf!(TestRelation, crate::test::agg::run_test_relation, n0: u32, n1: u32, b0: bool, p1: *mut c_void, p0: *mut c_void, i0: i64, n2: u32, u0: u64, p2: *mut c_void, p3: *mut c_void, n3: u32, u1: u64);
local_test_leaf!(TestMaintenance, crate::test::agg::run_test_maintenance, n0: u32, i0: i64, i1: i64, b0: bool, u0: u64, u1: u64, p0: *mut c_void, n1: u32, n2: u32, n3: u32, p1: *mut c_void, b1: bool, i2: i64);
local_test_leaf!(TestParallel, crate::test::agg::run_test_parallel, n0: u32, p0: *mut c_void, i0: i64, u0: u64, p1: *mut c_void, p2: *mut c_void, b0: bool, n1: u32, n2: u32, n3: u32, b1: bool);
sift_pg_base::pg_leaf!(TestMemory, sift_test_pg_memory, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, in n1: u32, in p0: *mut c_void, out p1: *mut c_void, out p2: *mut c_void, out p3: *mut c_void, out b0: bool, out u0: u64, out b1: bool, out p4: *mut c_void, in n2: u32, out u1: u64, out u2: u64, out u3: u64, out i0: i64, in i1: i64, in i2: i64, in n3: u32);
sift_pg_base::pg_leaf!(TestRoot, sift_test_pg_root, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out u0: u64, out u1: u64, out u2: u64, out u3: u64, out n1: u32, out b0: bool, out i0: i64, in i1: i64, in p1: *mut c_void, in p0: *mut c_void, out p2: *mut c_void, in i2: i64, in n2: u32, in n3: u32);
unsafe extern "C" {
    pub(crate) fn sift_core_test_guc_var(id: u32) -> *mut c_void;
    pub(crate) static mut sift_ring_test_start: u32;
    pub(crate) static mut sift_lease_block0_x_locks: [u64; 4];
}
#[inline]
pub(crate) fn test_guc_set_bool(id: u32, v: bool) {
    // SAFETY: caller passes a boolean test GUC id registered in C.
    unsafe { *sift_core_test_guc_var(id).cast::<bool>() = v };
}
#[inline]
pub(crate) fn test_guc_i32(id: u32) -> i32 {
    // SAFETY: caller passes an i32 test GUC id registered in C.
    unsafe { sift_core_test_guc_var(id).cast::<i32>().read_unaligned() }
}
/// Runs a pointer-free `TestMaintenance` test leaf op.
pub(crate) fn test_maint_op(n0: u32, n1: u32, i0: i64, i1: i64, u0: u64, b0: bool) -> CtResult<TestMaintenance> {
    // SAFETY: no raw pointers are passed; C dispatches on scalar test opcodes.
    pg_leaf!(TestMaintenance; n0: n0, n1: n1, i0: i0, i1: i1, u0: u0, b0: b0).try_run()
}
/// Runs a pointer-free `TestMemory` test leaf op.
pub(crate) fn test_mem_op(n0: u32, n1: u32, n2: u32, b0: bool) -> CtResult<TestMemory> {
    // SAFETY: no raw pointers are passed; C dispatches on scalar test opcodes.
    pg_leaf!(TestMemory; n0: n0, n1: n1, n2: n2, b0: b0).try_run()
}
/// Runs a pointer-free `TestParallel` test leaf op.
pub(crate) fn test_par_op(n0: u32, n1: u32, n2: u32, i0: i64, u0: u64, b0: bool) -> CtResult<TestParallel> {
    // SAFETY: no raw pointers are passed; C dispatches on scalar test opcodes.
    pg_leaf!(TestParallel; n0: n0, n1: n1, n2: n2, i0: i0, u0: u0, b0: b0).try_run()
}
/// Runs a pointer-free `TestRoot` test leaf op.
pub(crate) fn test_root_op(n0: u32, n1: u32, n2: u32, n3: u32, b0: bool) -> CtResult<TestRoot> {
    // SAFETY: no raw pointers are passed; C dispatches on scalar test opcodes.
    pg_leaf!(TestRoot; n0: n0, n1: n1, n2: n2, n3: n3, b0: b0).try_run()
}
/// Runs a pointer-free `TestRelation` test leaf op.
pub(crate) fn test_rel_op(n0: u32, n1: u32, i0: i64) -> CtResult<TestRelation> {
    // SAFETY: no raw pointers are passed; C dispatches on scalar test opcodes.
    pg_leaf!(TestRelation; n0: n0, n1: n1, i0: i0).try_run()
}
/// Runs a `TestRelation` test leaf op on a live `HostRel`.
pub(crate) fn test_rel_on(n0: u32, rel: &HostRel) -> CtResult<TestRelation> {
    // SAFETY: `rel` is a live open relation for the duration of the call.
    pg_leaf!(TestRelation; n0: n0, p0: rel.as_ptr()).try_run()
}
pub(crate) fn ct_err(msg: &str) -> SiftError {
    match ct_ereport(PG_ELEVEL_ERROR, 0, msg, None, None) {
        Err(e) => e,
        Ok(()) => SiftError::invariant(msg),
    }
}
pub(crate) fn ct_err_code(sqlstate: u32, msg: &str, hint: Option<&str>) -> SiftError {
    match ct_ereport(PG_ELEVEL_ERROR, sqlstate, msg, None, hint) {
        Err(e) => e,
        Ok(()) => SiftError::invariant(msg),
    }
}
fn fc_leaf(fcinfo: &HostCallInfo, n0: u32, n1: u32) -> CtResult<TestArgument> {
    // SAFETY: `fcinfo` is a live PostgreSQL `FunctionCallInfo`.
    pg_leaf!(TestArgument; p0: fcinfo.as_ptr(), n1: n1, n0: n0).try_run()
}
pub(crate) fn fc_arg(fcinfo: &HostCallInfo, idx: u32) -> CtResult<(u64, bool, u32)> {
    let a = fc_leaf(fcinfo, 0, idx)?;
    Ok((a.u0, a.b0, a.n2))
}
pub(crate) fn fc_i32(fcinfo: &HostCallInfo, idx: u32) -> CtResult<i32> {
    Ok(fc_arg(fcinfo, idx)?.0 as i32)
}
pub(crate) fn fc_i64(fcinfo: &HostCallInfo, idx: u32) -> CtResult<i64> {
    Ok(fc_arg(fcinfo, idx)?.0 as i64)
}
pub(crate) fn fc_oid(fcinfo: &HostCallInfo, idx: u32) -> CtResult<u32> {
    Ok(fc_arg(fcinfo, idx)?.0 as u32)
}
pub(crate) fn fc_bool(fcinfo: &HostCallInfo, idx: u32) -> CtResult<bool> {
    Ok(fc_arg(fcinfo, idx)?.0 != 0)
}
pub(crate) fn fc_fxid(fcinfo: &HostCallInfo, idx: u32) -> CtResult<u64> {
    Ok(fc_leaf(fcinfo, 5, idx)?.u0)
}
pub(crate) fn fc_text(fcinfo: &HostCallInfo, idx: u32) -> CtResult<String> {
    let a = fc_leaf(fcinfo, 1, idx)?;
    let s = unsafe { sift_pg_base::cstr::cstr_lossy(a.p1.cast::<c_char>()) }.into_owned();
    Ok(s)
}
pub(crate) fn fc_array_slice<'a, T>(fcinfo: &'a HostCallInfo, idx: u32) -> CtResult<&'a [T]> {
    let a = fc_leaf(fcinfo, 2, idx)?;
    let ptr: *const T = a.p1.cast();
    // SAFETY: `TestArgument` op 2 returns a detoasted PostgreSQL array buffer of `a.i0` elements of `T`.
    unsafe { Ok(opt_slice(ptr, a.i0.max(0) as usize)) }
}
pub(crate) fn fc_jsonb(fcinfo: &HostCallInfo, idx: u32) -> CtResult<Option<NonNull<c_void>>> {
    Ok(NonNull::new(fc_leaf(fcinfo, 4, idx)?.p1))
}
pub(crate) fn text_datum(s: &str) -> CtResult<u64> {
    let bytes = s.as_bytes();
    unsafe {
        pg_try_call(|| {
            server::cstring_to_text_with_len(bytes.as_ptr().cast(), bytes.len() as core::ffi::c_int).addr() as u64
        })
    }
}
pub(crate) fn srf_init(fcinfo: &HostCallInfo) -> CtResult<()> {
    unsafe { pg_try_call(|| server::InitMaterializedSRF(fcinfo.as_ptr(), 0)) }
}
pub(crate) fn srf_put(fcinfo: &HostCallInfo, vals: &[u64], nulls: &[bool]) -> CtResult<()> {
    pg_leaf!(TestArgument; p2: nulls.as_ptr().cast_mut(), p1: vals.as_ptr().cast_mut(), p0: fcinfo.as_ptr(), n0: 9)
        .try_call()
}
pub(crate) fn res_row(fcinfo: &HostCallInfo, vals: &[u64], nulls: &[bool]) -> CtResult<u64> {
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_plan_cold::plan::quarantine::pg_entry::sift_result_row(
                fcinfo.as_ptr().cast(),
                crate::ffi_ptr(vals.as_ptr()),
                nulls.as_ptr().cast_mut(),
            ) as u64
        })
    }
}
pub(crate) fn tuple_row(fcinfo: &HostCallInfo, vals: &[u64], nulls: &[bool]) -> CtResult<u64> {
    let a = pg_leaf!(TestArgument; p2: nulls.as_ptr().cast_mut(), p1: vals.as_ptr().cast_mut(), p0: fcinfo.as_ptr(), n0: 11)
            .try_run()?;
    Ok(a.u0)
}
pub(crate) fn make_array(elems: &[u64], elem_oid: u32, typlen: i64, typalign: u8) -> CtResult<u64> {
    let a = pg_leaf!(TestArgument; n2: elem_oid, n1: 0, n0: 12, p1: elems.as_ptr().cast_mut(), i2: i64::from(typalign), i1: typlen, i0: elems.len() as i64).try_run()?;
    Ok(a.u0)
}
pub(crate) fn make_i64_array(elems: &[i64]) -> CtResult<u64> {
    let d: Vec<u64> = elems.iter().map(|&v| v as u64).collect();
    make_array(&d, INT8OID, 8, b'd')
}
pub(crate) fn make_bool_array(elems: &[bool]) -> CtResult<u64> {
    let d: Vec<u64> = elems.iter().map(|&b| u64::from(b)).collect();
    make_array(&d, BOOLOID, 1, b'c')
}
pub(crate) fn srf_per_query_mcxt(fcinfo: &HostCallInfo) -> CtResult<McxtRef<'_>> {
    // SAFETY: `TestArgument` op 13 returns the per-query memory context of `fcinfo`.
    unsafe {
        let a = pg_leaf!(TestArgument; p0: fcinfo.as_ptr(), n0: 13).try_run()?;
        Ok(McxtRef::from_raw(a.p1.cast()))
    }
}
fn deconstruct_arr<T>(
    fcinfo: &HostCallInfo,
    idx: u32,
    elem_oid: u32,
    align: u8,
    len: i64,
    conv: fn(u64) -> T,
) -> CtResult<Vec<Option<T>>> {
    unsafe {
        let a =
            pg_leaf!(TestArgument; p0: fcinfo.as_ptr(), n2: elem_oid, n1: idx, n0: 3, i1: i64::from(align), i0: len)
                .try_run()?;
        let n = a.i2.max(0) as usize;
        let mut out = Vec::with_capacity(n);
        let (dp, np) = (a.p1.cast::<u64>(), a.p2.cast::<bool>());
        for i in 0..n {
            out.push(if *np.add(i) { None } else { Some(conv(*dp.add(i))) });
        }
        Ok(out)
    }
}
pub(crate) fn deconstruct_i32_arr(fcinfo: &HostCallInfo, idx: u32) -> CtResult<Vec<Option<i32>>> {
    deconstruct_arr(fcinfo, idx, INT4OID, b'i', 4, |d| d as i32)
}
pub(crate) fn deconstruct_i64_arr(fcinfo: &HostCallInfo, idx: u32) -> CtResult<Vec<Option<i64>>> {
    deconstruct_arr(fcinfo, idx, INT8OID, b'd', 8, |d| d as i64)
}
#[inline]
pub(crate) fn sift_mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}
pub(crate) fn pg_f1_check_int() -> CtResult<()> {
    check_interrupts()
}
pub unsafe extern "C" fn sift_rs_core_test_dispatch(
    id: u32,
    fcinfo: *mut HostCallInfo,
    res_out: *mut u64,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fc = &*fcinfo;
        let r = match id {
            1..=12 => test::f1_dir::dispatch(id, fc),
            14..=22 => test::f1_store::dispatch(id, fc),
            23..=48 => test::maint::dispatch(id, fc),
            49..=60 => test::mem_leak::dispatch(id, fc),
            61..=76 => test::par_shm::dispatch(id, fc),
            77..=95 => test::root::dispatch(id, fc),
            96..=122 => test::store::dispatch(id, fc),
            _ => Err(ct_err("unknown core_test dispatch id")),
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
            Err(e) => write_error(err, &e),
        }
    }
}
pub unsafe extern "C" fn sift_rs_core_test_worker(
    which: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: PostgreSQL worker entry passes valid `shm_toc` in `p1` and `SiftErrBuf` in `err`.
    unsafe {
        let r = match which {
            0 => test::maint::run_pg_worker_main(p0.expose_provenance() as u64),
            1 => test::par_shm::run_morsel_worker(&*p1.cast()),
            2 => test::par_shm::run_barrier_worker(&*p1.cast()),
            _ => Ok(()),
        };
        match r {
            Ok(()) => SiftStatus::Ok,
            Err(e) => write_error(err, &e),
        }
    }
}
pub unsafe extern "C" fn sift_rs_core_test_am_build(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
    res_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: AM build entry passes live `heap`, `index`, `IndexInfo`, `res_out`, and `err`.
    unsafe {
        match test::f1_dir::run_test_ambuild(&*heap, &*index, &*info.cast()) {
            Ok(p) => {
                *res_out = p.as_ptr();
                SiftStatus::Ok
            }
            Err(e) => write_error(err, &e),
        }
    }
}
pub extern "C" fn sift_rs_core_test_am_buildempty(index: Option<&HostRel>, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    let Some(index) = index else { return SiftStatus::Ok };
    let err_ptr = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    match test::f1_dir::run_test_ambuildempty(index) {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err_ptr, &e) },
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_core_test_cb(id: u32, p0: *mut c_void, p1: *mut c_void, i0: i64, u0: u64) {
    // SAFETY: each callback id receives the matching live state pointer from C.
    unsafe {
        match id {
            0 => test::par_shm::layout_probe_init_cb(&mut *p0.cast()),
            1 => test::mem_leak::leaked_contexts_exit_cb(),
            2 => test::mem_leak::log_marks_exit_cb(),
            3 => test::par_shm::release_test_claim_cb(u0 as i32),
            4 => test::mem_leak::serial_release_cb(NonNull::new(p0.cast()).map(|p| p.as_ref())),
            5 => test::par_shm::par_emit_cb(&mut *p0.cast(), i0 as i32, &*p1.cast()),
            6 => test::f1_dir::build_cb_push(&mut *p0.cast(), i0 as i32),
            _ => {}
        }
    }
}
pub unsafe fn sift_rs_core_test_bool_cb(id: u32, p0: *mut c_void, p1: *mut c_void, i0: i64, u0: u64) -> bool {
    unsafe {
        match id {
            0 => test::par_shm::par_fill_cb(
                &mut *p0.cast(),
                u0 as i32,
                (i0 >> 32) as u32,
                (i0 & 0xFFFF_FFFF) as u32,
                &mut *p1.cast(),
            ),
            _ => false,
        }
    }
}
pub unsafe extern "C" fn sift_rs_core_test_guc_check(newval: *mut *mut c_char, extra: *mut *mut c_void) -> bool {
    unsafe {
        let val = sift_pg_base::guard::cstr_or_empty(*newval);
        let Some(id) = test::gucs::crash_point_check_cb(val) else { return false };
        let p = crate::maint::pg::guc_malloc(15, 4).cast::<i32>();
        if p.is_null() {
            return false;
        }
        *p = id;
        *extra = p.cast();

        true
    }
}
pub unsafe extern "C" fn sift_rs_core_test_guc_assign(which: u32, _newval: i32, extra: *const c_void) {
    let id = (!extra.is_null()).then(|| unsafe { core::ptr::read_unaligned(extra.cast::<i32>()) });
    test::gucs::guc_assign_cb(which, id);
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl15C([*const c_void; 6]);
// SAFETY: `SiftFnTbl15C` holds only immutable static function pointers.
unsafe impl Sync for SiftFnTbl15C {}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_15_mod: SiftFnTbl15C = SiftFnTbl15C([
    sift_rs_core_test_dispatch as *const c_void,
    sift_rs_core_test_worker as *const c_void,
    sift_rs_core_test_am_build as *const c_void,
    sift_rs_core_test_am_buildempty as *const c_void,
    sift_rs_core_test_guc_check as *const c_void,
    sift_rs_core_test_guc_assign as *const c_void,
]);
