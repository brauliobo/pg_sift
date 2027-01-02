use crate::bm25::pg_b::exports_plan::CSiftIndexStats;
use crate::crt::explain_json::sift_rs_r3_explain_format_refusal;
use crate::crt::host::cache_prog::{self, CSiftPhase};
use crate::crt::host::leaf::op;
use crate::crt::host::prog_sql::{explain_resource, resource_identity_inner};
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
use sift_pg_base::pg::SqlCall;
use sift_pg_base::pg::explain::{Explain, ExplainLine, Property, Show};
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
pub(crate) fn sift_r3_host_coll_ascii_lower_probe(collid: u32) -> Result<bool, SiftError> {
    Ok(sift_pg_base::pg::guard(|| unsafe {
        let low = sift_pg_sys::pg::str_tolower(c"ABCDEFGHIJKLMNOPQRSTUVWXYZ".as_ptr(), 26, collid);
        let ok = sift_pg_base::cstr::cstr_bytes(low) == b"abcdefghijklmnopqrstuvwxyz";
        sift_pg_sys::pg::pfree(low.cast());
        ok
    })?)
}
super::host_fns! { safe
    pub(crate) fn sift_r3_host_wait_latch(wait_event: u32, ms: i64) -> Result<(), SiftError> => pg::sift_crt_pg_wait_latch(u64::from(wait_event), ms);
    pub(crate) fn sift_r3_host_get_default_btree_opclass(type_oid: u32) -> Result<u32, SiftError> => pg::sift_crt_pg_default_class(u64::from(type_oid));
    pub(crate) fn sift_r3_host_coll_ctype_is_c(collid: u32) -> bool => pg::sift_crt_pg_ctype_c(collid);
    pub(crate) fn sift_r3_host_coll_is_utf8_det(collid: u32) -> bool => pg::sift_crt_pg_deterministic(collid);
    pub(crate) fn sift_r3_host_opclass_memo_begin() -> u64 => pg::sift_crt_pg_memo_begin();
    pub(crate) fn sift_r3_host_opclass_memo_valid(gen_id: u64) -> bool => pg::sift_crt_pg_memo_valid(&gen_id) != 0;
    pub(crate) fn sift_r3_host_opclass_memo_slot() -> usize => pg::sift_crt_pg_opclass_slot() as usize;
    pub(crate) fn sift_r3_host_get_opclass_family(opclass: u32) -> u32 => sift_pg_sys::pg::get_opclass_family(opclass);
    pub(crate) fn sift_r3_host_census_kb() -> i32 => pg_syms::sift_r3_census_kb_val;
    pub(crate) fn sift_r3_host_wait_event_new(name: &CStr) -> u32 => sift_pg_sys::pg::WaitEventExtensionNew(name.as_ptr());
}
fn children(parent: &HostMemCtx) -> impl Iterator<Item = &HostMemCtx> {
    core::iter::successors(cache_prog::first_child(parent), |&cx| cache_prog::next_child(cx))
}
fn context_name(cx: &HostMemCtx) -> Option<&CStr> {
    let off = sift_pg_base::sys::pg_layout().mcxt_name;
    // SAFETY: the context is live, and its name is null or a string literal.
    unsafe {
        let bytes =
            sift_pg_base::guard::opt_slice(cx.as_ptr().cast::<u8>(), off + core::mem::size_of::<*const c_char>());
        let name = bytes[off..].as_ptr().cast::<*const c_char>().read_unaligned();
        opt_cstr(name)
    }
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
pub(crate) fn sift_r3_host_census_log(line: &CStr) {
    // SAFETY: `line` is NUL-terminated.
    unsafe {
        if sift_pg_sys::pg::errstart(sift_pg_sys::pg::PG_LOG_SERVER_ONLY, ptr::null()) {
            let _ = sift_pg_sys::pg::errhidestmt(true);
            let _ = sift_pg_sys::pg::errhidecontext(true);
            let _ = sift_pg_sys::pg::errmsg_internal(c"%s".as_ptr(), line.as_ptr());
            sift_pg_sys::pg::errfinish(ptr::null(), 0, ptr::null());
        }
    };
}

pub(crate) extern "C" fn sift_resource_identity(
    id: c_int,
    schema: Option<&mut [usize; 2]>,
    identity: Option<&mut [usize; 4]>,
) -> *const CSiftPhase {
    let (Some(schema), Some(identity)) = (schema, identity) else { return ptr::null() };
    pg_global::result_out(ptr::null(), |out| {
        let (version, named, phase) = resource_identity_inner(id)?;
        *schema = version;
        *identity = named;
        *out = ptr::from_ref(phase);
        Ok(())
    })
}
pub unsafe extern "C" fn sift_explain_resource(es: *mut PgExplainState, id: c_int) {
    unsafe { pg_global::result(|| explain_resource(&*es, id)) };
}
pub unsafe extern "C" fn sift_explain_wanted(es: *mut PgExplainState) -> bool {
    unsafe { es.as_ref() }.is_some_and(|es| pg::sift_crt_pg_explain_state(es) != 0)
}
pub unsafe fn sift_explain_index(es: *mut PgExplainState, indexoid: u32) {
    unsafe {
        if sift_explain_wanted(es) {
            pg_global::result(|| explain_index(&*es, indexoid));
        }
    }
}
fn explain_index(es: &PgExplainState, indexoid: u32) -> Result<(), SiftError> {
    let mut st = CSiftIndexStats::default();
    if !op::explain_index_stats(&mut st, u64::from(indexoid))? {
        return Ok(());
    }
    let dead = if st.rows != 0 { 100.0 * (st.dead_rows as f64) / (st.rows as f64) } else { 0.0 };
    let mut line = ExplainLine::new(es, c"Sift Index State");
    line.integer(c"Sift Segments", "segments", st.segments, Show::Always)?;
    line.integer(c"Sift Buffered Rows", "buffered rows", st.buffered_rows, Show::Always)?;
    line.percent(c"Sift Dead Percent", "dead", dead)?;
    Ok(line.show()?)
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
pub(crate) fn sift_crt_explain_print_refusals(es: &PgExplainState) -> Result<(), SiftError> {
    unsafe {
        let ns = sift_pg_agg_plan::plan::pb::exports::agg_explain_take();
        let n = sift_pg_sys::pg::list_length(ns.cast()).max(0) as usize;
        if n == 0 {
            return Ok(());
        }
        let mut notes = Vec::with_capacity(n);
        for i in 0..n {
            notes.push((*sift_pg_sys::pg::list_nth_cell(ns.cast(), i)).ptr_value.cast::<CRefusalNoteView>().read());
        }
        if es.is_text() {
            for note in &notes {
                let mut line: [c_char; 512] = [0; 512];
                let opt_str = |p: *const c_char| (!p.is_null()).then(|| sift_pg_base::guard::cstr_or_empty(p));
                sift_rs_r3_explain_format_refusal(
                    sift_maint::explain::FormatExplainRefusalArgs {
                        has_oid: note.candidate_oid != 0,
                        cand: sift_pg_base::guard::cstr_or_empty(note.candidate),
                        candidate_name: opt_str(note.candidate_name),
                        candidate_am: opt_str(note.candidate_am),
                        cube_ordinal: note.cube_ordinal,
                        coverage: note.coverage,
                        linked_ratio: note.linked_ratio,
                        scan_cost: note.scan_cost,
                        slug: sift_pg_base::guard::cstr_or_empty(note.slug),
                        reason: sift_pg_base::guard::cstr_or_empty(note.reason),
                    },
                    &mut line,
                );
                es.text(c"Sift Refusal", CStr::from_ptr(line.as_ptr()))?;
            }
        } else {
            es.open_group(c"Sift Refusals", Some(c"Sift Refusals"), false)?;
            for note in &notes {
                es.open_group(c"Sift Refusal", None, true)?;
                let txt = |k: &CStr, v: *const c_char| es.text(k, CStr::from_ptr(v));
                txt(c"Arm", note.arm)?;
                txt(c"Slug", note.slug)?;
                txt(c"Reason", note.reason)?;
                txt(c"Candidate", note.candidate)?;
                if note.candidate_oid != 0 {
                    es.unsigned(c"Candidate OID", u64::from(note.candidate_oid))?;
                    if !note.candidate_name.is_null() {
                        txt(c"Candidate Index", note.candidate_name)?;
                    }
                    if !note.candidate_am.is_null() {
                        txt(c"Access Method", note.candidate_am)?;
                    }
                    if note.cube_ordinal >= 0 {
                        es.integer(c"Cube", i64::from(note.cube_ordinal))?;
                    }
                    if note.coverage >= 0.0 {
                        es.measure(c"Coverage", Some(c"%"), Property::Float(note.coverage * 100.0, 1))?;
                    }
                    if note.linked_ratio >= 0.0 {
                        es.measure(c"Linked Row Ratio", Some(c"%"), Property::Float(note.linked_ratio * 100.0, 1))?;
                    }
                    if note.scan_cost > 0.0 {
                        es.measure(c"Scan Cost", None, Property::Float(note.scan_cost, 2))?;
                    }
                    if note.normal_cost >= 0.0 {
                        es.measure(c"Normal Cost", None, Property::Float(note.normal_cost, 2))?;
                    }
                }
                es.close_group(c"Sift Refusal", None, true)?;
            }
            es.close_group(c"Sift Refusals", Some(c"Sift Refusals"), false)?;
        }
        Ok(())
    }
}
pub(crate) use crate::crt::host::leaf::op_par::init_explain as sift_explain_init;
pub extern "C" fn sift_wait(w: u32, ms: i64) {
    pg_global::result(|| sift_rs_r3_wait(w, ms));
}
pub extern "C" fn sift_collation_ascii_lower(collid: u32) -> bool {
    pg_global::result_out(false, |out| {
        *out = sift_rs_r3_collation_ascii_lower(collid)?;
        Ok(())
    })
}
pub extern "C" fn sift_default_btree_opclass(type_oid: u32) -> u32 {
    pg_global::result_out(0u32, |out| {
        *out = sift_rs_r3_default_btree_opclass(type_oid)?;
        Ok(())
    })
}
pub extern "C" fn sift_default_btree_opfamily(type_oid: u32) -> u32 {
    pg_global::result_out(0u32, |out| {
        *out = sift_rs_r3_default_btree_opfamily(type_oid)?;
        Ok(())
    })
}
pub unsafe extern "C" fn sift_wal_snapshot_conflict(index: *mut HostRel, blk: u32, horizon: u64) -> bool {
    unsafe {
        pg_result_out(index, false, |out| {
            *out = pg::sift_crt_pg_log_reuse(&*index, u64::from(blk), horizon)? != 0;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_log_pages(index: *mut HostRel, bufs: *mut c_int, srcs: *mut *mut c_char, n: c_int) {
    unsafe {
        pg_result(index, || pg::sift_crt_pg_log_pages(index.cast(), bufs.cast(), srcs.cast(), i64::from(n)));
    }
}
pub extern "C" fn sift_depend_scan_begin(
    s: Option<&mut sift_abi::handles::SiftDependScan>,
    classid: u32,
    objid: u32,
    dep: bool,
) {
    let Some(s) = s else { return };
    unsafe {
        pg_global::result(|| pg::sift_crt_pg_depend_begin(&mut *ptr::from_mut(s).cast(), classid, objid, dep));
    }
}
pub extern "C" fn sift_depend_scan_next(
    s: Option<&mut sift_abi::handles::SiftDependScan>,
    e: Option<&mut sift_abi::handles::SiftDependEdge>,
) -> bool {
    let (Some(s), Some(e)) = (s, e) else { return false };
    unsafe {
        pg_global::result_out(false, |out| {
            *out = pg::sift_crt_pg_depend_next(&mut *ptr::from_mut(s).cast(), &mut *ptr::from_mut(e).cast())?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_depend_scan_end(s: Option<&mut sift_abi::handles::SiftDependScan>) {
    let Some(s) = s else { return };
    unsafe { pg_global::result(|| pg::sift_crt_pg_depend_end(&mut *ptr::from_mut(s).cast())) };
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_owner_sql(rel: u32, q: Option<&sift_abi::handles::SiftOwnerSql>) {
    let Some(q) = q else { return };
    unsafe {
        pg_global::result(|| pg::sift_crt_pg_owner_sql(&*ptr::from_ref(q).cast(), rel));
    }
}
pub(crate) fn sift_crt_scope_refresh_as_owner(call: &SqlCall<'_>) -> Result<(), SiftError> {
    let prev = sift_rs_r3_follow_set_refreshing(true);
    let res = crate::crt::host::leaf::op_rt::scope_refresh_owner(call);
    let _ = sift_rs_r3_follow_set_refreshing(prev);
    res
}
pub(crate) fn sift_crt_in_follow_refresh() -> bool {
    sift_rs_r3_follow_is_refreshing()
}
fn build_check_raise(other: Option<&CStr>, max_len: usize) {
    let other = other.and_then(|s| s.to_str().ok()).unwrap_or("");
    unsafe {
        let lib = opt_cstr(pg_syms::sift_library_build()).and_then(|s| s.to_str().ok()).unwrap_or("");
        pg_global::result(|| sift_rs_r3_build_guard_check(lib, other, max_len));
    }
}
pub fn sift_parallel_check_build() {
    unsafe {
        if pg::sift_crt_pg_parallel_worker() != 0 {
            let sess = pg_syms::sift_r3_session_build_val;
            build_check_raise(opt_cstr(sess), 0);
        }
    }
}
pub extern "C" fn sift_bgw_stamp_build(bw: Option<&mut sift_pg_sys::pg::BackgroundWorker>) {
    let Some(bw) = bw else { return };
    let bw: *mut c_void = ptr::from_mut(bw).cast();
    unsafe {
        let extra = &mut (*bw.cast::<sift_pg_sys::pg::BackgroundWorker>()).bgw_extra;
        let dst = &mut extra[crate::maint::SIFT_BGW_BUILD_OFFSET..][..pg_syms::SIFT_DSM_CODE_ID_BYTES];
        crate::crt::copy_cstr(dst, &sift_pg_base::cstr::cstr_lossy(pg_syms::sift_library_build()));
    }
}
pub extern "C" fn sift_bgw_check_build() {
    let off = crate::maint::SIFT_BGW_BUILD_OFFSET;
    let build = unsafe {
        sift_pg_sys::pg::MyBgworkerEntry
            .as_ref()
            .and_then(|e| e.bgw_extra.get(off..))
            .and_then(|s| opt_cstr(s.as_ptr()))
    };
    build_check_raise(build, pg_syms::SIFT_DSM_CODE_ID_BYTES - 1);
}
pub(crate) use crate::crt::host::leaf::op_par::init_build_guard as sift_build_guard_init;
pub(crate) extern "C" fn sift_crt_census_stmt_begin() {
    sift_rs_r3_census_stmt_begin();
}
pub(crate) extern "C" fn sift_crt_census_stmt_abort() {
    sift_rs_r3_census_stmt_abort();
}
pub(crate) unsafe extern "C" fn sift_crt_census_stmt_end(query: *const c_char) {
    let q = unsafe { opt_cstr(query) }.and_then(|s| s.to_str().ok());
    sift_rs_r3_census_stmt_end(q);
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
    use sift_pg_base::guard::{cstr_or_empty, opt_slice, opt_slice_mut};
    unsafe {
        sift_rs_r3_limits_parse(
            cstr_or_empty(nv),
            opt_slice(rows, n),
            opt_slice(defs, n),
            opt_slice_mut(ov, n),
            opt_slice_mut(em, emc),
            opt_slice_mut(eh, ehc),
        )
    }
}
#[cfg(feature = "testing")]
pub(crate) fn sift_crt_limits_assign(ov: &[i64], defs: &[i64], eff: &mut [i64]) {
    sift_rs_r3_limits_assign(ov, defs, eff);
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
            let d0 = pg::sift_crt_pg_cstring_text(CStr::from_ptr(limits[i].id))?;
            let d1 = pg::sift_crt_pg_cstring_text(CStr::from_ptr(limits[i].macro_name))?;
            let vals = [d0, d1, defs[i] as usize, eff[i] as usize, usize::from(limits[i].hooked)];
            rows.put(&vals, &[false; 5])?;
        }
        Ok(())
    }
}
