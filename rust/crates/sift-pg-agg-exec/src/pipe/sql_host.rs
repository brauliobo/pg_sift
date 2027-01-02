use crate::abi::pg_leaves::c_try;
use crate::abi::pg_sys::FunctionCall2Coll;
use crate::abi::spec::CSiftAggSpec;
use crate::shared::externs::InitMaterializedSRF;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::HostCallInfo;
use sift_abi::handles::AggGenAgg;
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};

unsafe extern "C" {
    fn sift_sql_pg_share(index: i64, amount: i64);
    fn sift_sql_pg_refusal(index: i64, limit: i64);
    fn sift_sql_pg_reset();
    fn sift_sql_pg_prepare(
        fcinfo: *mut HostCallInfo,
        local: bool,
        allowed: *mut bool,
        stats: *mut *mut c_void,
        reason: *mut *mut c_void,
        count: *mut i64,
        refused: *mut i64,
        limits: *mut u64,
    );
    fn sift_sql_pg_stat(t: *mut c_void, index: i64, local: bool, name: *mut *mut c_void, value: *mut i64);
    fn sift_sql_pg_refused(t: *mut c_void, index: i64, value: *mut i64);
    fn sift_sql_pg_limit(t: *mut c_void, index: i64, local: bool, name: *mut *mut c_void, value: *mut i64);
    fn sift_sql_pg_row(fcinfo: *mut HostCallInfo, name: *mut c_void, count: i64);
    fn sift_sql_pg_suggest(
        fcinfo: *mut HostCallInfo,
        name: *mut c_void,
        count: i64,
        index: u64,
        rel: u64,
        bytes: i64,
        ddl: *mut c_void,
    );
    fn sift_sql_pg_miss(fcinfo: *mut HostCallInfo, name: *mut c_void, count: i64, rel: u64, exact: bool, bytes: i64);
    fn sift_sql_pg_context(fcinfo: *mut HostCallInfo, ctx: *mut *mut c_void, aggregate: *mut bool);
    fn sift_sql_pg_hash_init(
        fcinfo: *mut HostCallInfo,
        kind: i64,
        typid: u64,
        collid: u64,
        result: *mut *mut c_void,
        reason: *mut *mut c_void,
        ok: *mut bool,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_sql_pg_hash_info(
        fcinfo: *mut HostCallInfo,
        result: *mut *mut c_void,
        kind: *mut i64,
        typid: *mut u64,
        collid: *mut u64,
        missing: *mut bool,
        deterministic: *mut bool,
    );
    fn sift_sql_pg_text(value: u64, bytes: *mut *mut c_void, size: *mut u64);
    fn sift_sql_pg_encode(
        fcinfo: *mut HostCallInfo,
        value: *mut u64,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_sql_pg_decode(fcinfo: *mut HostCallInfo, bytes: *mut *mut c_void, size: *mut u64);
    fn sift_sql_pg_reference(
        refs: *mut c_void,
        index: i64,
        count: *mut i64,
        flags: *mut u64,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_sql_pg_vector(agg: *mut c_void, count: *mut i64, typid: *mut u64, flags: *mut u64);
    fn sift_sql_pg_argument(fcinfo: *mut HostCallInfo, index: i64, isnull: *mut bool, value: *mut u64);
}

#[derive(Copy, Clone)]
pub(super) struct PipeSqlCall<'a>(PgRef<'a, HostCallInfo>);
#[derive(Copy, Clone)]
pub(super) struct StatsTable<'a> {
    ptr: Option<NonNull<c_void>>,
    _lt: PhantomData<&'a ()>,
}
#[derive(Copy, Clone)]
pub(super) struct ApproxHash<'a> {
    ptr: NonNull<c_void>,
    _lt: PhantomData<&'a ()>,
}
pub(super) struct StatsPrep<'a> {
    pub allowed: bool,
    pub table: StatsTable<'a>,
    pub reason: String,
    pub n_stats: usize,
    pub n_refuse: usize,
    pub n_lim: usize,
}
pub(super) struct ApproxHashInfo<'a> {
    pub missing: bool,
    pub deterministic: bool,
    pub kind: c_int,
    pub typid: u32,
    pub collid: u32,
    pub state: Option<ApproxHash<'a>>,
}
impl<'a> ApproxHash<'a> {
    pub(super) fn hash_extended(self, datum: u64) -> Result<u64, SiftError> {
        #[repr(C)]
        struct CApproxHashHead {
            _kind: c_int,
            collid: u32,
            fn_off: u8,
        }
        unsafe {
            let ah = &mut *self.ptr.as_ptr().cast::<CApproxHashHead>();
            let collid = ah.collid;
            let finfo = (&raw mut ah.fn_off).cast::<c_void>();
            c_try(|| FunctionCall2Coll(finfo.cast(), collid, datum, 0))
        }
    }
}
impl<'a> PipeSqlCall<'a> {
    /// # Safety
    /// `fcinfo` must point to a live PostgreSQL `FunctionCallInfoBaseData` for `'a`.
    pub(super) fn new(fcinfo: Option<PgRef<'a, HostCallInfo>>) -> Result<Self, SiftError> {
        fcinfo.map(Self).ok_or_else(|| SiftError::invariant("missing fcinfo"))
    }
    pub(super) fn materialize(self) -> Result<(), SiftError> {
        unsafe { c_try(|| InitMaterializedSRF(self.0.as_ptr().cast(), 0)) }
    }
    pub(super) fn put_stat_cstr(self, name: &CStr, count: i64) -> Result<(), SiftError> {
        unsafe { c_try(|| sift_sql_pg_row(self.0.as_ptr(), name.as_ptr().cast_mut().cast(), count)) }
    }
    pub(super) fn put_suggest(
        self,
        name: &CStr,
        count: i64,
        index: u32,
        rel: u32,
        units: i64,
        ddl: &CStr,
    ) -> Result<(), SiftError> {
        unsafe {
            c_try(|| {
                sift_sql_pg_suggest(
                    self.0.as_ptr(),
                    name.as_ptr().cast_mut().cast(),
                    count,
                    u64::from(index),
                    u64::from(rel),
                    units,
                    ddl.as_ptr().cast_mut().cast(),
                )
            })
        }
    }
    pub(super) fn put_miss(
        self,
        name: &CStr,
        count: i64,
        rel: u32,
        fixable: bool,
        units: i64,
    ) -> Result<(), SiftError> {
        unsafe {
            c_try(|| {
                sift_sql_pg_miss(
                    self.0.as_ptr(),
                    name.as_ptr().cast_mut().cast(),
                    count,
                    u64::from(rel),
                    fixable,
                    units,
                )
            })
        }
    }
    pub(super) fn argument(self, idx: i64) -> Result<(bool, u64), SiftError> {
        let (mut isnull, mut value) = (false, 0u64);
        unsafe { sift_sql_pg_argument(self.0.as_ptr(), idx, &mut isnull, &mut value) };
        Ok((isnull, value))
    }
    pub(super) fn approx_context(self) -> Result<McxtRef<'a>, SiftError> {
        let (mut ctx, mut is_agg) = (ptr::null_mut(), false);
        unsafe {
            sift_sql_pg_context(self.0.as_ptr(), &mut ctx, &mut is_agg);
            if !is_agg {
                return Err(SiftError::unsupported(
                    "the support functions of sift.approx_count_distinct run only inside the aggregate",
                    "Call sift.approx_count_distinct(x).",
                ));
            }
            Ok(McxtRef::from_raw(ctx.cast()))
        }
    }
    pub(super) fn approx_hash_info(self) -> Result<ApproxHashInfo<'a>, SiftError> {
        let (mut state, mut kind, mut typid, mut collid, mut missing, mut deterministic) =
            (ptr::null_mut(), 0i64, 0u64, 0u64, false, false);
        unsafe {
            c_try(|| {
                sift_sql_pg_hash_info(
                    self.0.as_ptr(),
                    &mut state,
                    &mut kind,
                    &mut typid,
                    &mut collid,
                    &mut missing,
                    &mut deterministic,
                )
            })?;
        }
        Ok(ApproxHashInfo {
            missing,
            deterministic,
            kind: kind as c_int,
            typid: typid as u32,
            collid: collid as u32,
            state: NonNull::new(state).map(|ptr| ApproxHash { ptr, _lt: PhantomData }),
        })
    }
    pub(super) fn approx_hash_init(
        self,
        kind: c_int,
        typid: u32,
        collid: u32,
    ) -> Result<Result<Option<ApproxHash<'a>>, String>, SiftError> {
        let (mut result, mut reason, mut ok) = (ptr::null_mut(), ptr::null_mut(), true);
        unsafe {
            crate::guard::call_host(|err| {
                sift_sql_pg_hash_init(
                    self.0.as_ptr(),
                    i64::from(kind),
                    u64::from(typid),
                    u64::from(collid),
                    &mut result,
                    &mut reason,
                    &mut ok,
                    err,
                )
            })?;
            if ok {
                Ok(Ok(NonNull::new(result).map(|ptr| ApproxHash { ptr, _lt: PhantomData })))
            } else {
                Ok(Err(cstr_or_empty(reason.cast::<c_char>()).to_owned()))
            }
        }
    }
    pub(super) fn approx_serialize(self) -> Result<u64, SiftError> {
        let mut value = 0u64;
        crate::guard::call_host(|err| unsafe { sift_sql_pg_encode(self.0.as_ptr(), &mut value, err) })?;
        Ok(value)
    }
    pub(super) fn approx_deserialize(self) -> Result<&'a [u8], SiftError> {
        let (mut bytes, mut size) = (ptr::null_mut(), 0u64);
        unsafe {
            c_try(|| sift_sql_pg_decode(self.0.as_ptr(), &mut bytes, &mut size))?;
            Ok(sift_pg_base::guard::opt_slice(bytes.cast::<u8>(), size as usize))
        }
    }
    pub(super) fn stats_prepare(self, local: bool) -> Result<StatsPrep<'a>, SiftError> {
        let (mut allowed, mut stats, mut reason, mut count, mut refused, mut limits) =
            (false, ptr::null_mut(), ptr::null_mut(), 0i64, 0i64, 0u64);
        let reason_s = unsafe {
            c_try(|| {
                sift_sql_pg_prepare(
                    self.0.as_ptr(),
                    local,
                    &mut allowed,
                    &mut stats,
                    &mut reason,
                    &mut count,
                    &mut refused,
                    &mut limits,
                )
            })?;
            if reason.is_null() { String::new() } else { cstr_or_empty(reason.cast()).to_owned() }
        };
        Ok(StatsPrep {
            allowed,
            table: StatsTable { ptr: NonNull::new(stats), _lt: PhantomData },
            reason: reason_s,
            n_stats: count.max(0) as usize,
            n_refuse: refused.max(0) as usize,
            n_lim: limits as usize,
        })
    }
}
impl<'a> StatsTable<'a> {
    pub(super) fn is_null(self) -> bool {
        self.ptr.is_none()
    }
    pub(super) fn read_counter(self, idx: usize, local: bool) -> (&'a CStr, i64) {
        let (mut name, mut value) = (ptr::null_mut(), 0i64);
        let p = self.ptr.map_or(ptr::null_mut(), NonNull::as_ptr);
        unsafe {
            sift_sql_pg_stat(p, idx as i64, local, &mut name, &mut value);
            (if name.is_null() { c"" } else { CStr::from_ptr(name.cast()) }, value)
        }
    }
    pub(super) fn read_refused(self, idx: usize) -> i64 {
        let mut value = 0i64;
        let p = self.ptr.map_or(ptr::null_mut(), NonNull::as_ptr);
        unsafe { sift_sql_pg_refused(p, idx as i64, &mut value) };
        value
    }
    pub(super) fn read_limit(self, idx: usize, local: bool) -> (&'a CStr, i64) {
        let (mut name, mut value) = (ptr::null_mut(), 0i64);
        let p = self.ptr.map_or(ptr::null_mut(), NonNull::as_ptr);
        unsafe {
            sift_sql_pg_limit(p, idx as i64, local, &mut name, &mut value);
            (if name.is_null() { c"" } else { CStr::from_ptr(name.cast()) }, value)
        }
    }
}
pub(super) fn stats_share(index: i64, amount: i64) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_share(index, amount)) }
}
pub(super) fn stats_refusal(index: i64, limit: i64) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_refusal(index, limit)) }
}
pub(super) fn stats_reset() -> Result<(), SiftError> {
    unsafe { sift_sql_pg_reset() };
    Ok(())
}
pub(super) fn approx_text_hash(datum: u64) -> Result<u64, SiftError> {
    let (mut bytes, mut size) = (ptr::null_mut(), 0u64);
    unsafe {
        c_try(|| sift_sql_pg_text(datum, &mut bytes, &mut size))?;
        Ok(sift_pg_core::sys::hll::sift_hll_hash_bytes(sift_pg_base::guard::opt_slice(bytes.cast(), size as usize)))
    }
}
pub(super) fn sketch_reference(spec: &CSiftAggSpec, index: usize) -> Result<(i32, u64), SiftError> {
    let (mut count, mut flags) = (0i64, 0u64);
    crate::guard::call_host(|err| unsafe {
        sift_sql_pg_reference(spec.genref, index as i64, &mut count, &mut flags, err)
    })?;
    Ok((count as i32, flags))
}
pub(super) fn approx_vector_info(agg: &AggGenAgg) -> Result<(i32, u32, u64), SiftError> {
    let (mut count, mut typid, mut flags) = (0i64, 0u64, 0u64);
    unsafe { c_try(|| sift_sql_pg_vector(ptr::from_ref(agg).cast_mut().cast(), &mut count, &mut typid, &mut flags))? };
    Ok((count as i32, typid as u32, flags))
}
