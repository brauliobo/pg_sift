use crate::abi::pg_leaves::c_try;
use crate::abi::pg_sys::FunctionCall2Coll;
use crate::abi::spec::CSiftAggSpec;
use crate::shared::externs::InitMaterializedSRF;
use core::ffi::{CStr, c_int, c_void};
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::HostCallInfo;
use sift_abi::handles::AggGenAgg;
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg;

const HLL_ENCODE_CAP: usize = 8 + (1 << 14) * 6 / 8;

#[repr(C)]
pub(super) struct CApproxHash {
    kind: c_int,
    collid: u32,
    fn_info: pg::FmgrInfo,
}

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
    fn sift_sql_pg_reference(
        refs: *mut c_void,
        index: i64,
        count: *mut i64,
        flags: *mut u64,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_sql_pg_vector(agg: *mut c_void, count: *mut i64, typid: *mut u64, flags: *mut u64);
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
    ptr: NonNull<CApproxHash>,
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
        // SAFETY: `self.ptr` points to a live `CApproxHash` in `fn_mcxt`.
        unsafe {
            let ah = &mut *self.ptr.as_ptr();
            let collid = ah.collid;
            let finfo = &raw mut ah.fn_info;
            c_try(|| FunctionCall2Coll(finfo, collid, datum, 0))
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
        // SAFETY: `self.0` has an initialized `ReturnSetInfo` from `materialize`.
        unsafe {
            c_try(|| {
                let rsi =
                    &*(*self.0.as_ptr().cast::<pg::FunctionCallInfoBaseData>()).resultinfo.cast::<pg::ReturnSetInfo>();
                let mut vals = [pg::PointerGetDatum(pg::cstring_to_text(name.as_ptr())), count as pg::Datum];
                let mut nulls = [false; 2];
                pg::tuplestore_putvalues(rsi.setResult, rsi.setDesc, vals.as_mut_ptr(), nulls.as_mut_ptr());
            })
        }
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
        // SAFETY: `self.0` has an initialized `ReturnSetInfo` from `materialize`.
        unsafe {
            c_try(|| {
                if pg::get_rel_name(index).is_null()
                    || pg::get_rel_name(rel).is_null()
                    || pg::pg_class_aclcheck(rel, pg::GetUserId(), pg::ACL_MAINTAIN as pg::AclMode)
                        != pg::AclResult::ACLCHECK_OK
                {
                    return;
                }
                let rsi =
                    &*(*self.0.as_ptr().cast::<pg::FunctionCallInfoBaseData>()).resultinfo.cast::<pg::ReturnSetInfo>();
                let mut vals = [
                    rel as pg::Datum,
                    pg::PointerGetDatum(pg::cstring_to_text(name.as_ptr())),
                    count as pg::Datum,
                    units as pg::Datum,
                    pg::PointerGetDatum(pg::cstring_to_text(ddl.as_ptr())),
                ];
                let mut nulls = [false; 5];
                pg::tuplestore_putvalues(rsi.setResult, rsi.setDesc, vals.as_mut_ptr(), nulls.as_mut_ptr());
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
        // SAFETY: `self.0` has an initialized `ReturnSetInfo` from `materialize`.
        unsafe {
            c_try(|| {
                let rsi =
                    &*(*self.0.as_ptr().cast::<pg::FunctionCallInfoBaseData>()).resultinfo.cast::<pg::ReturnSetInfo>();
                let mut vals = [
                    rel as pg::Datum,
                    pg::PointerGetDatum(pg::cstring_to_text(name.as_ptr())),
                    pg::Datum::from(fixable),
                    count as pg::Datum,
                    units as pg::Datum,
                ];
                let mut nulls = [false; 5];
                pg::tuplestore_putvalues(rsi.setResult, rsi.setDesc, vals.as_mut_ptr(), nulls.as_mut_ptr());
            })
        }
    }
    pub(super) fn argument(self, idx: i64) -> Result<(bool, u64), SiftError> {
        // SAFETY: caller guarantees `idx` is within `fcinfo.nargs`.
        unsafe {
            let fc = self.0.as_ptr().cast::<pg::FunctionCallInfoBaseData>();
            let arg = *(*fc).args.as_ptr().add(idx as usize);
            Ok((arg.isnull, if arg.isnull { 0 } else { arg.value as u64 }))
        }
    }
    pub(super) fn approx_context(self) -> Result<McxtRef<'a>, SiftError> {
        let mut ctx: pg::MemoryContext = ptr::null_mut();
        // SAFETY: `self.0` is a live `FunctionCallInfo`.
        unsafe {
            if pg::AggCheckCallContext(self.0.as_ptr().cast(), &raw mut ctx) == 0 {
                return Err(SiftError::unsupported(
                    "the support functions of sift.approx_count_distinct run only inside the aggregate",
                    "Call sift.approx_count_distinct(x).",
                ));
            }
            Ok(McxtRef::from_raw(ctx.cast()))
        }
    }
    pub(super) fn approx_hash_info(self) -> Result<ApproxHashInfo<'a>, SiftError> {
        // SAFETY: `self.0` is a live `FunctionCallInfo` with valid `flinfo`.
        unsafe {
            let fc = &*self.0.as_ptr().cast::<pg::FunctionCallInfoBaseData>();
            let ah = (*fc.flinfo).fn_extra.cast::<CApproxHash>();
            if let Some(ptr) = NonNull::new(ah) {
                return Ok(ApproxHashInfo {
                    missing: false,
                    deterministic: false,
                    kind: ptr.as_ref().kind,
                    typid: 0,
                    collid: 0,
                    state: Some(ApproxHash { ptr, _lt: PhantomData }),
                });
            }
            let collid = fc.fncollation;
            let (typid, deterministic) = c_try(|| {
                let typid = pg::get_fn_expr_argtype(fc.flinfo, 1);
                let det = collid == pg::InvalidOid || pg::get_collation_isdeterministic(collid);
                (typid, det)
            })?;
            Ok(ApproxHashInfo { missing: true, deterministic, kind: 0, typid, collid, state: None })
        }
    }
    pub(super) fn approx_hash_init(
        self,
        kind: c_int,
        typid: u32,
        collid: u32,
    ) -> Result<Result<Option<ApproxHash<'a>>, String>, SiftError> {
        // SAFETY: `self.0` is a live `FunctionCallInfo` with valid `flinfo.fn_mcxt`.
        unsafe {
            let fc = &*self.0.as_ptr().cast::<pg::FunctionCallInfoBaseData>();
            let flinfo = fc.flinfo;
            let (ah, reason) = c_try(|| {
                let ah = pg::MemoryContextAllocZero((*flinfo).fn_mcxt, size_of::<CApproxHash>()).cast::<CApproxHash>();
                (*ah).kind = kind;
                (*ah).collid = collid;
                if kind == 0 {
                    let tc = pg::lookup_type_cache(typid, pg::TYPECACHE_HASH_EXTENDED_PROC_FINFO);
                    if (*tc).hash_extended_proc == pg::InvalidOid {
                        return (ptr::null_mut(), pg::format_type_be(typid));
                    }
                    pg::fmgr_info_copy(
                        &raw mut (*ah).fn_info,
                        &raw mut (*tc).hash_extended_proc_finfo,
                        (*flinfo).fn_mcxt,
                    );
                }
                (*flinfo).fn_extra = ah.cast();
                (ah, ptr::null_mut())
            })?;
            if reason.is_null() {
                Ok(Ok(NonNull::new(ah).map(|ptr| ApproxHash { ptr, _lt: PhantomData })))
            } else {
                Ok(Err(cstr_or_empty(reason).to_owned()))
            }
        }
    }
    pub(super) fn approx_serialize(self) -> Result<u64, SiftError> {
        let mut buf = vec![0u8; HLL_ENCODE_CAP];
        // SAFETY: argument 0 is a live `SiftHll` pointer; `cstring_to_text_with_len` runs under `c_try`.
        unsafe {
            let fc = self.0.as_ptr().cast::<pg::FunctionCallInfoBaseData>();
            let h = pg::DatumGetPointer((*(*fc).args.as_ptr()).value);
            let n = sift_pg_core::sys::hll::sift_hll_encode_buf(h, buf.as_mut_ptr(), buf.len() as u32);
            let txt = c_try(|| pg::cstring_to_text_with_len(buf.as_ptr().cast(), n as c_int))?;
            Ok(pg::PointerGetDatum(txt) as u64)
        }
    }
    pub(super) fn approx_deserialize(self) -> Result<&'a [u8], SiftError> {
        // SAFETY: argument 0 is a `bytea` datum; detoasted slice lives for `'a`.
        unsafe {
            let fc = self.0.as_ptr().cast::<pg::FunctionCallInfoBaseData>();
            let raw = pg::DatumGetPointer((*(*fc).args.as_ptr()).value);
            let packed = c_try(|| pg::pg_detoast_datum_packed(raw))?;
            Ok(sift_pg_base::guard::opt_slice(
                pg::VARDATA_ANY(packed.cast()).cast(),
                pg::VARSIZE_ANY_EXHDR(packed.cast()),
            ))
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
    // SAFETY: `datum` is a PostgreSQL `text` datum.
    unsafe {
        let packed = c_try(|| pg::pg_detoast_datum_packed(pg::DatumGetPointer(datum as pg::Datum)))?;
        let bytes =
            sift_pg_base::guard::opt_slice(pg::VARDATA_ANY(packed.cast()).cast(), pg::VARSIZE_ANY_EXHDR(packed.cast()));
        Ok(sift_pg_core::sys::hll::sift_hll_hash_bytes(bytes))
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
