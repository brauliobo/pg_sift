use crate::abi::pg_leaves::c_try;
use crate::abi::pg_sys::FunctionCall2Coll;
use crate::abi::spec::CSiftAggSpec;
use crate::generic::eval::CAggGenAggHead;
use crate::shared::externs::InitMaterializedSRF;
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use sift_abi::HostCallInfo;
use sift_abi::handles::AggGenAgg;
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg;

const HLL_ENCODE_CAP: usize = 8 + (1 << 14) * 6 / 8;
const SIFT_STAT_COUNT: usize = 36;
const AGG_REFUSE_COUNT: usize = 26;
const SIFT_LIM_COUNT: usize = 212;
const STAT_SHARDS: usize = 32;

const STAT_NAMES: [&CStr; SIFT_STAT_COUNT] = [
    c"scans",
    c"workers_launched",
    c"units",
    c"units_pruned_zone",
    c"units_pruned_set",
    c"units_pruned_search",
    c"units_preagg",
    c"rows_decoded",
    c"rows_vetted",
    c"rows_rechecked",
    c"units_rechecked",
    c"rows_dirty_units",
    c"maintenance_asks",
    c"units_no_rollup",
    c"units_rollup_cost",
    c"lookup_cache_hits",
    c"lookup_cache_misses",
    c"verdict_cache_hits",
    c"verdict_cache_misses",
    c"verdict_cache_flips",
    c"verdict_cache_shared_hits",
    c"leaf_stats_built",
    c"leaf_stats_shared",
    c"leaf_stats_checked",
    c"leaf_stats_dir_read",
    c"qual_selectivity_estimated",
    c"dict_shared_hits",
    c"dict_shared_misses",
    c"dict_shared_held",
    c"group_table_spills",
    c"statements_rerun",
    c"base_rows_rescanned",
    c"global_rollup_inputs",
    c"preagg_dict_merge_values",
    c"preagg_dict_sort_values",
    c"checks_incomplete",
];

#[repr(C, align(128))]
struct StatsShard {
    stat: [AtomicU64; SIFT_STAT_COUNT],
    refused: [AtomicU64; AGG_REFUSE_COUNT],
    limit: [AtomicU64; SIFT_LIM_COUNT],
}

#[repr(C)]
struct SharedStats {
    shard: [StatsShard; STAT_SHARDS],
}

#[unsafe(no_mangle)]
pub static sift_stat_v: [AtomicI64; SIFT_STAT_COUNT] = [const { AtomicI64::new(0) }; SIFT_STAT_COUNT];

struct LocalStatsState {
    shared: Option<NonNull<SharedStats>>,
    unavail: bool,
    why: String,
}

thread_local! {
    static STATS_STATE: RefCell<LocalStatsState> = const {
        RefCell::new(LocalStatsState { shared: None, unavail: false, why: String::new() })
    };
}

unsafe extern "C" fn stats_dsm_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: DSM allocates `size_of::<SharedStats>()` writable bytes for `SharedStats`.
    unsafe { ptr.cast::<u8>().write_bytes(0, size_of::<SharedStats>()) };
}

fn stats_table() -> Result<(Option<NonNull<SharedStats>>, String), SiftError> {
    if let Some(hit) = STATS_STATE.with(|s| {
        let st = s.borrow();
        if st.shared.is_some() {
            Some((st.shared, st.why.clone()))
        } else if st.unavail {
            Some((None, st.why.clone()))
        } else {
            None
        }
    }) {
        return Ok(hit);
    }
    // SAFETY: `dsm_try` attaches or initializes the shared stats DSM segment on the PG backend.
    let raw = NonNull::new(
        unsafe { crate::host::dsm_try(c"sift_stats_3", size_of::<SharedStats>(), stats_dsm_init) }?
            .cast::<SharedStats>(),
    );
    let why = if raw.is_none() {
        // SAFETY: `sift_dsm_why` returns a static NUL-terminated C string.
        unsafe { cstr_or_empty(crate::host::sift_dsm_why()) }.to_owned()
    } else {
        String::new()
    };
    STATS_STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.shared = raw;
        if raw.is_none() {
            st.unavail = true;
            st.why.clone_from(&why);
        }
    });
    Ok((raw, why))
}

