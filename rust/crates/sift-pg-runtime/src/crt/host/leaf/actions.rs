use crate::bm25::analyze;
use crate::crt::host::leaf::actions;
use crate::crt::host::leaf::op;
use crate::crt::host::leaf::q_rt;
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    ACCESS_SHARE_LOCK, CArgMeta, CArgState, NO_LOCK, initStringInfo, pfree, relation_close,
};
use crate::crt::host::shm;
use crate::crt::host::sql_inspect;
use crate::crt::host::{CastPtrExt, ERRCODE_TRIGGER_VIOLATED, set_pg_err};
use crate::pg::externs;
use crate::root::filter;
use core::ffi::{CStr, c_char, c_void};
use core::mem;
use core::ptr;
use sift_abi::ffi::CStringInfoData;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe fn read_fc_text_arg(
    fc: *mut u8,
    arg_idx: i64,
    err: &mut SiftErrBuf,
) -> Result<CStringInfoData, SiftStatus> {
    let mut buf = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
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
    unsafe {
        let mut a_ret: u64 = 0;
        let heap = q_rt::heap_of_rel(a_u0 as u32);
        st_try!(pg::sift_crt_pg_acl_mask(
            u64::from(heap),
            a_u1,
            &mut a_ret,
            err
        ));
        if a_ret == 0 {
            return pg::sift_crt_pg_access_denied(a_u0, err);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn inspect_open_target(
    a_u0: u64,
    a_u1: u64,
    a_i0: i64,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let relid = a_u0 as u32;
        let any_of = a_u1 as u32;
        let lock = a_i0 as i32;
        let mut ma_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_must_exist(
            u64::from(relid),
            &mut ma_ret,
            err
        ));
        let verified = ma_ret as u32;
        st_try!(inspect_acl_mask(
            u64::from(verified),
            u64::from(any_of),
            err
        ));
        let mut oa_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_open_relation(
            u64::from(verified),
            i64::from(lock),
            &mut oa_ret,
            err
        ));
        let rel = oa_ret as usize as *mut u8;
        let st = inspect_acl_mask(u64::from(verified), u64::from(any_of), err);
        if st != SiftStatus::Ok {
            relation_close(rel.cast(), lock);
            return st;
        }
        *out_ret = (rel) as usize as u64;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn inspect_try_open(
    open: unsafe extern "C" fn(u64, i64, *mut u64, *mut SiftErrBuf) -> SiftStatus,
    a_p0: *mut c_void,
    a_u0: u64,
    a_i0: i64,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let relid = a_u0 as u32;
        let lock = a_i0 as i32;
        let busy = a_p0.cast::<bool>();
        if !busy.is_null() {
            *busy = false;
            let mut la_ret: u64 = 0;
            st_try!(pg::sift_crt_pg_try_lock_oid(
                u64::from(relid),
                i64::from(lock),
                &mut la_ret,
                err
            ));
            if la_ret == 0 {
                *busy = true;
                *out_ret = 0;
                return SiftStatus::Ok;
            }
        }
        let mode = if busy.is_null() { lock } else { NO_LOCK };
        st_try!(open(u64::from(relid), i64::from(mode), out_ret, err));
        if !busy.is_null() && *out_ret == 0 {
            return pg::sift_crt_pg_unlock_oid(a_u0, a_i0, err);
        }
        SiftStatus::Ok
    }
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
    unsafe {
        let fn_name = crate::crt::cstr_or_empty(a_p1.cast());
        let catalog = crate::crt::cstr_or_empty(a_p2.cast());
        let mut ca_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_check_trigger(
            a_p0.cast(),
            a_p2.cast(),
            &mut ca_ret,
            err
        ));
        match ca_ret {
            1 => set_pg_err(
                err,
                ERRCODE_TRIGGER_VIOLATED,
                &std::format!("{fn_name} is a BEFORE ROW trigger function"),
                None,
                None,
            ),
            2 => set_pg_err(
                err,
                ERRCODE_TRIGGER_VIOLATED,
                &std::format!("{fn_name}: only valid on {catalog}"),
                None,
                None,
            ),
            _ => SiftStatus::Ok,
        }
    }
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
        let mut dv_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_copy_datum(
            s.val as u64,
            u64::from(m.val_byval),
            i64::from(m.val_len),
            &mut dv_ret,
            err
        ));
        *out_ret = dv_ret;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn argext_serial(
    a_p0: *mut u8,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fc = a_p0;
        let s_ptr = pg::sift_crt_pg_arg(fc.cast_const().cast(), 0) as usize as *const CArgState;
        let s = &*s_ptr;
        let m = &*s.m;
        let mut e1_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_estimate_datum(
            s.cmp as u64,
            0,
            u64::from(m.cmp_byval),
            i64::from(m.cmp_len),
            &mut e1_ret,
            err
        ));
        let mut e2_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_estimate_datum(
            s.val as u64,
            u64::from(s.val_null),
            u64::from(m.val_byval),
            i64::from(m.val_len),
            &mut e2_ret,
            err
        ));
        let cap = 24 + (e1_ret as usize) + (e2_ret as usize);
        let mut pa_ret: u64 = 0;
        let pa_u0: u64 = (4 + cap) as u64;
        st_try!(pg::sift_crt_pg_alloc(
            ptr::null_mut(),
            pa_u0,
            &mut pa_ret,
            err
        ));
        let out_buf = pa_ret as usize as *mut u8;
        let body = out_buf.add(4);
        let mut p = body.add(24);
        let mut s1_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_serialize_datum(
            p.cast(),
            s.cmp as u64,
            0,
            u64::from(m.cmp_byval),
            i64::from(m.cmp_len),
            &mut s1_ret,
            err
        ));
        p = s1_ret as usize as *mut u8;
        let mut s2_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_serialize_datum(
            p.cast(),
            s.val as u64,
            u64::from(s.val_null),
            u64::from(m.val_byval),
            i64::from(m.val_len),
            &mut s2_ret,
            err
        ));
        let end_p = s2_ret as usize as *mut u8;
        let body_len = (end_p as usize) - (body as usize);
        *body.cast::<u32>() = m.cmp_type;
        *body.add(4).cast::<u32>() = m.val_type;
        *body.add(8).cast::<u32>() = m.collation;
        *body.add(12).cast::<i16>() = m.cmp_len;
        *body.add(14).cast::<i16>() = m.val_len;
        *body.add(16) = u8::from(m.cmp_byval);
        *body.add(17) = u8::from(m.val_byval);
        *body.add(18) = u8::from(s.val_null);
        *out_buf.cast::<u32>() = ((4 + body_len) as u32) << 2;
        *out_ret = (out_buf.cast::<c_void>()) as usize as u64;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn argext_deserial(
    a_p0: *mut u8,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fc = a_p0;
        let mut body_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_arg_bytea(fc.cast(), &mut body_ret, err));
        let body = body_ret as usize as *const u8;
        let (cmp_type, val_type, coll) = (
            *body.cast::<u32>(),
            *body.add(4).cast::<u32>(),
            *body.add(8).cast::<u32>(),
        );
        let mut ca_ret: u64 = 0; // AggCheckCallContext
        st_try!(pg::sift_crt_pg_arg_init(fc.cast(), &mut ca_ret, err));
        let agg_cx = ca_ret as usize as *mut sift_abi::HostMemCtx;
        let mut ma_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_arg_meta(
            fc.cast(),
            u64::from(cmp_type),
            u64::from(val_type),
            u64::from(coll),
            &mut ma_ret,
            err
        ));
        let meta = ma_ret as usize as *mut CArgMeta;
        let old =
            pg::sift_crt_pg_switch_context(agg_cx.cast()) as usize as *mut sift_abi::HostMemCtx;
        let mut sa_ret: u64 = 0;
        let st = pg::sift_crt_pg_alloc_zero(
            agg_cx,
            mem::size_of::<CArgState>() as u64,
            &mut sa_ret,
            err,
        );
        if st != SiftStatus::Ok {
            let _ = pg::sift_crt_pg_switch_context(old.cast());
            return st;
        }
        let s = &mut *sa_ret.cast_ptr::<CArgState>();
        s.m = meta;
        s.has = true;
        let mut r1_u0: u64 = 0;
        let mut r1_ret: u64 = 0;
        let mut r1_p0: *mut u8 = body.add(24).cast_mut().cast();
        let st1 = pg::sift_crt_pg_restore_datum(
            r1_p0.cast(),
            (&raw mut r1_p0).cast(),
            &mut r1_u0,
            &mut r1_ret,
            err,
        );
        if st1 != SiftStatus::Ok {
            let _ = pg::sift_crt_pg_switch_context(old.cast());
            return st1;
        }
        s.cmp = r1_ret as usize;
        let mut r2_u0: u64 = 0;
        let mut r2_ret: u64 = 0;
        let mut r2_p0: *mut u8 = r1_p0;
        let st2 = pg::sift_crt_pg_restore_datum(
            r2_p0.cast(),
            (&raw mut r2_p0).cast(),
            &mut r2_u0,
            &mut r2_ret,
            err,
        );
        let _ = pg::sift_crt_pg_switch_context(old.cast());
        st_try!(st2);
        s.val = r2_ret as usize;
        s.val_null = r2_u0 != 0;
        *out_ret = ((s as *mut CArgState).cast::<c_void>()) as usize as u64;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn analyzer_lookup_idx(
    a_p0: *mut u8,
    a_u0: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ma_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_must_exist(a_u0, &mut ma_ret, err));
        let idx = match op::open_index_lock(ma_ret as u32, ACCESS_SHARE_LOCK, err) {
            Ok(p) => p,
            Err(st) => return st,
        };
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
            );
        }
        let st = pg::sift_crt_pg_analyzer_config(idx.cast(), a_p0.cast(), err);
        crate::crt::host::pg_syms::index_close(idx.cast(), ACCESS_SHARE_LOCK);
        st
    }
}
pub(crate) unsafe fn tokenize_exec(a_p0: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let fc = a_p0;
        let mut sa_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_init_srf(fc.cast(), &mut sa_ret, err));
        let rsi = sa_ret as usize as *mut u8;
        if pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 0) != 0 {
            return SiftStatus::Ok;
        }
        let mut cfg = crate::bm25::SiftAnalyzerConfig::default();
        let idx_is_null = pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 1) != 0;
        if idx_is_null {
            analyze::sift_analyzer_config_default(&mut cfg);
        } else {
            let idx_oid = pg::sift_crt_pg_arg(fc.cast_const().cast(), 1) as u32;
            let mut ma_ret: u64 = 0;
            st_try!(pg::sift_crt_pg_must_exist(
                u64::from(idx_oid),
                &mut ma_ret,
                err
            ));
            let verified = ma_ret as u32;
            let may =
                sift_pg_base::try_status!(value, sql_inspect::may_inspect_rel_inner(verified, err));
            if !may {
                let ac_u1: u64 = (1u64 << 1) | (1u64 << 14); // ACL_SELECT | ACL_MAINTAIN
                st_try!(inspect_acl_mask(u64::from(idx_oid), ac_u1, err));
            }
            st_try!(actions::analyzer_lookup_idx(
                (&raw mut cfg).cast(),
                u64::from(idx_oid),
                err
            ));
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
            let sbuf = sift_pg_base::try_status!(value, read_fc_text_arg(fc, 2, err));
            analyze::sift_analyzer_config_set_stemmer(&mut cfg, sbuf.data);
            if !sbuf.data.is_null() {
                pfree(sbuf.data.cast());
            }
        }
        if idx_is_null && accent_null && cfg.stemmer == crate::bm25::consts::SIFT_STEM_TS {
            analyze::sift_analyzer_config_set_accent_fold(&mut cfg, false);
        }
        analyze::sift_analyzer_config_set_keyword(&mut cfg, keyword);
        let mut cr_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_analyzer_create(
            (&raw const cfg).cast_mut().cast(),
            &mut cr_ret,
            err
        ));
        let an = cr_ret as usize as *mut u8;
        let buf = sift_pg_base::try_status!(value, read_fc_text_arg(fc, 0, err));
        let mut toks: *mut crate::bm25::SiftToken = ptr::null_mut();
        let mut aa_ret: u64 = 0;
        let st_an = pg::sift_crt_pg_tokens(
            an.cast(),
            buf.data.cast(),
            (&raw mut toks).cast(),
            buf.len as u64,
            &mut aa_ret,
            err,
        );
        if st_an != SiftStatus::Ok {
            if !buf.data.is_null() {
                pfree(buf.data.cast());
            }
            return st_an;
        }
        let ntoks = aa_ret as usize;
        let mut byte = 0usize;
        let mut chr = 0i32;
        for i in 0..ntoks {
            let t = &*toks.add(i);
            let start = t.start as usize;
            let end = t.end as usize;
            chr += externs::pg_mbstrlen_with_len(buf.data.add(byte), (start - byte) as i32);
            let start_chr = chr;
            chr += externs::pg_mbstrlen_with_len(buf.data.add(start), (end - start) as i32);
            byte = end;
            let mut td_ret: u64 = 0;
            let st_td = pg::sift_crt_pg_text_len(
                t.str.cast_mut().cast(),
                u64::from(t.len),
                &mut td_ret,
                err,
            );
            if st_td != SiftStatus::Ok {
                if !buf.data.is_null() {
                    pfree(buf.data.cast());
                }
                return st_td;
            }
            let vals: [usize; 4] = [
                td_ret as usize,
                t.pos as usize,
                start_chr as usize,
                chr as usize,
            ];
            let nulls = [false; 4];
            let st_row = crate::crt::host::crt_put_srf_row(rsi.cast(), &vals, &nulls, err);
            if st_row != SiftStatus::Ok {
                if !buf.data.is_null() {
                    pfree(buf.data.cast());
                }
                return st_row;
            }
        }
        if !buf.data.is_null() {
            pfree(buf.data.cast());
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn filter_build(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_u0: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (f, tbm, maxbytes) = (a_p0, a_p1, a_u0);
        let mut ba_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_tbm_begin(tbm.cast(), &mut ba_ret, err));
        let it = ba_ret as usize as *mut u8;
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
                return st;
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
pub(crate) struct ShmLeaseGrowTryArgs<'a0, 'a1, 'a2> {
    pub(crate) a_p0: *mut u8,
    pub(crate) a_p1: *mut u8,
    pub(crate) a_p2: *mut u8,
    pub(crate) a_u0: u64,
    pub(crate) a_i0: i64,
    pub(crate) out_ret: &'a0 mut u64,
    pub(crate) out_u1: &'a1 mut u64,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn shm_lease_grow_try(
    ShmLeaseGrowTryArgs {
        a_p0,
        a_p1,
        a_p2,
        a_u0,
        a_i0,
        out_ret,
        out_u1,
        err,
    }: ShmLeaseGrowTryArgs<'_, '_, '_>,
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
        let fc = a_p0;
        let mut nulls = [false; 9];
        let mut td: *mut u8 = ptr::null_mut();
        let mut ha_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_form_tuple(
            fc.cast(),
            vals.as_mut_ptr().cast(),
            nulls.as_mut_ptr().cast(),
            (&raw mut td).cast(),
            &mut ha_ret,
            err
        ));
        *out_ret = ha_ret;
        SiftStatus::Ok
    }
}
