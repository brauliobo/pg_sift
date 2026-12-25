//! Part 2 throwing leaf op dispatcher (SQL / Store / Qual / Par / Hybrid, OP 250..399).

//! state/wire serialization, tokenize, filter build, SHM test helpers, and
//! SQL status/API/inspect orchestration in Rust.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::pg_syms::{
    ACCESS_SHARE_LOCK, CArgMeta, CArgState, CErrorDataHead, CSiftAnalyzerConfig, FreeErrorData,
    IndexGetRelation, MemoryContextDelete, MyDatabaseId, MyProcPid, NO_LOCK, RELATION_RELATION_ID,
    appendBinaryStringInfo, get_func_name, initStringInfo, pfree, relation_close, sift_catalog,
    table_close,
};
use super::{
    ERRCODE_INVALID_PARAM, ERRCODE_NULL_NOT_ALLOWED, ERRCODE_TRIGGER_VIOLATED,
    ERRCODE_WRONG_OBJECT_TYPE, OP_ANALYZER_LOOKUP_IDX, OP_ARGEXT_AGG_CTX, OP_ARGEXT_AGGREF_DIR,
    OP_ARGEXT_DATUM_COPY, OP_ARGEXT_DESERIAL, OP_ARGEXT_META_OF, OP_ARGEXT_SERIAL,
    OP_ARGEXT_STATE_BETTER, OP_ARGEXT_STATE_SET, OP_FACET_BEGIN, OP_FACET_END, OP_FACET_VERIFY,
    OP_FILTER_BUILD, OP_HYB_BATCH_CHECK, OP_HYB_HEAP_CHECK, OP_HYB_HIT_NEXT, OP_HYB_PAGE_NEXT,
    OP_HYB_SCAN_BRIDGE, OP_HYB_SCAN_QUALS, OP_HYB_SINK_CALL, OP_INSPECT_ACL_ERR,
    OP_INSPECT_ACL_MASK, OP_INSPECT_CAT_TRIG_CHK, OP_INSPECT_EXPECT_LOOKUP, OP_INSPECT_MAY_AS,
    OP_INSPECT_OPEN_TARGET, OP_INSPECT_OWNER_CHECK, OP_INSPECT_PREVENT_RO, OP_INSPECT_REL_MISSING,
    OP_INSPECT_REL_MUST, OP_INSPECT_TRY_IDX_OPEN, OP_INSPECT_TRY_OPEN_LIST, OP_JSONB_BUILD_OBJ,
    OP_JSONB_CALLS, OP_JSONB_SWAP, OP_PAR_CALL_FALLBACK, OP_PAR_CALL_FEED, OP_PAR_CALL_FINISH,
    OP_PAR_CALL_MAY_FEED, OP_PAR_CALL_OVF_DRAIN, OP_PAR_CALL_RELEASE, OP_PAR_CALL_SEAL,
    OP_PAR_ERR_RETHROW, OP_QUAL_BOOL_QUAL, OP_QUAL_COMMUTE_OPEXPR, OP_QUAL_COPY_NT_STRIP,
    OP_QUAL_COPY_OPEXPR, OP_QUAL_COPY_SAOP_STRIP, OP_QUAL_DECONSTRUCT_ARR, OP_QUAL_EXPR_TYPE,
    OP_QUAL_NUMERIC_EXACT, OP_SHM_CHECK_INT, OP_SHM_COMB_APPLY_TRY, OP_SHM_EPOCH_HOLD,
    OP_SHM_LEASE_GROW_TRY, OP_SHM_POSTWAL_FAULT, OP_SHM_RETHROW_ED, OP_SHM_TEST_EPOCH_LEAVE,
    OP_SHM_TEST_EPOCH_STATS, OP_SPAN_FAIL_DAMAGE, OP_SQL_ACTIVE_IDXS, OP_SQL_API_OPEN,
    OP_SQL_COLLECT_CANDS, OP_SQL_DER_BASE_OID, OP_SQL_DER_MAINT, OP_SQL_DER_STATUS,
    OP_SQL_DESC_EXTRACT, OP_SQL_FG_PACE_ENTER, OP_SQL_FG_PACE_PAY, OP_SQL_INSPECT_LW,
    OP_SQL_INSPECT_MAINT, OP_SQL_INSPECT_SPACE, OP_SQL_INSPECT_STATUS, OP_SQL_L0_BACKLOG_DUE,
    OP_SQL_LOCK_BUSY, OP_SQL_MAINT_F2_PROBE, OP_SQL_MAINT_TBL_ACL, OP_SQL_PARTS_RUN,
    OP_SQL_REL_OPEN_SHARE, OP_SQL_RELID_IS_DER, OP_SQL_STATUS_EMIT, OP_SQL_STATUS_GUARDED,
    OP_SQL_STATUS_PEEK_OPS, OP_SQL_TBL_OPTS_UNAPP, OP_STORE_CALL_OWNS, OP_TOKENIZE_EXEC,
    SiftCrtLeafArgs, leaf_sub, leaf_sub_shift, set_pg_err, sift_crt_leaf_op, sift_crt_leaf_query,
};
use crate::r3_core_ffi::st_try;
use crate::r3_csys_ffi::sql_api::CApiRel;
use crate::r3_csys_ffi::sql_status::{CStatusCandidate, CStatusRow};

