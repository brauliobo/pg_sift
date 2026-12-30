use crate::abi::consts::{
    PROGRESS_COMMAND_CREATE_INDEX, PROGRESS_CREATEIDX_COMMAND_REINDEX_CONCURRENTLY,
};
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    ACCESS_SHARE_LOCK, CErrorDataHead, FreeErrorData, IndexGetRelation, MyDatabaseId,
    relation_close, sift_catalog,
};
use crate::crt::host::{ERRCODE_WRONG_OBJECT_TYPE, pg_err};
use crate::csys::sql_api::CApiRel;
use crate::csys::sql_status::{CStatusCandidate, CStatusResult};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
pub(crate) unsafe fn sql_tbl_opts_unapp(a_p0: *mut u8) -> Result<u64, SiftError> {
    unsafe {
        if !crate::crt::host::pg_syms::sift_tbl_is_table(a_p0.cast()) {
            return Ok(0);
        }
        let peek = crate::crt::host::io_meta::sift_meta_peek_format(a_p0.cast());
        if peek.status != crate::abi::consts::SIFT_FMT_KNOWN {
            return Ok(0);
        }
        pg::sift_crt_pg_unapplied(a_p0.cast(), u64::from(peek.major))
    }
}
pub(crate) unsafe fn sql_l0_backlog_due(a_p0: *mut u8) -> Result<u64, SiftError> {
    unsafe {
        let rel = a_p0;
        let peek = crate::crt::host::io_meta::sift_meta_peek_format(rel.cast());
        let is_tbl = crate::crt::host::pg_syms::sift_tbl_is_table(rel.cast());
        let inspect = crate::crt::meta_peek::sift_meta_inspect_ops(peek, is_tbl);
        let mut tmp = CApiRel::default();
        tmp.rel = rel.cast();
        tmp.inspect = inspect.cast();
        pg::sift_crt_pg_backlog((&raw mut tmp).cast())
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
pub(crate) unsafe fn sql_api_open(
    a_p0: *mut CApiRel,
    a_u0: u64,
    a_i0: i64,
) -> Result<(), SiftError> {
    unsafe {
        let (out, relid, lock) = (&mut *a_p0, a_u0 as u32, a_i0 as c_int);
        crate::crt::host::sql_inspect::inspect_expect_inner(relid, ptr::null(), ptr::null())?;
        let verified = inspectable_relation(relid)?;
        let heap = IndexGetRelation(verified, true);
        if heap != 0 {
            pg::sift_crt_pg_lock_oid(u64::from(heap), i64::from(lock))?;
        }
        let rel = crate::crt::host::open_relation(verified, lock)?;
        crate::crt::host::sql_inspect::check_inspect_inner(verified)?;
        let am_oid = crate::crt::host::leaf::q_sql::sql_rel_am(rel) as u32;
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
            let name =
                crate::crt::cstr_or_empty(crate::crt::host::sift_r3_host_rel_name(rel.cast()));
            let msg = std::format!("\"{name}\" is not a sift index or sift_table");
            relation_close(rel.cast(), lock);
            return Err(pg_err(ERRCODE_WRONG_OBJECT_TYPE, &msg, None, None));
        };
        let mut o = [0u32; 5];
        pg::sift_crt_pg_locator(rel.cast(), o.as_mut_ptr().cast());
        if (o[4] & 0xFF) as u8 == b'i' {
            if let Err(e) = crate::crt::host::sql_inspect::inspect_require_ready_inner(rel.cast()) {
                relation_close(rel.cast(), lock);
                return Err(e);
            }
        }
        let peek = crate::crt::host::io_meta::sift_meta_peek_format(rel.cast());
        if peek.status == crate::abi::consts::SIFT_FMT_BAD {
            let name =
                crate::crt::cstr_or_empty(crate::crt::host::sift_r3_host_rel_name(rel.cast()));
            let msg = format!("\"{name}\" has no metapage: block 0 is not one of pg_sift");
            relation_close(rel.cast(), lock);
            return Err(SiftError::corrupt_other_data(msg));
        }
        let inspect = crate::crt::meta_peek::sift_meta_inspect_ops(peek, api_am == 2);
        out.rel = rel.cast();
        out.am = api_am;
        out.peek = crate::csys::sql_api::CMetaPeek {
            status: peek.status,
            major: peek.major,
            minor: peek.minor,
            flags: peek.flags,
            magic: peek.magic,
            used: peek.used,
        };
        out.inspect = inspect.cast();
        Ok(())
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
    unsafe { crate::crt::host::pg_syms::sift_am_oid_is_derived(am) }
}
pub(crate) unsafe fn sql_status_peek_ops(a_p0: *mut CApiRel) -> (*mut u8, *mut u8, u64, u64, u64) {
    unsafe {
        let r = &mut *a_p0;
        let mut o = [0u32; 5];
        pg::sift_crt_pg_locator(r.rel.cast(), o.as_mut_ptr().cast());
        let is_idx = (o[4] & 0xFF) as u8 == b'i';
        let peek = crate::crt::host::io_meta::sift_meta_peek_format(r.rel);
        r.peek = crate::csys::sql_api::CMetaPeek {
            status: peek.status,
            major: peek.major,
            minor: peek.minor,
            flags: peek.flags,
            magic: peek.magic,
            used: peek.used,
        };
        r.inspect = crate::crt::meta_peek::sift_meta_inspect_ops(peek, r.am == 2).cast();
        let compat = crate::crt::meta_peek::sift_meta_inspect_compatible(peek, r.am as i32);
        let quar_flag =
            is_idx && sift_pg_agg_plan_cold::plan::maint::entry::sift_index_quarantined(r.rel);
        let q = (peek.status != 3 && (peek.flags & 0x0004_0000) != 0) || quar_flag;
        let quar_reason = if q && is_idx {
            sift_pg_agg_plan_cold::plan::maint::entry::sift_quarantine_reason(r.rel).cast()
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
            && crate::crt::host::pg_syms::sift_col_is_scope_journal(r.rel);
        (
            quar_reason,
            inspect_note.cast_mut().cast(),
            u64::from(compat),
            u64::from(quar_flag),
            u64::from(scope_journal),
        )
    }
}
pub(crate) unsafe fn sql_collect_cands(a_u0: u64, a_u1: u64) -> Result<(*mut u8, u64), SiftError> {
    unsafe {
        let has_relid = a_u0 != 0;
        let target_relid = a_u1 as u32;
        let cat = &*sift_catalog();
        let mut cands = std::vec::Vec::<CStatusCandidate>::new();
        crate::crt::host::leaf::op::scan_pg_class(|row_buf| {
            let oid = row_buf.as_ptr().cast::<u32>().read_unaligned();
            if has_relid && oid != target_relid {
                return Ok(());
            }
            let relam = row_buf.as_ptr().add(84).cast::<u32>().read_unaligned();
            let rk = *row_buf
                .as_ptr()
                .add(sift_pg_base::sys::pg_layout().class_relkind);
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
                let (mut ia_u1, mut ia_u2) = (0u64, 0u64);
                let ia_ret = pg::sift_crt_pg_index_info(u64::from(oid), &mut ia_u1, &mut ia_u2)?;
                if ia_ret == 0 {
                    return Ok(());
                }
                heap = ia_u1 as u32;
                valid = ia_u2 != 0;
            }
            cands.push(CStatusCandidate {
                relid: oid,
                heap,
                am: api_am,
                valid,
                building: false,
            });
            Ok(())
        })?;
        let n = cands.len();
        let p = crate::crt::host::palloc_copy_bytes(
            cands.as_ptr().cast(),
            n * core::mem::size_of::<CStatusCandidate>(),
        )?;
        Ok((p, n as u64))
    }
}
pub(crate) unsafe fn sql_active_idxs() -> Result<(*mut u8, u64), SiftError> {
    unsafe {
        let (mut oids, mut reindex) = (Vec::new(), Vec::new());
        let nbe = pg::sift_crt_pg_backend_count()?;
        for idx in 1..=(nbe as i64) {
            let (mut ba_u0, mut ba_u1, mut ba_u2, mut ba_u3, mut ba_i2) =
                (0u64, 0u64, 0u64, 0u64, 0i64);
            pg::sift_crt_pg_backend_status(
                idx, &mut ba_u0, &mut ba_u1, &mut ba_u2, &mut ba_u3, &mut ba_i2,
            )?;
            if ba_u0 == u64::from(MyDatabaseId) && ba_u1 == PROGRESS_COMMAND_CREATE_INDEX {
                if ba_u2 != 0 {
                    oids.push(ba_u2 as u32);
                }
                if ba_u3 == PROGRESS_CREATEIDX_COMMAND_REINDEX_CONCURRENTLY {
                    reindex.push(ba_i2 as i32);
                }
            }
        }
        if !reindex.is_empty() {
            let ld = pg::sift_crt_pg_lock_status()? as usize as *mut u8;
            for idx in 0..pg::sift_crt_pg_lock_count(ld.cast()) {
                let mut pid = 0;
                let oid = pg::sift_crt_pg_lock_entry(ld.cast(), idx, &mut pid);
                if oid != 0 && reindex.contains(&pid) {
                    oids.push(oid);
                }
            }
            pg::sift_crt_pg_lock_free(ld.cast());
        }
        let n = oids.len();
        let p = crate::crt::host::palloc_copy_bytes(oids.as_ptr().cast(), n * 4)?;
        Ok((p, n as u64))
    }
}
pub(crate) unsafe fn sql_status_guarded(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_p2: *mut sift_abi::HostMemCtx,
) -> Result<u64, SiftError> {
    unsafe {
        let (cand, row, scratch) = (a_p0, a_p1, a_p2);
        let mut sa_p3 = core::ptr::null_mut();
        let mut sa_u1: u64 = 0;
        let rollback = (*row.cast::<CStatusResult>()).check_derived_lag
            || crate::csys::sql_api::api_am_is_derived((*cand.cast::<CStatusCandidate>()).am);
        pg::sift_crt_pg_status_row(
            cand.cast(),
            row.cast(),
            scratch,
            rollback,
            &mut sa_p3,
            &mut sa_u1,
        )?;
        if !sa_p3.is_null() {
            let ed = &*sa_p3.cast::<CErrorDataHead>();
            let msg = if ed.message.is_null() {
                c"".as_ptr()
            } else {
                ed.message.cast_const()
            };
            let _ = sift_pg_base::pg::pg_try(|eb| {
                crate::csys::sql_status::sift_rs_status_row_unreadable(
                    row.cast(),
                    &*cand.cast::<CStatusCandidate>(),
                    msg,
                    eb,
                )
                .err()
                .unwrap_or(sift_abi::SiftStatus::Ok)
            });
            FreeErrorData(sa_p3.cast());
            Ok(1)
        } else {
            Ok(sa_u1)
        }
    }
}
pub(crate) unsafe fn sql_status_emit(
    a_p0: *mut u8,
    a_p1: *mut CStatusResult,
    a_u0: u64,
) -> Result<(), SiftError> {
    unsafe {
        let row = &mut *a_p1;
        if a_u0 != 0 {
            const N: usize = crate::csys::sql_status::ST_NCOLS;
            let mut v = [0usize; N + 1];
            let mut nulls = [false; N + 1];
            v[..N].copy_from_slice(&row.v);
            nulls[..N].copy_from_slice(&row.nulls);
            if row.derived_lag.is_null() {
                nulls[N] = true;
            } else {
                v[N] = pg::sift_crt_pg_cstring_text(row.derived_lag.cast_mut().cast())?;
            }
            pg::sift_crt_pg_put_values(
                a_p0.cast(),
                v.as_mut_ptr().cast(),
                nulls.as_mut_ptr().cast(),
            )
        } else {
            pg::sift_crt_pg_put_values(
                a_p0.cast(),
                row.v.as_mut_ptr().cast(),
                row.nulls.as_mut_ptr().cast(),
            )
        }
    }
}
pub(crate) unsafe fn sql_maint_tbl_acl(a_p0: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let relid = crate::crt::host::sift_r3_host_rel_oid(a_p0.cast());
        let ok = pg::sift_crt_pg_acl_check(
            u64::from(crate::crt::host::pg_syms::GetUserId()),
            u64::from(relid),
            1 << 14,
        )?;
        if !ok {
            pg::sift_crt_pg_access_denied(u64::from(relid))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn qual_copy_opexpr(
    a_p0: *mut PgNode,
) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode, u64, i64), SiftError> {
    unsafe { pg::sift_crt_pg_copy_opexpr(a_p0) }
}

pub(crate) unsafe fn qual_deconstruct_arr(
    a_p0: *mut u8,
    a_u0: u64,
    a_u1: u64,
    a_i0: i64,
) -> Result<(*mut u8, *mut u8, i64), SiftError> {
    unsafe {
        let mut p0: *mut u64 = ptr::null_mut();
        let mut p1: *mut bool = ptr::null_mut();
        let mut n: i64 = 0;
        pg::sift_crt_pg_deconstruct_array(a_p0.cast(), a_u0, a_u1, a_i0, &mut p0, &mut p1, &mut n)?;
        Ok((p0.cast(), p1.cast(), n))
    }
}
