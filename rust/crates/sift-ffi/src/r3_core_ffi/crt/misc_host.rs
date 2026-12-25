//! Rust orchestration and unified leaf adapters replacing `src/host_pg/core_misc.c`
//! and `src/host_pg/hybrid_driver.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::cache_prog::CSiftPhase;
use super::prog_sql::{explain_resource_inner, resource_identity_inner};
use super::{
    ERRCODE_OBJECT_NOT_IN_PREREQ, OP_COLL_PROBE, OP_DATUM_CSTR_TEXT, OP_DEFAULT_BTREE_OC,
    OP_DEPEND_BEGIN, OP_DEPEND_END, OP_DEPEND_NEXT, OP_EXPLAIN_CLOSE_GRP, OP_EXPLAIN_INDEX_STATS,
    OP_EXPLAIN_OPEN_GRP, OP_EXPLAIN_PROP_FLOAT, OP_EXPLAIN_PROP_INT, OP_EXPLAIN_PROP_TEXT,
    OP_EXPLAIN_PROP_UINT, OP_HYB_BATCH_CHECK, OP_HYB_HEAP_CHECK, OP_HYB_HIT_NEXT, OP_HYB_PAGE_NEXT,
    OP_HYB_SCAN_BRIDGE, OP_HYB_SCAN_QUALS, OP_HYB_SINK_CALL, OP_INIT_SUBSYS, OP_LOG_PAGES,
    OP_MCXT_ALLOC_ZERO, OP_MCXT_CREATE_ALLOCSET, OP_OWNER_SQL, OP_PALLOC, OP_SCOPE_REFRESH_OWNER,
    OP_SRF_INIT, OP_TUPLESTORE_PUT, OP_WAIT_LATCH, OP_WAL_CONFLICT, Q_BGW_OTHER_BUILD,
    Q_BGW_STAMP_BUILD, Q_CENSUS_CTXS, Q_CENSUS_KB, Q_CENSUS_LOG, Q_CENSUS_SAMPLE, Q_COLL_CTYPE_C,
    Q_COLL_UTF8_DET, Q_EXPLAIN_APPEND, Q_EXPLAIN_INIT_BUF, Q_EXPLAIN_IS_TEXT, Q_EXPLAIN_IS_VERBOSE,
    Q_EXPLAIN_TAKE_REFUSALS, Q_EXPLAIN_WANTED, Q_IS_PAR_WORKER, Q_LIB_BUILD, Q_LIMIT_INFO,
    Q_MCXT_DELETE, Q_OP_MEMO_BEGIN, Q_OP_MEMO_SLOT, Q_OP_MEMO_VALID, Q_OPCLASS_FAM,
    Q_SESSION_BUILD, Q_WAIT_EVENT_NEW, crt_q, crt_q_bool, crt_q_ptr, crt_ret_bool, crt_ret_ptr,
    crt_ret_u32, crt_ret_u64, crt_void, set_invariant, set_pg_err, sift_par_host_pfree,
};
use crate::r3_core_ffi::explain_json::{
    CExplainLine, CStringInfoData, sift_explain_begin, sift_explain_end, sift_explain_int,
    sift_explain_pct, sift_rs_r3_explain_format_refusal,
};
use crate::r3_core_ffi::memcensus_limits::{
    CCtxSum, CLimitRow, sift_rs_r3_census_at_exit, sift_rs_r3_census_stmt_abort,
    sift_rs_r3_census_stmt_begin, sift_rs_r3_census_stmt_end, sift_rs_r3_limits_assign,
    sift_rs_r3_limits_parse,
};
use crate::r3_core_ffi::small_pg::{
    sift_rs_r3_build_guard_check, sift_rs_r3_collation_ascii_lower,
    sift_rs_r3_default_btree_opclass, sift_rs_r3_default_btree_opfamily,
    sift_rs_r3_follow_is_refreshing, sift_rs_r3_follow_set_refreshing, sift_rs_r3_wait,
};
use crate::r3_core_ffi::{pg_rs_call, st_try};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

// ---- Explain / Wait / Collation / Opclass / Census host adapters ----

