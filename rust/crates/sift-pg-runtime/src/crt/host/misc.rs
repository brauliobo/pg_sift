//! Rust orchestration and unified leaf adapters replacing `src/host_pg/core_misc.c`
//! and `src/host_pg/hybrid_driver.c`.

use crate::crt::host::pg;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostCallInfo, HostRel, PgExplainState, SiftErrBuf, SiftStatus};

use crate::bm25::pg_b::exports_plan::CSiftIndexStats;
use crate::crt::explain_json::{
    CExplainLine, CStringInfoData, sift_explain_begin, sift_explain_end, sift_explain_int,
    sift_explain_pct, sift_rs_r3_explain_format_refusal,
};
use crate::crt::host::ERRCODE_OBJECT_NOT_IN_PREREQ;
use crate::crt::host::cache_prog::CSiftPhase;
use crate::crt::host::prog_sql::explain_resource_inner;
use crate::crt::host::prog_sql::resource_identity_inner;
use crate::crt::host::sift_par_host_pfree;
use crate::crt::memcensus_limits::{
    CCtxSum, CLimitRow, sift_rs_r3_census_at_exit, sift_rs_r3_census_stmt_abort,
    sift_rs_r3_census_stmt_begin, sift_rs_r3_census_stmt_end, sift_rs_r3_limits_assign,
    sift_rs_r3_limits_parse,
};
use crate::crt::pg_rs_call;
use crate::crt::small::sift_rs_r3_build_guard_check;
use crate::crt::small::sift_rs_r3_collation_ascii_lower;
use crate::crt::small::sift_rs_r3_default_btree_opclass;
use crate::crt::small::sift_rs_r3_default_btree_opfamily;
use crate::crt::small::sift_rs_r3_follow_is_refreshing;
use crate::crt::small::sift_rs_r3_follow_set_refreshing;
use crate::crt::small::sift_rs_r3_wait;
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

// ---- Explain / Wait / Collation / Opclass / Census host adapters ----

#[inline]
pub(crate) unsafe fn sift_r3_host_explain_init_buf(buf: *mut CStringInfoData) {
    // SAFETY: calls `initStringInfo`.
    unsafe { crate::crt::host::leaf::q_rt::explain_init_buf(buf.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_explain_append(
    buf: *mut CStringInfoData,
    s: *const c_char,
    len: usize,
) {
    // SAFETY: calls `appendBinaryStringInfo`.
    unsafe { crate::crt::host::leaf::q_rt::explain_append(buf.cast(), s.cast(), len as i64) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_explain_is_text(es: *mut PgExplainState) -> bool {
    // SAFETY: reads `es->format == EXPLAIN_FORMAT_TEXT`.
    unsafe { pg::sift_crt_pg_explain_text_format(es) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_explain_is_verbose(es: *mut PgExplainState) -> bool {
    // SAFETY: reads `es->verbose`.
    unsafe { pg::sift_crt_pg_verbose(es.cast()) != 0 }
}

pub(crate) unsafe fn sift_r3_host_explain_prop_int(
    es: *mut PgExplainState,
    prop: *const c_char,
    unit: *const c_char,
    v: i64,
) {
    // SAFETY: `ExplainPropertyInteger`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            pg::sift_crt_pg_explain_int(es, prop.cast_mut().cast(), unit.cast_mut().cast(), v, eb)
        });
    }
}

pub(crate) unsafe fn sift_r3_host_explain_prop_float(
    es: *mut PgExplainState,
    prop: *const c_char,
    unit: *const c_char,
    v: f64,
    nd: c_int,
) {
    // SAFETY: `ExplainPropertyFloat`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            pg::sift_crt_pg_explain_float(
                es,
                prop.cast_mut().cast(),
                unit.cast_mut().cast(),
                v.to_bits(),
                i64::from(nd),
                eb,
            )
        });
    }
}

