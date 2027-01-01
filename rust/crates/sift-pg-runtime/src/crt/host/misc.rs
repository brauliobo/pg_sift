use crate::bm25::pg_b::exports_plan::CSiftIndexStats;
use crate::crt::explain_json::{
    ExplainLine, sift_explain_end, sift_explain_int, sift_explain_pct, sift_rs_r3_explain_format_refusal,
};
use crate::crt::host::cache_prog;
use crate::crt::host::cache_prog::CSiftPhase;
use crate::crt::host::leaf::op;
use crate::crt::host::prog_sql::{explain_resource_inner, resource_identity_inner};
use crate::crt::host::sift_par_host_pfree;
use crate::crt::host::{pg, pg_syms};
use crate::crt::memcensus_limits::{
    CCtxSum, sift_rs_r3_census_stmt_abort, sift_rs_r3_census_stmt_begin, sift_rs_r3_census_stmt_end,
};
#[cfg(feature = "testing")]
use crate::crt::memcensus_limits::{CLimitRow, sift_rs_r3_limits_assign, sift_rs_r3_limits_parse};
use crate::crt::small::{
    sift_rs_r3_build_guard_check, sift_rs_r3_collation_ascii_lower, sift_rs_r3_default_btree_opclass,
    sift_rs_r3_default_btree_opfamily, sift_rs_r3_follow_is_refreshing, sift_rs_r3_follow_set_refreshing,
    sift_rs_r3_wait,
};
use crate::csys::sql_api::opt_cstr;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgExplainState};
use sift_host::SiftError;
use sift_pg_base::guard;
use sift_pg_base::pg::SqlCall;
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_explain_is_text(es: &PgExplainState) -> bool => pg::sift_crt_pg_explain_text_format(ptr::from_ref(es).cast_mut()) != 0;
    pub(crate) fn sift_r3_host_explain_is_verbose(es: &PgExplainState) -> bool => pg::sift_crt_pg_verbose(ptr::from_ref(es).cast_mut().cast()) != 0;
    pub(crate) fn sift_r3_host_explain_prop_int(es: &PgExplainState, prop: &CStr, unit: Option<&CStr>, v: i64) => { let unit = unit.map_or(ptr::null(), CStr::as_ptr); pg_global::result(|| pg::sift_crt_pg_explain_int(ptr::from_ref(es).cast_mut(), prop.as_ptr(), unit, v)); };
    pub(crate) fn sift_r3_host_explain_prop_float(es: &PgExplainState, prop: &CStr, unit: &CStr, v: f64, nd: c_int) => { pg_global::result(|| pg::sift_crt_pg_explain_float(ptr::from_ref(es).cast_mut(), prop.as_ptr(), unit.as_ptr(), v.to_bits(), i64::from(nd))); };
    pub(crate) fn sift_r3_host_explain_prop_text(es: &PgExplainState, label: &CStr, text: &CStr) => { pg_global::result(|| pg::sift_crt_pg_explain_text(ptr::from_ref(es).cast_mut(), label.as_ptr(), text.as_ptr())); };
    pub(crate) fn sift_r3_host_wait_latch(wait_event: u32, ms: i64) -> Result<(), SiftError> => pg::sift_crt_pg_wait_latch(u64::from(wait_event), ms);
    pub(crate) fn sift_r3_host_coll_ascii_lower_probe(collid: u32) -> Result<bool, SiftError> => pg::sift_crt_pg_lower_ascii(u64::from(collid)).map(|v| v != 0);
    pub(crate) fn sift_r3_host_get_default_btree_opclass(type_oid: u32) -> Result<u32, SiftError> => pg::sift_crt_pg_default_class(u64::from(type_oid));
}
super::host_fns! {
    pub(crate) fn sift_r3_host_coll_ctype_is_c(collid: u32) -> bool => unsafe { pg::sift_crt_pg_ctype_c(collid) };
    pub(crate) fn sift_r3_host_coll_is_utf8_det(collid: u32) -> bool => unsafe { pg::sift_crt_pg_deterministic(collid) };
    pub(crate) fn sift_r3_host_opclass_memo_begin() -> u64 => unsafe { pg::sift_crt_pg_memo_begin() };
    pub(crate) fn sift_r3_host_opclass_memo_valid(gen_id: u64) -> bool => unsafe { pg::sift_crt_pg_memo_valid((&raw const gen_id).cast()) != 0 };
    pub(crate) fn sift_r3_host_opclass_memo_slot() -> usize => unsafe { pg::sift_crt_pg_opclass_slot() as usize };
    pub(crate) fn sift_r3_host_get_opclass_family(opclass: u32) -> u32 => unsafe { pg_syms::get_opclass_family(opclass) };
    pub(crate) fn sift_r3_host_census_kb() -> i32 => unsafe { pg_syms::sift_r3_census_kb_val };
}
fn children(parent: &HostMemCtx) -> impl Iterator<Item = &HostMemCtx> {
    // SAFETY: a context and its children stay while this backend does nothing else with them.
    let first = unsafe { cache_prog::first_child(parent) };
    core::iter::successors(first, |&cx| unsafe { cache_prog::next_child(cx) })
}
fn context_name(cx: &HostMemCtx) -> Option<&CStr> {
    // SAFETY: the context is live, and its name is null or a string literal.
    unsafe { opt_cstr(pg::sift_crt_pg_context_name(cx.as_ptr())) }
}
fn has_name(cx: &HostMemCtx, test: impl FnOnce(&[u8]) -> bool) -> bool {
    test(context_name(cx).map_or(b"", CStr::to_bytes))
}
fn allocated(cx: Option<&HostMemCtx>) -> usize {
    // SAFETY: the context is live.
    cx.map_or(0, |cx| unsafe { pg_syms::MemoryContextMemAllocated(cx.as_ptr(), true) })
}
/// Adds up our contexts below `parent` by name; returns their bytes.
fn walk_sift_contexts(parent: &HostMemCtx, sums: &mut [CCtxSum], used: &mut usize) -> usize {
    let mut total = 0;
    for cx in children(parent) {
        if !has_name(cx, |name| name.starts_with(b"sift")) {
            total += walk_sift_contexts(cx, sums, used);
            continue;
        }
        let bytes = allocated(Some(cx));
        let name = context_name(cx);
        // SAFETY: the names of the sums are those of contexts that were found above.
        let same = |sum: &CCtxSum| unsafe { opt_cstr(sum.name) == name };
        let found = sums[..*used].iter().position(same).unwrap_or(*used);
        if found == *used && *used < sums.len() {
            sums[found] = CCtxSum { name: name.map_or(ptr::null(), CStr::as_ptr), n: 0, bytes: 0 };
            *used += 1;
        }
        if found < *used {
            sums[found].n += 1;
            sums[found].bytes += bytes;
        }
        total += bytes;
    }
    total
}
/// What the backend holds now; `with_db` adds the name of its database.
pub(crate) struct CensusSample {
    pub(crate) hwm_kb: i64,
    pub(crate) top: usize,
    pub(crate) kept: usize,
    pub(crate) cache: usize,
    pub(crate) pid: i32,
    pub(crate) db: Option<String>,
}
pub(crate) fn sift_r3_host_census_sample(with_db: bool) -> CensusSample {
    // SAFETY: the contexts are the global ones of this backend, and the name is a C string of this one.
    unsafe {
        let mut usage = <pg_syms::CRusage as sift_pg_base::zero::FromZeros>::new_zeroed();
        let hwm_kb = if pg_syms::getrusage(0, &mut usage) == 0 { usage.ru_maxrss } else { 0 };
        let top_cx = pg_syms::TopMemoryContext.cast::<HostMemCtx>().as_ref();
        let portals = top_cx.and_then(|top| children(top).find(|cx| has_name(cx, |n| n == b"TopPortalContext")));
        let top = allocated(top_cx);
        let transient = allocated(pg_syms::MessageContext.cast::<HostMemCtx>().as_ref())
            + allocated(pg_syms::TopTransactionContext.cast::<HostMemCtx>().as_ref())
            + allocated(portals);
        let db = with_db
            .then(|| opt_cstr(pg_syms::get_database_name(pg_syms::MyDatabaseId)))
            .flatten()
            .map(|name| name.to_string_lossy().into_owned());
        CensusSample {
            hwm_kb,
            top,
            kept: top.saturating_sub(transient),
            cache: allocated(pg_syms::CacheMemoryContext.cast::<HostMemCtx>().as_ref()),
            pid: pg_syms::MyProcPid,
            db,
        }
    }
}
pub(crate) fn sift_r3_host_census_collect_sift_ctxs(sums: &mut [CCtxSum], out_nsums: &mut i32, out_total: &mut usize) {
    let mut used = 0;
    // SAFETY: the context is the one of this backend.
    let top = unsafe { pg_syms::TopMemoryContext.cast::<HostMemCtx>().as_ref() };
    *out_total = top.map_or(0, |top| walk_sift_contexts(top, sums, &mut used));
    *out_nsums = used as i32;
}
pub(crate) fn sift_r3_host_wait_event_new(name: &CStr) -> u32 {
    // SAFETY: `name` is NUL-terminated.
    unsafe { sift_pg_sys::pg::WaitEventExtensionNew(name.as_ptr()) }
}
pub(crate) fn sift_r3_host_census_log(line: &CStr) {
    // SAFETY: `line` is NUL-terminated.
    unsafe { pg::sift_crt_pg_log_server(line.as_ptr().cast()) };
}

