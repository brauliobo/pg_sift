use crate::bm25::analyze;
use crate::crt::host::leaf::{actions, op, q_rt};
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    ACCESS_SHARE_LOCK, CArgMeta, CArgState, NO_LOCK, initStringInfo, pfree, relation_close,
};
use crate::crt::host::{CastPtrExt, ERRCODE_TRIGGER_VIOLATED, ret_val, set_pg_err, try_status};
use crate::crt::host::{shm, sql_inspect};
use crate::pg::externs;
use crate::root::filter;
use core::ffi::{CStr, c_char, c_void};
use core::{mem, ptr};
use sift_abi::ffi::CStringInfoData;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe fn read_fc_text_arg(
    fc: *mut u8,
    arg_idx: i64,
    err: &mut SiftErrBuf,
) -> Result<CStringInfoData, SiftStatus> {
    let mut buf = <CStringInfoData as sift_pg_base::zero::FromZeros>::new_zeroed();
    unsafe {
        initStringInfo((&raw mut buf).cast());
        let a_u0: u64 = pg::sift_crt_pg_arg(fc.cast_const().cast(), arg_idx);
        let st = pg::sift_crt_pg_append_text((&raw mut buf).cast(), a_u0, err);
        if st != SiftStatus::Ok {
            if !buf.data.is_null() {
                pfree(buf.data.cast());
            }
            return Err(st);
        }
    }
    Ok(buf)
}
pub(crate) unsafe fn inspect_acl_mask(a_u0: u64, a_u1: u64, err: &mut SiftErrBuf) -> SiftStatus {
    try_status(|| unsafe {
        let heap = q_rt::heap_of_rel(a_u0 as u32);
        let ok: u64 = ret_val(|r| pg::sift_crt_pg_acl_mask(u64::from(heap), a_u1, r, err))?;
        if ok == 0 {
            pg::sift_crt_pg_access_denied(a_u0, err).into_result()?;
        }
        Ok(())
    })
}
pub(crate) unsafe fn inspect_open_target(
    a_u0: u64,
    a_u1: u64,
    a_i0: i64,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let (relid, any_of, lock) = (a_u0 as u32, a_u1 as u32, a_i0 as i32);
        let verified: u32 = ret_val(|r| pg::sift_crt_pg_must_exist(u64::from(relid), r, err))?;
        inspect_acl_mask(u64::from(verified), u64::from(any_of), err).into_result()?;
        let rel: *mut u8 = ret_val(|r| {
            pg::sift_crt_pg_open_relation(u64::from(verified), i64::from(lock), r, err)
        })?;
        let st = inspect_acl_mask(u64::from(verified), u64::from(any_of), err);
        if st != SiftStatus::Ok {
            relation_close(rel.cast(), lock);
            return Err(st);
        }
        *out_ret = rel as usize as u64;
        Ok(())
    })
}
pub(crate) unsafe fn inspect_try_open(
    open: unsafe fn(u64, i64, *mut u64, *mut SiftErrBuf) -> SiftStatus,
    a_p0: *mut c_void,
    a_u0: u64,
    a_i0: i64,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let (relid, lock, busy) = (a_u0 as u32, a_i0 as i32, a_p0.cast::<bool>());
        if !busy.is_null() {
            *busy = false;
            let got: u64 = ret_val(|r| {
                pg::sift_crt_pg_try_lock_oid(u64::from(relid), i64::from(lock), r, err)
            })?;
            if got == 0 {
                *busy = true;
                *out_ret = 0;
                return Ok(());
            }
        }
        let mode = if busy.is_null() { lock } else { NO_LOCK };
        open(u64::from(relid), i64::from(mode), out_ret, err).into_result()?;
        if !busy.is_null() && *out_ret == 0 {
            pg::sift_crt_pg_unlock_oid(a_u0, a_i0, err).into_result()?;
        }
        Ok(())
    })
}
pub(crate) unsafe fn inspect_expect_lookup(
    a_u0: u64,
    out_p0: &mut *mut u8,
    out_p1: &mut *mut u8,
    out_ret: &mut u64,
    out_u0: &mut u64,
    out_u1: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_u0 = a_u0;
        pg::sift_crt_pg_inspect_target(
            *out_u0,
            (out_p0 as *mut *mut u8).cast(),
            (out_p1 as *mut *mut u8).cast(),
            out_u0,
            out_u1,
            out_ret,
            err,
        )
    }
}
pub(crate) unsafe fn inspect_cat_trig_chk(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_p2: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let fn_name = crate::crt::cstr_or_empty(a_p1.cast());
        let catalog = crate::crt::cstr_or_empty(a_p2.cast());
        let code: u64 =
            ret_val(|r| pg::sift_crt_pg_check_trigger(a_p0.cast(), a_p2.cast(), r, err))?;
        match code {
            1 => set_pg_err(
                err,
                ERRCODE_TRIGGER_VIOLATED,
                &std::format!("{fn_name} is a BEFORE ROW trigger function"),
                None,
                None,
            )
            .into_result(),
            2 => set_pg_err(
                err,
                ERRCODE_TRIGGER_VIOLATED,
                &std::format!("{fn_name}: only valid on {catalog}"),
                None,
                None,
            )
            .into_result(),
            _ => Ok(()),
        }
    })
}
pub(crate) unsafe fn argext_state_set(
    a_p0: *mut u8,
    a_p1: *mut sift_abi::HostMemCtx,
    a_u0: u64,
    a_u1: u64,
    a_u2: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let s = &mut *a_p0.cast::<CArgState>();
        let cx = a_p1;
        let m = &*s.m;
        let cmp_arg = a_u0 as usize;
        let val_arg = a_u1 as usize;
        let val_null = a_u2 != 0;
        let old = pg::sift_crt_pg_switch_context(cx.cast()) as usize as *mut sift_abi::HostMemCtx;
        let copy = |datum: usize, byval: bool, len: i16, out: &mut u64| {
            pg::sift_crt_pg_copy_datum(datum as u64, u64::from(byval), i64::from(len), out, err)
        };
        let mut new_cmp = 0;
        let mut new_val = 0;
        let mut st = copy(cmp_arg, m.cmp_byval, m.cmp_len, &mut new_cmp);
        if st == SiftStatus::Ok && !val_null {
            st = copy(val_arg, m.val_byval, m.val_len, &mut new_val);
        }
        pg::sift_crt_pg_switch_context(old.cast());
        st_try!(st);
        let new_cmp = new_cmp as usize;
        let new_val = new_val as usize;
        if s.has {
            if !m.cmp_byval && s.cmp != 0 {
                pfree((s.cmp as *mut u8).cast());
            }
            if !s.val_null && !m.val_byval && s.val != 0 {
                pfree((s.val as *mut u8).cast());
            }
        }
        s.has = true;
        s.val_null = val_null;
        s.cmp = new_cmp;
        s.val = new_val;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn argext_datum_copy(
    a_p0: *mut u8,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let s = &*a_p0.cast::<CArgState>();
        let m = &*s.m;
        pg::sift_crt_pg_copy_datum(
            s.val as u64,
            u64::from(m.val_byval),
            i64::from(m.val_len),
            out_ret,
            err,
        )
    }
}
pub(crate) unsafe fn argext_serial(
    a_p0: *mut u8,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let s_ptr = pg::sift_crt_pg_arg(a_p0.cast_const().cast(), 0) as usize as *const CArgState;
        let (s, m) = (&*s_ptr, &*(*s_ptr).m);
        let e1: usize = ret_val(|r| {
            pg::sift_crt_pg_estimate_datum(
                s.cmp as u64,
                0,
                u64::from(m.cmp_byval),
                i64::from(m.cmp_len),
                r,
                err,
            )
        })?;
        let e2: usize = ret_val(|r| {
            pg::sift_crt_pg_estimate_datum(
                s.val as u64,
                u64::from(s.val_null),
                u64::from(m.val_byval),
                i64::from(m.val_len),
                r,
                err,
            )
        })?;
        let out_buf: *mut u8 =
            ret_val(|r| pg::sift_crt_pg_alloc(ptr::null_mut(), (28 + e1 + e2) as u64, r, err))?;
        let body = out_buf.add(4);
        let p: *mut u8 = ret_val(|r| {
            pg::sift_crt_pg_serialize_datum(
                body.add(24).cast(),
                s.cmp as u64,
                0,
                u64::from(m.cmp_byval),
                i64::from(m.cmp_len),
                r,
                err,
            )
        })?;
        let end_p: *mut u8 = ret_val(|r| {
            pg::sift_crt_pg_serialize_datum(
                p.cast(),
                s.val as u64,
                u64::from(s.val_null),
                u64::from(m.val_byval),
                i64::from(m.val_len),
                r,
                err,
            )
        })?;
        let body_len = (end_p as usize) - (body as usize);
        body.cast::<u32>().write_unaligned(m.cmp_type);
        body.add(4).cast::<u32>().write_unaligned(m.val_type);
        body.add(8).cast::<u32>().write_unaligned(m.collation);
        body.add(12).cast::<i16>().write_unaligned(m.cmp_len);
        body.add(14).cast::<i16>().write_unaligned(m.val_len);
        *body.add(16) = u8::from(m.cmp_byval);
        *body.add(17) = u8::from(m.val_byval);
        *body.add(18) = u8::from(s.val_null);
        out_buf
            .cast::<u32>()
            .write_unaligned(((4 + body_len) as u32) << 2);
        *out_ret = out_buf as usize as u64;
        Ok(())
    })
}
pub(crate) unsafe fn argext_deserial(
    a_p0: *mut u8,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let fc = a_p0;
        let body: *const u8 = ret_val(|r| pg::sift_crt_pg_arg_bytea(fc.cast(), r, err))?;
        let (cmp_type, val_type, coll) = (
            body.cast::<u32>().read_unaligned(),
            body.add(4).cast::<u32>().read_unaligned(),
            body.add(8).cast::<u32>().read_unaligned(),
        );
        let agg_cx: *mut sift_abi::HostMemCtx =
            ret_val(|r| pg::sift_crt_pg_arg_init(fc.cast(), r, err))?;
        let meta: *mut CArgMeta = ret_val(|r| {
            pg::sift_crt_pg_arg_meta(
                fc.cast(),
                u64::from(cmp_type),
                u64::from(val_type),
                u64::from(coll),
                r,
                err,
            )
        })?;
        let old =
            pg::sift_crt_pg_switch_context(agg_cx.cast()) as usize as *mut sift_abi::HostMemCtx;
        let res = (|| -> Result<*mut CArgState, SiftStatus> {
            let s_raw: u64 = ret_val(|r| {
                pg::sift_crt_pg_alloc_zero(agg_cx, mem::size_of::<CArgState>() as u64, r, err)
            })?;
            let s = &mut *s_raw.cast_ptr::<CArgState>();
            s.m = meta;
            s.has = true;
            let mut p: *mut u8 = body.add(24).cast_mut();
            let mut null_flag: u64 = 0;
            s.cmp = ret_val(|r| {
                pg::sift_crt_pg_restore_datum(p.cast(), (&raw mut p).cast(), &mut null_flag, r, err)
            })?;
            s.val = ret_val(|r| {
                pg::sift_crt_pg_restore_datum(p.cast(), (&raw mut p).cast(), &mut null_flag, r, err)
            })?;
            s.val_null = null_flag != 0;
            Ok(s)
        })();
        let _ = pg::sift_crt_pg_switch_context(old.cast());
        *out_ret = res? as usize as u64;
        Ok(())
    })
}
pub(crate) unsafe fn analyzer_lookup_idx(
    a_p0: *mut u8,
    a_u0: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let verified: u32 = ret_val(|r| pg::sift_crt_pg_must_exist(a_u0, r, err))?;
        let idx = op::open_index_lock(verified, ACCESS_SHARE_LOCK, err)?;
        let mut info_buf = [0u8; 80];
        pg::sift_crt_pg_relation_info(idx.cast_const().cast(), info_buf.as_mut_ptr().cast());
        let relam = u32::from_ne_bytes([info_buf[12], info_buf[13], info_buf[14], info_buf[15]]);
        let sift_am = (*crate::crt::host::pg_syms::sift_catalog()).am;
        if relam != sift_am {
            let rname = CStr::from_ptr(info_buf.as_ptr().add(16).cast())
                .to_string_lossy()
                .into_owned();
            crate::crt::host::pg_syms::index_close(idx.cast(), ACCESS_SHARE_LOCK);
            return set_pg_err(
                err,
                crate::crt::host::ERRCODE_WRONG_OBJECT_TYPE,
                &format!("\"{rname}\" is not a sift index"),
                None,
                None,
            )
            .into_result();
        }
        let st = pg::sift_crt_pg_analyzer_config(idx.cast(), a_p0.cast(), err);
        crate::crt::host::pg_syms::index_close(idx.cast(), ACCESS_SHARE_LOCK);
        st.into_result()
    })
}
pub(crate) unsafe fn tokenize_exec(a_p0: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    try_status(|| unsafe {
        let fc = a_p0;
        let rsi: *mut u8 = ret_val(|r| pg::sift_crt_pg_init_srf(fc.cast(), r, err))?;
        if pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 0) != 0 {
            return Ok(());
        }
        let mut cfg = crate::bm25::SiftAnalyzerConfig::default();
        let idx_is_null = pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 1) != 0;
        if idx_is_null {
            analyze::sift_analyzer_config_default(&mut cfg);
        } else {
            let idx_oid = pg::sift_crt_pg_arg(fc.cast_const().cast(), 1) as u32;
            let verified: u32 =
                ret_val(|r| pg::sift_crt_pg_must_exist(u64::from(idx_oid), r, err))?;
            if !sql_inspect::may_inspect_rel_inner(verified, err)? {
                let ac_u1: u64 = (1u64 << 1) | (1u64 << 14); // ACL_SELECT | ACL_MAINTAIN
                inspect_acl_mask(u64::from(idx_oid), ac_u1, err).into_result()?;
            }
            actions::analyzer_lookup_idx((&raw mut cfg).cast(), u64::from(idx_oid), err)
                .into_result()?;
        }
        let keyword = cfg.keyword;
        let mut stemmer: [c_char; 64] = [0; 64];
        if cfg.stemmer == crate::bm25::consts::SIFT_STEM_TS {
            let n = stemmer.len().min(cfg.tsconfig.len());
            stemmer[..n].copy_from_slice(&cfg.tsconfig[..n]);
            stemmer[n - 1] = 0;
        } else if cfg.stemmer == 1 {
            stemmer[0] = b'e' as c_char;
            stemmer[1] = b'n' as c_char;
        }
        let case_fold = if pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 3) != 0 {
            cfg.case_fold
        } else {
            pg::sift_crt_pg_arg(fc.cast_const().cast(), 3) != 0
        };
        let accent_null = pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 4) != 0;
        let accent_fold = if accent_null {
            cfg.accent_fold
        } else {
            pg::sift_crt_pg_arg(fc.cast_const().cast(), 4) != 0
        };
        analyze::sift_analyzer_config_set(
            &mut cfg,
            case_fold,
            accent_fold,
            u32::from(crate::bm25::consts::SIFT_STEM_NONE),
        );
        if pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 2) != 0 {
            analyze::sift_analyzer_config_set_stemmer(&mut cfg, stemmer.as_ptr());
        } else {
            let sbuf = read_fc_text_arg(fc, 2, err)?;
            analyze::sift_analyzer_config_set_stemmer(&mut cfg, sbuf.data);
            if !sbuf.data.is_null() {
                pfree(sbuf.data.cast());
            }
        }
        if idx_is_null && accent_null && cfg.stemmer == crate::bm25::consts::SIFT_STEM_TS {
            analyze::sift_analyzer_config_set_accent_fold(&mut cfg, false);
        }
        analyze::sift_analyzer_config_set_keyword(&mut cfg, keyword);
        let an: *mut u8 = ret_val(|r| {
            pg::sift_crt_pg_analyzer_create((&raw const cfg).cast_mut().cast(), r, err)
        })?;
        let buf = read_fc_text_arg(fc, 0, err)?;
        let res = (|| -> Result<(), SiftStatus> {
            let mut toks: *mut crate::bm25::SiftToken = ptr::null_mut();
            let ntoks: usize = ret_val(|r| {
                pg::sift_crt_pg_tokens(
                    an.cast(),
                    buf.data.cast(),
                    (&raw mut toks).cast(),
                    buf.len as u64,
                    r,
                    err,
                )
            })?;
            let (mut byte, mut chr) = (0usize, 0i32);
            for i in 0..ntoks {
                let t = &*toks.add(i);
                let (start, end) = (t.start as usize, t.end as usize);
                chr += externs::pg_mbstrlen_with_len(buf.data.add(byte), (start - byte) as i32);
                let start_chr = chr;
                chr += externs::pg_mbstrlen_with_len(buf.data.add(start), (end - start) as i32);
                byte = end;
                let td: usize = ret_val(|r| {
                    pg::sift_crt_pg_text_len(t.str.cast_mut().cast(), u64::from(t.len), r, err)
                })?;
                let vals = [td, t.pos as usize, start_chr as usize, chr as usize];
                crate::crt::host::crt_put_srf_row(rsi.cast(), &vals, &[false; 4], err)
                    .into_result()?;
            }
            Ok(())
        })();
        if !buf.data.is_null() {
            pfree(buf.data.cast());
        }
        res
    })
}
pub(crate) unsafe fn filter_build(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_u0: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let (f, tbm, maxbytes) = (a_p0, a_p1, a_u0);
        let it: *mut u8 = ret_val(|r| pg::sift_crt_pg_tbm_begin(tbm.cast(), r, err))?;
        let (mut blk, mut lossy, mut offs, mut noffs) = (0u32, false, [0u16; 291], 0i32);
        loop {
            let mut na_ret: u64 = 0;
            let st = pg::sift_crt_pg_tbm_next(
                it.cast(),
                (&raw mut blk).cast(),
                (&raw mut lossy).cast(),
                offs.as_mut_ptr().cast(),
                (&raw mut noffs).cast(),
                &mut na_ret,
                err,
            );
            if st != SiftStatus::Ok || na_ret == 0 {
                let _ = pg::sift_crt_pg_tbm_end(it.cast(), err);
                return st.into_result();
            }
            filter::sift_rs_filter_add_tbm_page(
                f.cast(),
                blk,
                lossy,
                offs.as_ptr(),
                noffs,
                maxbytes,
            );
        }
    })
}

