use crate::bm25::pg_b::exports_plan::CSiftIndexStats;
use crate::crt::explain_json::{
    CExplainLine, CStringInfoData, sift_explain_begin, sift_explain_end, sift_explain_int,
    sift_explain_pct, sift_rs_r3_explain_format_refusal,
};
use crate::crt::host::cache_prog::CSiftPhase;
use crate::crt::host::leaf::{op, q_rt};
use crate::crt::host::prog_sql::{explain_resource_inner, resource_identity_inner};
use crate::crt::host::{ERRCODE_OBJECT_NOT_IN_PREREQ, sift_par_host_pfree};
use crate::crt::host::{pg, pg_syms};
use crate::crt::memcensus_limits::{
    CCtxSum, sift_rs_r3_census_stmt_abort, sift_rs_r3_census_stmt_begin, sift_rs_r3_census_stmt_end,
};
#[cfg(feature = "testing")]
use crate::crt::memcensus_limits::{CLimitRow, sift_rs_r3_limits_assign, sift_rs_r3_limits_parse};
use crate::crt::small::{
    sift_rs_r3_build_guard_check, sift_rs_r3_collation_ascii_lower,
    sift_rs_r3_default_btree_opclass, sift_rs_r3_default_btree_opfamily,
    sift_rs_r3_follow_is_refreshing, sift_rs_r3_follow_set_refreshing, sift_rs_r3_wait,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostRel, PgExplainState, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard;
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_explain_init_buf(buf: *mut CStringInfoData) => { super::pg_syms::initStringInfo(buf.cast()); };
    pub(crate) fn sift_r3_host_explain_append(buf: *mut CStringInfoData, s: *const c_char, len: usize) => { super::pg_syms::appendBinaryStringInfo(buf.cast(), s, len as c_int); };
    pub(crate) fn sift_r3_host_explain_is_text(es: *mut PgExplainState) -> bool => pg::sift_crt_pg_explain_text_format(es) != 0;
    pub(crate) fn sift_r3_host_explain_is_verbose(es: *mut PgExplainState) -> bool => pg::sift_crt_pg_verbose(es.cast()) != 0;
    pub(crate) fn sift_r3_host_explain_prop_int(es: *mut PgExplainState, prop: *const c_char, unit: *const c_char, v: i64) => { pg_global::result(|| pg::sift_crt_pg_explain_int(es, prop.cast_mut().cast(), unit.cast_mut().cast(), v)); };
    pub(crate) fn sift_r3_host_explain_prop_float(es: *mut PgExplainState, prop: *const c_char, unit: *const c_char, v: f64, nd: c_int) => { pg_global::result(|| pg::sift_crt_pg_explain_float(es, prop.cast_mut().cast(), unit.cast_mut().cast(), v.to_bits(), i64::from(nd))); };
    pub(crate) fn sift_r3_host_explain_prop_text(es: *mut PgExplainState, label: *const c_char, text: *const c_char) => { crate::crt::host::crt_pg_void3_explain_prop_text(es, label, text); };
    pub(crate) fn sift_r3_host_wait_event_new(name: *const c_char) -> u32 => super::pg_syms::WaitEventExtensionNew(name);
    pub(crate) fn sift_r3_host_wait_latch(wait_event: u32, ms: i64, err: &mut SiftErrBuf) -> SiftStatus => super::write_res(err, pg::sift_crt_pg_wait_latch(u64::from(wait_event), ms));
    pub(crate) fn sift_r3_host_coll_ascii_lower_probe(collid: u32, out_ok: &mut bool, err: &mut SiftErrBuf) -> SiftStatus => super::write_out_res(out_ok, err, pg::sift_crt_pg_lower_ascii(u64::from(collid)).map(|v| v != 0));
    pub(crate) fn sift_r3_host_get_default_btree_opclass(type_oid: u32, out_opclass: &mut u32, err: &mut SiftErrBuf) -> SiftStatus => super::write_out_res(out_opclass, err, pg::sift_crt_pg_default_class(u64::from(type_oid)));
    pub(crate) fn sift_r3_host_census_log(line: *const c_char) => { pg::sift_crt_pg_log_server(line.cast()); };
}
super::host_fns! {
    pub(crate) fn sift_r3_host_coll_ctype_is_c(collid: u32) -> bool => unsafe { pg::sift_crt_pg_ctype_c(collid) };
    pub(crate) fn sift_r3_host_coll_is_utf8_det(collid: u32) -> bool => unsafe { pg::sift_crt_pg_deterministic(collid) };
    pub(crate) fn sift_r3_host_opclass_memo_begin() -> u64 => unsafe { pg::sift_crt_pg_memo_begin() };
    pub(crate) fn sift_r3_host_opclass_memo_valid(gen_id: u64) -> bool => q_rt::op_memo_valid(gen_id as i64) != 0;
    pub(crate) fn sift_r3_host_opclass_memo_slot() -> usize => unsafe { pg::sift_crt_pg_opclass_slot() as usize };
    pub(crate) fn sift_r3_host_get_opclass_family(opclass: u32) -> u32 => unsafe { pg_syms::get_opclass_family(opclass) };
    pub(crate) fn sift_r3_host_census_kb() -> i32 => unsafe { pg_syms::sift_r3_census_kb_val };
}
#[repr(C)]
struct CCensusSampleOut {
    hwm: i64,
    top: usize,
    kept: usize,
    cache: usize,
    pid: i32,
    db: *const c_char,
}
pub(crate) unsafe fn sift_r3_host_census_sample(
    out_hwm_kb: &mut i64,
    out_top: &mut usize,
    out_kept: &mut usize,
    out_cache: &mut usize,
    out_pid: &mut i32,
    out_db: *mut *const c_char,
) {
    let mut s = CCensusSampleOut {
        hwm: 0,
        top: 0,
        kept: 0,
        cache: 0,
        pid: 0,
        db: ptr::null(),
    };
    let want_db = i64::from(!out_db.is_null());
    unsafe {
        q_rt::census_sample((&raw mut s).cast(), want_db);
        *out_hwm_kb = s.hwm;
        *out_top = s.top;
        *out_kept = s.kept;
        *out_cache = s.cache;
        *out_pid = s.pid;
        guard::write_opt(out_db, s.db);
    }
}
pub(crate) unsafe fn sift_r3_host_census_collect_sift_ctxs(
    sums: *mut CCtxSum,
    max_sums: i32,
    out_nsums: &mut i32,
    out_total: &mut usize,
) {
    let mut nsums: i32 = 0;
    let total = unsafe {
        q_rt::census_ctxs(sums.cast(), (&raw mut nsums).cast(), i64::from(max_sums)) as usize
    };
    *out_nsums = nsums;
    *out_total = total;
}

