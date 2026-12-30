use crate::bm25::analyze;
use crate::crt::host::leaf::{actions, op, q_rt};
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    ACCESS_SHARE_LOCK, CArgMeta, CArgState, NO_LOCK, initStringInfo, pfree, relation_close,
};
use crate::crt::host::{ERRCODE_TRIGGER_VIOLATED, pg_err};
use crate::crt::host::{shm, sql_inspect};
use crate::pg::externs;
use crate::root::filter;
use core::ffi::{CStr, c_char, c_void};
use core::{mem, ptr};
use sift_abi::ffi::CStringInfoData;
use sift_host::SiftError;
unsafe fn read_fc_text_arg(fc: *mut u8, arg_idx: i64) -> Result<CStringInfoData, SiftError> {
    let mut buf = <CStringInfoData as sift_pg_base::zero::FromZeros>::new_zeroed();
    unsafe {
        initStringInfo((&raw mut buf).cast());
        let a_u0: u64 = pg::sift_crt_pg_arg(fc.cast_const().cast(), arg_idx);
        if let Err(e) = pg::sift_crt_pg_append_text((&raw mut buf).cast(), a_u0) {
            if !buf.data.is_null() {
                pfree(buf.data.cast());
            }
            return Err(e);
        }
    }
    Ok(buf)
}
pub(crate) unsafe fn inspect_acl_mask(a_u0: u64, a_u1: u64) -> Result<(), SiftError> {
    unsafe {
        let heap = q_rt::heap_of_rel(a_u0 as u32);
        let ok = pg::sift_crt_pg_acl_mask(u64::from(heap), a_u1)?;
        if ok == 0 {
            pg::sift_crt_pg_access_denied(a_u0)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn inspect_open_target(
    a_u0: u64,
    a_u1: u64,
    a_i0: i64,
) -> Result<u64, SiftError> {
    unsafe {
        let (relid, any_of, lock) = (a_u0 as u32, a_u1 as u32, a_i0 as i32);
        let verified = pg::sift_crt_pg_must_exist(u64::from(relid))?;
        inspect_acl_mask(u64::from(verified), u64::from(any_of))?;
        let rel = pg::sift_crt_pg_open_relation(u64::from(verified), i64::from(lock))?;
        if let Err(e) = inspect_acl_mask(u64::from(verified), u64::from(any_of)) {
            relation_close(rel.cast(), lock);
            return Err(e);
        }
        Ok(rel as usize as u64)
    }
}
pub(crate) unsafe fn inspect_try_open(
    open: unsafe fn(u64, i64) -> Result<*mut sift_abi::HostRel, SiftError>,
    a_p0: *mut c_void,
    a_u0: u64,
    a_i0: i64,
) -> Result<*mut sift_abi::HostRel, SiftError> {
    unsafe {
        let (relid, lock, busy) = (a_u0 as u32, a_i0 as i32, a_p0.cast::<bool>());
        if !busy.is_null() {
            *busy = false;
            let got = pg::sift_crt_pg_try_lock_oid(u64::from(relid), i64::from(lock))?;
            if got == 0 {
                *busy = true;
                return Ok(ptr::null_mut());
            }
        }
        let mode = if busy.is_null() { lock } else { NO_LOCK };
        let rel = open(u64::from(relid), i64::from(mode))?;
        if !busy.is_null() && rel.is_null() {
            pg::sift_crt_pg_unlock_oid(a_u0, a_i0)?;
        }
        Ok(rel)
    }
}
pub(crate) unsafe fn inspect_expect_lookup(
    a_u0: u64,
) -> Result<(*mut u8, *mut u8, u64, u64, u64), SiftError> {
    unsafe {
        let (mut p0, mut p1) = (ptr::null_mut(), ptr::null_mut());
        let (mut u0, mut u1) = (a_u0, 0u64);
        let ret = pg::sift_crt_pg_inspect_target(u0, &mut p0, &mut p1, &mut u0, &mut u1)?;
        Ok((p0.cast(), p1.cast(), ret, u0, u1))
    }
}
pub(crate) unsafe fn inspect_cat_trig_chk(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_p2: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        let fn_name = crate::crt::cstr_or_empty(a_p1.cast());
        let catalog = crate::crt::cstr_or_empty(a_p2.cast());
        let code = pg::sift_crt_pg_check_trigger(a_p0.cast(), a_p2.cast())?;
        match code {
            1 => Err(pg_err(
                ERRCODE_TRIGGER_VIOLATED,
                &std::format!("{fn_name} is a BEFORE ROW trigger function"),
                None,
                None,
            )),
            2 => Err(pg_err(
                ERRCODE_TRIGGER_VIOLATED,
                &std::format!("{fn_name}: only valid on {catalog}"),
                None,
                None,
            )),
            _ => Ok(()),
        }
    }
}
pub(crate) unsafe fn argext_state_set(
    a_p0: *mut u8,
    a_p1: *mut sift_abi::HostMemCtx,
    a_u0: u64,
    a_u1: u64,
    a_u2: u64,
) -> Result<(), SiftError> {
    unsafe {
        let s = &mut *a_p0.cast::<CArgState>();
        let cx = a_p1;
        let m = &*s.m;
        let cmp_arg = a_u0 as usize;
        let val_arg = a_u1 as usize;
        let val_null = a_u2 != 0;
        let (new_cmp, new_val) = {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
            let new_cmp = pg::sift_crt_pg_copy_datum(
                cmp_arg as u64,
                u64::from(m.cmp_byval),
                i64::from(m.cmp_len),
            )? as usize;
            let new_val = if !val_null {
                pg::sift_crt_pg_copy_datum(
                    val_arg as u64,
                    u64::from(m.val_byval),
                    i64::from(m.val_len),
                )? as usize
            } else {
                0
            };
            (new_cmp, new_val)
        };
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
        Ok(())
    }
}
pub(crate) unsafe fn argext_datum_copy(a_p0: *mut u8) -> Result<u64, SiftError> {
    unsafe {
        let s = &*a_p0.cast::<CArgState>();
        let m = &*s.m;
        pg::sift_crt_pg_copy_datum(s.val as u64, u64::from(m.val_byval), i64::from(m.val_len))
    }
}
pub(crate) unsafe fn argext_serial(a_p0: *mut u8) -> Result<u64, SiftError> {
    unsafe {
        let s_ptr = pg::sift_crt_pg_arg(a_p0.cast_const().cast(), 0) as usize as *const CArgState;
        let (s, m) = (&*s_ptr, &*(*s_ptr).m);
        let e1 = pg::sift_crt_pg_estimate_datum(
            s.cmp as u64,
            0,
            u64::from(m.cmp_byval),
            i64::from(m.cmp_len),
        )? as usize;
        let e2 = pg::sift_crt_pg_estimate_datum(
            s.val as u64,
            u64::from(s.val_null),
            u64::from(m.val_byval),
            i64::from(m.val_len),
        )? as usize;
        let out_buf = pg::sift_crt_pg_alloc(ptr::null_mut(), (28 + e1 + e2) as u64)?;
        let body = out_buf.add(4);
        let p = pg::sift_crt_pg_serialize_datum(
            body.add(24).cast(),
            s.cmp as u64,
            0,
            u64::from(m.cmp_byval),
            i64::from(m.cmp_len),
        )? as usize as *mut u8;
        let end_p = pg::sift_crt_pg_serialize_datum(
            p.cast(),
            s.val as u64,
            u64::from(s.val_null),
            u64::from(m.val_byval),
            i64::from(m.val_len),
        )? as usize as *mut u8;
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
        Ok(out_buf as usize as u64)
    }
}
pub(crate) unsafe fn argext_deserial(a_p0: *mut u8) -> Result<u64, SiftError> {
    unsafe {
        let fc = a_p0;
        let body = pg::sift_crt_pg_arg_bytea(fc.cast())? as usize as *const u8;
        let (cmp_type, val_type, coll) = (
            body.cast::<u32>().read_unaligned(),
            body.add(4).cast::<u32>().read_unaligned(),
            body.add(8).cast::<u32>().read_unaligned(),
        );
        let agg_cx = pg::sift_crt_pg_arg_init(fc.cast())? as usize as *mut sift_abi::HostMemCtx;
        let meta = pg::sift_crt_pg_arg_meta(
            fc.cast(),
            u64::from(cmp_type),
            u64::from(val_type),
            u64::from(coll),
        )? as usize as *mut CArgMeta;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(agg_cx.cast());
        let s = &mut *pg::sift_crt_pg_alloc_zero(agg_cx, mem::size_of::<CArgState>() as u64)?
            .cast::<CArgState>();
        s.m = meta;
        s.has = true;
        let mut p: *mut u8 = body.add(24).cast_mut();
        let mut null_flag: u64 = 0;
        s.cmp = pg::sift_crt_pg_restore_datum(p.cast(), (&raw mut p).cast(), &mut null_flag)?
            as usize;
        s.val = pg::sift_crt_pg_restore_datum(p.cast(), (&raw mut p).cast(), &mut null_flag)?
            as usize;
        s.val_null = null_flag != 0;
        Ok(ptr::from_mut(s) as usize as u64)
    }
}
pub(crate) unsafe fn analyzer_lookup_idx(a_p0: *mut u8, a_u0: u64) -> Result<(), SiftError> {
    unsafe {
        let verified = pg::sift_crt_pg_must_exist(a_u0)?;
        let idx = op::open_index_lock(verified, ACCESS_SHARE_LOCK)?;
        let mut info_buf = [0u8; 80];
        pg::sift_crt_pg_relation_info(idx.cast_const().cast(), info_buf.as_mut_ptr().cast());
        let relam = u32::from_ne_bytes([info_buf[12], info_buf[13], info_buf[14], info_buf[15]]);
        let sift_am = (*crate::crt::host::pg_syms::sift_catalog()).am;
        if relam != sift_am {
            let rname = CStr::from_ptr(info_buf.as_ptr().add(16).cast())
                .to_string_lossy()
                .into_owned();
            crate::crt::host::pg_syms::index_close(idx.cast(), ACCESS_SHARE_LOCK);
            return Err(pg_err(
                crate::crt::host::ERRCODE_WRONG_OBJECT_TYPE,
                &format!("\"{rname}\" is not a sift index"),
                None,
                None,
            ));
        }
        let res = pg::sift_crt_pg_analyzer_config(idx.cast(), a_p0.cast());
        crate::crt::host::pg_syms::index_close(idx.cast(), ACCESS_SHARE_LOCK);
        res
    }
}
pub(crate) unsafe fn tokenize_exec(a_p0: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let fc = a_p0;
        let rsi = pg::sift_crt_pg_init_srf(fc.cast())?;
        if pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 0) != 0 {
            return Ok(());
        }
        let mut cfg = crate::bm25::SiftAnalyzerConfig::default();
        let idx_is_null = pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 1) != 0;
        if idx_is_null {
            analyze::sift_analyzer_config_default(&mut cfg);
        } else {
            let idx_oid = pg::sift_crt_pg_arg(fc.cast_const().cast(), 1) as u32;
            let verified = pg::sift_crt_pg_must_exist(u64::from(idx_oid))?;
            if !sql_inspect::may_inspect_rel_inner(verified)? {
                let ac_u1: u64 = (1u64 << 1) | (1u64 << 14); // ACL_SELECT | ACL_MAINTAIN
                inspect_acl_mask(u64::from(idx_oid), ac_u1)?;
            }
            actions::analyzer_lookup_idx((&raw mut cfg).cast(), u64::from(idx_oid))?;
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
            let sbuf = read_fc_text_arg(fc, 2)?;
            analyze::sift_analyzer_config_set_stemmer(&mut cfg, sbuf.data);
            if !sbuf.data.is_null() {
                pfree(sbuf.data.cast());
            }
        }
        if idx_is_null && accent_null && cfg.stemmer == crate::bm25::consts::SIFT_STEM_TS {
            analyze::sift_analyzer_config_set_accent_fold(&mut cfg, false);
        }
        analyze::sift_analyzer_config_set_keyword(&mut cfg, keyword);
        let an = pg::sift_crt_pg_analyzer_create((&raw const cfg).cast_mut().cast())?;
        let buf = read_fc_text_arg(fc, 0)?;
        let res = (|| -> Result<(), SiftError> {
            let mut toks: *mut crate::bm25::SiftToken = ptr::null_mut();
            let ntoks = pg::sift_crt_pg_tokens(
                an,
                buf.data.cast(),
                (&raw mut toks).cast(),
                buf.len as u64,
            )? as usize;
            let (mut byte, mut chr) = (0usize, 0i32);
            for i in 0..ntoks {
                let t = &*toks.add(i);
                let (start, end) = (t.start as usize, t.end as usize);
                chr += externs::pg_mbstrlen_with_len(buf.data.add(byte), (start - byte) as i32);
                let start_chr = chr;
                chr += externs::pg_mbstrlen_with_len(buf.data.add(start), (end - start) as i32);
                byte = end;
                let td = pg::sift_crt_pg_text_len(t.str.cast_mut().cast(), u64::from(t.len))?;
                let vals = [td, t.pos as usize, start_chr as usize, chr as usize];
                crate::crt::host::crt_put_srf_row(rsi.cast(), &vals, &[false; 4])?;
            }
            Ok(())
        })();
        if !buf.data.is_null() {
            pfree(buf.data.cast());
        }
        res
    }
}
pub(crate) unsafe fn filter_build(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_u0: u64,
) -> Result<(), SiftError> {
    unsafe {
        let (f, tbm, maxbytes) = (a_p0, a_p1, a_u0);
        let it = pg::sift_crt_pg_tbm_begin(tbm.cast())? as usize as *mut u8;
        let (mut blk, mut lossy, mut offs, mut noffs) = (0u32, false, [0u16; 291], 0i32);
        loop {
            let res = pg::sift_crt_pg_tbm_next(
                it.cast(),
                (&raw mut blk).cast(),
                (&raw mut lossy).cast(),
                offs.as_mut_ptr().cast(),
                (&raw mut noffs).cast(),
            );
            match res {
                Ok(0) => {
                    let _ = pg::sift_crt_pg_tbm_end(it.cast());
                    return Ok(());
                }
                Err(e) => {
                    let _ = pg::sift_crt_pg_tbm_end(it.cast());
                    return Err(e);
                }
                Ok(_) => {}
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
    }
}

pub(crate) unsafe fn shm_lease_grow_try(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_p2: *mut u8,
    a_u0: u64,
    a_i0: i64,
) -> Result<(u64, u64), SiftError> {
    let mut u1 = 0u64;
    let ret = unsafe {
        pg::sift_crt_pg_grow_lease(a_p0.cast(), a_p1.cast(), a_p2.cast(), a_u0, a_i0, &mut u1)?
    };
    Ok((ret, u1))
}
pub(crate) unsafe fn shm_test_epoch_leave(a_u0: u64) -> Result<(), SiftError> {
    unsafe {
        let rel = crate::crt::host::open_relation(a_u0 as u32, ACCESS_SHARE_LOCK)?;
        shm::sift_struct_epoch_leave(rel.cast());
        relation_close(rel.cast(), ACCESS_SHARE_LOCK);
        Ok(())
    }
}
pub(crate) unsafe fn shm_test_epoch_stats(
    a_p0: *mut u8,
    vals: &mut [u64; 9],
) -> Result<u64, SiftError> {
    unsafe {
        let mut nulls = [false; 9];
        let mut td: *mut u8 = ptr::null_mut();
        pg::sift_crt_pg_form_tuple(
            a_p0.cast(),
            vals.as_mut_ptr().cast(),
            nulls.as_mut_ptr().cast(),
            (&raw mut td).cast(),
        )
    }
}