pub(crate) unsafe fn shm_lease_grow_try(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_p2: *mut u8,
    a_u0: u64,
    a_i0: i64,
    out_ret: &'_ mut u64,
    out_u1: &'_ mut u64,
    err: &'_ mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::sift_crt_pg_grow_lease(
            a_p0.cast(),
            a_p1.cast(),
            a_p2.cast(),
            a_u0,
            a_i0,
            out_u1,
            out_ret,
            err,
        )
    }
}
pub(crate) unsafe fn shm_test_epoch_leave(a_u0: u64, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let rel = sift_pg_base::try_status!(
            value,
            crate::crt::host::open_relation(a_u0 as u32, ACCESS_SHARE_LOCK, err)
        );
        shm::sift_struct_epoch_leave(rel.cast());
        relation_close(rel.cast(), ACCESS_SHARE_LOCK);
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn shm_test_epoch_stats(
    a_p0: *mut u8,
    vals: &mut [u64; 9],
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut nulls = [false; 9];
        let mut td: *mut u8 = ptr::null_mut();
        pg::sift_crt_pg_form_tuple(
            a_p0.cast(),
            vals.as_mut_ptr().cast(),
            nulls.as_mut_ptr().cast(),
            (&raw mut td).cast(),
            out_ret,
            err,
        )
    }
}
