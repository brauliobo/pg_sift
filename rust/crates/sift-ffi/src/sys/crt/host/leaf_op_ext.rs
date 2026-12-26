//! Part 2 throwing leaf op dispatcher (`OP_*` 200..399).
//!
//! Translates symbolic `OP_*` opcodes to the compacted `sift_crt_leaf_op`
//! primitives in `core_rt_pg_ext.c`, implementing JSONB builder, argext
//! state/wire serialization, tokenize, filter build, SHM test helpers, and
//! SQL status/API/inspect orchestration in Rust.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::pg_syms::{
    ACCESS_SHARE_LOCK, CArgMeta, CArgState, MemoryContextDelete, NO_LOCK, appendBinaryStringInfo,
    get_func_name, initStringInfo, pfree, relation_close,
};
use super::{
    ERRCODE_INVALID_PARAM, ERRCODE_NULL_NOT_ALLOWED, ERRCODE_TRIGGER_VIOLATED,
    OP_ANALYZER_LOOKUP_IDX, OP_ARGEXT_AGG_CTX, OP_ARGEXT_AGGREF_DIR, OP_ARGEXT_DATUM_COPY,
    OP_ARGEXT_DESERIAL, OP_ARGEXT_META_OF, OP_ARGEXT_SERIAL, OP_ARGEXT_STATE_BETTER,
    OP_ARGEXT_STATE_SET, OP_FACET_BEGIN, OP_FACET_END, OP_FACET_VERIFY, OP_FILTER_BUILD,
    OP_INSPECT_ACL_ERR, OP_INSPECT_ACL_MASK, OP_INSPECT_CAT_TRIG_CHK, OP_INSPECT_EXPECT_LOOKUP,
    OP_INSPECT_MAY_AS, OP_INSPECT_OPEN_TARGET, OP_INSPECT_OWNER_CHECK, OP_INSPECT_PREVENT_RO,
    OP_INSPECT_REL_MISSING, OP_INSPECT_REL_MUST, OP_INSPECT_TRY_IDX_OPEN, OP_INSPECT_TRY_OPEN_LIST,
    OP_JSONB_BUILD_OBJ, OP_JSONB_CALLS, OP_JSONB_SWAP, OP_SHM_CHECK_INT, OP_SHM_COMB_APPLY_TRY,
    OP_SHM_EPOCH_HOLD, OP_SHM_LEASE_GROW_TRY, OP_SHM_POSTWAL_FAULT, OP_SHM_RETHROW_ED,
    OP_SHM_TEST_EPOCH_LEAVE, OP_SHM_TEST_EPOCH_STATS, OP_SPAN_FAIL_DAMAGE, OP_TOKENIZE_EXEC,
    SiftCrtLeafArgs, leaf_sub, set_pg_err, sift_crt_leaf_op, sift_crt_leaf_query,
};

use sift_abi::ffi::CStringInfoData;

#[inline]
unsafe fn leaf(op: u32, a: &mut SiftCrtLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: invokes C `sift_crt_leaf_op`.
    unsafe { sift_crt_leaf_op(op, a, err) }
}