pub(crate) unsafe fn sift_r3_host_explain_prop_text(
    es: *mut PgExplainState,
    label: *const c_char,
    text: *const c_char,
) {
    // SAFETY: `ExplainPropertyText`.
    unsafe { crate::crt::host::crt_pg_void3_explain_prop_text(es, label, text) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_wait_event_new(name: *const c_char) -> u32 {
    // SAFETY: `WaitEventExtensionNew`.
    unsafe { crate::crt::host::leaf::q_rt::wait_event_new(name.cast()) as u32 }
}

pub(crate) unsafe fn sift_r3_host_wait_latch(
    wait_event: u32,
    ms: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `WaitLatch` + `ResetLatch` + `CHECK_FOR_INTERRUPTS` under `SIFT_HOST_TRY`.
    unsafe { pg::sift_crt_pg_wait_latch(u64::from(wait_event), ms, err) }
}

#[inline]
pub(crate) fn sift_r3_host_coll_ctype_is_c(collid: u32) -> bool {
    // SAFETY: `sift_ctype_is_c`.
    unsafe { crate::crt::host::pg::sift_crt_pg_ctype_c(collid) }
}

#[inline]
pub(crate) fn sift_r3_host_coll_is_utf8_det(collid: u32) -> bool {
    // SAFETY: checks UTF8 + deterministic collation.
    unsafe { crate::crt::host::pg::sift_crt_pg_deterministic(collid) }
}

pub(crate) unsafe fn sift_r3_host_coll_ascii_lower_probe(
    collid: u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: probes ASCII lowercasing under `SIFT_HOST_TRY`.
    unsafe {
        crate::crt::host::return_value(out_ok, |result| {
            pg::sift_crt_pg_lower_ascii(u64::from(collid), result, err)
        })
    }
}

#[inline]
pub(crate) fn sift_r3_host_opclass_memo_begin() -> u64 {
    // SAFETY: `sift_catmemo_begin(&opclass_memo_ring)`.
    unsafe { pg::sift_crt_pg_memo_begin() }
}

#[inline]
pub(crate) fn sift_r3_host_opclass_memo_valid(gen_id: u64) -> bool {
    crate::crt::host::leaf::q_rt::op_memo_valid(gen_id as i64) != 0
}

#[inline]
pub(crate) fn sift_r3_host_opclass_memo_slot() -> usize {
    // SAFETY: `SIFT_CATMEMO_SLOT`.
    unsafe { pg::sift_crt_pg_opclass_slot() as usize }
}

pub(crate) unsafe fn sift_r3_host_get_default_btree_opclass(
    type_oid: u32,
    out_opclass: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `GetDefaultOpClass(type_oid, BTREE_AM_OID)` under `SIFT_HOST_TRY`.
    unsafe {
        crate::crt::host::return_value(out_opclass, |result| {
            pg::sift_crt_pg_default_class(u64::from(type_oid), result, err)
        })
    }
}

#[inline]
pub(crate) fn sift_r3_host_get_opclass_family(opclass: u32) -> u32 {
    // SAFETY: `get_opclass_family`.
    unsafe {
        (u64::from(crate::crt::host::pg_syms::get_opclass_family(
            (i64::from(opclass)) as u32,
        ))) as u32
    }
}

#[inline]
pub(crate) fn sift_r3_host_census_kb() -> i32 {
    // SAFETY: reads `census_kb`.
    unsafe { crate::crt::host::pg_syms::sift_r3_census_kb_val }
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
    // SAFETY: populates `CCensusSampleOut`.
    unsafe {
        crate::crt::host::leaf::q_rt::census_sample((&raw mut s).cast(), want_db);
        *out_hwm_kb = s.hwm;
        *out_top = s.top;
        *out_kept = s.kept;
        *out_cache = s.cache;
        *out_pid = s.pid;
        sift_pg_base::guard::write_opt(out_db, s.db);
    }
}

pub(crate) unsafe fn sift_r3_host_census_collect_sift_ctxs(
    sums: *mut CCtxSum,
    max_sums: i32,
    out_nsums: &mut i32,
    out_total: &mut usize,
) {
    let mut nsums: i32 = 0;
    // SAFETY: walks `TopMemoryContext` for `"sift*"` contexts.
    let total = unsafe {
        crate::crt::host::leaf::q_rt::census_ctxs(
            sums.cast(),
            (&raw mut nsums).cast(),
            i64::from(max_sums),
        ) as usize
    };
    *out_nsums = nsums;
    *out_total = total;
}

#[inline]
pub(crate) unsafe fn sift_r3_host_census_log(line: *const c_char) {
    // SAFETY: logs `LOG_SERVER_ONLY` line.
    unsafe { pg::sift_crt_pg_log_server(line.cast()) };
}

// ---- Direct public C-ABI entrypoints replacing `core_misc.c` ----

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_resource_identity(
    id: c_int,
    schema: *mut usize,
    identity: *mut usize,
) -> *const CSiftPhase {
    // SAFETY: populates schema and identity datums via `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(
            ptr::null_mut(),
            ptr::null(),
            |out, eb| match resource_identity_inner(id, schema, identity, eb) {
                Ok(p) => {
                    *out = p;
                    SiftStatus::Ok
                }
                Err(st) => st,
            },
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_explain_resource(es: *mut PgExplainState, id: c_int) {
    // SAFETY: emits resource properties to `ExplainState`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| explain_resource_inner(es, id, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_explain_wanted(es: *mut PgExplainState) -> bool {
    // SAFETY: queries PG18+ explain extension state.
    unsafe { pg::sift_crt_pg_explain_state(es) != 0 }
}

pub unsafe fn sift_explain_index(es: *mut PgExplainState, indexoid: u32) {
    // SAFETY: reads index stats and formats `Sift Index State` line.
    unsafe {
        if !sift_explain_wanted(es) {
            return;
        }
        let mut st = CSiftIndexStats::default();
        let ok = pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            crate::crt::host::return_value(out, |result| {
                crate::crt::host::leaf::op::explain_index_stats(
                    (&raw mut st).cast(),
                    u64::from(indexoid),
                    result,
                    eb,
                )
            })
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut notes_ptr: *mut CRefusalNoteView = ptr::null_mut();
        let n = pg::sift_crt_pg_take_refusals((&raw mut notes_ptr).cast()) as usize;
        if n == 0 || notes_ptr.is_null() {
            return SiftStatus::Ok;
        }
        let notes = core::slice::from_raw_parts(notes_ptr, n);
        let is_text = sift_r3_host_explain_is_text(es);
        let st = (|| -> SiftStatus {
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
                        line.as_mut_ptr(),
                        line.len(),
                    );

                    st_try!(pg::sift_crt_pg_explain_text(
                        es,
                        c"Sift Refusal".as_ptr().cast_mut().cast(),
                        line.as_ptr().cast_mut().cast(),
                        err,
                    ));
                }
            } else {
                let grp_name = c"Sift Refusals".as_ptr().cast_mut().cast();
                st_try!(pg::sift_crt_pg_open_group(es, grp_name, grp_name, 0, err));
                for note in notes {
                    st_try!(pg::sift_crt_pg_open_group(
                        es,
                        c"Sift Refusal".as_ptr().cast_mut().cast(),
                        ptr::null_mut(),
                        1,
                        err,
                    ));
                    let txt = |k: &CStr, v: *const c_char| {
                        pg::sift_crt_pg_explain_text(
                            es,
                            k.as_ptr().cast_mut().cast(),
                            v.cast_mut().cast(),
                            err,
                        )
                    };
                    st_try!(txt(c"Arm", note.arm));
                    st_try!(txt(c"Slug", note.slug));
                    st_try!(txt(c"Reason", note.reason));
                    st_try!(txt(c"Candidate", note.candidate));
                    if note.candidate_oid != 0 {
                        st_try!(pg::sift_crt_pg_explain_uint(
                            es,
                            c"Candidate OID".as_ptr().cast_mut().cast(),
                            ptr::null_mut(),
                            u64::from(note.candidate_oid),
                            err,
                        ));
                        if !note.candidate_name.is_null() {
                            st_try!(txt(c"Candidate Index", note.candidate_name));
                        }
                        if !note.candidate_am.is_null() {
                            st_try!(txt(c"Access Method", note.candidate_am));
                        }
                        if note.cube_ordinal >= 0 {
                            st_try!(pg::sift_crt_pg_explain_int(
                                es,
                                c"Cube".as_ptr().cast_mut().cast(),
                                ptr::null_mut(),
                                i64::from(note.cube_ordinal),
                                err,
                            ));
                        }
                        let flt = |k: &CStr, u: Option<&CStr>, val: f64, nd: i64| {
                            let up = u.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
                            pg::sift_crt_pg_explain_float(
                                es,
                                k.as_ptr().cast_mut().cast(),
                                up,
                                val.to_bits(),
                                nd,
                                err,
                            )
                        };
                        if note.coverage >= 0.0 {
                            st_try!(flt(c"Coverage", Some(c"%"), note.coverage * 100.0, 1));
                        }
                        if note.linked_ratio >= 0.0 {
                            st_try!(flt(
                                c"Linked Row Ratio",
                                Some(c"%"),
                                note.linked_ratio * 100.0,
                                1
                            ));
                        }
                        if note.scan_cost > 0.0 {
                            st_try!(flt(c"Scan Cost", None, note.scan_cost, 2));
                        }
                        if note.normal_cost >= 0.0 {
                            st_try!(flt(c"Normal Cost", None, note.normal_cost, 2));
                        }
                    }
                    st_try!(pg::sift_crt_pg_close_group(
                        es,
                        c"Sift Refusal".as_ptr().cast_mut().cast(),
                        ptr::null_mut(),
                        1,
                        err,
                    ));
                }
                st_try!(pg::sift_crt_pg_close_group(
                    es,
                    c"Sift Refusals".as_ptr().cast_mut().cast(),
                    c"Sift Refusals".as_ptr().cast_mut().cast(),
                    0,
                    err,
                ));
            }
            SiftStatus::Ok
        })();
        sift_par_host_pfree(notes_ptr.cast());
        st
    }
}