pub(crate) unsafe extern "C" fn sift_resource_identity(
    id: c_int,
    schema: *mut usize,
    identity: *mut usize,
) -> *const CSiftPhase {
    unsafe {
        pg_global::result_out(ptr::null(), |out| {
            *out = resource_identity_inner(id, schema, identity)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_explain_resource(es: *mut PgExplainState, id: c_int) {
    unsafe { pg_global::result(|| explain_resource_inner(es, id)) };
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
            *out = op::explain_index_stats((&raw mut st).cast(), u64::from(indexoid))?;
            Ok(())
        });
        if !ok {
            return;
        }
        let mut ln = CExplainLine {
            es: ptr::null_mut(),
            label: ptr::null(),
            buf: CStringInfoData {
                data: ptr::null_mut(),
                len: 0,
                maxlen: 0,
                cursor: 0,
                pad: 0,
            },
            open: false,
        };
        sift_explain_begin(&mut ln, es, c"Sift Index State".as_ptr());
        sift_explain_int(
            &mut ln,
            c"Sift Segments".as_ptr(),
            ptr::null(),
            c"segments".as_ptr(),
            st.segments,
            1,
        );
        sift_explain_int(
            &mut ln,
            c"Sift Buffered Rows".as_ptr(),
            ptr::null(),
            c"buffered rows".as_ptr(),
            st.buffered_rows,
            1,
        );
        let pct = if st.rows != 0 {
            100.0 * (st.dead_rows as f64) / (st.rows as f64)
        } else {
            0.0
        };
        sift_explain_pct(
            &mut ln,
            c"Sift Dead Percent".as_ptr(),
            c"dead".as_ptr(),
            pct,
            0,
        );
        sift_explain_end(&mut ln);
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
pub(crate) unsafe fn sift_crt_explain_print_refusals(
    es: *mut PgExplainState,
) -> Result<(), SiftError> {
    unsafe {
        let mut notes_ptr: *mut CRefusalNoteView = ptr::null_mut();
        let n = pg::sift_crt_pg_take_refusals((&raw mut notes_ptr).cast()) as usize;
        if n == 0 || notes_ptr.is_null() {
            return Ok(());
        }
        let notes = sift_pg_base::guard::opt_slice(notes_ptr, n);
        let is_text = sift_r3_host_explain_is_text(es);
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
                    pg::sift_crt_pg_explain_text(
                        es,
                        c"Sift Refusal".as_ptr().cast_mut().cast(),
                        line.as_ptr().cast_mut().cast(),
                    )?;
                }
            } else {
                let grp_name = c"Sift Refusals".as_ptr().cast_mut().cast();
                pg::sift_crt_pg_open_group(es, grp_name, grp_name, 0)?;
                for note in notes {
                    pg::sift_crt_pg_open_group(
                        es,
                        c"Sift Refusal".as_ptr().cast_mut().cast(),
                        ptr::null_mut(),
                        1,
                    )?;
                    let txt = |k: &CStr, v: *const c_char| {
                        pg::sift_crt_pg_explain_text(
                            es,
                            k.as_ptr().cast_mut().cast(),
                            v.cast_mut().cast(),
                        )
                    };
                    txt(c"Arm", note.arm)?;
                    txt(c"Slug", note.slug)?;
                    txt(c"Reason", note.reason)?;
                    txt(c"Candidate", note.candidate)?;
                    if note.candidate_oid != 0 {
                        pg::sift_crt_pg_explain_uint(
                            es,
                            c"Candidate OID".as_ptr().cast_mut().cast(),
                            ptr::null_mut(),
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
                                c"Cube".as_ptr().cast_mut().cast(),
                                ptr::null_mut(),
                                i64::from(note.cube_ordinal),
                            )?;
                        }
                        let flt = |k: &CStr, u: Option<&CStr>, val: f64, nd: i64| {
                            let up = u.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
                            pg::sift_crt_pg_explain_float(
                                es,
                                k.as_ptr().cast_mut().cast(),
                                up,
                                val.to_bits(),
                                nd,
                            )
                        };
                        if note.coverage >= 0.0 {
                            flt(c"Coverage", Some(c"%"), note.coverage * 100.0, 1)?;
                        }
                        if note.linked_ratio >= 0.0 {
                            flt(
                                c"Linked Row Ratio",
                                Some(c"%"),
                                note.linked_ratio * 100.0,
                                1,
                            )?;
                        }
                        if note.scan_cost > 0.0 {
                            flt(c"Scan Cost", None, note.scan_cost, 2)?;
                        }
                        if note.normal_cost >= 0.0 {
                            flt(c"Normal Cost", None, note.normal_cost, 2)?;
                        }
                    }
                    pg::sift_crt_pg_close_group(
                        es,
                        c"Sift Refusal".as_ptr().cast_mut().cast(),
                        ptr::null_mut(),
                        1,
                    )?;
                }
                pg::sift_crt_pg_close_group(
                    es,
                    c"Sift Refusals".as_ptr().cast_mut().cast(),
                    c"Sift Refusals".as_ptr().cast_mut().cast(),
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
    unsafe { pg_global::call(|eb| sift_rs_r3_wait(w, ms, eb)) };
}
pub unsafe extern "C" fn sift_collation_ascii_lower(collid: u32) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            sift_rs_r3_collation_ascii_lower(collid, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_default_btree_opclass(type_oid: u32) -> u32 {
    unsafe {
        pg_global::call_out(0u32, |out, eb| {
            sift_rs_r3_default_btree_opclass(type_oid, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_default_btree_opfamily(type_oid: u32) -> u32 {
    unsafe {
        pg_global::call_out(0u32, |out, eb| {
            sift_rs_r3_default_btree_opfamily(type_oid, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_wal_snapshot_conflict(
    index: *mut HostRel,
    blk: u32,
    horizon: u64,
) -> bool {
    unsafe {
        pg_result_out(index, false, |out| {
            *out = pg::sift_crt_pg_log_reuse(index.cast(), u64::from(blk), horizon)? != 0;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_log_pages(
    index: *mut HostRel,
    bufs: *mut c_int,
    srcs: *mut *mut c_char,
    n: c_int,
) {
    unsafe {
        pg_result(index, || {
            pg::sift_crt_pg_log_pages(index.cast(), bufs.cast(), srcs.cast(), i64::from(n))
        });
    }
}
pub unsafe extern "C" fn sift_depend_scan_begin(
    s: *mut c_void,
    classid: u32,
    objid: u32,
    dep: bool,
) {
    unsafe {
        pg_global::result(|| {
            pg::sift_crt_pg_depend_begin(
                s.cast(),
                u64::from(classid),
                u64::from(objid),
                u64::from(dep),
            )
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
        pg_global::result(|| pg::sift_crt_pg_owner_sql(q.cast_mut().cast(), u64::from(rel)));
    }
}
pub(crate) unsafe fn sift_crt_scope_refresh_as_owner(
    fcinfo: *mut HostCallInfo,
) -> Result<(), SiftError> {
    let prev = sift_rs_r3_follow_set_refreshing(true);
    let res = unsafe { crate::crt::host::leaf::op_rt::scope_refresh_owner(fcinfo.cast()) };
    let _ = sift_rs_r3_follow_set_refreshing(prev);
    res
}
pub(crate) fn sift_crt_in_follow_refresh() -> bool {
    sift_rs_r3_follow_is_refreshing()
}
unsafe fn build_check_raise(other: *const c_char, max_len: usize) {
    unsafe {
        let lib = pg_syms::sift_library_build()
            .cast_mut()
            .cast::<c_void>()
            .cast::<c_char>();
        pg_global::call(|eb| {
            let st = sift_rs_r3_build_guard_check(lib, other, max_len, eb);
            if st != SiftStatus::Ok {
                (*eb).status = SiftStatus::ErrHostPropagate as u32;
                (*eb).arg0 = ERRCODE_OBJECT_NOT_IN_PREREQ as u32;
                return SiftStatus::ErrHostPropagate;
            }
            st
        });
    }
}
pub unsafe fn sift_parallel_check_build() {
    if unsafe { pg::sift_crt_pg_parallel_worker() != 0 } {
        let sess = unsafe { pg_syms::sift_r3_session_build_val };
        unsafe { build_check_raise(sess, 0) };
    }
}
pub unsafe extern "C" fn sift_bgw_stamp_build(bw: *mut c_void) {
    unsafe { pg::sift_crt_pg_stamp_worker(bw.cast(), pg_syms::sift_library_build()) };
}
pub unsafe extern "C" fn sift_bgw_check_build() {
    unsafe {
        build_check_raise(
            pg::sift_crt_pg_worker_build(),
            pg_syms::SIFT_DSM_CODE_ID_BYTES - 1,
        )
    };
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
pub(crate) unsafe fn sift_crt_limits_assign(
    ov: *const i64,
    defs: *const i64,
    eff: *mut i64,
    n: usize,
) {
    unsafe { sift_rs_r3_limits_assign(ov, defs, eff, n) };
}
#[repr(C)]
#[cfg(feature = "testing")]
struct CLimitTableInfo {
    rows: *const CLimitRow,
    defs: *const i64,
    eff: *const i64,
    count: usize,
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_crt_test_limits(fcinfo: *mut HostCallInfo) -> Result<(), SiftError> {
    unsafe {
        let rsi = pg::sift_crt_pg_init_srf(fcinfo.cast())?;
        let mut info = CLimitTableInfo {
            rows: ptr::null(),
            defs: ptr::null(),
            eff: ptr::null(),
            count: 0,
        };
        q_rt::limit_info((&raw mut info).cast());
        let (rows, defs, eff) = (
            sift_pg_base::guard::opt_slice(info.rows, info.count),
            sift_pg_base::guard::opt_slice(info.defs, info.count),
            sift_pg_base::guard::opt_slice(info.eff, info.count),
        );
        for i in 0..info.count {
            let d0 = pg::sift_crt_pg_cstring_text(rows[i].id.cast_mut().cast())?;
            let d1 = pg::sift_crt_pg_cstring_text(rows[i].macro_name.cast_mut().cast())?;
            let vals = [
                d0,
                d1,
                defs[i] as usize,
                eff[i] as usize,
                usize::from(rows[i].hooked),
            ];
            crate::crt::host::crt_put_srf_row(rsi, &vals, &[false; 5])?;
        }
        Ok(())
    }
}
