use crate::abi::consts::PROGRESS_CREATEIDX_COMMAND_REINDEX_CONCURRENTLY;
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{ACCESS_SHARE_LOCK, FreeErrorData, MyDatabaseId, relation_close, sift_catalog};
use crate::crt::host::{ERRCODE_WRONG_OBJECT_TYPE, pg_err};
use crate::csys::sql_api::{CApiRel, opt_cstr};
use crate::csys::sql_status::{CStatusCandidate, CStatusResult};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::rel::RelFields;
use sift_pg_base::pg::sql_call::SetRows;
use sift_pg_base::pg::types::LockMode;
use sift_pg_sys::pg::{IndexGetRelation, ProgressCommandType};
pub(crate) fn sql_tbl_opts_unapp(rel: &HostRel) -> Result<bool, SiftError> {
    // SAFETY: the relation is open.
    unsafe {
        if !crate::crt::host::pg_syms::sift_tbl_is_table(rel.as_ptr().cast()) {
            return Ok(false);
        }
        let peek = crate::crt::host::io_meta::sift_meta_peek_format(rel.as_ptr().cast());
        if peek.status != crate::abi::consts::SIFT_FMT_KNOWN {
            return Ok(false);
        }
        Ok(pg::sift_crt_pg_unapplied(rel.as_ptr().cast(), u64::from(peek.major))? != 0)
    }
}
pub(crate) fn sql_l0_backlog_due(rel: &HostRel) -> Result<bool, SiftError> {
    // SAFETY: the relation is open, and the record is read only during the call.
    unsafe {
        let peek = crate::crt::host::io_meta::sift_meta_peek_format(rel.as_ptr().cast());
        let is_tbl = crate::crt::host::pg_syms::sift_tbl_is_table(rel.as_ptr().cast());
        let inspect = crate::crt::meta_peek::sift_meta_inspect_ops(peek, is_tbl);
        let tmp = CApiRel { rel: rel.as_ptr(), inspect: inspect.cast(), ..CApiRel::default() };
        let ops = tmp.inspect.cast::<sift_pg_f2_storage::storage::ops_vtables::F2InspectOpsC>().as_ref();
        Ok(sift_pg_base::pg::guard(|| ops.and_then(|o| o.l0_backlog_due).is_some_and(|f| f(tmp.rel)))?)
    }
}
fn inspectable_relation(relid: u32) -> Result<u32, SiftError> {
    unsafe {
        let oid = pg::sift_crt_pg_must_exist(u64::from(relid))?;
        if !crate::crt::host::sql_inspect::may_inspect_rel_inner(oid)? {
            pg::sift_crt_pg_access_denied(u64::from(oid))?;
        }
        Ok(oid)
    }
}
pub(crate) fn sql_api_open(relid: u32, lock: c_int) -> Result<CApiRel, SiftError> {
    // SAFETY: the relation is opened here, and closed again on every error.
    unsafe {
        crate::crt::host::sql_inspect::inspect_expect_inner(relid, None, None)?;
        let verified = inspectable_relation(relid)?;
        let heap = IndexGetRelation(verified, true);
        if heap != 0 {
            pg::sift_crt_pg_lock_oid(u64::from(heap), i64::from(lock))?;
        }
        let open = crate::crt::host::open_relation(verified, LockMode::from_raw(lock))?;
        let rel = open.as_ptr();
        crate::crt::host::sql_inspect::check_inspect_inner(verified)?;
        let am_oid = crate::crt::host::leaf::q_sql::sql_rel_am(&open);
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
            let name = crate::crt::cstr_or_empty(crate::crt::host::sift_r3_host_rel_name(rel.cast()));
            let msg = std::format!("\"{name}\" is not a sift index or sift_table");
            return Err(pg_err(ERRCODE_WRONG_OBJECT_TYPE, &msg, None, None));
        };
        let mut o = [0u32; 5];
        pg::sift_crt_pg_locator(rel.cast(), o.as_mut_ptr().cast());
        if (o[4] & 0xFF) as u8 == b'i' {
            if let Err(e) =
                crate::crt::host::sql_inspect::inspect_require_ready_inner(&*rel.cast::<sift_abi::HostRel>())
            {
                return Err(e);
            }
        }
        let peek = guard(|| crate::crt::host::io_meta::sift_meta_peek_format(rel.cast()))?;
        if peek.status == crate::abi::consts::SIFT_FMT_BAD {
            let name = crate::crt::cstr_or_empty(crate::crt::host::sift_r3_host_rel_name(rel.cast()));
            let msg = format!("\"{name}\" has no metapage: block 0 is not one of pg_sift");
            return Err(SiftError::corrupt_other_data(msg));
        }
        let inspect = crate::crt::meta_peek::sift_meta_inspect_ops(peek, api_am == 2);
        Ok(CApiRel { rel: open.into_raw(), am: api_am, peek: to_c_meta_peek(peek), inspect: inspect.cast() })
    }
}
fn to_c_meta_peek(peek: crate::crt::meta_peek::CMetaPeek) -> crate::csys::sql_api::CMetaPeek {
    crate::csys::sql_api::CMetaPeek {
        status: peek.status,
        major: peek.major,
        minor: peek.minor,
        flags: peek.flags,
        magic: peek.magic,
        used: peek.used,
    }
}
pub(crate) fn sql_maint_f2_probe(a_u0: u64) -> Result<bool, SiftError> {
    unsafe {
        let relid = inspectable_relation(a_u0 as u32)?;
        let rel = pg::sift_crt_pg_try_relation(u64::from(relid), i64::from(ACCESS_SHARE_LOCK))?;
        if rel.is_null() {
            return Ok(false);
        }
        let is_f2 = crate::crt::host::io_meta::sift_meta_is_f2(rel.cast());
        relation_close(rel.cast(), ACCESS_SHARE_LOCK);
        Ok(is_f2)
    }
}
pub(crate) fn sql_relid_is_der(a_u0: u64) -> bool {
    let am = crate::crt::host::leaf::queries::relid_relam(a_u0 as u32);
    crate::crt::host::pg_syms::sift_am_oid_is_derived(am)
}
pub(crate) struct StatusPeek<'a> {
    pub(crate) is_readable: bool,
    pub(crate) quarantined: bool,
    pub(crate) reason: Option<&'a CStr>,
    pub(crate) note: Option<&'a CStr>,
    pub(crate) journal: bool,
}
/// Reads what the metapage says of the relation of `r`. The texts live as long as it is open.
pub(crate) fn sql_status_peek_ops<'a>(r: &mut CApiRel, _open: &'a HostRel) -> StatusPeek<'a> {
    // SAFETY: the relation is open, and the texts are null or C strings of its access method.
    unsafe {
        let mut o = [0u32; 5];
        pg::sift_crt_pg_locator(r.rel.cast(), o.as_mut_ptr().cast());
        let is_idx = (o[4] & 0xFF) as u8 == b'i';
        let peek = crate::crt::host::io_meta::sift_meta_peek_format(r.rel);
        r.peek = to_c_meta_peek(peek);
        r.inspect = crate::crt::meta_peek::sift_meta_inspect_ops(peek, r.am == 2).cast();
        let compat = crate::crt::meta_peek::sift_meta_inspect_compatible(peek, r.am as i32);
        let quar_flag = is_idx && sift_pg_agg_plan_cold::plan::maint::entry::sift_index_quarantined(r.rel);
        let q = (peek.status != 3 && (peek.flags & 0x0004_0000) != 0) || quar_flag;
        let quar_reason = if q && is_idx {
            sift_pg_agg_plan_cold::plan::maint::entry::sift_quarantine_reason(r.rel).cast::<c_char>()
        } else {
            ptr::null()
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
            && crate::crt::host::pg_syms::sift_col_is_scope_journal(r.rel);
        StatusPeek {
            is_readable: compat,
            quarantined: quar_flag,
            reason: opt_cstr(quar_reason),
            note: opt_cstr(inspect_note),
            journal: scope_journal,
        }
    }
}
pub(crate) fn sql_collect_cands(relid: Option<u32>) -> Result<Vec<CStatusCandidate>, SiftError> {
    // SAFETY: the catalog is set up, and each row of pg_class is read inside the scan.
    unsafe {
        let cat = &*sift_catalog();
        let mut cands = std::vec::Vec::<CStatusCandidate>::new();
        crate::crt::host::leaf::op::scan_pg_class(|row_buf| {
            let oid = row_buf.as_ptr().cast::<u32>().read_unaligned();
            if relid.is_some_and(|relid| relid != oid) {
                return Ok(());
            }
            let relam = row_buf.as_ptr().add(84).cast::<u32>().read_unaligned();
            let rk = *row_buf.as_ptr().add(sift_pg_base::sys::pg_layout().class_relkind);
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
                let info = sift_pg_base::pg::guard(|| {
                    let t =
                        sift_pg_sys::pg::SearchSysCache1(sift_pg_sys::pg::SysCacheIdentifier::INDEXRELID, oid as usize);
                    (!t.is_null()).then(|| {
                        let ix = &*sift_pg_sys::pg::GETSTRUCT::<sift_pg_sys::pg::FormData_pg_index>(t);
                        let out = (ix.indrelid, ix.indisvalid && ix.indisready);
                        sift_pg_sys::pg::ReleaseSysCache(t);
                        out
                    })
                })?;
                let Some((h, v)) = info else {
                    return Ok(());
                };
                heap = h;
                valid = v;
            }
            cands.push(CStatusCandidate { relid: oid, heap, am: api_am, valid, building: false });
            Ok(())
        })?;
        Ok(cands)
    }
}
pub(crate) fn sql_active_idxs() -> Result<Vec<u32>, SiftError> {
    // SAFETY: it reads the status of the backends and their locks.
    unsafe {
        let (mut oids, mut reindex) = (Vec::new(), Vec::new());
        let nbe = sift_pg_sys::pg::pgstat_fetch_stat_numbackends();
        let l = sift_pg_base::sys::pg_layout();
        for idx in 1..=(nbe as c_int) {
            let (ba_u0, ba_u1, ba_u2, ba_u3, ba_i2) = sift_pg_base::pg::guard(|| {
                let be = sift_pg_sys::pg::pgstat_get_local_beentry_by_index(idx).cast::<u8>();
                let db = u64::from(be.byte_add(l.be_dbid).cast::<u32>().read());
                let cmd = u64::from(be.byte_add(l.be_prog_cmd).cast::<u32>().read());
                let idx_oid = be.byte_add(l.be_prog_param6).cast::<u64>().read();
                let prog_cmd = be.byte_add(l.be_prog_param0).cast::<u64>().read();
                let pid = be.byte_add(l.be_procpid).cast::<i32>().read();
                (db, cmd, idx_oid, prog_cmd, pid)
            })?;
            if ba_u0 == u64::from(MyDatabaseId)
                && ba_u1 == u64::from(ProgressCommandType::PROGRESS_COMMAND_CREATE_INDEX.0)
            {
                if ba_u2 != 0 {
                    oids.push(ba_u2 as u32);
                }
                if ba_u3 == PROGRESS_CREATEIDX_COMMAND_REINDEX_CONCURRENTLY {
                    reindex.push(ba_i2);
                }
            }
        }
        if !reindex.is_empty() {
            let ld = sift_pg_base::pg::guard(|| sift_pg_sys::pg::GetLockStatusData())?;
            let l = sift_pg_base::sys::pg_layout();
            let excl_bit = 1u32 << sift_pg_sys::pg::ShareUpdateExclusiveLock;
            let base = (*ld).locks.cast::<u8>();
            for idx in 0..((*ld).nelements.max(0) as usize) {
                let inst = base.byte_add(idx * l.size_lockinstancedata);
                let tag = &*inst.byte_add(l.lockinst_tag).cast::<sift_pg_sys::pg::LOCKTAG>();
                let hold_mask = inst.byte_add(l.lockinst_holdmask).cast::<u32>().read();
                let pid = inst.byte_add(l.lockinst_pid).cast::<i32>().read();
                if i32::from(tag.locktag_type) == sift_pg_sys::pg::LOCKTAG_RELATION
                    && tag.locktag_field1 == MyDatabaseId
                    && (hold_mask & excl_bit) != 0
                    && tag.locktag_field2 != 0
                    && reindex.contains(&pid)
                {
                    oids.push(tag.locktag_field2);
                }
            }
            sift_pg_sys::pg::pfree((*ld).locks.cast());
            sift_pg_sys::pg::pfree(ld.cast());
        }
        Ok(oids)
    }
}
pub(crate) fn sql_status_guarded(
    cand: &CStatusCandidate,
    row: &mut CStatusResult,
    scratch: McxtRef<'_>,
) -> Result<bool, SiftError> {
    let mut error = core::ptr::null_mut();
    let mut listed: u64 = 0;
    let rollback = row.check_derived_lag || crate::csys::sql_api::api_am_is_derived(cand.am);
    // SAFETY: the C function fills the row only during the call, and the error it copies lives in the scratch context.
    unsafe {
        pg::sift_crt_pg_status_row(
            ptr::from_ref(cand).cast_mut().cast(),
            ptr::from_mut(row).cast(),
            scratch.as_ptr(),
            rollback,
            &mut error,
            &mut listed,
        )?;
        if error.is_null() {
            return Ok(listed != 0);
        }
        let message = opt_cstr((*error.cast::<sift_pg_sys::pg::ErrorData>()).message).unwrap_or_default();
        let noted = crate::csys::sql_status::sift_rs_status_row_unreadable(row, cand, message);
        FreeErrorData(error.cast());
        noted?;
        Ok(true)
    }
}
pub(crate) fn sql_status_emit(rows: &mut SetRows<'_>, row: &CStatusResult, with_health: bool) -> Result<(), SiftError> {
    // SAFETY: each value of the row was made for its column, and the text of the lag lives as long as the row.
    unsafe {
        if !with_health {
            return rows.put(&row.v, &row.nulls);
        }
        const N: usize = crate::csys::sql_status::ST_NCOLS;
        let mut v = [0usize; N + 1];
        let mut nulls = [false; N + 1];
        v[..N].copy_from_slice(&row.v);
        nulls[..N].copy_from_slice(&row.nulls);
        match row.derived_lag() {
            Some(lag) => v[N] = pg::sift_crt_pg_cstring_text(lag.as_ptr())?,
            None => nulls[N] = true,
        }
        rows.put(&v, &nulls)
    }
}
pub(crate) fn sql_maint_tbl_acl(rel: &HostRel) -> Result<(), SiftError> {
    let relid = u64::from(rel.oid());
    // SAFETY: checks by object ids of the rights of the current user.
    unsafe {
        if !pg::sift_crt_pg_acl_check(u64::from(sift_pg_sys::pg::GetUserId()), relid, 1 << 14)? {
            pg::sift_crt_pg_access_denied(relid)?;
        }
    }
    Ok(())
}
