use crate::crt::host::pg;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::crt::host::CastPtrExt;
use crate::crt::host::ERRCODE_INVALID_PARAM;
use crate::crt::host::ERRCODE_NULL_NOT_ALLOWED;
use crate::crt::host::ERRCODE_TRIGGER_VIOLATED;
use crate::crt::host::pg_syms::ACCESS_SHARE_LOCK;
use crate::crt::host::pg_syms::CArgMeta;
use crate::crt::host::pg_syms::CArgState;
use crate::crt::host::pg_syms::NO_LOCK;
use crate::crt::host::pg_syms::appendBinaryStringInfo;
use crate::crt::host::pg_syms::initStringInfo;
use crate::crt::host::pg_syms::pfree;
use crate::crt::host::pg_syms::relation_close;
use crate::crt::host::set_pg_err;

use sift_abi::ffi::CStringInfoData;

unsafe fn read_fc_text_arg(
    fc: *mut c_void,
    arg_idx: i64,
    err: *mut SiftErrBuf,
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
        let a_u0: u64 = pg::sift_crt_pg_arg(fc, arg_idx);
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

fn append_str(si: &mut CStringInfoData, s: &[u8]) {
    // SAFETY: appends `s` bytes to PG `StringInfo`.
    unsafe {
        appendBinaryStringInfo(
            core::ptr::from_mut(si).cast(),
            s.as_ptr().cast(),
            s.len() as c_int,
        );
    }
}

unsafe fn json_categorize(
    typid: u32,
    finfo: &mut [u64; 8],
    err: *mut SiftErrBuf,
) -> Result<(c_int, u32), SiftStatus> {
    let mut cat: c_int = 0;
    let mut outfn_oid: u32 = 0;
    let ca_p0: *mut c_void = (&raw mut cat).cast();
    let ca_p1: *mut c_void = (&raw mut outfn_oid).cast();
    let ca_p2: *mut c_void = finfo.as_mut_ptr().cast();
    let ca_p3: *mut c_void = unsafe { crate::crt::host::pg_syms::CurrentMemoryContext.cast() };
    let ca_u0: u64 = u64::from(typid);
    let st = unsafe { pg::sift_crt_pg_categorize(ca_p0, ca_p1, ca_p2, ca_p3, ca_u0, err) };
    if st == SiftStatus::Ok {
        Ok((cat, outfn_oid))
    } else {
        Err(st)
    }
}

///
/// # Safety
/// Caller must populate `a` according to `op`'s contract and provide valid `err`.
unsafe fn jb_escape(out: &mut CStringInfoData, s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let esc_p0: *mut c_void = core::ptr::from_mut(out).cast();
    let esc_p1: *mut c_void = s;
    unsafe { pg::sift_crt_pg_escape_json(esc_p0, esc_p1, err) }
}

unsafe fn jb_datum_json(
    out: &mut CStringInfoData,
    val: u64,
    cat: c_int,
    out_oid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let va_p0: *mut c_void = core::ptr::from_mut(out).cast();
    let va_u0: u64 = val;
    let va_u1: u64 = cat as u64;
    let va_u2: u64 = u64::from(out_oid);
    unsafe { pg::sift_crt_pg_append_json(va_p0, va_u0, va_u1, va_u2, err) }
}

pub(crate) unsafe fn inspect_acl_mask(a_u0: u64, a_u1: u64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let mut a_ret: u64 = 0;
        let heap = crate::crt::host::leaf::q_rt::heap_of_rel(a_u0 as u32);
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let relid = a_u0 as u32;
        let any_of = a_u1 as u32;
        let lock = a_i0 as c_int;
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
        let rel = oa_ret as usize as *mut c_void;
        let st = inspect_acl_mask(u64::from(verified), u64::from(any_of), err);
        if st != SiftStatus::Ok {
            relation_close(rel.cast(), lock);
            return st;
        }
        *out_ret = rel as usize as u64;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn inspect_try_open(
    open: unsafe extern "C" fn(u64, i64, *mut u64, *mut SiftErrBuf) -> SiftStatus,
    a_p0: *mut c_void,
    a_u0: u64,
    a_i0: i64,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let relid = a_u0 as u32;
        let lock = a_i0 as c_int;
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
    out_p0: &mut *mut c_void,
    out_p1: &mut *mut c_void,
    out_ret: &mut u64,
    out_u0: &mut u64,
    out_u1: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_u0 = a_u0;
        pg::sift_crt_pg_inspect_target(*out_u0, out_p0, out_p1, out_u0, out_u1, out_ret, err)
    }
}

pub(crate) unsafe fn inspect_cat_trig_chk(
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    a_p2: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fn_name = crate::crt::cstr_or_empty(a_p1.cast());
        let catalog = crate::crt::cstr_or_empty(a_p2.cast());
        let mut ca_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_check_trigger(a_p0, a_p2, &mut ca_ret, err));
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

pub(crate) unsafe fn jsonb_build_obj(
    a_p0: *mut c_void,
    out_ret: &mut u64,
    out_u0: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        use crate::abi::consts::UNKNOWNOID;
        let fc = a_p0;
        let mut args_p: *mut usize = ptr::null_mut();
        let mut types_p: *mut u32 = ptr::null_mut();
        let mut nulls_p: *mut bool = ptr::null_mut();
        let mut ea_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_variadic_args(
            fc,
            (&raw mut args_p).cast(),
            (&raw mut types_p).cast(),
            (&raw mut nulls_p).cast(),
            &mut ea_ret,
            err
        ));
        let nargs = ea_ret as i64;
        if nargs < 0 {
            *out_u0 = 1;
            *out_ret = 0;
            return SiftStatus::Ok;
        }
        if (nargs & 1) != 0 {
            return set_pg_err(
                err,
                ERRCODE_INVALID_PARAM,
                "sift.json_build_object: argument list must have even number of elements",
                None,
                Some(
                    "The arguments of json_build_object() must consist of alternating keys and values.",
                ),
            );
        }
        let mut out = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        initStringInfo((&raw mut out).cast());
        append_str(&mut out, b"{");
        let nargs_u = nargs as usize;
        let mut i = 0usize;
        while i < nargs_u {
            if i > 0 {
                append_str(&mut out, b", ");
            }
            if *nulls_p.add(i) {
                return set_pg_err(
                    err,
                    ERRCODE_NULL_NOT_ALLOWED,
                    "sift.json_build_object: null value not allowed for object key",
                    None,
                    None,
                );
            }
            let ktype = *types_p.add(i);
            let kval = *args_p.add(i) as u64;
            if ktype == UNKNOWNOID {
                st_try!(jb_escape(&mut out, kval as usize as *mut c_void, err));
            } else {
                let mut finfo = [0u64; 8];
                let (kcat, kout_oid) = match json_categorize(ktype, &mut finfo, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                match kcat {
                    1 => {
                        append_str(&mut out, if kval != 0 { b"\"true\"" } else { b"\"false\"" });
                    }
                    2 => {
                        let mut oa_ret: u64 = 0;
                        st_try!(pg::sift_crt_pg_output_call(
                            finfo.as_mut_ptr().cast(),
                            kval,
                            &mut oa_ret,
                            err
                        ));
                        append_str(&mut out, b"\"");
                        let s = CStr::from_ptr(oa_ret as usize as *const c_char);
                        append_str(&mut out, s.to_bytes());
                        append_str(&mut out, b"\"");
                    }
                    6..=10 => {
                        // JSON, JSONB, ARRAY, COMPOSITE, CAST
                        return set_pg_err(
                            err,
                            ERRCODE_INVALID_PARAM,
                            "sift.json_build_object: key value must be scalar, not array, composite, or json",
                            None,
                            None,
                        );
                    }
                    11 => {
                        let mut oa_ret: u64 = 0;
                        st_try!(pg::sift_crt_pg_output_call(
                            finfo.as_mut_ptr().cast(),
                            kval,
                            &mut oa_ret,
                            err
                        ));
                        st_try!(jb_escape(&mut out, oa_ret as usize as *mut c_void, err));
                    }
                    _ => {
                        // DATE, TIMESTAMP, TIMESTAMPTZ
                        st_try!(jb_datum_json(&mut out, kval, kcat, kout_oid, err));
                    }
                }
            }
            append_str(&mut out, b" : ");

            if *nulls_p.add(i + 1) {
                append_str(&mut out, b"null");
            } else {
                let vtype = *types_p.add(i + 1);
                let vval = *args_p.add(i + 1) as u64;
                if vtype == UNKNOWNOID {
                    st_try!(jb_escape(&mut out, vval as usize as *mut c_void, err));
                } else {
                    const BUILTIN_OID_MAX: u32 = 16384;
                    thread_local! {
                        static JCAT_CACHE: std::cell::RefCell<[(u32, i32, u32); 16]> =
                            const { std::cell::RefCell::new([(0, 0, 0); 16]) };
                    }
                    let cached = if vtype < BUILTIN_OID_MAX {
                        JCAT_CACHE.with(|c| {
                            let tab = c.borrow();
                            tab.iter()
                                .find(|(t, _, _)| *t == vtype)
                                .map(|&(_, cat, oid)| (cat, oid))
                        })
                    } else {
                        None
                    };
                    let (vcat, vout_oid) = if let Some(hit) = cached {
                        hit
                    } else {
                        let mut vfinfo = [0u64; 8];
                        let res = match json_categorize(vtype, &mut vfinfo, err) {
                            Ok(v) => v,
                            Err(st) => return st,
                        };
                        if vtype < BUILTIN_OID_MAX {
                            JCAT_CACHE.with(|c| {
                                let mut tab = c.borrow_mut();
                                if let Some(slot) = tab.iter_mut().find(|(t, _, _)| *t == 0) {
                                    *slot = (vtype, res.0, res.1);
                                }
                            });
                        }
                        res
                    };
                    st_try!(jb_datum_json(&mut out, vval, vcat, vout_oid, err));
                }
            }
            i += 2;
        }
        append_str(&mut out, b"}");
        let mut ra_ret: u64 = 0;

        st_try!(pg::sift_crt_pg_text_len(
            out.data.cast(),
            out.len as u64,
            &mut ra_ret,
            err
        ));
        *out_u0 = 0;
        *out_ret = ra_ret;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn argext_state_set(
    a_p0: *mut c_void,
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
                pfree(s.cmp as *mut c_void);
            }
            if !s.val_null && !m.val_byval && s.val != 0 {
                pfree(s.val as *mut c_void);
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
    a_p0: *mut c_void,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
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
    a_p0: *mut c_void,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fc = a_p0;
        let s_ptr = pg::sift_crt_pg_arg(fc, 0) as usize as *const CArgState;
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
            core::ptr::null_mut(),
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
        // Header: `cmp_type(4), val_type(4), collation(4), cmp_len(2), val_len(2), cmp_byval(1), val_byval(1), val_null(1), pad(5)`
        *body.cast::<u32>() = m.cmp_type;
        *body.add(4).cast::<u32>() = m.val_type;
        *body.add(8).cast::<u32>() = m.collation;
        *body.add(12).cast::<i16>() = m.cmp_len;
        *body.add(14).cast::<i16>() = m.val_len;
        *body.add(16) = u8::from(m.cmp_byval);
        *body.add(17) = u8::from(m.val_byval);
        *body.add(18) = u8::from(s.val_null);
        // SET_VARSIZE(out_buf, 4 + body_len): PG 4-byte varlena header `(len << 2)`
        *out_buf.cast::<u32>() = ((4 + body_len) as u32) << 2;
        *out_ret = out_buf as usize as u64;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn argext_deserial(
    a_p0: *mut c_void,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fc = a_p0;
        let mut body_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_arg_bytea(fc, &mut body_ret, err));
        let body = body_ret as usize as *const u8;
        let (cmp_type, val_type, coll) = (
            *body.cast::<u32>(),
            *body.add(4).cast::<u32>(),
            *body.add(8).cast::<u32>(),
        );
        let mut ca_ret: u64 = 0; // AggCheckCallContext
        st_try!(pg::sift_crt_pg_arg_init(fc, &mut ca_ret, err));
        let agg_cx = ca_ret as usize as *mut sift_abi::HostMemCtx;
        let mut ma_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_arg_meta(
            fc,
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
            core::mem::size_of::<CArgState>() as u64,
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
        let mut r1_p0: *mut c_void = body.add(24).cast_mut().cast();
        let st1 = pg::sift_crt_pg_restore_datum(r1_p0, &mut r1_p0, &mut r1_u0, &mut r1_ret, err);
        if st1 != SiftStatus::Ok {
            let _ = pg::sift_crt_pg_switch_context(old.cast());
            return st1;
        }
        s.cmp = r1_ret as usize;
        let mut r2_u0: u64 = 0;
        let mut r2_ret: u64 = 0;
        let mut r2_p0: *mut c_void = r1_p0;
        let st2 = pg::sift_crt_pg_restore_datum(r2_p0, &mut r2_p0, &mut r2_u0, &mut r2_ret, err);
        let _ = pg::sift_crt_pg_switch_context(old.cast());
        st_try!(st2);
        s.val = r2_ret as usize;
        s.val_null = r2_u0 != 0;
        *out_ret = (s as *mut CArgState) as usize as u64;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn analyzer_lookup_idx(
    a_p0: *mut c_void,
    a_u0: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ma_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_must_exist(a_u0, &mut ma_ret, err));
        let idx = match crate::crt::host::leaf::op::open_index_lock(
            ma_ret as u32,
            ACCESS_SHARE_LOCK,
            err,
        ) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let mut info_buf = [0u8; 80];
        pg::sift_crt_pg_relation_info(idx, info_buf.as_mut_ptr().cast());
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

        let st = pg::sift_crt_pg_analyzer_config(idx, a_p0, err);
        crate::crt::host::pg_syms::index_close(idx.cast(), ACCESS_SHARE_LOCK);
        st
    }
}

pub(crate) unsafe fn tokenize_exec(a_p0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let fc = a_p0;
        let mut sa_ret: u64 = 0;

        st_try!(pg::sift_crt_pg_init_srf(fc, &mut sa_ret, err));
        let rsi = sa_ret as usize as *mut c_void;
        if pg::sift_crt_pg_arg_null(fc, 0) != 0 {
            return SiftStatus::Ok;
        }
        let mut cfg = crate::bm25::SiftAnalyzerConfig::zeroed();
        let idx_is_null = pg::sift_crt_pg_arg_null(fc, 1) != 0;
        if idx_is_null {
            crate::bm25::analyze::sift_analyzer_config_default(&mut cfg);
        } else {
            let idx_oid = pg::sift_crt_pg_arg(fc, 1) as u32;
            let mut ma_ret: u64 = 0;
            st_try!(pg::sift_crt_pg_must_exist(
                u64::from(idx_oid),
                &mut ma_ret,
                err
            ));
            let verified = ma_ret as u32;
            let may = match crate::crt::host::sql_inspect::may_inspect_rel_inner(verified, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            if !may {
                let ac_u1: u64 = (1u64 << 1) | (1u64 << 14); // ACL_SELECT | ACL_MAINTAIN
                st_try!(inspect_acl_mask(u64::from(idx_oid), ac_u1, err));
            }

            st_try!(crate::crt::host::leaf::actions::analyzer_lookup_idx(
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
        let case_fold = if pg::sift_crt_pg_arg_null(fc, 3) != 0 {
            cfg.case_fold
        } else {
            pg::sift_crt_pg_arg(fc, 3) != 0
        };
        let accent_null = pg::sift_crt_pg_arg_null(fc, 4) != 0;
        let accent_fold = if accent_null {
            cfg.accent_fold
        } else {
            pg::sift_crt_pg_arg(fc, 4) != 0
        };
        crate::bm25::analyze::sift_analyzer_config_set(
            &mut cfg,
            case_fold,
            accent_fold,
            u32::from(crate::bm25::consts::SIFT_STEM_NONE),
        );
        if pg::sift_crt_pg_arg_null(fc, 2) != 0 {
            crate::bm25::analyze::sift_analyzer_config_set_stemmer(&mut cfg, stemmer.as_ptr());
        } else {
            let sbuf = match read_fc_text_arg(fc, 2, err) {
                Ok(b) => b,
                Err(st) => return st,
            };
            crate::bm25::analyze::sift_analyzer_config_set_stemmer(&mut cfg, sbuf.data);
            if !sbuf.data.is_null() {
                pfree(sbuf.data.cast());
            }
        }
        if idx_is_null && accent_null && cfg.stemmer == crate::bm25::consts::SIFT_STEM_TS {
            crate::bm25::analyze::sift_analyzer_config_set_accent_fold(&mut cfg, false);
        }
        crate::bm25::analyze::sift_analyzer_config_set_keyword(&mut cfg, keyword);
        let mut cr_ret: u64 = 0;

        st_try!(pg::sift_crt_pg_analyzer_create(
            (&raw const cfg).cast_mut().cast(),
            &mut cr_ret,
            err
        ));
        let an = cr_ret as usize as *mut c_void;
        let buf = match read_fc_text_arg(fc, 0, err) {
            Ok(b) => b,
            Err(st) => return st,
        };
        let mut toks: *mut crate::bm25::SiftToken = ptr::null_mut();
        let mut aa_ret: u64 = 0;

        let st_an = pg::sift_crt_pg_tokens(
            an,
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
            chr += crate::pg::externs::pg_mbstrlen_with_len(
                buf.data.add(byte),
                (start - byte) as c_int,
            );
            let start_chr = chr;
            chr += crate::pg::externs::pg_mbstrlen_with_len(
                buf.data.add(start),
                (end - start) as c_int,
            );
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
            let st_row = crate::crt::host::crt_put_srf_row(rsi, &vals, &nulls, err);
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
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    a_u0: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (f, tbm, maxbytes) = (a_p0, a_p1, a_u0);
        let mut ba_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_tbm_begin(tbm, &mut ba_ret, err));
        let it = ba_ret as usize as *mut c_void;
        let (mut blk, mut lossy, mut offs, mut noffs) = (0u32, false, [0u16; 291], 0i32);
        loop {
            let mut na_ret: u64 = 0;
            let st = pg::sift_crt_pg_tbm_next(
                it,
                (&raw mut blk).cast(),
                (&raw mut lossy).cast(),
                offs.as_mut_ptr().cast(),
                (&raw mut noffs).cast(),
                &mut na_ret,
                err,
            );
            if st != SiftStatus::Ok || na_ret == 0 {
                let _ = pg::sift_crt_pg_tbm_end(it, err);
                return st;
            }
            crate::root::filter::sift_rs_filter_add_tbm_page(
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
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    a_p2: *mut c_void,
    a_u0: u64,
    a_i0: i64,
    out_ret: &mut u64,
    out_u1: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_grow_lease(a_p0, a_p1, a_p2, a_u0, a_i0, out_u1, out_ret, err) }
}

pub(crate) unsafe fn shm_test_epoch_leave(a_u0: u64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let rel = match crate::crt::host::open_relation(a_u0 as u32, ACCESS_SHARE_LOCK, err) {
            Ok(p) => p,
            Err(st) => return st,
        };
        crate::crt::host::shm::sift_struct_epoch_leave(rel.cast());
        relation_close(rel.cast(), ACCESS_SHARE_LOCK);
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn shm_test_epoch_stats(
    a_p0: *mut c_void,
    vals: &mut [u64; 9],
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fc = a_p0;
        let mut nulls = [false; 9];
        let mut td: *mut c_void = ptr::null_mut();
        let mut ha_ret: u64 = 0;

        st_try!(pg::sift_crt_pg_form_tuple(
            fc,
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