#[inline]
pub(crate) unsafe fn sift_r3_host_explain_init_buf(buf: *mut CStringInfoData) {
    // SAFETY: calls `initStringInfo`.
    unsafe {
        crt_q(Q_EXPLAIN_INIT_BUF, buf.cast(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_explain_append(
    buf: *mut CStringInfoData,
    s: *const c_char,
    len: usize,
) {
    // SAFETY: calls `appendBinaryStringInfo`.
    unsafe {
        crt_q(Q_EXPLAIN_APPEND, buf.cast(), s.cast(), len as i64);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_explain_is_text(es: *mut c_void) -> bool {
    // SAFETY: reads `es->format == EXPLAIN_FORMAT_TEXT`.
    unsafe { crt_q_bool(Q_EXPLAIN_IS_TEXT, es, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_explain_is_verbose(es: *mut c_void) -> bool {
    // SAFETY: reads `es->verbose`.
    unsafe { crt_q_bool(Q_EXPLAIN_IS_VERBOSE, es, ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_host_explain_prop_int(
    es: *mut c_void,
    prop: *const c_char,
    unit: *const c_char,
    v: i64,
) {
    // SAFETY: `ExplainPropertyInteger`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(
                OP_EXPLAIN_PROP_INT,
                &[es, prop.cast_mut().cast(), unit.cast_mut().cast()],
                &[],
                &[v],
                eb,
            )
        });
    }
}

pub(crate) unsafe fn sift_r3_host_explain_prop_float(
    es: *mut c_void,
    prop: *const c_char,
    unit: *const c_char,
    v: f64,
    nd: c_int,
) {
    // SAFETY: `ExplainPropertyFloat`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(
                OP_EXPLAIN_PROP_FLOAT,
                &[es, prop.cast_mut().cast(), unit.cast_mut().cast()],
                &[v.to_bits()],
                &[i64::from(nd)],
                eb,
            )
        });
    }
}

pub(crate) unsafe fn sift_r3_host_explain_prop_text(
    es: *mut c_void,
    label: *const c_char,
    text: *const c_char,
) {
    // SAFETY: `ExplainPropertyText`.
    unsafe { super::crt_pg_void3(OP_EXPLAIN_PROP_TEXT, es, label, text) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_wait_event_new(name: *const c_char) -> u32 {
    // SAFETY: `WaitEventExtensionNew`.
    unsafe { crt_q(Q_WAIT_EVENT_NEW, name.cast(), ptr::null(), 0) as u32 }
}

pub(crate) unsafe fn sift_r3_host_wait_latch(
    wait_event: u32,
    ms: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `WaitLatch` + `ResetLatch` + `CHECK_FOR_INTERRUPTS` under `SIFT_HOST_TRY`.
    unsafe { crt_void(OP_WAIT_LATCH, &[], &[u64::from(wait_event)], &[ms], err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_coll_ctype_is_c(collid: u32) -> bool {
    // SAFETY: `sift_ctype_is_c`.
    unsafe { crt_q_bool(Q_COLL_CTYPE_C, ptr::null(), ptr::null(), i64::from(collid)) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_coll_is_utf8_det(collid: u32) -> bool {
    // SAFETY: checks UTF8 + deterministic collation.
    unsafe { crt_q_bool(Q_COLL_UTF8_DET, ptr::null(), ptr::null(), i64::from(collid)) }
}

pub(crate) unsafe fn sift_r3_host_coll_ascii_lower_probe(
    collid: u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: probes ASCII lowercasing under `SIFT_HOST_TRY`.
    unsafe { crt_ret_bool(OP_COLL_PROBE, &[], &[u64::from(collid)], &[], out_ok, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_opclass_memo_begin() -> u64 {
    // SAFETY: `sift_catmemo_begin(&opclass_memo_ring)`.
    unsafe { crt_q(Q_OP_MEMO_BEGIN, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_opclass_memo_valid(gen_id: u64) -> bool {
    // SAFETY: `sift_catmemo_valid`.
    unsafe { crt_q_bool(Q_OP_MEMO_VALID, ptr::null(), ptr::null(), gen_id as i64) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_opclass_memo_slot() -> usize {
    // SAFETY: `SIFT_CATMEMO_SLOT`.
    unsafe { crt_q(Q_OP_MEMO_SLOT, ptr::null(), ptr::null(), 0) as usize }
}

pub(crate) unsafe fn sift_r3_host_get_default_btree_opclass(
    type_oid: u32,
    out_opclass: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `GetDefaultOpClass(type_oid, BTREE_AM_OID)` under `SIFT_HOST_TRY`.
    unsafe {
        crt_ret_u32(
            OP_DEFAULT_BTREE_OC,
            &[],
            &[u64::from(type_oid)],
            &[],
            out_opclass,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_get_opclass_family(opclass: u32) -> u32 {
    // SAFETY: `get_opclass_family`.
    unsafe { crt_q(Q_OPCLASS_FAM, ptr::null(), ptr::null(), i64::from(opclass)) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_census_kb() -> i32 {
    // SAFETY: reads `r3_census_kb`.
    unsafe { crt_q(Q_CENSUS_KB, ptr::null(), ptr::null(), 0) as i32 }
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
    out_hwm_kb: *mut i64,
    out_top: *mut usize,
    out_kept: *mut usize,
    out_cache: *mut usize,
    out_pid: *mut i32,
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
        crt_q(Q_CENSUS_SAMPLE, (&raw mut s).cast(), ptr::null(), want_db);
        *out_hwm_kb = s.hwm;
        *out_top = s.top;
        *out_kept = s.kept;
        *out_cache = s.cache;
        *out_pid = s.pid;
        if !out_db.is_null() {
            *out_db = s.db;
        }
    }
}

pub(crate) unsafe fn sift_r3_host_census_collect_sift_ctxs(
    sums: *mut CCtxSum,
    max_sums: i32,
    out_nsums: *mut i32,
    out_total: *mut usize,
) {
    let mut nsums: i32 = 0;
    // SAFETY: walks `TopMemoryContext` for `"sift*"` contexts.
    let total = unsafe {
        crt_q(
            Q_CENSUS_CTXS,
            sums.cast(),
            (&raw mut nsums).cast(),
            i64::from(max_sums),
        ) as usize
    };
    // SAFETY: caller pointers are valid.
    unsafe {
        *out_nsums = nsums;
        *out_total = total;
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_census_log(line: *const c_char) {
    // SAFETY: logs `LOG_SERVER_ONLY` line.
    unsafe {
        crt_q(Q_CENSUS_LOG, line.cast(), ptr::null(), 0);
    }
}

// ---- Direct public C-ABI entrypoints replacing `core_misc.c` ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_resource_identity(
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
pub unsafe extern "C" fn sift_explain_resource(es: *mut c_void, id: c_int) {
    // SAFETY: emits resource properties to `ExplainState`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| explain_resource_inner(es, id, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_explain_wanted(es: *mut c_void) -> bool {
    // SAFETY: queries PG18+ explain extension state.
    unsafe { crt_q_bool(Q_EXPLAIN_WANTED, es, ptr::null(), 0) }
}

#[repr(C)]
struct CIndexStats {
    rows: u64,
    dead_rows: u64,
    buffered_rows: u64,
    segments: i32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_explain_index(es: *mut c_void, indexoid: u32) {
    // SAFETY: reads index stats and formats `Sift Index State` line.
    unsafe {
        if !sift_explain_wanted(es) {
            return;
        }
        let mut st = CIndexStats {
            rows: 0,
            dead_rows: 0,
            buffered_rows: 0,
            segments: 0,
        };
        let ok = pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            crt_ret_bool(
                OP_EXPLAIN_INDEX_STATS,
                &[(&raw mut st).cast()],
                &[u64::from(indexoid)],
                &[],
                out,
                eb,
            )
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
            i64::from(st.segments),
            1,
        );
        sift_explain_int(
            &mut ln,
            c"Sift Buffered Rows".as_ptr(),
            ptr::null(),
            c"buffered rows".as_ptr(),
            st.buffered_rows as i64,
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
    coverage: f64,
    linked_ratio: f64,
    scan_cost: f64,
    normal_cost: f64,
}

pub(crate) unsafe extern "C" fn sift_crt_explain_print_refusals(
    es: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut notes_ptr: *mut CRefusalNoteView = ptr::null_mut();
    // SAFETY: takes refusal notes array allocated in CurrentMemoryContext.
    let n = unsafe {
        crt_q(
            Q_EXPLAIN_TAKE_REFUSALS,
            (&raw mut notes_ptr).cast(),
            ptr::null(),
            0,
        ) as usize
    };
    if n == 0 || notes_ptr.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `notes_ptr` holds `n` valid entries.
    let notes = unsafe { core::slice::from_raw_parts(notes_ptr, n) };
    let is_text = unsafe { sift_r3_host_explain_is_text(es) };
    let st = (|| -> SiftStatus {
        if is_text {
            for note in notes {
                let mut line = [0 as c_char; 512];
                unsafe {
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
                }
                st_try!(unsafe {
                    crt_void(
                        OP_EXPLAIN_PROP_TEXT,
                        &[
                            es,
                            c"Sift Refusal".as_ptr().cast_mut().cast(),
                            line.as_ptr().cast_mut().cast(),
                        ],
                        &[],
                        &[],
                        err,
                    )
                });
            }
        } else {
            let grp_name = c"Sift Refusals".as_ptr().cast_mut().cast();
            st_try!(unsafe {
                crt_void(
                    OP_EXPLAIN_OPEN_GRP,
                    &[es, grp_name, grp_name],
                    &[0],
                    &[],
                    err,
                )
            });
            for note in notes {
                st_try!(unsafe {
                    crt_void(
                        OP_EXPLAIN_OPEN_GRP,
                        &[
                            es,
                            c"Sift Refusal".as_ptr().cast_mut().cast(),
                            ptr::null_mut(),
                        ],
                        &[1],
                        &[],
                        err,
                    )
                });
                let txt = |k: &CStr, v: *const c_char| unsafe {
                    crt_void(
                        OP_EXPLAIN_PROP_TEXT,
                        &[es, k.as_ptr().cast_mut().cast(), v.cast_mut().cast()],
                        &[],
                        &[],
                        err,
                    )
                };
                st_try!(txt(c"Arm", note.arm));
                st_try!(txt(c"Slug", note.slug));
                st_try!(txt(c"Reason", note.reason));
                st_try!(txt(c"Candidate", note.candidate));
                if note.candidate_oid != 0 {
                    st_try!(unsafe {
                        crt_void(
                            OP_EXPLAIN_PROP_UINT,
                            &[
                                es,
                                c"Candidate OID".as_ptr().cast_mut().cast(),
                                ptr::null_mut(),
                            ],
                            &[u64::from(note.candidate_oid)],
                            &[],
                            err,
                        )
                    });
                    if !note.candidate_name.is_null() {
                        st_try!(txt(c"Candidate Index", note.candidate_name));
                    }
                    if !note.candidate_am.is_null() {
                        st_try!(txt(c"Access Method", note.candidate_am));
                    }
                    if note.cube_ordinal >= 0 {
                        st_try!(unsafe {
                            crt_void(
                                OP_EXPLAIN_PROP_INT,
                                &[es, c"Cube".as_ptr().cast_mut().cast(), ptr::null_mut()],
                                &[],
                                &[i64::from(note.cube_ordinal)],
                                err,
                            )
                        });
                    }
                    let flt = |k: &CStr, u: Option<&CStr>, val: f64, nd: i64| unsafe {
                        let up = u.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
                        crt_void(
                            OP_EXPLAIN_PROP_FLOAT,
                            &[es, k.as_ptr().cast_mut().cast(), up],
                            &[val.to_bits()],
                            &[nd],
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
                st_try!(unsafe {
                    crt_void(
                        OP_EXPLAIN_CLOSE_GRP,
                        &[
                            es,
                            c"Sift Refusal".as_ptr().cast_mut().cast(),
                            ptr::null_mut(),
                        ],
                        &[1],
                        &[],
                        err,
                    )
                });
            }
            st_try!(unsafe {
                crt_void(
                    OP_EXPLAIN_CLOSE_GRP,
                    &[
                        es,
                        c"Sift Refusals".as_ptr().cast_mut().cast(),
                        c"Sift Refusals".as_ptr().cast_mut().cast(),
                    ],
                    &[0],
                    &[],
                    err,
                )
            });
        }
        SiftStatus::Ok
    })();
    // SAFETY: frees temporary array.
    unsafe { sift_par_host_pfree(notes_ptr.cast()) };
    st
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_explain_init() {
    // SAFETY: registers PG18+ EXPLAIN extension and hooks.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_INIT_SUBSYS, &[], &[], &[1], eb)
        })
    };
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
    index: *mut c_void,
    blk: u32,
    horizon: u64,
) -> bool {
    // SAFETY: logs `XLOG_BTREE_REUSE_PAGE` when standby info active and WAL needed.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            crt_ret_bool(
                OP_WAL_CONFLICT,
                &[index],
                &[u64::from(blk), horizon],
                &[],
                out,
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_log_pages(
    index: *mut c_void,
    bufs: *mut c_int,
    srcs: *mut *mut c_char,
    n: c_int,
) {
    // SAFETY: writes FPI WAL record inside critical section.
    unsafe {
        pg_rs_call(index, |eb| {
            crt_void(
                OP_LOG_PAGES,
                &[index, bufs.cast(), srcs.cast()],
                &[],
                &[i64::from(n)],
                eb,
            )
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
            crt_void(
                OP_DEPEND_BEGIN,
                &[s],
                &[u64::from(classid), u64::from(objid), u64::from(dep)],
                &[],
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
            crt_ret_bool(OP_DEPEND_NEXT, &[s, e], &[], &[], out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_depend_scan_end(s: *mut c_void) {
    // SAFETY: closes `pg_depend` systable scan.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_DEPEND_END, &[s], &[], &[], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_owner_sql(rel: u32, q: *const c_void) {
    // SAFETY: executes SPI statement as relation owner under `PG_TRY`/`PG_FINALLY`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_OWNER_SQL, &[q.cast_mut()], &[u64::from(rel)], &[], eb)
        });
    }
}

pub(crate) unsafe extern "C" fn sift_crt_scope_refresh_as_owner(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let prev = sift_rs_r3_follow_set_refreshing(true);
    // SAFETY: runs scope refresh SPI as owner under `SIFT_HOST_TRY`.
    let st = unsafe { crt_void(OP_SCOPE_REFRESH_OWNER, &[fcinfo], &[], &[], err) };
    let _ = sift_rs_r3_follow_set_refreshing(prev);
    st
}

pub(crate) extern "C" fn sift_crt_in_follow_refresh() -> bool {
    sift_rs_r3_follow_is_refreshing()
}

unsafe fn build_check_raise(other: *const c_char, max_len: usize) {
    // SAFETY: compares library build ID with session/bgw build ID.
    let lib = unsafe { crt_q_ptr(Q_LIB_BUILD, ptr::null(), ptr::null(), 0).cast::<c_char>() };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let st = sift_rs_r3_build_guard_check(lib, other, max_len, eb);
            if st != SiftStatus::Ok && !eb.is_null() {
                (*eb).status = SiftStatus::ErrHostPropagate as u32;
                (*eb).arg0 = ERRCODE_OBJECT_NOT_IN_PREREQ;
                return SiftStatus::ErrHostPropagate;
            }
            st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_parallel_check_build() {
    // SAFETY: checks parallel worker build parity.
    if unsafe { crt_q_bool(Q_IS_PAR_WORKER, ptr::null(), ptr::null(), 0) } {
        let sess =
            unsafe { crt_q_ptr(Q_SESSION_BUILD, ptr::null(), ptr::null(), 0).cast::<c_char>() };
        unsafe { build_check_raise(sess, 0) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bgw_stamp_build(bw: *mut c_void) {
    // SAFETY: stamps library build ID into `bgw_extra`.
    unsafe {
        crt_q(Q_BGW_STAMP_BUILD, bw, ptr::null(), 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bgw_check_build() {
    // SAFETY: reads bgw build string and validates parity.
    let mut max_len = 0usize;
    let other = unsafe {
        crt_q_ptr(Q_BGW_OTHER_BUILD, (&raw mut max_len).cast(), ptr::null(), 0).cast::<c_char>()
    };
    unsafe { build_check_raise(other, max_len) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_build_guard_init() {
    // SAFETY: defines `sift.session_build` GUC and hooks `ExecutorStart_hook`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_INIT_SUBSYS, &[], &[], &[2], eb)
        })
    };
}

pub(crate) extern "C" fn sift_crt_census_stmt_begin() {
    sift_rs_r3_census_stmt_begin();
}

pub(crate) extern "C" fn sift_crt_census_stmt_abort() {
    sift_rs_r3_census_stmt_abort();
}

pub(crate) unsafe extern "C" fn sift_crt_census_stmt_end(query: *const c_char) {
    // SAFETY: forwards to `memcensus_limits`.
    unsafe { sift_rs_r3_census_stmt_end(query) };
}

pub(crate) extern "C" fn sift_crt_census_at_exit(has_top: bool) {
    sift_rs_r3_census_at_exit(has_top);
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_memcensus_init() {
    // SAFETY: registers memcensus GUC and executor/utility/exit hooks.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_INIT_SUBSYS, &[], &[], &[3], eb)
        })
    };
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_limits_init() {
    // SAFETY: initializes `sift_limit_eff` and registers `sift.test_limits` GUC.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_INIT_SUBSYS, &[], &[], &[4], eb)
        })
    };
}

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
    // SAFETY: forwards to `sift_rs_r3_limits_parse`.
    unsafe { sift_rs_r3_limits_parse(nv, rows, defs, n, ov, em, emc, eh, ehc) }
}

#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn sift_crt_limits_assign(
    ov: *const i64,
    defs: *const i64,
    eff: *mut i64,
    n: usize,
) {
    // SAFETY: forwards to `sift_rs_r3_limits_assign`.
    unsafe { sift_rs_r3_limits_assign(ov, defs, eff, n) };
}

#[cfg(feature = "testing")]
#[repr(C)]
struct CLimitTableInfo {
    rows: *const CLimitRow,
    defs: *const i64,
    eff: *const i64,
    count: usize,
}

#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn sift_crt_test_limits(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SRF_INIT, &[fcinfo], &[], &[], &mut rsi, err) });
    let mut info = CLimitTableInfo {
        rows: ptr::null(),
        defs: ptr::null(),
        eff: ptr::null(),
        count: 0,
    };
    // SAFETY: reads static limit tables from C.
    unsafe {
        crt_q(Q_LIMIT_INFO, (&raw mut info).cast(), ptr::null(), 0);
    }
    let rows = unsafe { core::slice::from_raw_parts(info.rows, info.count) };
    let defs = unsafe { core::slice::from_raw_parts(info.defs, info.count) };
    let eff = unsafe { core::slice::from_raw_parts(info.eff, info.count) };
    for i in 0..info.count {
        let mut d0 = 0u64;
        let mut d1 = 0u64;
        st_try!(unsafe {
            crt_ret_u64(
                OP_DATUM_CSTR_TEXT,
                &[rows[i].id.cast_mut().cast()],
                &[],
                &[],
                &mut d0,
                err,
            )
        });
        st_try!(unsafe {
            crt_ret_u64(
                OP_DATUM_CSTR_TEXT,
                &[rows[i].macro_name.cast_mut().cast()],
                &[],
                &[],
                &mut d1,
                err,
            )
        });
        let vals = [
            d0 as usize,
            d1 as usize,
            defs[i] as usize,
            eff[i] as usize,
            usize::from(rows[i].hooked),
        ];
        let nulls = [false; 5];
        st_try!(unsafe { super::crt_put_srf_row(rsi, &vals, &nulls, err) });
    }
    SiftStatus::Ok
}
