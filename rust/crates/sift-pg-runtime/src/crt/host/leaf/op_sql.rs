use crate::abi::consts::{
    PROGRESS_COMMAND_CREATE_INDEX, PROGRESS_CREATEIDX_COMMAND_REINDEX_CONCURRENTLY,
};
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    ACCESS_SHARE_LOCK, CErrorDataHead, FreeErrorData, IndexGetRelation, MyDatabaseId,
    relation_close, sift_catalog,
};
use crate::crt::host::{ERRCODE_WRONG_OBJECT_TYPE, set_pg_err};
use crate::csys::sql_api::CApiRel;
use crate::csys::sql_status::{CStatusCandidate, CStatusResult};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
pub(crate) unsafe fn sql_inspect_space(
    a_p0: *mut u8,
    a_p1: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a_ret: u64 = 0;
        pg::sift_crt_pg_space(a_p0.cast(), a_p1.cast(), &mut a_ret, err)
    }
}
pub(crate) unsafe fn sql_inspect_maint(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_u0: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a_ret: u64 = 0;
        pg::sift_crt_pg_maintain(a_p0.cast(), a_p1.cast(), a_u0, &mut a_ret, err)
    }
}
pub(crate) unsafe fn sql_inspect_status(
    mut a_p0: *mut u8,
    mut a_p1: *mut u8,
    mut a_p2: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a_ret: u64 = 0;
        let row = a_p0;
        let r = a_p1;
        let sp = a_p2;
        a_p0 = r;
        a_p1 = row;
        a_p2 = sp;
        pg::sift_crt_pg_status(a_p0.cast(), a_p1.cast(), a_p2.cast(), &mut a_ret, err)
    }
}
pub(crate) unsafe fn sql_fg_pace_enter(
    a_u0: u64,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_pace_enter(a_u0, 0, out_ret, err) }
}
pub(crate) unsafe fn sql_tbl_opts_unapp(
    a_p0: *mut u8,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !crate::crt::host::pg_syms::sift_tbl_is_table(a_p0.cast()) {
            *out_ret = 0;
            return SiftStatus::Ok;
        }
        let peek = crate::crt::host::io_meta::sift_meta_peek_format(a_p0.cast());
        if peek.status != crate::abi::consts::SIFT_FMT_KNOWN {
            *out_ret = 0;
            return SiftStatus::Ok;
        }
        let a_u0 = u64::from(peek.major);
        pg::sift_crt_pg_unapplied(a_p0.cast(), a_u0, out_ret, err)
    }
}
pub(crate) unsafe fn sql_l0_backlog_due(
    mut a_p0: *mut u8,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rel = a_p0;
        let peek = crate::crt::host::io_meta::sift_meta_peek_format(rel.cast());
        let is_tbl = crate::crt::host::pg_syms::sift_tbl_is_table(rel.cast());
        let inspect = crate::crt::meta_peek::sift_meta_inspect_ops(peek, is_tbl);
        let mut tmp = CApiRel::default();
        tmp.rel = rel.cast();
        tmp.inspect = inspect.cast();
        a_p0 = (&raw mut tmp).cast();
        pg::sift_crt_pg_backlog(a_p0.cast(), out_ret, err)
    }
}
unsafe fn inspectable_relation(relid: u32, err: &mut SiftErrBuf) -> Result<u32, SiftStatus> {
    unsafe {
        let mut oid = 0;
        let st = pg::sift_crt_pg_must_exist(u64::from(relid), &mut oid, err);
        st.into_result()?;
        if !crate::crt::host::sql_inspect::may_inspect_rel_inner(oid as u32, err)? {
            return Err(pg::sift_crt_pg_access_denied(oid, err));
        }
        Ok(oid as u32)
    }
}
pub(crate) unsafe fn sql_api_open(
    a_p0: *mut CApiRel,
    a_u0: u64,
    a_i0: i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let out = &mut *a_p0;
        let relid = a_u0 as u32;
        let lock = a_i0 as c_int;
        st_try!(crate::crt::host::sql_inspect::inspect_expect_inner(
            relid,
            ptr::null(),
            ptr::null(),
            err
        ));
        let verified = sift_pg_base::try_status!(value, inspectable_relation(relid, err));
        let heap = IndexGetRelation(verified, true);
        if heap != 0 {
            st_try!(pg::sift_crt_pg_lock_oid(
                u64::from(heap),
                i64::from(lock),
                &mut 0,
                err
            ));
        }
        let rel =
            sift_pg_base::try_status!(value, crate::crt::host::open_relation(verified, lock, err));
        st_try!(crate::crt::host::sql_inspect::check_inspect_inner(
            verified, err
        ));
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
            return set_pg_err(err, ERRCODE_WRONG_OBJECT_TYPE, &msg, None, None);
        };
        let mut o = [0u32; 5];
        pg::sift_crt_pg_locator(rel.cast(), o.as_mut_ptr().cast());
        if (o[4] & 0xFF) as u8 == b'i' {
            let st = crate::crt::host::sql_inspect::inspect_require_ready_inner(rel.cast(), err);
            if st != SiftStatus::Ok {
                relation_close(rel.cast(), lock);
                return st;
            }
        }
        let peek = crate::crt::host::io_meta::sift_meta_peek_format(rel.cast());
        if peek.status == crate::abi::consts::SIFT_FMT_BAD {
            let name =
                crate::crt::cstr_or_empty(crate::crt::host::sift_r3_host_rel_name(rel.cast()));
            let msg = format!("\"{name}\" has no metapage: block 0 is not one of pg_sift");
            relation_close(rel.cast(), lock);
            return crate::crt::set_err(err, SiftStatus::ErrCorruptOtherIndex, &msg, None, None);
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
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sql_maint_f2_probe(
    a_u0: u64,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let relid = sift_pg_base::try_status!(value, inspectable_relation(a_u0 as u32, err));
        let mut oa_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_try_relation(
            u64::from(relid),
            i64::from(ACCESS_SHARE_LOCK),
            &mut oa_ret,
            err
        ));
        let rel = core::ptr::with_exposed_provenance_mut::<c_void>(oa_ret as usize);
        if rel.is_null() {
            *out_ret = 0;
            return SiftStatus::Ok;
        }
        let is_f2 = crate::crt::host::io_meta::sift_meta_is_f2(rel.cast());
        relation_close(rel.cast(), ACCESS_SHARE_LOCK);
        *out_ret = u64::from(is_f2);
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sql_relid_is_der(
    a_u0: u64,
    out_ret: &mut u64,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let am = crate::crt::host::leaf::queries::relid_relam(a_u0 as u32);
        *out_ret = u64::from(crate::crt::host::pg_syms::sift_am_oid_is_derived(am));
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sql_status_peek_ops(
    a_p0: *mut CApiRel,
    out_p1: &mut *mut u8,
    out_p2: &mut *mut u8,
    out_u0: &mut u64,
    out_u1: &mut u64,
    out_u2: &mut u64,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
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
        *out_u0 = u64::from(compat);
        *out_u1 = u64::from(quar_flag);
        *out_p1 = quar_reason;
        *out_p2 = inspect_note.cast_mut().cast();
        *out_u2 = u64::from(scope_journal);
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sql_collect_cands(
    a_u0: u64,
    a_u1: u64,
    out_p0: &mut *mut u8,
    out_u0: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_u0 = a_u0;
        let has_relid = (*out_u0) != 0;
        let target_relid = a_u1 as u32;
        let cat = &*sift_catalog();
        let mut cands = std::vec::Vec::<CStatusCandidate>::new();
        st_try!(crate::crt::host::leaf::op::scan_pg_class(err, |row_buf| {
            let oid = *row_buf.as_ptr().cast::<u32>();
            if has_relid && oid != target_relid {
                return Ok(());
            }
            let relam = *row_buf.as_ptr().add(84).cast::<u32>();
            let rk = *row_buf
                .as_ptr()
                .add(crate::table::leaf::dispatch::pg_off::get(
                    crate::table::leaf::dispatch::pg_off::CLASS_RELKIND,
                ));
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
                let mut ia_u1: u64 = 0;
                let mut ia_u2: u64 = 0;
                let mut ia_ret: u64 = 0;
                let st = pg::sift_crt_pg_index_info(
                    u64::from(oid),
                    &mut ia_u1,
                    &mut ia_u2,
                    &mut ia_ret,
                    err,
                );
                st.into_result()?;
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
        }));
        let n = cands.len();
        *out_p0 = match crate::crt::host::palloc_copy_bytes(
            cands.as_ptr().cast(),
            n * core::mem::size_of::<CStatusCandidate>(),
            err,
        ) {
            Ok(p) => p,
            Err(st) => return st,
        };
        *out_u0 = n as u64;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sql_active_idxs(
    out_p0: &mut *mut u8,
    out_u0: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut oids = Vec::new();
        let mut reindex = Vec::new();
        let mut nb_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_backend_count(&mut nb_ret, err));
        let nbe = nb_ret as i64;
        for idx in 1..=nbe {
            let mut ba_u0: u64 = 0;
            let mut ba_u1: u64 = 0;
            let mut ba_u2: u64 = 0;
            let mut ba_u3: u64 = 0;
            let mut ba_i2: i64 = 0;
            st_try!(pg::sift_crt_pg_backend_status(
                idx, &mut ba_u0, &mut ba_u1, &mut ba_u2, &mut ba_u3, &mut ba_i2, err
            ));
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
            let mut locks = 0;
            st_try!(pg::sift_crt_pg_lock_status(&mut locks, err));
            let ld = core::ptr::with_exposed_provenance_mut::<c_void>(locks as usize);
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
        *out_p0 = match crate::crt::host::palloc_copy_bytes(oids.as_ptr().cast(), n * 4, err) {
            Ok(p) => p,
            Err(st) => return st,
        };
        *out_u0 = n as u64;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sql_status_guarded(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_p2: *mut sift_abi::HostMemCtx,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cand = a_p0;
        let row = a_p1;
        let scratch = a_p2;
        let mut sa_p3 = core::ptr::null_mut();
        let mut sa_u1: u64 = 0;
        let rollback = (*row.cast::<CStatusResult>()).check_derived_lag
            || crate::csys::sql_api::api_am_is_derived((*cand.cast::<CStatusCandidate>()).am);
        st_try!(pg::sift_crt_pg_status_row(
            cand.cast(),
            row.cast(),
            scratch,
            rollback,
            &mut sa_p3,
            &mut sa_u1,
            err
        ));
        if !sa_p3.is_null() {
            let ed = &*sa_p3.cast::<CErrorDataHead>();
            let msg = if ed.message.is_null() {
                c"".as_ptr()
            } else {
                ed.message.cast_const()
            };
            let _ = crate::csys::sql_status::sift_rs_status_row_unreadable(
                row.cast(),
                &*cand.cast::<CStatusCandidate>(),
                msg,
                err,
            );
            FreeErrorData(sa_p3.cast());
            *out_ret = 1;
        } else {
            *out_ret = sa_u1;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sql_status_emit(
    a_p0: *mut u8,
    a_p1: *mut CStatusResult,
    a_u0: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rsi = a_p0;
        let row = &mut *a_p1;
        let with_health = a_u0 != 0;
        let ta_p1;
        let ta_p2;
        let ta_p0 = rsi;
        if with_health {
            const N: usize = crate::csys::sql_status::ST_NCOLS;
            let mut v = [0usize; N + 1];
            let mut nulls = [false; N + 1];
            v[..N].copy_from_slice(&row.v);
            nulls[..N].copy_from_slice(&row.nulls);
            if row.derived_lag.is_null() {
                nulls[N] = true;
            } else {
                let mut da_ret: u64 = 0;
                st_try!(pg::sift_crt_pg_cstring_text(
                    row.derived_lag.cast_mut().cast(),
                    &mut da_ret,
                    err
                ));
                v[N] = da_ret as usize;
            }
            ta_p1 = v.as_mut_ptr().cast();
            ta_p2 = nulls.as_mut_ptr().cast();
            pg::sift_crt_pg_put_values(ta_p0.cast(), ta_p1, ta_p2, err)
        } else {
            ta_p1 = row.v.as_mut_ptr().cast();
            ta_p2 = row.nulls.as_mut_ptr().cast();
            pg::sift_crt_pg_put_values(ta_p0.cast(), ta_p1, ta_p2, err)
        }
    }
}
pub(crate) unsafe fn sql_maint_tbl_acl(a_p0: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let rel = a_p0;
        let relid = crate::crt::host::sift_r3_host_rel_oid(rel.cast());
        let mut ca_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_acl_check(
            u64::from(crate::crt::host::pg_syms::GetUserId()),
            u64::from(relid),
            1 << 14,
            &mut ca_ret,
            err
        ));
        if ca_ret == 0 {
            return pg::sift_crt_pg_access_denied(u64::from(relid), err);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn qual_copy_opexpr(
    a_p0: *mut PgNode,
    out_i0: &mut i64,
    out_p0: &mut *mut PgNode,
    out_p1: &mut *mut PgNode,
    out_p2: &mut *mut PgNode,
    out_u0: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a_i1: i64 = 0;
        *out_p0 = a_p0;
        *out_i0 = 4;
        st_try!(pg::sift_crt_pg_copy_opexpr(
            *out_p0, out_p0, out_p1, out_p2, out_u0, &mut a_i1, err
        ));
        *out_i0 = a_i1;
        SiftStatus::Ok
    }
}
pub(crate) struct QualDeconstructArrArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) a_p0: *mut u8,
    pub(crate) a_u0: u64,
    pub(crate) a_u1: u64,
    pub(crate) a_i0: i64,
    pub(crate) out_i0: &'a0 mut i64,
    pub(crate) out_p0: &'a1 mut *mut u8,
    pub(crate) out_p1: &'a2 mut *mut u8,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
pub(crate) unsafe fn qual_deconstruct_arr(
    QualDeconstructArrArgs {
        a_p0,
        a_u0,
        a_u1,
        a_i0,
        out_i0,
        out_p0,
        out_p1,
        err,
    }: QualDeconstructArrArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *out_p0 = a_p0;
        *out_i0 = a_i0;
        let mut a_i1: i64 = *out_i0;
        *out_i0 = 6;
        st_try!(pg::sift_crt_pg_deconstruct_array(
            (*out_p0).cast(),
            a_u0,
            a_u1,
            a_i1,
            core::ptr::from_mut(out_p0).cast(),
            core::ptr::from_mut(out_p1).cast(),
            &mut a_i1,
            err
        ));
        *out_i0 = a_i1;
        SiftStatus::Ok
    }
}