fn shard_sum(t: Option<NonNull<SharedStats>>, kind: u8, idx: usize) -> i64 {
    let Some(t) = t else { return 0 };
    let mut sum = 0u64;
    // SAFETY: `t` points to the live DSM `SharedStats` segment.
    let shards = unsafe { &t.as_ref().shard };
    for s in shards {
        let cell = match kind {
            0 => &s.stat[idx],
            1 => &s.refused[idx],
            _ => &s.limit[idx],
        };
        sum = sum.wrapping_add(cell.load(Ordering::Relaxed));
    }
    sum as i64
}

#[repr(C)]
pub(super) struct CApproxHash {
    kind: c_int,
    collid: u32,
    fn_info: pg::FmgrInfo,
}

unsafe extern "C-unwind" {
    fn sift_approx_trans(fcinfo: pg::FunctionCallInfo) -> pg::Datum;
}
unsafe extern "C" {
    fn sift_agg_limit_name(lim: c_int) -> *const c_char;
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
            let arg = sift_pg_base::guard::opt_slice((*fc).args.as_ptr(), (*fc).nargs as usize)[idx as usize];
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
        let (stats, reason) = if local { (None, String::new()) } else { stats_table()? };
        // SAFETY: `GetUserId`, `has_privs_of_role`, and `InitMaterializedSRF` run under `c_try`.
        let allowed = unsafe {
            c_try(|| {
                let ok = local || pg::has_privs_of_role(pg::GetUserId(), pg::ROLE_PG_READ_ALL_STATS as u32);
                if ok && (local || stats.is_some()) {
                    pg::InitMaterializedSRF(self.0.as_ptr().cast(), 0);
                }
                ok
            })?
        };
        Ok(StatsPrep {
            allowed,
            table: StatsTable { ptr: stats.map(NonNull::cast), _lt: PhantomData },
            reason,
            n_stats: SIFT_STAT_COUNT,
            n_refuse: AGG_REFUSE_COUNT,
            n_lim: SIFT_LIM_COUNT,
        })
    }
}
impl<'a> StatsTable<'a> {
    pub(super) fn is_null(self) -> bool {
        self.ptr.is_none()
    }
    pub(super) fn read_counter(self, idx: usize, local: bool) -> (&'a CStr, i64) {
        let val = if local {
            sift_stat_v[idx].load(Ordering::Relaxed)
        } else {
            shard_sum(self.ptr.map(NonNull::cast), 0, idx)
        };
        (STAT_NAMES[idx], val)
    }
    pub(super) fn read_refused(self, idx: usize) -> i64 {
        shard_sum(self.ptr.map(NonNull::cast), 1, idx)
    }
    pub(super) fn read_limit(self, idx: usize, local: bool) -> (&'a CStr, i64) {
        let val = if local { 0 } else { shard_sum(self.ptr.map(NonNull::cast), 2, idx) };
        // SAFETY: `sift_agg_limit_name` returns a static NUL-terminated C string.
        let name = unsafe {
            let raw = sift_agg_limit_name(idx as c_int);
            if raw.is_null() { c"" } else { CStr::from_ptr(raw) }
        };
        (name, val)
    }
}
pub(super) fn stats_share(index: i64, amount: i64) -> Result<(), SiftError> {
    let (t, _) = stats_table()?;
    if let Some(t) = t {
        // SAFETY: `MyProcNumber` is a PG backend global; `t` is the live DSM `SharedStats`.
        unsafe {
            let shard = (pg::MyProcNumber as usize) & (STAT_SHARDS - 1);
            t.as_ref().shard[shard].stat[index as usize].fetch_add(amount as u64, Ordering::Relaxed);
        }
    }
    Ok(())
}
pub(super) fn stats_refusal(index: i64, limit: i64) -> Result<(), SiftError> {
    let (t, _) = stats_table()?;
    if let Some(t) = t {
        // SAFETY: `MyProcNumber` is a PG backend global; `t` is the live DSM `SharedStats`.
        unsafe {
            let shard = &t.as_ref().shard[(pg::MyProcNumber as usize) & (STAT_SHARDS - 1)];
            shard.refused[index as usize].fetch_add(1, Ordering::Relaxed);
            if limit >= 0 {
                shard.limit[limit as usize].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    Ok(())
}
pub(super) fn stats_reset() -> Result<(), SiftError> {
    for cell in &sift_stat_v {
        cell.store(0, Ordering::Relaxed);
    }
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
    // SAFETY: `spec.genref` is a live PostgreSQL `List` of `Aggref` nodes.
    unsafe {
        c_try(|| -> Result<(i32, u64), SiftError> {
            let list = spec.genref.cast::<pg::List>();
            let aggref = &*(*(*list).elements.add(index)).ptr_value.cast::<pg::Aggref>();
            let tup = pg::SearchSysCache1(pg::SysCacheIdentifier::AGGFNOID, aggref.aggfnoid as usize);
            if tup.is_null() {
                return Err(SiftError::invariant(format!("cache lookup failed for aggregate {}", aggref.aggfnoid)));
            }
            let transfn = (*pg::GETSTRUCT::<pg::FormData_pg_aggregate>(tup)).aggtransfn;
            let mut fi = pg::FmgrInfo::new_zeroed();
            pg::fmgr_info(transfn, &raw mut fi);
            pg::ReleaseSysCache(tup);
            let count = if aggref.args.is_null() { 0 } else { (*aggref.args).length };
            let first_is_var = count == 1 && {
                let te = &*(*(*aggref.args).elements).ptr_value.cast::<pg::TargetEntry>();
                !te.expr.is_null() && (*te.expr.cast::<pg::Node>()).type_ == pg::NodeTag::T_Var
            };
            let det = aggref.inputcollid == 0 || pg::get_collation_isdeterministic(aggref.inputcollid);
            let is_approx = fi.fn_addr.is_some_and(|f| {
                ptr::fn_addr_eq(f, sift_approx_trans as unsafe extern "C-unwind" fn(pg::FunctionCallInfo) -> pg::Datum)
            });
            let flags = u64::from(!aggref.aggdistinct.is_null())
                | (u64::from(!aggref.aggorder.is_null()) << 1)
                | (u64::from(first_is_var) << 2)
                | (u64::from(det) << 3)
                | (u64::from(is_approx) << 4);
            Ok((count, flags))
        })?
    }
}
pub(super) fn approx_vector_info(agg: &AggGenAgg) -> Result<(i32, u32, u64), SiftError> {
    // SAFETY: `agg` points to a live `AggGenAgg` whose prefix matches `CAggGenAggHead` and `transfn` is at `gen_agg_transfn_offset()`.
    unsafe {
        c_try(|| {
            let base = ptr::from_ref(agg).cast::<u8>();
            let head = &*base.cast::<CAggGenAggHead>();
            let transfn = &*base.add(crate::host::gen_agg_transfn_offset()).cast::<pg::FmgrInfo>();
            let count = head.nargs;
            let (typid, varies, has_expr) = if count == 1 && !head.arg.is_null() {
                let a0 = &*head.arg;
                (head.col[a0.col as usize].typid, a0.varies, !a0.expr.is_null())
            } else {
                (0, false, false)
            };
            let aggref = &*head.r#ref.cast::<pg::Aggref>();
            let det = aggref.inputcollid == 0 || pg::get_collation_isdeterministic(aggref.inputcollid);
            let is_approx = transfn.fn_addr.is_some_and(|f| {
                ptr::fn_addr_eq(f, sift_approx_trans as unsafe extern "C-unwind" fn(pg::FunctionCallInfo) -> pg::Datum)
            });
            let flags = u64::from(is_approx)
                | (u64::from(head.sorted) << 1)
                | (u64::from(varies) << 2)
                | (u64::from(has_expr) << 3)
                | (u64::from(det) << 4);
            (count, typid, flags)
        })
    }
}