const PROGRESS_COMMAND_CREATE_INDEX: u64 = 3;
const PROGRESS_CREATEIDX_COMMAND_CREATE: u64 = 1;
const PROGRESS_CREATEIDX_COMMAND_CREATE_CONCURRENTLY: u64 = 2;
const PROGRESS_CREATEIDX_COMMAND_REINDEX: u64 = 3;
const PROGRESS_CREATEIDX_COMMAND_REINDEX_CONCURRENTLY: u64 = 4;
#[inline]
unsafe fn leaf(op: u32, a: &mut SiftCrtLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_crt_leaf_op(op, a, err) }
}

pub(crate) unsafe fn dispatch_op_sql(
    op: u32,
    a: &mut SiftCrtLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates SQL/store/qual/par/hybrid leaf ops under `SIFT_HOST_TRY`.
    unsafe {
        match op {
            // ---- SQL Host ----
            OP_SQL_INSPECT_SPACE => leaf_sub(250, 0, a, err),
            OP_SQL_INSPECT_LW => leaf_sub(250, 1, a, err),
            OP_SQL_PARTS_RUN => leaf_sub(250, 2, a, err),
            OP_SQL_INSPECT_MAINT => leaf_sub(250, 3, a, err),
            OP_SQL_INSPECT_STATUS => {
                let row = a.p[0];
                let r = a.p[1];
                let sp = a.p[2];
                a.p[0] = r;
                a.p[1] = row;
                a.p[2] = sp;
                a.i[0] = 4;
                leaf(250, a, err)
            }
            OP_SQL_DER_MAINT => {
                a.p[1] = a.p[0];
                a.i[0] = 5;
                leaf(250, a, err)
            }
            OP_SQL_DER_BASE_OID => leaf_sub(250, 6, a, err),
            OP_SQL_DER_STATUS => leaf_sub(250, 7, a, err),
            OP_SQL_FG_PACE_ENTER => {
                a.i[0] = 8;
                a.i[1] = 0;
                leaf(250, a, err)
            }
            OP_SQL_FG_PACE_PAY => leaf_sub(250, 9, a, err),
            OP_SQL_TBL_OPTS_UNAPP => {
                let peek = super::io_meta::sift_meta_peek_format(a.p[0]);
                a.i[0] = 10;
                a.u[0] = u64::from(peek.major);
                leaf(250, a, err)
            }
            OP_SQL_L0_BACKLOG_DUE => {
                let rel = a.p[0];
                let peek = super::io_meta::sift_meta_peek_format(rel);
                let is_tbl = super::pg_syms::sift_tbl_is_table(rel);
                let inspect = crate::r3_core_ffi::meta_peek::sift_meta_inspect_ops(peek, is_tbl);
                let mut tmp = CApiRel::default();
                tmp.rel = rel;
                tmp.inspect = inspect;
                a.p[0] = (&raw mut tmp).cast();
                leaf_sub(250, 11, a, err)
            }
            OP_SQL_API_OPEN => {
                let out = &mut *a.p[0].cast::<CApiRel>();
                let relid = a.u[0] as u32;
                let lock = a.i[0] as c_int;
                st_try!(super::sql_misc::inspect_expect_inner(
                    relid,
                    ptr::null(),
                    ptr::null(),
                    err
                ));
                let mut ma = SiftCrtLeafArgs::default();
                ma.i[0] = 0; // sift_rel_must_exist
                ma.u[0] = u64::from(relid);
                st_try!(leaf(201, &mut ma, err));
                let verified = ma.ret as u32;
                st_try!(super::sql_misc::check_inspect_inner(verified, err));
                let heap = IndexGetRelation(verified, true);
                if heap != 0 {
                    let mut la = SiftCrtLeafArgs::default();
                    la.i[0] = 4; // LockRelationOid
                    la.u[0] = u64::from(heap);
                    la.i[1] = i64::from(lock);
                    st_try!(leaf(205, &mut la, err));
                }
                let rel = match super::leaf_open_rel(0, verified, lock, err) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                let am_oid =
                    super::leaf_q_ext::dispatch_q_part2(super::Q_SQL_REL_AM, rel, ptr::null(), 0)
                        as u32;
                let cat = &*sift_catalog();
                let api_am: u32 = if am_oid == cat.am {
                    0
                } else if am_oid == cat.col_am {
                    1
                } else if am_oid == cat.tbl_am {
                    2
                } else if am_oid == cat.proj_am {
                    3
                } else if am_oid == cat.preagg_am {
                    4
                } else if am_oid == cat.scope_am {
                    5
                } else {
                    let name = super::super::cstr_or_empty(super::sift_r3_host_rel_name(rel));
                    let msg = std::format!("\"{name}\" is not a sift index or sift_table");
                    relation_close(rel, lock);
                    return set_pg_err(err, ERRCODE_WRONG_OBJECT_TYPE, &msg, None, None);
                };
                let mut o = [0u32; 5];
                sift_crt_leaf_query(54, rel, o.as_mut_ptr().cast(), 0);
                if (o[4] & 0xFF) as u8 == b'i' {
                    let st = super::sql_misc::inspect_require_ready_inner(rel, err);
                    if st != SiftStatus::Ok {
                        relation_close(rel, lock);
                        return st;
                    }
                }
                let peek = super::io_meta::sift_meta_peek_format(rel);
                let inspect =
                    crate::r3_core_ffi::meta_peek::sift_meta_inspect_ops(peek, api_am == 2);
                out.rel = rel;
                out.am = api_am;
                out.peek = crate::r3_csys_ffi::sql_api::CMetaPeek {
                    status: peek.status as u32,
                    major: peek.major,
                    minor: peek.minor,
                    flags: peek.flags,
                    magic: peek.magic,
                    used: peek.used,
                };
                out.inspect = inspect;
                SiftStatus::Ok
            }
            OP_SQL_MAINT_F2_PROBE => {
                let relid = a.u[0] as u32;
                let mut oa = SiftCrtLeafArgs::default();
                oa.i[0] = 1; // try_relation_open
                oa.u[0] = u64::from(relid);
                oa.i[1] = i64::from(ACCESS_SHARE_LOCK);
                st_try!(leaf(205, &mut oa, err));
                let rel = oa.ret as usize as *mut c_void;
                if rel.is_null() {
                    a.ret = 0;
                    return SiftStatus::Ok;
                }
                let is_f2 = super::io_meta::sift_meta_is_f2(rel);
                relation_close(rel, ACCESS_SHARE_LOCK);
                a.ret = u64::from(is_f2);
                SiftStatus::Ok
            }
            OP_SQL_RELID_IS_DER => {
                let am = super::leaf_q_ext::relid_relam(a.u[0] as u32);
                a.ret = u64::from(super::pg_syms::sift_am_oid_is_derived(am));
                SiftStatus::Ok
            }
            OP_SQL_STATUS_PEEK_OPS => {
                let r = &mut *a.p[0].cast::<CApiRel>();
                let mut o = [0u32; 5];
                sift_crt_leaf_query(54, r.rel, o.as_mut_ptr().cast(), 0);
                let is_idx = (o[4] & 0xFF) as u8 == b'i';
                let peek = super::io_meta::sift_meta_peek_format(r.rel);
                r.peek = crate::r3_csys_ffi::sql_api::CMetaPeek {
                    status: peek.status as u32,
                    major: peek.major,
                    minor: peek.minor,
                    flags: peek.flags,
                    magic: peek.magic,
                    used: peek.used,
                };
                r.inspect = crate::r3_core_ffi::meta_peek::sift_meta_inspect_ops(peek, r.am == 2);
                let compat =
                    crate::r3_core_ffi::meta_peek::sift_meta_inspect_compatible(peek, r.am as i32);
                let quar_flag = is_idx
                    && crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(r.rel);
                let q = (peek.status != 3 && (peek.flags & 0x0004_0000) != 0) || quar_flag;
                let quar_reason = if q && is_idx {
                    crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_quarantine_reason(r.rel).cast()
                } else {
                    ptr::null_mut()
                };
                let inspect_note = if !r.inspect.is_null() && (r.am as usize) < 6 {
                    *r.inspect
                        .cast::<u8>()
                        .add(80 + (r.am as usize) * core::mem::size_of::<*const c_char>())
                        .cast::<*const c_char>()
                } else {
                    ptr::null()
                };
                let scope_journal = r.am == 1
                    && peek.major == 1
                    && !inspect_note.is_null()
                    && super::pg_syms::sift_col_is_scope_journal(r.rel);
                a.u[0] = u64::from(compat);
                a.u[1] = u64::from(quar_flag);
                a.p[1] = quar_reason;
                a.p[2] = inspect_note.cast_mut().cast();
                a.u[2] = u64::from(scope_journal);
                SiftStatus::Ok
            }
            OP_SQL_COLLECT_CANDS => {
                let has_relid = a.u[0] != 0;
                let target_relid = a.u[1] as u32;
                let cat = &*sift_catalog();
                // Collect active CREATE INDEX OIDs from backend progress stats
                let mut active = std::vec::Vec::<u32>::new();
                let mut nb = SiftCrtLeafArgs::default();
                nb.i[0] = 6;
                nb.i[1] = -1;
                st_try!(leaf(264, &mut nb, err));
                let nbe = nb.ret as i64;
                for idx in 1..=nbe {
                    let mut ba = SiftCrtLeafArgs::default();
                    ba.i[0] = 6;
                    ba.i[1] = idx;
                    st_try!(leaf(264, &mut ba, err));
                    if ba.u[0] == u64::from(MyDatabaseId)
                        && ba.u[1] == PROGRESS_COMMAND_CREATE_INDEX
                        && ba.i[2] != i64::from(MyProcPid)
                        && matches!(
                            ba.u[3],
                            PROGRESS_CREATEIDX_COMMAND_CREATE
                                | PROGRESS_CREATEIDX_COMMAND_CREATE_CONCURRENTLY
                                | PROGRESS_CREATEIDX_COMMAND_REINDEX
                                | PROGRESS_CREATEIDX_COMMAND_REINDEX_CONCURRENTLY
                        )
                    {
                        active.push(ba.u[2] as u32);
                    }
                }
                let mut cands = std::vec::Vec::<CStatusCandidate>::new();
                st_try!(super::leaf_op::scan_pg_class(err, |row_buf| {
                    let oid = *row_buf.as_ptr().cast::<u32>();
                    if has_relid && oid != target_relid {
                        return Ok(());
                    }
                    let relam = *row_buf.as_ptr().add(84).cast::<u32>();
                    let rk = *row_buf.as_ptr().add(119);
                    let Some(api_am): Option<u32> = (if rk == b'i' && relam == cat.am {
                        Some(0)
                    } else if rk == b'i' && relam == cat.col_am {
                        Some(1)
                    } else if (rk == b'r' || rk == b'm') && relam == cat.tbl_am {
                        Some(2)
                    } else if rk == b'i' && relam == cat.proj_am {
                        Some(3)
                    } else if rk == b'i' && relam == cat.preagg_am {
                        Some(4)
                    } else if rk == b'i' && relam == cat.scope_am {
                        Some(5)
                    } else {
                        None
                    }) else {
                        return Ok(());
                    };
                    let mut heap = oid;
                    let mut valid = true;
                    if rk == b'i' {
                        let mut ia = SiftCrtLeafArgs::default();
                        ia.u[0] = u64::from(oid);
                        let st = leaf_sub(264, 4, &mut ia, err);
                        if st != SiftStatus::Ok {
                            return Err(st);
                        }
                        if ia.ret == 0 {
                            return Ok(());
                        }
                        heap = ia.u[1] as u32;
                        valid = ia.u[2] != 0;
                    }
                    let building = active.contains(&oid);
                    cands.push(CStatusCandidate {
                        relid: oid,
                        heap,
                        am: api_am,
                        valid,
                        building,
                    });
                    Ok(())
                }));
                let n = cands.len();
                a.p[0] = match super::palloc_copy_bytes(
                    cands.as_ptr().cast(),
                    n * core::mem::size_of::<CStatusCandidate>(),
                    err,
                ) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                a.u[0] = n as u64;
                SiftStatus::Ok
            }
            OP_SQL_ACTIVE_IDXS => {
                let mut la = SiftCrtLeafArgs::default();
                st_try!(leaf_sub(264, 7, &mut la, err));
                let ld = la.ret as usize as *mut c_void;
                let ne = sift_crt_leaf_query(200, ld, ptr::null(), 16) as usize;
                let mut oids = std::vec::Vec::<u32>::new();
                for idx in 0..ne {
                    let oid = sift_crt_leaf_query(200, ld, idx as *const c_void, 16) as u32;
                    if oid != 0 && !oids.contains(&oid) {
                        oids.push(oid);
                    }
                }
                if !ld.is_null() {
                    pfree(ld);
                }
                let n = oids.len();
                a.p[0] = match super::palloc_copy_bytes(oids.as_ptr().cast(), n * 4, err) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                a.u[0] = n as u64;
                SiftStatus::Ok
            }
            OP_SQL_STATUS_GUARDED => {
                let cand = a.p[0];
                let row = a.p[1];
                let scratch = a.p[2];
                let mut sa = SiftCrtLeafArgs::default();
                sa.p[0] = cand;
                sa.p[1] = row;
                sa.p[2] = scratch;
                sa.u[0] = 34; // sift_crt_status_one
                st_try!(leaf(72, &mut sa, err));
                if !sa.p[3].is_null() {
                    let ed = &*sa.p[3].cast::<CErrorDataHead>();
                    let msg = if ed.message.is_null() {
                        c"".as_ptr()
                    } else {
                        ed.message.cast_const()
                    };
                    let _ = super::sql_host::sift_crt_status_row_unreadable(
                        row.cast(),
                        cand.cast(),
                        msg,
                        err,
                    );
                    FreeErrorData(sa.p[3]);
                    a.ret = 1;
                } else {
                    a.ret = sa.u[1];
                }
                SiftStatus::Ok
            }
            OP_SQL_STATUS_EMIT => {
                let rsi = a.p[0];
                let row = &mut *a.p[1].cast::<CStatusRow>();
                let with_health = a.u[0] != 0;
                let mut ta = SiftCrtLeafArgs::default();
                ta.i[0] = 3; // tuplestore_putvalues
                ta.p[0] = rsi;
                if with_health {
                    const N: usize = crate::r3_csys_ffi::sql_status::ST_NCOLS;
                    let mut v = [0usize; N + 1];
                    let mut nulls = [false; N + 1];
                    v[..N].copy_from_slice(&row.v);
                    nulls[..N].copy_from_slice(&row.nulls);
                    if row.derived_lag.is_null() {
                        nulls[N] = true;
                    } else {
                        let mut da = SiftCrtLeafArgs::default();
                        da.i[0] = 0; // CStringGetTextDatum
                        da.p[0] = row.derived_lag.cast_mut().cast();
                        st_try!(leaf(25, &mut da, err));
                        v[N] = da.ret as usize;
                    }
                    ta.p[1] = v.as_mut_ptr().cast();
                    ta.p[2] = nulls.as_mut_ptr().cast();
                    leaf(21, &mut ta, err)
                } else {
                    ta.p[1] = row.v.as_mut_ptr().cast();
                    ta.p[2] = row.nulls.as_mut_ptr().cast();
                    leaf(21, &mut ta, err)
                }
            }
            OP_SQL_DESC_EXTRACT => {
                if a.i[0] == 1 {
                    a.ret = sift_crt_leaf_query(260, a.p[0], ptr::null(), 0);
                } else {
                    let natts = sift_crt_leaf_query(260, a.p[0], a.p[1], 1);
                    a.i[0] = natts as i64;
                }
                SiftStatus::Ok
            }
            OP_SQL_LOCK_BUSY => {
                a.i[1] = a.i[0];
                a.i[0] = 5; // GetLockConflicts
                leaf(264, a, err)
            }
            OP_SQL_MAINT_TBL_ACL => {
                let rel = a.p[0];
                let relid = super::sift_r3_host_rel_oid(rel);
                let mut ca = SiftCrtLeafArgs::default();
                ca.i[0] = 9; // pg_class_aclcheck
                ca.u[0] = u64::from(super::pg_syms::GetUserId());
                ca.u[1] = u64::from(relid);
                ca.u[2] = 1 << 14; // ACL_MAINTAIN
                st_try!(leaf(205, &mut ca, err));
                if ca.ret == 0 {
                    let mut ea = SiftCrtLeafArgs::default();
                    ea.i[0] = 4; // aclcheck_error(NO_PRIV)
                    ea.u[0] = u64::from(relid);
                    return leaf(201, &mut ea, err);
                }
                SiftStatus::Ok
            }
            OP_SQL_REL_OPEN_SHARE => {
                a.i[0] = 0; // relation_open
                a.i[1] = i64::from(ACCESS_SHARE_LOCK);
                leaf(205, a, err)
            }

            // ---- Store & Qual Host ----
            OP_STORE_CALL_OWNS => leaf_sub(290, 0, a, err),
            OP_QUAL_EXPR_TYPE => leaf_sub(290, 1, a, err),
            OP_QUAL_NUMERIC_EXACT => leaf_sub_shift(290, 2, a, err),
            OP_QUAL_BOOL_QUAL => leaf_sub(290, 3, a, err),
            OP_QUAL_COPY_OPEXPR => {
                a.i[0] = 4;
                st_try!(leaf(290, a, err));
                a.i[0] = a.i[1];
                SiftStatus::Ok
            }
            OP_QUAL_COMMUTE_OPEXPR => leaf_sub(290, 5, a, err),
            OP_QUAL_DECONSTRUCT_ARR => {
                a.i[1] = a.i[0];
                a.i[0] = 6;
                st_try!(leaf(290, a, err));
                a.i[0] = a.i[1];
                SiftStatus::Ok
            }
            OP_QUAL_COPY_SAOP_STRIP => leaf_sub(290, 7, a, err),
            OP_QUAL_COPY_NT_STRIP => leaf_sub(290, 8, a, err),

            // ---- Par Host ----
            OP_PAR_CALL_FEED => leaf_sub(320, 0, a, err),
            OP_PAR_CALL_RELEASE => leaf_sub(320, 1, a, err),
            OP_PAR_CALL_MAY_FEED => leaf_sub(320, 2, a, err),
            OP_PAR_CALL_FALLBACK => leaf_sub(320, 1, a, err),
            OP_PAR_CALL_SEAL => leaf_sub(320, 3, a, err),
            OP_PAR_CALL_FINISH => leaf_sub(320, 4, a, err),
            OP_PAR_CALL_OVF_DRAIN => leaf_sub(320, 5, a, err),
            OP_PAR_ERR_RETHROW => leaf_sub(320, 6, a, err),

            // ---- Hybrid Driver ----
            OP_HYB_SCAN_QUALS => leaf_sub(330, 0, a, err),
            OP_HYB_SCAN_BRIDGE => leaf_sub(330, 1, a, err),
            OP_HYB_HEAP_CHECK => leaf_sub(330, 2, a, err),
            OP_HYB_BATCH_CHECK => leaf_sub(330, 3, a, err),
            OP_HYB_HIT_NEXT => leaf_sub(330, 4, a, err),
            OP_HYB_PAGE_NEXT => leaf_sub(330, 5, a, err),
            OP_HYB_SINK_CALL => leaf_sub(330, 6, a, err),
            _ => SiftStatus::Ok,
        }
    }
}
