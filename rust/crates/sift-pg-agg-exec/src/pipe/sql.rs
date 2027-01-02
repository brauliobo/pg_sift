use crate::abi::pg_leaves::u64_p;
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::common::{ERRCODE_INSUFFICIENT_PRIV, ERRCODE_INSUFFICIENT_RES, ERRCODE_UNDEFINED_FUNC, pg_run, pg_run_void};
use crate::host::{
    sift_agg_refusal_row, sift_rs_stats_miss_get, sift_rs_stats_misses_count, sift_rs_stats_misses_reset,
    sift_rs_stats_misses_sorted_order, sift_rs_stats_rollup_miss,
};
use crate::pipe::sql_host::{
    ApproxHash, PipeSqlCall, approx_text_hash, approx_vector_info, sketch_reference, stats_refusal, stats_reset,
    stats_share,
};
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::agg::{SAGG_GEN_PG, SAGG_OSA};
use sift_abi::handles::AggGenAgg;
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::approx::{approx_sketch_eligible, approx_vec_eligible, classify_approx_hash_kind};
use sift_host::SiftError;
use sift_pg_base::abi::consts::AGGGEN_INIT;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{McxtOps, McxtRef, borrow::PgRef};
use sift_pg_core::sys::hll::{
    SiftHll, sift_hll_add, sift_hll_check, sift_hll_estimate, sift_hll_hash_bytes, sift_hll_hash_i32,
    sift_hll_hash_i64, sift_hll_init, sift_hll_merge, sift_hll_merge_blob,
};
const STATS_MISSES: usize = 256;
sift_pg_base::pg_backend_local! {
    static LOCAL_REFUSED: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
    static LOCAL_LIMIT: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
}
fn bump_local(cell: &RefCell<Vec<i64>>, idx: c_int) {
    if idx < 0 {
        return;
    }
    let u = idx as usize;
    let mut v = cell.borrow_mut();
    if v.len() <= u {
        v.resize(u + 1, 0);
    }
    v[u] += 1;
}
fn read_local(cell: &RefCell<Vec<i64>>, idx: usize) -> i64 {
    cell.borrow().get(idx).copied().unwrap_or(0)
}
pub fn sift_stats_rollup_miss(rel: u32, slug: Option<&CStr>, fixable: bool, scans: i64, units: i64) {
    if let Some(slug) = slug {
        unsafe { sift_rs_stats_rollup_miss(rel, slug.as_ptr(), fixable, scans, units) };
    }
}
pub extern "C" fn sift_stats_share(s: c_int, n: i64) {
    if n != 0 {
        let _ = stats_share(i64::from(s), n);
    }
}
/// Counts why a query did not use the index, and the limit that it met.
pub fn count_refusal(why: c_int, lim: c_int) -> Result<(), SiftError> {
    LOCAL_REFUSED.with(|c| bump_local(c, why));
    LOCAL_LIMIT.with(|c| bump_local(c, lim));
    stats_refusal(i64::from(why), i64::from(lim))
}
pub fn sift_stats_refusal(why: c_int, lim: c_int) {
    pg_run_void(|| count_refusal(why, lim));
}
fn put_stat_row(call: PipeSqlCall<'_>, label: &str, val: i64) -> Result<(), SiftError> {
    let c_label = std::ffi::CString::new(label).unwrap_or_default();
    call.put_stat_cstr(&c_label, val)
}
pub extern "C" fn sift_rs_sql_stats_rows(
    fcinfo: Option<PgRef<'_, HostCallInfo>>,
    local: bool,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err.as_ptr(), || {
            let call = PipeSqlCall::new(fcinfo)?;
            let prep = call.stats_prepare(local)?;
            if !local && !prep.allowed {
                return Err(SiftError::host_sqlstate(
                    ERRCODE_INSUFFICIENT_PRIV,
                    "permission denied to read the counters of the server",
                )
                .with_detail(
                    "Only roles with the privileges of the \"pg_read_all_stats\" role may read what every session of the server did.",
                )
                .with_hint("sift.stats(local => true) returns the counters of this session."));
            }
            if !local && prep.table.is_null() {
                return Err(SiftError::host_sqlstate(
                    ERRCODE_INSUFFICIENT_RES,
                    "sift.stats: the counters of the server need shared memory",
                )
                .with_detail(prep.reason)
                .with_hint("sift.stats(local => true) returns the counters of this session."));
            }
            for i in 0..prep.n_stats {
                let (name, count) = prep.table.read_counter(i, local);
                call.put_stat_cstr(name, count)?;
            }
            for i in 1..prep.n_refuse {
                let val = if local { LOCAL_REFUSED.with(|c| read_local(c, i)) } else { prep.table.read_refused(i) };
                if val > 0 {
                    let (mut slug, mut text, mut action, mut limit) = (ptr::null(), ptr::null(), ptr::null(), false);
                    let ok = sift_agg_refusal_row(i as i32, &mut slug, &mut text, &mut action, &mut limit);
                    let slug_s = if ok { cstr_or_empty(slug) } else { "" };
                    put_stat_row(call, &format!("refused.{slug_s}"), val)?;
                }
            }
            for i in 0..prep.n_lim {
                let (name, val) = if local {
                    let v = LOCAL_LIMIT.with(|c| read_local(c, i));
                    if v <= 0 {
                        continue;
                    }
                    (prep.table.read_limit(i, true).0, v)
                } else {
                    let (n, v) = prep.table.read_limit(i, false);
                    if v <= 0 {
                        continue;
                    }
                    (n, v)
                };
                put_stat_row(call, &format!("limit.{}", name.to_string_lossy()), val)?;
            }
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_sql_stats_reset(err: Option<PgRef<'_, SiftErrBuf>>) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err.as_ptr(), || {
            LOCAL_REFUSED.with(|c| c.borrow_mut().fill(0));
            LOCAL_LIMIT.with(|c| c.borrow_mut().fill(0));
            stats_reset()?;
            sift_rs_stats_misses_reset();
            Ok(())
        })
    }
}
struct MissRow {
    rel: u32,
    tbl: u32,
    fixable: bool,
    index_only: bool,
    scans: i64,
    units: i64,
}
fn fetch_miss_row(idx: c_int, slug: &mut [c_char], advice: Option<&mut [c_char]>) -> Option<MissRow> {
    let mut r = MissRow { rel: 0, tbl: 0, fixable: false, index_only: false, scans: 0, units: 0 };
    let (ap, al) = advice.map_or((ptr::null_mut(), 0), |buf| (buf.as_mut_ptr(), buf.len()));
    let ok = unsafe {
        sift_rs_stats_miss_get(
            idx,
            &mut r.rel,
            &mut r.tbl,
            &mut r.fixable,
            &mut r.index_only,
            &mut r.scans,
            &mut r.units,
            slug.as_mut_ptr(),
            slug.len(),
            ap,
            al,
        )
    };
    ok.then_some(r)
}
pub extern "C" fn sift_rs_sql_suggest_indexes(
    fcinfo: Option<PgRef<'_, HostCallInfo>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err.as_ptr(), || {
            let call = PipeSqlCall::new(fcinfo)?;
            call.materialize()?;
            let n = sift_rs_stats_misses_count().max(0);
            let mut slug: [c_char; 256] = [0; 256];
            let mut advice: Vec<c_char> = vec![0; 4096];
            for i in 0..n {
                let Some(m) = fetch_miss_row(i, &mut slug, Some(&mut advice)) else { continue };
                if advice[0] == 0 {
                    continue;
                }
                call.put_suggest(
                    CStr::from_ptr(slug.as_ptr()),
                    m.scans,
                    m.rel,
                    m.tbl,
                    m.units,
                    CStr::from_ptr(advice.as_ptr()),
                )?;
            }
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_sql_col_rollup_misses(
    fcinfo: Option<PgRef<'_, HostCallInfo>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err.as_ptr(), || {
            let call = PipeSqlCall::new(fcinfo)?;
            call.materialize()?;
            let mut order = [0i32; STATS_MISSES];
            let n = sift_rs_stats_misses_sorted_order(order.as_mut_ptr(), STATS_MISSES as i32).max(0) as usize;
            let mut slug: [c_char; 256] = [0; 256];
            for &idx in order.iter().take(n) {
                let Some(m) = fetch_miss_row(idx, &mut slug, None) else { continue };
                if !m.index_only {
                    call.put_miss(CStr::from_ptr(slug.as_ptr()), m.scans, m.rel, m.fixable, m.units)?;
                }
            }
            Ok(())
        })
    }
}
fn approx_new_hll(cx: McxtRef<'_>) -> Result<PgRef<'_, SiftHll>, SiftError> {
    unsafe {
        let h = crate::common::pg_alloc_in::<SiftHll>(cx.as_ptr(), 1, 0, false)?;
        sift_hll_init(h, cx.as_ptr());
        sift_pg_base::pg::planner::live(h)
    }
}
unsafe fn approx_hash_datum_rs(kind: c_int, ah: Option<ApproxHash<'_>>, d: u64) -> Result<u64, SiftError> {
    unsafe {
        match kind {
            1 => Ok(sift_hll_hash_i32(i32::from(d as i16))),
            2 => Ok(sift_hll_hash_i32(d as i32)),
            3 => Ok(sift_hll_hash_i64(d as i64)),
            4 => approx_text_hash(d),
            5 => Ok(sift_hll_hash_bytes(sift_pg_base::guard::opt_slice(u64_p(d), 16))),
            _ => ah.ok_or_else(|| SiftError::invariant("missing approx hash state"))?.hash_extended(d),
        }
    }
}
pub fn approx_hash_simple_datum(typid: u32, d: u64) -> u64 {
    let kind = classify_approx_hash_kind(typid, true);
    pg_run(0, || unsafe { approx_hash_datum_rs(kind, None, d) })
}
pub extern "C" fn sift_rs_sql_approx_trans(
    fcinfo: Option<PgRef<'_, HostCallInfo>>,
    out: Option<&mut u64>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err.as_ptr(), || {
            let out = out.ok_or_else(|| SiftError::invariant("missing approx out"))?;
            let call = PipeSqlCall::new(fcinfo)?;
            let aggcxt = call.approx_context()?;
            let (n0, v0) = call.argument(0)?;
            let h = if !n0 { u64_p::<SiftHll>(v0) } else { approx_new_hll(aggcxt)?.as_ptr() };
            let (n1, v1) = call.argument(1)?;
            if !n1 {
                let info = call.approx_hash_info()?;
                let (kind, ah) = if info.missing {
                    let k = classify_approx_hash_kind(info.typid, info.deterministic);
                    match call.approx_hash_init(k, info.typid, info.collid)? {
                        Ok(st) => (k, st),
                        Err(ty) => {
                            return Err(SiftError::host_sqlstate(
                                ERRCODE_UNDEFINED_FUNC,
                                format!("could not identify an extended hash function for type {ty}"),
                            )
                            .with_hint("sift.approx_count_distinct needs a type with a hash operator class."));
                        }
                    }
                } else {
                    (info.kind, info.state)
                };
                sift_hll_add(h, approx_hash_datum_rs(kind, ah, v1)?);
            }
            *out = h as usize as u64;
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_sql_approx_combine(
    fcinfo: Option<PgRef<'_, HostCallInfo>>,
    out: Option<&mut u64>,
    isnull_out: Option<&mut bool>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err.as_ptr(), || {
            let out = out.ok_or_else(|| SiftError::invariant("missing approx out"))?;
            let isnull_out = isnull_out.ok_or_else(|| SiftError::invariant("missing approx isnull_out"))?;
            let call = PipeSqlCall::new(fcinfo)?;
            let (n0, v0) = call.argument(0)?;
            let (n1, v1) = call.argument(1)?;
            if n1 {
                *isnull_out = n0;
                if !n0 {
                    *out = v0;
                }
                return Ok(());
            }
            let dst = if n0 { approx_new_hll(call.approx_context()?)?.as_ptr() } else { u64_p::<SiftHll>(v0) };
            sift_hll_merge(dst, u64_p::<SiftHll>(v1).cast_const());
            *isnull_out = false;
            *out = dst as usize as u64;
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_sql_approx_serial(
    fcinfo: Option<PgRef<'_, HostCallInfo>>,
    out: Option<&mut u64>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err.as_ptr(), || {
            let out = out.ok_or_else(|| SiftError::invariant("missing approx out"))?;
            *out = PipeSqlCall::new(fcinfo)?.approx_serialize()?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_sql_approx_deserial(
    fcinfo: Option<PgRef<'_, HostCallInfo>>,
    out: Option<&mut u64>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err.as_ptr(), || {
            let out = out.ok_or_else(|| SiftError::invariant("missing approx out"))?;
            let call = PipeSqlCall::new(fcinfo)?;
            let h = approx_new_hll(call.approx_context()?)?.as_ptr();
            let blob = call.approx_deserialize()?;
            if !blob.is_empty() {
                if !sift_hll_check(blob.as_ptr(), blob.len() as u32) {
                    return Err(SiftError::corrupt_other_data("malformed sift.approx_count_distinct state"));
                }
                sift_hll_merge_blob(h, blob.as_ptr());
            }
            *out = h as usize as u64;
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_sql_approx_final(
    fcinfo: Option<PgRef<'_, HostCallInfo>>,
    out: Option<&mut i64>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err.as_ptr(), || {
            let out = out.ok_or_else(|| SiftError::invariant("missing approx out"))?;
            let (n0, v0) = PipeSqlCall::new(fcinfo)?.argument(0)?;
            *out = if n0 { 0 } else { sift_hll_estimate(u64_p::<SiftHll>(v0)) };
            Ok(())
        })
    }
}
pub(crate) unsafe fn sift_agg_agg_sketch(sp: &CSiftAggSpec, call: &CSiftAggCall) -> bool {
    if call.kind != SAGG_GEN_PG {
        return false;
    }
    let at = sp
        .calls
        .iter()
        .take_while(|c| !ptr::eq(*c, call))
        .filter(|c| c.kind == SAGG_GEN_PG || c.kind == SAGG_OSA)
        .count();
    pg_run(false, || {
        let (cnt, f) = sketch_reference(sp, at)?;
        Ok(approx_sketch_eligible(
            call.kind,
            call.fclause,
            call.nxcols,
            call.arg.src,
            call.arg.jleaf,
            call.arg.derive,
            cnt,
            (f & 1) != 0,
            (f & 2) != 0,
            (f & 4) != 0,
            (f & 8) != 0,
            (f & 16) != 0,
        ))
    })
}
pub extern "C" fn sift_agg_sketch_acc(blob: Option<PgRef<'_, u8>>, cx: Option<McxtRef<'_>>, out: Option<&mut Acc>) {
    pg_run_void(|| unsafe {
        let out = out.ok_or_else(|| SiftError::invariant("missing sketch acc out"))?;
        let cx = cx.unwrap_or_else(|| McxtRef::from_raw(ptr::null_mut()));
        let h = approx_new_hll(cx)?.as_ptr();
        sift_hll_merge_blob(h, blob.as_ptr());
        *out = Acc { n: AGGGEN_INIT, v0: h as usize as u64, v1: 0, aux: 0 };
        Ok(())
    });
}
/// Whether an approximate aggregate can read whole vectors.
pub fn sift_approx_vec_ok(ga: Option<&AggGenAgg>) -> Result<bool, SiftError> {
    let Some(ga) = ga else { return Ok(false) };
    let (cnt, typid, f) = approx_vector_info(ga)?;
    Ok(approx_vec_eligible((f & 1) != 0, (f & 2) != 0, cnt, (f & 4) != 0, (f & 8) != 0, typid, (f & 16) != 0))
}