unsafe fn append_str(si: &mut CStringInfoData, s: &[u8]) {
    // SAFETY: appends `s` bytes to PG `StringInfo`.
    unsafe {
        appendBinaryStringInfo(
            (si as *mut CStringInfoData).cast(),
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
    let mut ca = SiftCrtLeafArgs::default();
    ca.u[0] = u64::from(typid);
    ca.p[0] = (&raw mut cat).cast();
    ca.p[1] = (&raw mut outfn_oid).cast();
    ca.p[2] = finfo.as_mut_ptr().cast();
    ca.p[3] = unsafe { super::pg_syms::CurrentMemoryContext };
    let st = unsafe { leaf_sub(212, 1, &mut ca, err) };
    if st == SiftStatus::Ok {
        Ok((cat, outfn_oid))
    } else {
        Err(st)
    }
}

/// Dispatches Part 2 throwing leaf ops (`OP_*` 200..399).
///
/// # Safety
/// Caller must populate `a` according to `op`'s contract and provide valid `err`.
unsafe fn jb_escape(out: &mut CStringInfoData, s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut esc = SiftCrtLeafArgs::default();
    esc.i[1] = 0;
    esc.p[0] = (out as *mut CStringInfoData).cast();
    esc.p[1] = s;
    unsafe { leaf_sub(212, 2, &mut esc, err) }
}

unsafe fn jb_datum_json(
    out: &mut CStringInfoData,
    val: u64,
    cat: c_int,
    out_oid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut va = SiftCrtLeafArgs::default();
    va.i[1] = 2;
    va.p[0] = (out as *mut CStringInfoData).cast();
    va.u[0] = val;
    va.u[1] = cat as u64;
    va.u[2] = u64::from(out_oid);
    unsafe { leaf_sub(212, 2, &mut va, err) }
}

pub(crate) unsafe fn dispatch_op_part2(
    op: u32,
    a: &mut SiftCrtLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: each arm enforces the exact C-ABI and `SIFT_HOST_TRY` boundary contract.
    unsafe {
        match op {
            // ---- Inspect & ACL ----
            OP_INSPECT_MAY_AS => leaf(200, a, err),
            OP_INSPECT_REL_MUST => leaf_sub(201, 0, a, err),
            OP_INSPECT_ACL_MASK => leaf_sub(201, 1, a, err),
            OP_INSPECT_REL_MISSING => leaf_sub(201, 2, a, err),
            OP_INSPECT_ACL_ERR => {
                // `a.i[0]`: 0 => NOT_OWNER (3), 1 => NO_PRIV (4), 2 => NO_PRIV + sift_rel_name (5)
                a.i[0] = match a.i[0] {
                    0 => 3,
                    2 => 5,
                    _ => 4,
                };
                leaf(201, a, err)
            }
            OP_INSPECT_OPEN_TARGET => {
                let relid = a.u[0] as u32;
                let any_of = a.u[1] as u32;
                let lock = a.i[0] as c_int;
                let mut ma = SiftCrtLeafArgs::default();
                ma.i[0] = 0;
                ma.u[0] = u64::from(relid);
                st_try!(leaf(201, &mut ma, err));
                let verified = ma.ret as u32;
                let mut oa = SiftCrtLeafArgs::default();
                oa.i[0] = 0; // relation_open
                oa.u[0] = u64::from(verified);
                oa.i[1] = i64::from(lock);
                st_try!(leaf(205, &mut oa, err));
                let rel = oa.ret as usize as *mut c_void;
                let mut aa = SiftCrtLeafArgs::default();
                aa.i[0] = 1; // pg_class_aclmask
                aa.u[0] = u64::from(verified);
                aa.u[1] = u64::from(any_of);
                let st = leaf(201, &mut aa, err);
                if st != SiftStatus::Ok {
                    relation_close(rel, lock);
                    return st;
                }
                if aa.ret == 0 {
                    relation_close(rel, lock);
                    let mut ea = SiftCrtLeafArgs::default();
                    ea.i[0] = 4; // aclcheck_error(NO_PRIV)
                    ea.u[0] = u64::from(verified);
                    return leaf(201, &mut ea, err);
                }
                a.ret = rel as usize as u64;
                SiftStatus::Ok
            }
            OP_INSPECT_TRY_OPEN_LIST | OP_INSPECT_TRY_IDX_OPEN => {
                let relid = a.u[0] as u32;
                let lock = a.i[0] as c_int;
                let busy = a.p[0].cast::<bool>();
                let is_idx = op == OP_INSPECT_TRY_IDX_OPEN;
                if !busy.is_null() {
                    *busy = false;
                    let mut la = SiftCrtLeafArgs::default();
                    la.i[0] = 5; // ConditionalLockRelationOid
                    la.u[0] = u64::from(relid);
                    la.i[1] = i64::from(lock);
                    st_try!(leaf(205, &mut la, err));
                    if la.ret == 0 {
                        *busy = true;
                        a.ret = 0;
                        return SiftStatus::Ok;
                    }
                }
                let mut oa = SiftCrtLeafArgs::default();
                oa.i[0] = if is_idx { 3 } else { 1 }; // try_index_open / try_relation_open
                oa.u[0] = u64::from(relid);
                oa.i[1] = i64::from(if !busy.is_null() { NO_LOCK } else { lock });
                st_try!(leaf(205, &mut oa, err));
                a.ret = oa.ret;
                SiftStatus::Ok
            }
            OP_INSPECT_PREVENT_RO => leaf_sub(205, 6, a, err),
            OP_INSPECT_EXPECT_LOOKUP => leaf(209, a, err),
            OP_INSPECT_OWNER_CHECK => {
                // `a.i[0]`: 0 => superuser_arg (7), 1 => object_ownercheck (8), 2 => pg_class_aclcheck (9)
                a.i[0] += 7;
                leaf(205, a, err)
            }
            OP_INSPECT_CAT_TRIG_CHK => {
                let fn_name = super::super::cstr_or_empty(a.p[1].cast());
                let catalog = super::super::cstr_or_empty(a.p[2].cast());
                let mut ca = SiftCrtLeafArgs::default();
                ca.p[0] = a.p[0];
                ca.p[1] = a.p[2];
                st_try!(leaf(211, &mut ca, err));
                match ca.ret {
                    1 => set_pg_err(
                        err,
                        ERRCODE_TRIGGER_VIOLATED,
                        &std::format!("{fn_name}: must be called as a BEFORE ROW trigger"),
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

            // ---- JSONB Build Object ----
            OP_JSONB_BUILD_OBJ => {
                use crate::abi::consts::UNKNOWNOID;
                let fc = a.p[0];
                let mut args_p: *mut usize = ptr::null_mut();
                let mut types_p: *mut u32 = ptr::null_mut();
                let mut nulls_p: *mut bool = ptr::null_mut();
                let mut ea = SiftCrtLeafArgs::default();
                ea.i[0] = 0;
                ea.p[0] = fc;
                ea.p[1] = (&raw mut args_p).cast();
                ea.p[2] = (&raw mut types_p).cast();
                ea.p[3] = (&raw mut nulls_p).cast();
                st_try!(leaf(212, &mut ea, err));
                let nargs = ea.ret as i64;
                if nargs < 0 {
                    a.u[0] = 1;
                    a.ret = 0;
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
                                // JSONTYPE_BOOL
                                append_str(
                                    &mut out,
                                    if kval != 0 { b"\"true\"" } else { b"\"false\"" },
                                );
                            }
                            2 => {
                                // JSONTYPE_NUMERIC
                                let mut oa = SiftCrtLeafArgs::default();
                                oa.i[1] = 1;
                                oa.p[1] = finfo.as_mut_ptr().cast();
                                oa.u[0] = kval;
                                st_try!(leaf_sub(212, 2, &mut oa, err));
                                append_str(&mut out, b"\"");
                                let s = CStr::from_ptr(oa.ret as usize as *const c_char);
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
                                // JSONTYPE_OTHER
                                let mut oa = SiftCrtLeafArgs::default();
                                oa.i[1] = 1;
                                oa.p[1] = finfo.as_mut_ptr().cast();
                                oa.u[0] = kval;
                                st_try!(leaf_sub(212, 2, &mut oa, err));
                                st_try!(jb_escape(&mut out, oa.ret as usize as *mut c_void, err));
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
                            let mut vfinfo = [0u64; 8];
                            let (vcat, vout_oid) = match json_categorize(vtype, &mut vfinfo, err) {
                                Ok(v) => v,
                                Err(st) => return st,
                            };
                            st_try!(jb_datum_json(&mut out, vval, vcat, vout_oid, err));
                        }
                    }
                    i += 2;
                }
                append_str(&mut out, b"}");
                let mut ra = SiftCrtLeafArgs::default();
                ra.i[0] = 2;
                ra.i[1] = 4; // cstring_to_text_with_len
                ra.p[1] = out.data.cast();
                ra.u[0] = out.len as u64;
                st_try!(leaf(212, &mut ra, err));
                a.u[0] = 0;
                a.ret = ra.ret;
                SiftStatus::Ok
            }
            OP_JSONB_CALLS => leaf_sub(212, 3, a, err),
            OP_JSONB_SWAP => leaf_sub(212, 4, a, err),

            // ---- ArgExt ----
            OP_ARGEXT_META_OF => leaf_sub(215, 0, a, err),
            OP_ARGEXT_STATE_SET => {
                let s = &mut *a.p[0].cast::<CArgState>();
                let cx = a.p[1];
                let m = &*s.m;
                let cmp_arg = a.u[0] as usize;
                let val_arg = a.u[1] as usize;
                let val_null = a.u[2] != 0;
                let old = sift_crt_leaf_query(1, cx, ptr::null(), 4) as usize as *mut c_void;
                let mut dc = SiftCrtLeafArgs::default();
                dc.i[0] = 1; // datumCopy
                dc.u[0] = cmp_arg as u64;
                dc.u[1] = u64::from(m.cmp_byval);
                dc.i[1] = i64::from(m.cmp_len);
                let st = leaf(215, &mut dc, err);
                if st != SiftStatus::Ok {
                    let _ = sift_crt_leaf_query(1, old, ptr::null(), 4);
                    return st;
                }
                let new_cmp = dc.ret as usize;
                let new_val = if val_null {
                    0
                } else {
                    let mut dv = SiftCrtLeafArgs::default();
                    dv.i[0] = 1;
                    dv.u[0] = val_arg as u64;
                    dv.u[1] = u64::from(m.val_byval);
                    dv.i[1] = i64::from(m.val_len);
                    let st2 = leaf(215, &mut dv, err);
                    if st2 != SiftStatus::Ok {
                        let _ = sift_crt_leaf_query(1, old, ptr::null(), 4);
                        return st2;
                    }
                    dv.ret as usize
                };
                let _ = sift_crt_leaf_query(1, old, ptr::null(), 4);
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
            OP_ARGEXT_STATE_BETTER => leaf_sub(215, 2, a, err),
            OP_ARGEXT_AGG_CTX => leaf_sub(215, 3, a, err),
            OP_ARGEXT_DATUM_COPY => {
                let s = &*a.p[0].cast::<CArgState>();
                let m = &*s.m;
                let mut dv = SiftCrtLeafArgs::default();
                dv.i[0] = 1;
                dv.u[0] = s.val as u64;
                dv.u[1] = u64::from(m.val_byval);
                dv.i[1] = i64::from(m.val_len);
                st_try!(leaf(215, &mut dv, err));
                a.ret = dv.ret;
                SiftStatus::Ok
            }
            OP_ARGEXT_SERIAL => {
                let fc = a.p[0];
                let s_ptr =
                    sift_crt_leaf_query(340, fc, ptr::null(), 0) as usize as *const CArgState;
                let s = &*s_ptr;
                let m = &*s.m;
                let mut e1 = SiftCrtLeafArgs::default();
                e1.i[0] = 4; // datumEstimateSpace
                e1.u[0] = s.cmp as u64;
                e1.u[1] = 0;
                e1.u[2] = u64::from(m.cmp_byval);
                e1.i[1] = i64::from(m.cmp_len);
                st_try!(leaf(215, &mut e1, err));
                let mut e2 = SiftCrtLeafArgs::default();
                e2.i[0] = 4;
                e2.u[0] = s.val as u64;
                e2.u[1] = u64::from(s.val_null);
                e2.u[2] = u64::from(m.val_byval);
                e2.i[1] = i64::from(m.val_len);
                st_try!(leaf(215, &mut e2, err));
                let cap = 24 + (e1.ret as usize) + (e2.ret as usize);
                let mut pa = SiftCrtLeafArgs::default();
                pa.i[0] = 0;
                pa.u[0] = (4 + cap) as u64;
                st_try!(leaf(4, &mut pa, err));
                let out_buf = pa.ret as usize as *mut u8;
                let body = out_buf.add(4);
                let mut p = body.add(24);
                let mut s1 = SiftCrtLeafArgs::default();
                s1.i[0] = 5; // datumSerialize
                s1.p[0] = p.cast();
                s1.u[0] = s.cmp as u64;
                s1.u[1] = 0;
                s1.u[2] = u64::from(m.cmp_byval);
                s1.i[1] = i64::from(m.cmp_len);
                st_try!(leaf(215, &mut s1, err));
                p = s1.ret as usize as *mut u8;
                let mut s2 = SiftCrtLeafArgs::default();
                s2.i[0] = 5;
                s2.p[0] = p.cast();
                s2.u[0] = s.val as u64;
                s2.u[1] = u64::from(s.val_null);
                s2.u[2] = u64::from(m.val_byval);
                s2.i[1] = i64::from(m.val_len);
                st_try!(leaf(215, &mut s2, err));
                let end_p = s2.ret as usize as *mut u8;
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
                a.ret = out_buf as usize as u64;
                SiftStatus::Ok
            }
            OP_ARGEXT_DESERIAL => {
                fn args_p0(i0: i64, p0: *mut c_void, u: [u64; 3]) -> SiftCrtLeafArgs {
                    let mut a = SiftCrtLeafArgs::default();
                    a.i[0] = i0;
                    a.p[0] = p0;
                    a.u[..3].copy_from_slice(&u);
                    a
                }
                let fc = a.p[0];
                let body =
                    (sift_crt_leaf_query(340, fc, ptr::null(), 0) as usize as *const u8).add(4);
                let (cmp_type, val_type, coll) = (
                    *body.cast::<u32>(),
                    *body.add(4).cast::<u32>(),
                    *body.add(8).cast::<u32>(),
                );
                let mut ca = args_p0(3, fc, [0; 3]); // AggCheckCallContext
                st_try!(leaf(215, &mut ca, err));
                let agg_cx = ca.ret as usize as *mut c_void;
                let mut ma = args_p0(
                    0,
                    fc,
                    [u64::from(cmp_type), u64::from(val_type), u64::from(coll)],
                );
                st_try!(leaf(215, &mut ma, err));
                let meta = ma.ret as usize as *mut CArgMeta;
                let old = sift_crt_leaf_query(1, agg_cx, ptr::null(), 4) as usize as *mut c_void;
                let mut sa = args_p0(1, agg_cx, [core::mem::size_of::<CArgState>() as u64, 0, 0]);
                let st = leaf(4, &mut sa, err);
                if st != SiftStatus::Ok {
                    let _ = sift_crt_leaf_query(1, old, ptr::null(), 4);
                    return st;
                }
                let s = &mut *sa.ret.cast::<CArgState>();
                s.m = meta;
                s.has = true;
                let mut r1 = SiftCrtLeafArgs::default();
                r1.i[0] = 6; // datumRestore
                r1.p[0] = body.add(24).cast_mut().cast();
                let st1 = leaf(215, &mut r1, err);
                if st1 != SiftStatus::Ok {
                    let _ = sift_crt_leaf_query(1, old, ptr::null(), 4);
                    return st1;
                }
                s.cmp = r1.ret as usize;
                let mut r2 = SiftCrtLeafArgs::default();
                r2.i[0] = 6;
                r2.p[0] = r1.p[0];
                let st2 = leaf(215, &mut r2, err);
                let _ = sift_crt_leaf_query(1, old, ptr::null(), 4);
                st_try!(st2);
                s.val = r2.ret as usize;
                s.val_null = r2.u[0] != 0;
                a.ret = (s as *mut CArgState) as usize as u64;
                SiftStatus::Ok
            }
            OP_ARGEXT_AGGREF_DIR => {
                // `Aggref` has `Oid aggfnoid` at offset 8 (after `Expr.type` (4) + pad? No, `NodeTag` is 4 bytes, `Oid aggfnoid` is at offset 4!).
                let aggfnoid = *a.p[0].cast::<u8>().add(4).cast::<u32>();
                let fname = get_func_name(aggfnoid);
                a.p[0] = fname.cast();
                SiftStatus::Ok
            }

            // ---- Analyzer / Tokenize / Facet / Filter / Span ----
            OP_ANALYZER_LOOKUP_IDX => {
                let mut ma = SiftCrtLeafArgs::default();
                ma.u[0] = a.u[0];
                st_try!(leaf_sub(201, 0, &mut ma, err));
                let idx =
                    match super::leaf_op::open_index_lock(ma.ret as u32, ACCESS_SHARE_LOCK, err) {
                        Ok(p) => p,
                        Err(st) => return st,
                    };
                let mut info_buf = [0u8; 80];
                sift_crt_leaf_query(29, idx, info_buf.as_mut_ptr().cast(), 0);
                let relam =
                    u32::from_ne_bytes([info_buf[12], info_buf[13], info_buf[14], info_buf[15]]);
                let sift_am = (*super::pg_syms::sift_catalog()).am;
                if relam != sift_am {
                    let rname = CStr::from_ptr(info_buf.as_ptr().add(16).cast())
                        .to_string_lossy()
                        .into_owned();
                    super::pg_syms::index_close(idx, ACCESS_SHARE_LOCK);
                    return set_pg_err(
                        err,
                        super::ERRCODE_WRONG_OBJECT_TYPE,
                        &format!("\"{rname}\" is not a sift index"),
                        None,
                        None,
                    );
                }
                let mut ca = SiftCrtLeafArgs::default();
                ca.i[0] = 0; // sift_analyzer_config_from_index
                ca.p[0] = idx;
                ca.p[1] = a.p[0];
                let st = leaf(223, &mut ca, err);
                super::pg_syms::index_close(idx, ACCESS_SHARE_LOCK);
                st
            }
            OP_TOKENIZE_EXEC => {
                let fc = a.p[0];
                let mut sa = SiftCrtLeafArgs::default();
                sa.i[0] = 2; // InitMaterializedSRF
                sa.p[0] = fc;
                st_try!(leaf(21, &mut sa, err));
                let rsi = sa.ret as usize as *mut c_void;
                if sift_crt_leaf_query(340, fc, ptr::null(), 100) != 0 {
                    return SiftStatus::Ok;
                }
                let mut cfg = crate::bm25::SiftAnalyzerConfig::zeroed();
                let idx_is_null = sift_crt_leaf_query(340, fc, ptr::null(), 101) != 0;
                if idx_is_null {
                    crate::bm25::analyze::sift_analyzer_config_default(&mut cfg);
                } else {
                    let idx_oid = sift_crt_leaf_query(340, fc, ptr::null(), 1) as u32;
                    let mut ma = SiftCrtLeafArgs::default();
                    ma.u[0] = u64::from(idx_oid);
                    st_try!(leaf_sub(201, 0, &mut ma, err));
                    let verified = ma.ret as u32;
                    let may = match super::sql_misc::may_inspect_rel_inner(verified, err) {
                        Ok(v) => v,
                        Err(st) => return st,
                    };
                    if !may {
                        let mut ac = SiftCrtLeafArgs::default();
                        ac.u[0] = u64::from(idx_oid);
                        ac.u[1] = (1u64 << 1) | (1u64 << 14); // ACL_SELECT | ACL_MAINTAIN
                        st_try!(leaf_sub(201, 1, &mut ac, err));
                    }
                    let mut la = SiftCrtLeafArgs::default();
                    la.p[0] = (&raw mut cfg).cast();
                    la.u[0] = u64::from(idx_oid);
                    st_try!(dispatch_op_part2(OP_ANALYZER_LOOKUP_IDX, &mut la, err));
                }
                let keyword = cfg.keyword;
                let mut stemmer = [0 as c_char; 64];
                if cfg.stemmer == crate::bm25::consts::SIFT_STEM_TS {
                    let n = stemmer.len().min(cfg.tsconfig.len());
                    stemmer[..n].copy_from_slice(&cfg.tsconfig[..n]);
                    stemmer[n - 1] = 0;
                } else if cfg.stemmer == 1 {
                    stemmer[0] = b'e' as c_char;
                    stemmer[1] = b'n' as c_char;
                }
                let case_fold = if sift_crt_leaf_query(340, fc, ptr::null(), 103) != 0 {
                    cfg.case_fold
                } else {
                    sift_crt_leaf_query(340, fc, ptr::null(), 3) != 0
                };
                let accent_null = sift_crt_leaf_query(340, fc, ptr::null(), 104) != 0;
                let accent_fold = if accent_null {
                    cfg.accent_fold
                } else {
                    sift_crt_leaf_query(340, fc, ptr::null(), 4) != 0
                };
                crate::bm25::analyze::sift_analyzer_config_set(
                    &mut cfg,
                    case_fold,
                    accent_fold,
                    u32::from(crate::bm25::consts::SIFT_STEM_NONE),
                );
                if sift_crt_leaf_query(340, fc, ptr::null(), 102) != 0 {
                    crate::bm25::analyze::sift_analyzer_config_set_stemmer(
                        &mut cfg,
                        stemmer.as_ptr(),
                    );
                } else {
                    let mut sbuf = CStringInfoData {
                        data: ptr::null_mut(),
                        len: 0,
                        maxlen: 0,
                        cursor: 0,
                        pad: 0,
                    };
                    initStringInfo((&raw mut sbuf).cast());
                    let mut sta = SiftCrtLeafArgs::default();
                    sta.i[0] = 2;
                    sta.i[1] = 3;
                    sta.p[0] = (&raw mut sbuf).cast();
                    sta.u[0] = sift_crt_leaf_query(340, fc, ptr::null(), 2);
                    let st = leaf(212, &mut sta, err);
                    if st != SiftStatus::Ok {
                        if !sbuf.data.is_null() {
                            pfree(sbuf.data.cast());
                        }
                        return st;
                    }
                    crate::bm25::analyze::sift_analyzer_config_set_stemmer(&mut cfg, sbuf.data);
                    if !sbuf.data.is_null() {
                        pfree(sbuf.data.cast());
                    }
                }
                if idx_is_null && accent_null && cfg.stemmer == crate::bm25::consts::SIFT_STEM_TS {
                    crate::bm25::analyze::sift_analyzer_config_set_accent_fold(&mut cfg, false);
                }
                crate::bm25::analyze::sift_analyzer_config_set_keyword(&mut cfg, keyword);
                let mut cr = SiftCrtLeafArgs::default();
                cr.i[0] = 1; // sift_analyzer_create
                cr.p[0] = (&raw const cfg).cast_mut().cast();
                st_try!(leaf(223, &mut cr, err));
                let an = cr.ret as usize as *mut c_void;
                let mut buf = CStringInfoData {
                    data: ptr::null_mut(),
                    len: 0,
                    maxlen: 0,
                    cursor: 0,
                    pad: 0,
                };
                initStringInfo((&raw mut buf).cast());
                let mut ta = SiftCrtLeafArgs::default();
                ta.i[0] = 2;
                ta.i[1] = 3;
                ta.p[0] = (&raw mut buf).cast();
                ta.u[0] = sift_crt_leaf_query(340, fc, ptr::null(), 0);
                let st_doc = leaf(212, &mut ta, err);
                if st_doc != SiftStatus::Ok {
                    if !buf.data.is_null() {
                        pfree(buf.data.cast());
                    }
                    return st_doc;
                }
                let mut toks: *mut crate::bm25::SiftToken = ptr::null_mut();
                let mut aa = SiftCrtLeafArgs::default();
                aa.i[0] = 2; // sift_analyze_tokens
                aa.p[0] = an;
                aa.p[1] = buf.data.cast();
                aa.p[2] = (&raw mut toks).cast();
                aa.u[0] = buf.len as u64;
                let st_an = leaf(223, &mut aa, err);
                if st_an != SiftStatus::Ok {
                    if !buf.data.is_null() {
                        pfree(buf.data.cast());
                    }
                    return st_an;
                }
                let ntoks = aa.ret as usize;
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
                    let mut td = SiftCrtLeafArgs::default();
                    td.i[0] = 2;
                    td.i[1] = 4; // cstring_to_text_with_len
                    td.p[1] = t.str.cast_mut().cast();
                    td.u[0] = u64::from(t.len);
                    let st_td = leaf(212, &mut td, err);
                    if st_td != SiftStatus::Ok {
                        if !buf.data.is_null() {
                            pfree(buf.data.cast());
                        }
                        return st_td;
                    }
                    let vals: [usize; 4] = [
                        td.ret as usize,
                        t.pos as usize,
                        start_chr as usize,
                        chr as usize,
                    ];
                    let nulls = [false; 4];
                    let st_row = super::crt_put_srf_row(rsi, &vals, &nulls, err);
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
            OP_FACET_BEGIN => leaf_sub(223, 3, a, err),
            OP_FACET_VERIFY => leaf_sub(223, 4, a, err),
            OP_FACET_END => leaf_sub(223, 5, a, err),
            OP_FILTER_BUILD => {
                let (f, tbm, maxbytes) = (a.p[0], a.p[1], a.u[0] as i64);
                let mut ba = SiftCrtLeafArgs::default();
                ba.p[0] = tbm;
                st_try!(leaf_sub(223, 6, &mut ba, err));
                let it = ba.ret as usize as *mut c_void;
                let (mut blk, mut lossy, mut offs, mut noffs) = (0u32, false, [0u16; 291], 0i32);
                loop {
                    let mut na = SiftCrtLeafArgs::default();
                    na.p[0] = it;
                    na.p[1] = (&raw mut blk).cast();
                    na.p[2] = (&raw mut lossy).cast();
                    na.p[3] = offs.as_mut_ptr().cast();
                    na.p[4] = (&raw mut noffs).cast();
                    let st = leaf_sub(223, 7, &mut na, err);
                    if st != SiftStatus::Ok || na.ret == 0 {
                        let mut ea = SiftCrtLeafArgs::default();
                        ea.p[0] = it;
                        let _ = leaf_sub(223, 8, &mut ea, err);
                        return st;
                    }
                    crate::flip7_core_root::filter::sift_rs_filter_add_tbm_page(
                        f.cast(),
                        blk,
                        lossy,
                        offs.as_ptr(),
                        noffs,
                        maxbytes,
                    );
                }
            }
            OP_SPAN_FAIL_DAMAGE => leaf_sub(223, 9, a, err),

            // ---- SHM Ext ----
            OP_SHM_POSTWAL_FAULT => leaf_sub(225, 3, a, err),
            OP_SHM_EPOCH_HOLD => leaf(231, a, err),
            OP_SHM_COMB_APPLY_TRY => leaf(232, a, err),
            OP_SHM_LEASE_GROW_TRY => leaf(233, a, err),
            OP_SHM_RETHROW_ED => leaf_sub(125, 7, a, err),
            OP_SHM_CHECK_INT => leaf_sub(235, 0, a, err),
            OP_SHM_TEST_EPOCH_LEAVE => {
                let rel = match super::leaf_open_rel(0, a.u[0] as u32, ACCESS_SHARE_LOCK, err) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                super::shm_host::sift_struct_epoch_leave(rel);
                relation_close(rel, ACCESS_SHARE_LOCK);
                SiftStatus::Ok
            }
            OP_SHM_TEST_EPOCH_STATS => {
                let fc = a.p[0];
                let st_ptr =
                    sift_crt_leaf_query(200, ptr::null(), ptr::null(), 8) as usize as *const u64;
                let s = core::slice::from_raw_parts(st_ptr, 8);
                let mut vals: [usize; 8] = [
                    s[0] as usize,
                    s[1] as usize,
                    s[2] as usize,
                    s[3] as usize,
                    s[4] as usize,
                    s[5] as usize,
                    s[6] as usize,
                    s[7] as usize,
                ];
                let mut nulls = [false; 8];
                let mut td: *mut c_void = ptr::null_mut();
                let mut ha = SiftCrtLeafArgs::default();
                ha.i[0] = 1; // heap_form_tuple
                ha.p[0] = fc;
                ha.p[1] = vals.as_mut_ptr().cast();
                ha.p[2] = nulls.as_mut_ptr().cast();
                ha.p[3] = (&raw mut td).cast();
                st_try!(leaf(235, &mut ha, err));
                a.ret = ha.ret;
                SiftStatus::Ok
            }

            _ => super::leaf_op_sql::dispatch_op_sql(op, a, err),
        }
    }
}

trait CastPtrExt2 {
    fn cast<T>(self) -> *mut T;
}
impl CastPtrExt2 for u64 {
    #[inline]
    fn cast<T>(self) -> *mut T {
        self as usize as *mut T
    }
}

const _: () = {
    let _ = (CStr::from_ptr, MemoryContextDelete);
};