pub unsafe fn sift_explain_init() {
    crate::crt::host::leaf::op_par::init_explain();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wait(w: u32, ms: i64) {
    // SAFETY: waits on PG latch via Rust `small_pg::sift_rs_r3_wait`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_r3_wait(w, ms, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_collation_ascii_lower(collid: u32) -> bool {
    // SAFETY: checks ASCII lowercasing via `small_pg`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_r3_collation_ascii_lower(collid, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_default_btree_opclass(type_oid: u32) -> u32 {
    // SAFETY: resolves default btree opclass via `small_pg`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u32, |out, eb| {
            sift_rs_r3_default_btree_opclass(type_oid, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_default_btree_opfamily(type_oid: u32) -> u32 {
    // SAFETY: resolves default btree opfamily via `small_pg`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u32, |out, eb| {
            sift_rs_r3_default_btree_opfamily(type_oid, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wal_snapshot_conflict(
    index: *mut HostRel,
    blk: u32,
    horizon: u64,
) -> bool {
    // SAFETY: logs `XLOG_BTREE_REUSE_PAGE` when standby info active and WAL needed.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            crate::crt::host::return_value(out, |result| {
                pg::sift_crt_pg_log_reuse(index.cast(), u64::from(blk), horizon, result, eb)
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_log_pages(
    index: *mut HostRel,
    bufs: *mut c_int,
    srcs: *mut *mut c_char,
    n: c_int,
) {
    // SAFETY: writes FPI WAL record inside critical section.
    unsafe {
        pg_rs_call(index, |eb| {
            pg::sift_crt_pg_log_pages(index.cast(), bufs.cast(), srcs.cast(), i64::from(n), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_depend_scan_begin(
    s: *mut c_void,
    classid: u32,
    objid: u32,
    dep: bool,
) {
    // SAFETY: opens `pg_depend` systable scan.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            pg::sift_crt_pg_depend_begin(
                s,
                u64::from(classid),
                u64::from(objid),
                u64::from(dep),
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_depend_scan_next(s: *mut c_void, e: *mut c_void) -> bool {
    // SAFETY: advances `pg_depend` systable scan.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            crate::crt::host::return_value(out, |result| {
                pg::sift_crt_pg_depend_next(s, e, result, eb)
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_depend_scan_end(s: *mut c_void) {
    // SAFETY: closes `pg_depend` systable scan.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg::sift_crt_pg_depend_end(s, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_owner_sql(rel: u32, q: *const c_void) {
    // SAFETY: executes SPI statement as relation owner under `PG_TRY`/`PG_FINALLY`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            pg::sift_crt_pg_owner_sql(q.cast_mut(), u64::from(rel), eb)
        });
    }
}

pub(crate) unsafe fn sift_crt_scope_refresh_as_owner(
    fcinfo: *mut HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let prev = sift_rs_r3_follow_set_refreshing(true);
    // SAFETY: runs scope refresh SPI as owner under `SIFT_HOST_TRY`.
    let st = unsafe { crate::crt::host::leaf::op_rt::scope_refresh_owner(fcinfo.cast(), err) };
    let _ = sift_rs_r3_follow_set_refreshing(prev);
    st
}

pub(crate) fn sift_crt_in_follow_refresh() -> bool {
    sift_rs_r3_follow_is_refreshing()
}

unsafe fn build_check_raise(other: *const c_char, max_len: usize) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let lib = ((crate::crt::host::pg_syms::sift_library_build() as usize as u64) as usize
            as *mut c_void)
            .cast::<c_char>();

        pg_rs_call(ptr::null_mut(), |eb| {
            let st = sift_rs_r3_build_guard_check(lib, other, max_len, eb);
            if st != SiftStatus::Ok && !eb.is_null() {
                (*eb).status = SiftStatus::ErrHostPropagate as u32;
                (*eb).arg0 = ERRCODE_OBJECT_NOT_IN_PREREQ as u32;
                return SiftStatus::ErrHostPropagate;
            }
            st
        });
    }
}

pub unsafe fn sift_parallel_check_build() {
    // SAFETY: checks parallel worker build parity.
    if unsafe { pg::sift_crt_pg_parallel_worker() != 0 } {
        let sess = unsafe { crate::crt::host::pg_syms::sift_r3_session_build_val };
        unsafe { build_check_raise(sess, 0) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bgw_stamp_build(bw: *mut c_void) {
    // SAFETY: stamps library build ID into `bgw_extra`.
    unsafe {
        crate::crt::host::pg::sift_crt_pg_stamp_worker(
            bw,
            crate::crt::host::pg_syms::sift_library_build(),
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bgw_check_build() {
    unsafe {
        build_check_raise(
            crate::crt::host::pg::sift_crt_pg_worker_build(),
            crate::crt::host::pg_syms::SIFT_DSM_CODE_ID_BYTES - 1,
        )
    };
}

pub unsafe fn sift_build_guard_init() {
    crate::crt::host::leaf::op_par::init_build_guard();
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn sift_crt_census_stmt_begin() {
    sift_rs_r3_census_stmt_begin();
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn sift_crt_census_stmt_abort() {
    sift_rs_r3_census_stmt_abort();
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_crt_census_stmt_end(query: *const c_char) {
    // SAFETY: forwards to `memcensus_limits`.
    unsafe { sift_rs_r3_census_stmt_end(query) };
}

pub(crate) extern "C" fn sift_crt_census_at_exit(has_top: bool) {
    sift_rs_r3_census_at_exit(has_top);
}

#[cfg(feature = "testing")]
pub unsafe fn sift_memcensus_init() {
    crate::crt::host::leaf::op_par::init_census();
}

#[cfg(feature = "testing")]
pub unsafe fn sift_limits_init() {
    crate::crt::host::leaf::op_par::init_limits();
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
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
    // SAFETY: forwards to `sift_rs_r3_limits_parse`.
    unsafe { sift_rs_r3_limits_parse(nv, rows, defs, n, ov, em, emc, eh, ehc) }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_crt_limits_assign(
    ov: *const i64,
    defs: *const i64,
    eff: *mut i64,
    n: usize,
) {
    // SAFETY: forwards to `sift_rs_r3_limits_assign`.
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
pub(crate) unsafe fn sift_crt_test_limits(
    fcinfo: *mut HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut rsi = ptr::null_mut();
        st_try!(crate::crt::host::return_value(&mut rsi, |result| {
            pg::sift_crt_pg_init_srf(fcinfo.cast(), result, err)
        }));
        let mut info = CLimitTableInfo {
            rows: ptr::null(),
            defs: ptr::null(),
            eff: ptr::null(),
            count: 0,
        };

        crate::crt::host::leaf::q_rt::limit_info((&raw mut info).cast());

        let (rows, defs, eff) = (
            core::slice::from_raw_parts(info.rows, info.count),
            core::slice::from_raw_parts(info.defs, info.count),
            core::slice::from_raw_parts(info.eff, info.count),
        );
        for i in 0..info.count {
            let mut d0 = 0u64;
            let mut d1 = 0u64;
            st_try!(crate::crt::host::return_value(&mut d0, |result| {
                pg::sift_crt_pg_cstring_text(rows[i].id.cast_mut().cast(), result, err)
            }));
            st_try!(crate::crt::host::return_value(&mut d1, |result| {
                pg::sift_crt_pg_cstring_text(rows[i].macro_name.cast_mut().cast(), result, err)
            }));
            let vals = [
                d0 as usize,
                d1 as usize,
                defs[i] as usize,
                eff[i] as usize,
                usize::from(rows[i].hooked),
            ];
            let nulls = [false; 5];
            st_try!(crate::crt::host::crt_put_srf_row(rsi, &vals, &nulls, err));
        }
        SiftStatus::Ok
    }
}