pub(crate) unsafe extern "C" fn sift_resource_identity(
    id: c_int,
    schema: *mut usize,
    identity: *mut usize,
) -> *const CSiftPhase {
    unsafe {
        pg_global::result_out(ptr::null(), |out| {
            let (version, named, phase) = resource_identity_inner(id)?;
            schema.cast::<[usize; 2]>().write(version);
            identity.cast::<[usize; 4]>().write(named);
            *out = ptr::from_ref(phase);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_explain_resource(es: *mut PgExplainState, id: c_int) {
    unsafe { pg_global::result(|| explain_resource_inner(&*es, id)) };
}
pub unsafe extern "C" fn sift_explain_wanted(es: *mut PgExplainState) -> bool {
    unsafe { pg::sift_crt_pg_explain_state(es) != 0 }
}
pub unsafe fn sift_explain_index(es: *mut PgExplainState, indexoid: u32) {
    unsafe {
        if !sift_explain_wanted(es) {
            return;
        }
        let mut st = CSiftIndexStats::default();
        let ok = pg_global::result_out(false, |out| {
            *out = op::explain_index_stats(&mut st, u64::from(indexoid))?;
            Ok(())
        });
        if !ok {
            return;
        }
        let es = &*es;
        let mut ln = ExplainLine::new(c"Sift Index State");
        sift_explain_int(es, &mut ln, c"Sift Segments", None, Some(c"segments"), st.segments, 1);
        sift_explain_int(es, &mut ln, c"Sift Buffered Rows", None, Some(c"buffered rows"), st.buffered_rows, 1);
        let pct = if st.rows != 0 { 100.0 * (st.dead_rows as f64) / (st.rows as f64) } else { 0.0 };
        sift_explain_pct(es, &mut ln, c"Sift Dead Percent", c"dead", pct, 0);
        sift_explain_end(es, ln);
    }
}
#[repr(C)]
struct CRefusalNoteView {
    arm: *const c_char,
    slug: *const c_char,
    reason: *const c_char,
    candidate: *const c_char,
    candidate_oid: u32,
    candidate_name: *const c_char,
    candidate_am: *const c_char,
    cube_ordinal: c_int,
    scan_cost: f64,
    normal_cost: f64,
    coverage: f64,
    linked_ratio: f64,
}
pub(crate) unsafe fn sift_crt_explain_print_refusals(es: *mut PgExplainState) -> Result<(), SiftError> {
    unsafe {
        let mut notes_ptr: *mut CRefusalNoteView = ptr::null_mut();
        let n = pg::sift_crt_pg_take_refusals((&raw mut notes_ptr).cast()) as usize;
        if n == 0 || notes_ptr.is_null() {
            return Ok(());
        }
        let notes = sift_pg_base::guard::opt_slice(notes_ptr, n);
        let is_text = sift_r3_host_explain_is_text(&*es);
        let res = (|| -> Result<(), SiftError> {
            if is_text {
                for note in notes {
                    let mut line: [c_char; 512] = [0; 512];
                    sift_rs_r3_explain_format_refusal(
                        note.candidate_oid != 0,
                        note.candidate,
                        note.candidate_name,
                        note.candidate_am,
                        note.cube_ordinal,
                        note.coverage,
                        note.linked_ratio,
                        note.scan_cost,
                        note.slug,
                        note.reason,
                        &mut line,
                    );
                    pg::sift_crt_pg_explain_text(es, c"Sift Refusal".as_ptr(), line.as_ptr())?;
                }
            } else {
                let grp_name = crate::ffi_ptr(c"Sift Refusals".as_ptr());
                pg::sift_crt_pg_open_group(es, grp_name, grp_name, 0)?;
                for note in notes {
                    pg::sift_crt_pg_open_group(es, crate::ffi_ptr(c"Sift Refusal".as_ptr()), ptr::null_mut(), 1)?;
                    let txt = |k: &CStr, v: *const c_char| pg::sift_crt_pg_explain_text(es, k.as_ptr(), v);
                    txt(c"Arm", note.arm)?;
                    txt(c"Slug", note.slug)?;
                    txt(c"Reason", note.reason)?;
                    txt(c"Candidate", note.candidate)?;
                    if note.candidate_oid != 0 {
                        pg::sift_crt_pg_explain_uint(
                            es,
                            c"Candidate OID".as_ptr(),
                            ptr::null(),
                            u64::from(note.candidate_oid),
                        )?;
                        if !note.candidate_name.is_null() {
                            txt(c"Candidate Index", note.candidate_name)?;
                        }
                        if !note.candidate_am.is_null() {
                            txt(c"Access Method", note.candidate_am)?;
                        }
                        if note.cube_ordinal >= 0 {
                            pg::sift_crt_pg_explain_int(
                                es,
                                c"Cube".as_ptr(),
                                ptr::null(),
                                i64::from(note.cube_ordinal),
                            )?;
                        }
                        let flt = |k: &CStr, u: Option<&CStr>, val: f64, nd: i64| {
                            let up = u.map_or(ptr::null(), CStr::as_ptr);
                            pg::sift_crt_pg_explain_float(es, k.as_ptr(), up, val.to_bits(), nd)
                        };
                        if note.coverage >= 0.0 {
                            flt(c"Coverage", Some(c"%"), note.coverage * 100.0, 1)?;
                        }
                        if note.linked_ratio >= 0.0 {
                            flt(c"Linked Row Ratio", Some(c"%"), note.linked_ratio * 100.0, 1)?;
                        }
                        if note.scan_cost > 0.0 {
                            flt(c"Scan Cost", None, note.scan_cost, 2)?;
                        }
                        if note.normal_cost >= 0.0 {
                            flt(c"Normal Cost", None, note.normal_cost, 2)?;
                        }
                    }
                    pg::sift_crt_pg_close_group(es, crate::ffi_ptr(c"Sift Refusal".as_ptr()), ptr::null_mut(), 1)?;
                }
                pg::sift_crt_pg_close_group(
                    es,
                    crate::ffi_ptr(c"Sift Refusals".as_ptr()),
                    crate::ffi_ptr(c"Sift Refusals".as_ptr()),
                    0,
                )?;
            }
            Ok(())
        })();
        sift_par_host_pfree(notes_ptr.cast());
        res
    }
}
pub(crate) use crate::crt::host::leaf::op_par::init_explain as sift_explain_init;
pub unsafe extern "C" fn sift_wait(w: u32, ms: i64) {
    unsafe { pg_global::result(|| sift_rs_r3_wait(w, ms)) };
}
pub unsafe extern "C" fn sift_collation_ascii_lower(collid: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = sift_rs_r3_collation_ascii_lower(collid)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_default_btree_opclass(type_oid: u32) -> u32 {
    unsafe {
        pg_global::result_out(0u32, |out| {
            *out = sift_rs_r3_default_btree_opclass(type_oid)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_default_btree_opfamily(type_oid: u32) -> u32 {
    unsafe {
        pg_global::result_out(0u32, |out| {
            *out = sift_rs_r3_default_btree_opfamily(type_oid)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_wal_snapshot_conflict(index: *mut HostRel, blk: u32, horizon: u64) -> bool {
    unsafe {
        pg_result_out(index, false, |out| {
            *out = pg::sift_crt_pg_log_reuse(index.cast(), u64::from(blk), horizon)? != 0;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_log_pages(index: *mut HostRel, bufs: *mut c_int, srcs: *mut *mut c_char, n: c_int) {
    unsafe {
        pg_result(index, || pg::sift_crt_pg_log_pages(index.cast(), bufs.cast(), srcs.cast(), i64::from(n)));
    }
}
pub unsafe extern "C" fn sift_depend_scan_begin(s: *mut c_void, classid: u32, objid: u32, dep: bool) {
    unsafe {
        pg_global::result(|| {
            pg::sift_crt_pg_depend_begin(s.cast(), u64::from(classid), u64::from(objid), u64::from(dep))
        });
    }
}
pub unsafe extern "C" fn sift_depend_scan_next(s: *mut c_void, e: *mut c_void) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = pg::sift_crt_pg_depend_next(s.cast(), e.cast())? != 0;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_depend_scan_end(s: *mut c_void) {
    unsafe { pg_global::result(|| pg::sift_crt_pg_depend_end(s.cast())) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_owner_sql(rel: u32, q: *const c_void) {
    unsafe {
        pg_global::result(|| pg::sift_crt_pg_owner_sql(crate::ffi_ptr(q), u64::from(rel)));
    }
}
pub(crate) fn sift_crt_scope_refresh_as_owner(call: &SqlCall<'_>) -> Result<(), SiftError> {
    let prev = sift_rs_r3_follow_set_refreshing(true);
    let res = unsafe { crate::crt::host::leaf::op_rt::scope_refresh_owner(call) };
    let _ = sift_rs_r3_follow_set_refreshing(prev);
    res
}
pub(crate) fn sift_crt_in_follow_refresh() -> bool {
    sift_rs_r3_follow_is_refreshing()
}
fn build_check_raise(other: Option<&CStr>, max_len: usize) {
    let other = other.map_or(ptr::null(), CStr::as_ptr);
    // SAFETY: both builds are C strings or null.
    unsafe {
        pg_global::result(|| sift_rs_r3_build_guard_check(pg_syms::sift_library_build(), other, max_len));
    }
}
pub unsafe fn sift_parallel_check_build() {
    if unsafe { pg::sift_crt_pg_parallel_worker() != 0 } {
        let sess = unsafe { pg_syms::sift_r3_session_build_val };
        build_check_raise(unsafe { opt_cstr(sess) }, 0);
    }
}
pub unsafe extern "C" fn sift_bgw_stamp_build(bw: *mut c_void) {
    unsafe { pg::sift_crt_pg_stamp_worker(bw.cast(), pg_syms::sift_library_build()) };
}
pub unsafe extern "C" fn sift_bgw_check_build() {
    build_check_raise(unsafe { opt_cstr(pg::sift_crt_pg_worker_build()) }, pg_syms::SIFT_DSM_CODE_ID_BYTES - 1);
}
pub(crate) use crate::crt::host::leaf::op_par::init_build_guard as sift_build_guard_init;
pub(crate) extern "C" fn sift_crt_census_stmt_begin() {
    sift_rs_r3_census_stmt_begin();
}
pub(crate) extern "C" fn sift_crt_census_stmt_abort() {
    sift_rs_r3_census_stmt_abort();
}
pub(crate) unsafe extern "C" fn sift_crt_census_stmt_end(query: *const c_char) {
    unsafe { sift_rs_r3_census_stmt_end(query) };
}
#[cfg(feature = "testing")]
pub(crate) use crate::crt::host::leaf::op_par::init_census as sift_memcensus_init;
#[cfg(feature = "testing")]
pub(crate) use crate::crt::host::leaf::op_par::init_limits as sift_limits_init;
#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn sift_crt_limits_parse(
    nv: *const c_char,
    rows: *const CLimitRow,
    defs: *const i64,
    n: usize,
    ov: *mut i64,
    em: *mut c_char,
    emc: usize,
    eh: *mut c_char,
    ehc: usize,
) -> bool {
    unsafe { sift_rs_r3_limits_parse(nv, rows, defs, n, ov, em, emc, eh, ehc) }
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_crt_limits_assign(ov: *const i64, defs: *const i64, eff: *mut i64, n: usize) {
    unsafe { sift_rs_r3_limits_assign(ov, defs, eff, n) };
}
#[cfg(feature = "testing")]
pub(crate) fn sift_crt_test_limits(rows: &mut sift_pg_base::pg::sql_call::SetRows<'_>) -> Result<(), SiftError> {
    // SAFETY: the limit table is static, and the values are made for their columns.
    unsafe {
        let count = pg::sift_crt_pg_limit_count() as usize;
        let limit_rows: *const CLimitRow = pg::sift_crt_pg_limit_rows().cast();
        let (limits, defs, eff) = (
            sift_pg_base::guard::opt_slice(limit_rows, count),
            sift_pg_base::guard::opt_slice(pg::sift_crt_pg_defaults(), count),
            sift_pg_base::guard::opt_slice(pg::sift_crt_pg_effective().cast_const(), count),
        );
        for i in 0..count {
            let d0 = pg::sift_crt_pg_cstring_text(limits[i].id)?;
            let d1 = pg::sift_crt_pg_cstring_text(limits[i].macro_name)?;
            let vals = [d0, d1, defs[i] as usize, eff[i] as usize, usize::from(limits[i].hooked)];
            rows.put(&vals, &[false; 5])?;
        }
        Ok(())
    }
}
