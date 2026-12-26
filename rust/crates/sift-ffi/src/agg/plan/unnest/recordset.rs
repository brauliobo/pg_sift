//! Rust port of `src/host_pg/agg_plan_unnest_recordset.c`.
//!
//! Heap fallback decoding for `jsonb_to_recordset`, `jsonb_array_elements`,
//! `jsonb_each`, and `jsonb_each_text` rows whose documents the index leaves
//! cannot hold.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_TEXT, SVEC_DATUM};
use sift_abi::pg::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NUMERICOID, TEXTOID,
    VARCHAROID,
};
use sift_host::SiftError;

use crate::agg::plan::abi::unnest::{
    CSiftAggXElem, CSiftStrView, CSiftVec, DEFAULT_COLLATION_OID, F_JSONB_ARRAY_ELEMENTS,
    F_JSONB_EXTRACT_PATH_TEXT, JBV_BINARY, JBV_BOOL, JBV_NULL, JBV_NUMERIC, JBV_STRING,
    MCXT_ALLOC_ZERO, SAGG_E_EACH, SAGG_E_MEMBERS, SAGG_JX_RAISES, SAGG_JX_VALUE, SAGG_V_CAST,
    SAGG_V_NONE, SAGG_V_NUMBER, SAGG_V_NUMERIC, SAGG_V_RAW, SAGG_V_TEXT, SIFT_ELEM_KIND_JNULL,
    SIFT_ELEM_KIND_VALUE, SIFT_VEC_ALIGN, SIFT_VEC_PAD, WJB_ELEM, elem_ord_slot,
};
use crate::agg::plan::common::{pg_call, pg_call_ret};
use crate::agg::plan::unnest::host::{
    SiftUnPgReq, alloc_if, check_stack_and_interrupts, exec_op, get_typlenbyvalalign, list_len,
    list_nth, mcxt_alloc, mcxt_alloc_aligned, mcxt_pfree, mcxt_switch, node_inspect, pg_globals,
    text_datum_to_cstr,
};
use crate::agg1_exec_ffi::agg_class_of_oid;
use crate::agg1_exec_ffi::unnest_join_ffi::{
    sift_rs_un_numeric_f8_needs_tiebreak, sift_rs_un_numeric_f8_tiebreak, sift_rs_un_recfn_layout,
};
use crate::flip5_agg_exec::gather::sift_gather_width;
use crate::flip7_core_root::col_types::sift_col_numeric_key_exact;
use crate::r3_aex_ffi::agg_tail_ffi::{sift_rs_un_recfn_cast_fn, sift_rs_un_recfn_col_type};
use crate::r3_aex_ffi::make_strview;
use crate::r3_aex_ffi::unnest_leaf_ffi::sift_agg_elem_fn_oid;
use crate::r3_aex_ffi::unnest_plan_ffi::sift_agg_elem_late;

#[derive(Copy, Clone)]
pub(crate) struct RecFnView {
    pub ncols: *mut c_int,
    pub ord_slot: *mut c_int,
    pub kind_slot: *mut c_int,
    pub ord: *mut u64,
    pub r#type: *mut u32,
    pub typlen: *mut i16,
    pub typbyval: *mut bool,
    pub present: *mut bool,
    pub r#fn: *mut u32,
    pub vread: *mut u32,
    pub member: *mut *mut c_void,
    pub mkey: *mut *const c_char,
    pub mkeylen: *mut c_int,
    pub has_late: *mut bool,
    pub need_val: *mut bool,
    pub jb: *mut *mut c_void,
    pub jit: *mut *mut c_void,
    pub jrem: *mut u32,
    pub elem_jbv: *mut *mut c_void,
    pub val: *mut *mut u64,
    pub val_null: *mut *mut bool,
    pub key: *mut *mut u64,
    pub desc: *mut c_void,
}

pub(crate) fn recfn_view(f: *mut c_void) -> Result<RecFnView, SiftError> {
    let mut ptrs = [ptr::null_mut::<c_void>(); 23];
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 13;
    r.p[0] = f;
    r.p[1] = ptrs.as_mut_ptr().cast();
    exec_op(8, r)?;
    Ok(RecFnView {
        ncols: ptrs[0].cast(),
        ord_slot: ptrs[1].cast(),
        kind_slot: ptrs[2].cast(),
        ord: ptrs[3].cast(),
        r#type: ptrs[4].cast(),
        typlen: ptrs[5].cast(),
        typbyval: ptrs[6].cast(),
        present: ptrs[7].cast(),
        r#fn: ptrs[8].cast(),
        vread: ptrs[9].cast(),
        member: ptrs[10].cast(),
        mkey: ptrs[11].cast(),
        mkeylen: ptrs[12].cast(),
        has_late: ptrs[13].cast(),
        need_val: ptrs[14].cast(),
        jb: ptrs[15].cast(),
        jit: ptrs[16].cast(),
        jrem: ptrs[17].cast(),
        elem_jbv: ptrs[18].cast(),
        val: ptrs[19].cast(),
        val_null: ptrs[20].cast(),
        key: ptrs[21].cast(),
        desc: ptrs[22],
    })
}

fn td_init_entry(
    f: *mut c_void,
    attno: i32,
    name: *const c_char,
    typid: u32,
    coll: u32,
) -> Result<(), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = attno;
    r.p[0] = f;
    r.p[1] = name.cast_mut().cast();
    r.u32s[0] = typid;
    r.u32s[1] = coll;
    exec_op(8, r)?;
    Ok(())
}

/// Exported C-ABI replacement for `sift_agg_recfn_new`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_recfn_new(
    cx: *mut c_void,
    e_ptr: *const CSiftAggXElem,
    names: *const c_void,
) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || {
        // SAFETY: allocates and initializes `SiftAggRecFn` in `cx`.
        unsafe {
            let e = &*e_ptr;
            let old = mcxt_switch(cx)?;
            let res = (|| -> Result<*mut c_void, SiftError> {
                let ord_slot = elem_ord_slot(e);
                let mut kind_slot: c_int = -1;
                let mut desc_natts: c_int = 0;
                let mut has_late = false;
                sift_rs_un_recfn_layout(
                    e.r#fn,
                    e.ncols,
                    ord_slot,
                    e.col_type.as_ptr(),
                    e.col_kind.as_ptr(),
                    &mut kind_slot,
                    &mut desc_natts,
                    &mut has_late,
                );
                let mut ar = SiftUnPgReq::default();
                ar.i32s[0] = 0;
                ar.i32s[1] = desc_natts;
                let f = exec_op(8, ar)?.p[0];
                let rv = recfn_view(f)?;
                *rv.ncols = e.ncols;
                *rv.ord_slot = ord_slot;
                *rv.kind_slot = kind_slot;
                *rv.r#fn = e.r#fn;
                *rv.vread = e.vread;
                *rv.has_late = has_late;
                if e.r#fn >= SAGG_E_EACH {
                    td_init_entry(f, 1, c"key".as_ptr(), TEXTOID, 0)?;
                    td_init_entry(
                        f,
                        2,
                        c"value".as_ptr(),
                        if e.r#fn == SAGG_E_EACH {
                            JSONBOID
                        } else {
                            TEXTOID
                        },
                        0,
                    )?;
                }
                if e.r#fn == SAGG_E_MEMBERS {
                    td_init_entry(f, 1, c"value".as_ptr(), JSONBOID, 0)?;
                }
                let mut c = 0;
                let mut dc = 0;
                for i in 0..list_len(names)? {
                    let s = node_inspect(list_nth(names, i)?)?.cstr;
                    if c == ord_slot {
                        c += 1;
                        continue;
                    }
                    if e.r#fn == SAGG_E_MEMBERS {
                        let slen = CStr::from_ptr(s).to_bytes().len() as i32;
                        let mut tr = SiftUnPgReq::default();
                        tr.i32s[0] = 3;
                        tr.i32s[1] = slen;
                        tr.p[0] = s.cast_mut().cast();
                        let txt = exec_op(3, tr)?.p[0];
                        *rv.member.add(c as usize) = txt;
                        let mut dr = SiftUnPgReq::default();
                        dr.i32s[0] = 5;
                        dr.u64s[0] = txt as usize as u64;
                        let det = exec_op(3, dr)?;
                        *rv.mkey.add(c as usize) = det.p[0].cast();
                        *rv.mkeylen.add(c as usize) = det.u32s[0] as c_int;
                    } else {
                        let typ = if e.col_kind[c as usize] {
                            JSONBOID
                        } else {
                            e.col_type[c as usize]
                        };
                        let coll = if agg_class_of_oid(e.col_type[c as usize]) == SAGG_C_TEXT {
                            DEFAULT_COLLATION_OID
                        } else {
                            0
                        };
                        td_init_entry(f, dc + 1, s, typ, coll)?;
                        dc += 1;
                    }
                    c += 1;
                }
                for ci in 0..e.ncols as usize {
                    let t = e.col_type[ci];
                    *rv.r#type.add(ci) = t;
                    if t != 0 {
                        let (len, bv, _) = get_typlenbyvalalign(t)?;
                        *rv.typlen.add(ci) = len;
                        *rv.typbyval.add(ci) = bv;
                    }
                    *rv.present.add(ci) = e.col_kind[ci];
                    if sift_agg_elem_late(e_ptr, ci as c_int) {
                        let mut ir = SiftUnPgReq::default();
                        ir.i32s[0] = 2;
                        ir.i32s[1] = ci as i32;
                        ir.u32s[0] = t;
                        ir.p[0] = f;
                        exec_op(8, ir)?;
                    }
                }
                let mut fr = SiftUnPgReq::default();
                fr.i32s[0] = 3;
                fr.p[0] = f;
                if e.r#fn >= SAGG_E_EACH {
                    fr.u32s[0] = if e.vread >= SAGG_V_CAST {
                        sift_rs_un_recfn_cast_fn(e.vread, *rv.r#type.add(1))
                    } else {
                        F_JSONB_EXTRACT_PATH_TEXT
                    };
                    fr.i32s[1] = i32::from(e.r#fn == SAGG_E_EACH && e.vread == SAGG_V_TEXT);
                }
                fr.u32s[1] = if e.r#fn == SAGG_E_MEMBERS {
                    F_JSONB_ARRAY_ELEMENTS
                } else {
                    sift_agg_elem_fn_oid(e.r#fn)
                };
                exec_op(8, fr)?;
                Ok(f)
            })();
            let _ = mcxt_switch(old);
            res
        }
    })
}

unsafe fn put_cell(
    cx: *mut c_void,
    v: &mut CSiftVec,
    typid: u32,
    k: u32,
    d: u64,
    isnull: bool,
) -> Result<(), SiftError> {
    if isnull {
        return Ok(());
    }
    let ku = k as usize;
    // SAFETY: `v.valid` and `v.data` cover index `ku`.
    unsafe {
        *v.valid.add(ku >> 6) |= 1u64 << (ku & 63);
        match typid {
            TEXTOID | VARCHAROID => {
                let mut dr = SiftUnPgReq::default();
                dr.i32s[0] = 5;
                dr.u64s[0] = d;
                let det = exec_op(3, dr)?;
                let len = det.u32s[0] as usize;
                let copy = mcxt_alloc(cx, len.max(1), false)?.cast::<u8>();
                if len > 0 {
                    ptr::copy_nonoverlapping(det.p[0].cast::<u8>(), copy, len);
                }
                *v.data.cast::<CSiftStrView>().add(ku) =
                    make_strview(core::slice::from_raw_parts(copy, len));
            }
            NUMERICOID => *v.data.cast::<u64>().add(ku) = d,
            FLOAT8OID => *v.data.cast::<f64>().add(ku) = f64::from_bits(d),
            FLOAT4OID => {
                let mut fr = SiftUnPgReq::default();
                fr.i32s[0] = 8;
                fr.u64s[0] = d;
                *v.data.cast::<f64>().add(ku) = exec_op(3, fr)?.f64s[0];
            }
            BOOLOID => *v.data.cast::<i64>().add(ku) = i64::from((d & 0xff) != 0),
            INT2OID => *v.data.cast::<i64>().add(ku) = i64::from(d as i16),
            INT4OID => *v.data.cast::<i64>().add(ku) = i64::from(d as i32),
            _ => *v.data.cast::<i64>().add(ku) = d as i64,
        }
        Ok(())
    }
}

pub(crate) fn json_type_inner(d: u64) -> Result<i32, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 0;
    r.u64s[0] = d;
    Ok(exec_op(9, r)?.i32s[1])
}

unsafe fn recfn_open_inner(
    f: *mut c_void,
    doc: u64,
    cx: *mut c_void,
    err: *mut *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `f` is a valid `SiftAggRecFn`.
    unsafe {
        let rv = recfn_view(f)?;
        *rv.ord = 0;
        *rv.jb = ptr::null_mut();
        *rv.jit = ptr::null_mut();
        *rv.jrem = 0;
        let mut r = SiftUnPgReq::default();
        r.i32s[0] = 4;
        r.i32s[1] = i32::from(*rv.r#fn == SAGG_E_MEMBERS);
        r.p[0] = f;
        r.p[1] = cx;
        r.p[2] = err.cast();
        r.u64s[0] = doc;
        exec_op(8, r)?;
        Ok(())
    }
}

/// Exported C-ABI replacement for `sift_agg_recfn_open`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_recfn_open(
    f: *mut c_void,
    doc: u64,
    cx: *mut c_void,
    err: *mut *mut c_void,
) {
    pg_call(|| {
        // SAFETY: valid pointers.
        unsafe { recfn_open_inner(f, doc, cx, err) }
    });
}

unsafe fn recfn_next_inner(
    f: *mut c_void,
    cx: *mut c_void,
    ev: *mut CSiftVec,
    max: u32,
) -> Result<u32, SiftError> {
    check_stack_and_interrupts()?;
    // SAFETY: `f`, `cx`, `ev` are valid.
    unsafe {
        let rv = recfn_view(f)?;
        let fn_kind = *rv.r#fn;
        let ncols = *rv.ncols as usize;
        let ord_slot = *rv.ord_slot;
        let kind_slot = *rv.kind_slot;
        let mut tsr = SiftUnPgReq::default();
        tsr.i32s[0] = 5;
        tsr.p[0] = f;
        let ts_out = exec_op(8, tsr)?;
        let ts_ptr = ts_out.p[0];
        let ts_cnt = ts_out.u64s[0];
        let room = if fn_kind == SAGG_E_MEMBERS {
            (*rv.jrem).min(max)
        } else if ts_ptr.is_null() {
            0
        } else {
            ts_cnt.min(u64::from(max)) as u32
        };
        let old = mcxt_switch(cx)?;
        let res = (|| -> Result<u32, SiftError> {
            for c in 0..ncols {
                let ct = *rv.r#type.add(c);
                let vtype = sift_rs_un_recfn_col_type(ct);
                let e = &mut *ev.add(c);
                e.r#type = vtype;
                e.typid = if vtype == SVEC_DATUM { ct } else { 0 };
                e.typlen = if vtype == SVEC_DATUM {
                    *rv.typlen.add(c)
                } else {
                    0
                };
                e.typbyval = vtype == SVEC_DATUM && *rv.typbyval.add(c);
                let w = sift_gather_width(vtype);
                e.data = mcxt_alloc_aligned(
                    cx,
                    (room.max(1) as usize) * w + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    MCXT_ALLOC_ZERO,
                )?;
                e.valid = mcxt_alloc(
                    cx,
                    (room.div_ceil(64) as usize + 1) * size_of::<u64>(),
                    true,
                )?
                .cast();
                e.all_valid = false;
            }
            let jbv_sz = {
                let mut r = SiftUnPgReq::default();
                r.i32s[0] = 7;
                exec_op(9, r)?.u64s[0] as usize
            };
            if fn_kind >= SAGG_E_MEMBERS {
                let need_vals = !(fn_kind == SAGG_E_MEMBERS && !*rv.has_late && !*rv.need_val);
                let n = room.max(1) as usize;
                *rv.val = alloc_if(cx, need_vals, n, true)?;
                *rv.val_null = alloc_if(cx, need_vals, n, true)?;
                *rv.key = alloc_if(cx, fn_kind >= SAGG_E_EACH, n, false)?;
                *rv.elem_jbv = if fn_kind == SAGG_E_MEMBERS && (*rv.has_late || *rv.need_val) {
                    mcxt_alloc(cx, (room.max(1) as usize) * jbv_sz, false)?
                } else {
                    ptr::null_mut()
                };
            }
            let mut k = 0u32;
            if fn_kind == SAGG_E_MEMBERS {
                let ejbv_base = (*rv.elem_jbv).cast::<u8>();
                while k < room {
                    let dst = if !ejbv_base.is_null() {
                        ejbv_base.add((k as usize) * jbv_sz).cast::<c_void>()
                    } else {
                        ptr::null_mut()
                    };
                    let mut nr = SiftUnPgReq::default();
                    nr.i32s[0] = 2;
                    nr.i32s[1] = 1;
                    nr.p[0] = *rv.jit;
                    nr.p[1] = dst;
                    let nout = exec_op(9, nr)?;
                    *rv.jit = nout.p[0];
                    if nout.i32s[0] != WJB_ELEM {
                        return Err(SiftError::Invariant {
                            msg: "direct jsonb_array_elements iterator yields an element"
                                .to_owned(),
                        });
                    }
                    *rv.ord += 1;
                    if ord_slot >= 0 {
                        put_cell(
                            cx,
                            &mut *ev.add(ord_slot as usize),
                            INT8OID,
                            k,
                            *rv.ord,
                            false,
                        )?;
                    }
                    if nout.i32s[1] == JBV_BINARY && (nout.u32s[0] & 1) != 0 {
                        let cont = nout.p[1];
                        for c in 0..ncols {
                            if c as c_int != ord_slot && *rv.r#type.add(c) == TEXTOID {
                                let mut kr = SiftUnPgReq::default();
                                kr.i32s[0] = 3;
                                kr.i32s[1] = *rv.mkeylen.add(c);
                                kr.p[0] = cont;
                                kr.p[1] = (*rv.mkey.add(c)).cast_mut().cast();
                                let kout = exec_op(9, kr)?;
                                let ftype = kout.i32s[0];
                                if ftype >= 0 && ftype != JBV_NULL {
                                    let v = &mut *ev.add(c);
                                    let ku = k as usize;
                                    *v.valid.add(ku >> 6) |= 1u64 << (ku & 63);
                                    match ftype {
                                        JBV_STRING => {
                                            let sl = core::slice::from_raw_parts(
                                                kout.p[0].cast::<u8>(),
                                                kout.i32s[1] as usize,
                                            );
                                            *v.data.cast::<CSiftStrView>().add(ku) =
                                                make_strview(sl);
                                        }
                                        JBV_BOOL => {
                                            let b = if kout.i32s[1] != 0 {
                                                b"true".as_slice()
                                            } else {
                                                b"false".as_slice()
                                            };
                                            *v.data.cast::<CSiftStrView>().add(ku) =
                                                make_strview(b);
                                        }
                                        JBV_NUMERIC | JBV_BINARY => {
                                            let sptr = kout.p[0].cast::<c_char>();
                                            let sl = CStr::from_ptr(sptr).to_bytes();
                                            *v.data.cast::<CSiftStrView>().add(ku) =
                                                make_strview(sl);
                                            if sl.len() <= 12 {
                                                mcxt_pfree(kout.p[0])?;
                                            }
                                        }
                                        _ => {
                                            *v.valid.add(ku >> 6) &= !(1u64 << (ku & 63));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    k += 1;
                }
                *rv.jrem -= k;
                if *rv.jrem == 0 {
                    *rv.jit = ptr::null_mut();
                    *rv.jb = ptr::null_mut();
                }
            } else {
                while k < max && !ts_ptr.is_null() {
                    let mut gr = SiftUnPgReq::default();
                    gr.i32s[0] = 6;
                    gr.p[0] = f;
                    let gout = exec_op(8, gr)?;
                    if gout.u64s[0] == 0 {
                        break;
                    }
                    let vals = gout.p[0].cast::<u64>();
                    let nulls = gout.p[1].cast::<bool>();
                    *rv.ord += 1;
                    if ord_slot >= 0 {
                        put_cell(
                            cx,
                            &mut *ev.add(ord_slot as usize),
                            INT8OID,
                            k,
                            *rv.ord,
                            false,
                        )?;
                    }
                    if fn_kind >= SAGG_E_EACH {
                        put_cell(cx, &mut *ev, TEXTOID, k, *vals, *nulls)?;
                        let mut cr = SiftUnPgReq::default();
                        cr.i32s[0] = 0;
                        cr.u64s[0] = *vals;
                        cr.i32s[1] = 0;
                        cr.i32s[2] = -1;
                        *(*rv.key).add(k as usize) = exec_op(3, cr)?.u64s[0];
                        let vn = *nulls.add(1);
                        *(*rv.val_null).add(k as usize) = vn;
                        *(*rv.val).add(k as usize) = if vn {
                            0
                        } else {
                            let mut vr = SiftUnPgReq::default();
                            vr.i32s[0] = 0;
                            vr.u64s[0] = *vals.add(1);
                            vr.i32s[1] = 0;
                            vr.i32s[2] = -1;
                            exec_op(3, vr)?.u64s[0]
                        };
                        if kind_slot >= 0 {
                            let jt = json_type_inner(*(*rv.val).add(k as usize))?;
                            let kd = if jt == JBV_NULL {
                                SIFT_ELEM_KIND_JNULL
                            } else {
                                SIFT_ELEM_KIND_VALUE
                            };
                            put_cell(
                                cx,
                                &mut *ev.add(kind_slot as usize),
                                INT8OID,
                                k,
                                kd as u64,
                                false,
                            )?;
                        }
                        k += 1;
                        continue;
                    }
                    let mut dc = 0usize;
                    for c in 0..ncols {
                        if c as c_int == ord_slot {
                            continue;
                        }
                        let is_pres = *rv.present.add(c);
                        let val_d = if is_pres { 1u64 } else { *vals.add(dc) };
                        let val_n = if is_pres { false } else { *nulls.add(dc) };
                        put_cell(cx, &mut *ev.add(c), *rv.r#type.add(c), k, val_d, val_n)?;
                        dc += 1;
                    }
                    k += 1;
                }
            }
            for c in 0..ncols {
                (*ev.add(c)).len = k.min(u32::from(u16::MAX)) as u16;
            }
            if k < max {
                let mut er = SiftUnPgReq::default();
                er.i32s[0] = 7;
                er.p[0] = f;
                exec_op(8, er)?;
            }
            Ok(k)
        })();
        let _ = mcxt_switch(old);
        res
    }
}

/// Exported C-ABI replacement for `sift_agg_recfn_next`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_recfn_next(
    f: *mut c_void,
    cx: *mut c_void,
    ev: *mut CSiftVec,
    max: u32,
) -> u32 {
    pg_call_ret(0, || {
        // SAFETY: valid pointers.
        unsafe { recfn_next_inner(f, cx, ev, max) }
    })
}

/// Exported C-ABI replacement for `sift_agg_recfn_call`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_recfn_call(
    f: *mut c_void,
    doc: u64,
    cx: *mut c_void,
    ev: *mut CSiftVec,
    err: *mut *mut c_void,
) -> u32 {
    pg_call_ret(0, || {
        // SAFETY: valid pointers.
        unsafe {
            recfn_open_inner(f, doc, cx, err)?;
            let rv = recfn_view(f)?;
            let max = if *rv.r#fn == SAGG_E_MEMBERS {
                *rv.jrem
            } else {
                let mut tsr = SiftUnPgReq::default();
                tsr.i32s[0] = 5;
                tsr.p[0] = f;
                let out = exec_op(8, tsr)?;
                if out.p[0].is_null() {
                    0
                } else {
                    out.u64s[0] as u32 + 1
                }
            };
            recfn_next_inner(f, cx, ev, max)
        }
    })
}

/// Exported C-ABI replacement for `sift_agg_recfn_free`.
///
/// # Safety
/// `f` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_recfn_free(f: *mut c_void) {
    pg_call(|| {
        // SAFETY: `f` is valid.
        unsafe {
            let rv = recfn_view(f)?;
            *rv.jb = ptr::null_mut();
            *rv.jit = ptr::null_mut();
            *rv.jrem = 0;
            let mut r = SiftUnPgReq::default();
            r.i32s[0] = 8;
            r.p[0] = f;
            exec_op(8, r)?;
            Ok(())
        }
    });
}

fn json_cast_error(f: *mut c_void, value: u64, cx: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 9;
    r.p[0] = f;
    r.p[1] = cx;
    r.u64s[0] = value;
    Ok(exec_op(8, r)?.p[0])
}

unsafe fn put_cstr_cast(
    f: *mut c_void,
    rv: &RecFnView,
    c: usize,
    k: u32,
    cx: *mut c_void,
    ev: *mut CSiftVec,
    cstr: *const c_char,
    error: &mut *mut c_void,
) -> Result<(), SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 10;
    r.i32s[1] = c as i32;
    r.p[0] = f;
    r.p[1] = cstr.cast_mut().cast();
    let out = exec_op(8, r)?;
    if out.u64s[0] != 0 {
        // SAFETY: `ev.add(c)` is valid.
        unsafe {
            put_cell(
                cx,
                &mut *ev.add(c),
                *rv.r#type.add(c),
                k,
                out.u64s[1],
                false,
            )?
        };
    } else if (*error).is_null() {
        *error = out.p[0];
    }
    Ok(())
}

unsafe fn member_casts(
    f: *mut c_void,
    rv: &RecFnView,
    jbv_sz: usize,
    k: u32,
    cx: *mut c_void,
    ev: *mut CSiftVec,
    error: &mut *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `rv.elem_jbv` points to `JsonbValue` array if non-null.
    unsafe {
        let ev_jbv = if !(*rv.elem_jbv).is_null() {
            (*rv.elem_jbv)
                .cast::<u8>()
                .add((k as usize) * jbv_sz)
                .cast::<c_void>()
        } else {
            ptr::null_mut()
        };
        if !ev_jbv.is_null() {
            // Check if ev_jbv is an object container via JsonbValueToJsonb + inspect?
            // No: inspect via direct `ev_jbv`: we can pass `ev_jbv` to jb_val_to_jsonb only when needed,
            // wait: let's inspect `ev_jbv` container safely by converting or checking!
            // Actually `JsonbValue` layout varies? No, we can inspect `ev_jbv` via `jb_val_to_jsonb` + `op 9 k=0`!
            let mut vr = SiftUnPgReq::default();
            vr.i32s[0] = 4;
            vr.p[0] = ev_jbv;
            let jb_datum = exec_op(9, vr)?.u64s[0];
            let mut ir = SiftUnPgReq::default();
            ir.i32s[0] = 0;
            ir.u64s[0] = jb_datum;
            let info = exec_op(9, ir)?;
            if (info.u32s[0] & 2) != 0 {
                let cont = info.p[0];
                let ncols = *rv.ncols as usize;
                let ord_slot = *rv.ord_slot;
                for c in 0..ncols {
                    if c as c_int == ord_slot || *rv.r#type.add(c) == TEXTOID {
                        continue;
                    }
                    let mut kr = SiftUnPgReq::default();
                    kr.i32s[0] = 3;
                    kr.i32s[1] = *rv.mkeylen.add(c);
                    kr.p[0] = cont;
                    kr.p[1] = (*rv.mkey.add(c)).cast_mut().cast();
                    let kout = exec_op(9, kr)?;
                    let ftype = kout.i32s[0];
                    if ftype < 0 || ftype == JBV_NULL {
                        continue;
                    }
                    let mut need_free = false;
                    let mut stack = [0u8; 256];
                    let cstr: *const c_char = match ftype {
                        JBV_STRING => {
                            let slen = kout.i32s[1] as usize;
                            if slen < stack.len() {
                                if slen > 0 {
                                    ptr::copy_nonoverlapping(
                                        kout.p[0].cast::<u8>(),
                                        stack.as_mut_ptr(),
                                        slen,
                                    );
                                }
                                stack[slen] = 0;
                                stack.as_ptr().cast()
                            } else {
                                need_free = true;
                                let mut pr = SiftUnPgReq::default();
                                pr.i32s[0] = 4;
                                pr.i32s[1] = slen as i32;
                                pr.p[0] = kout.p[0];
                                exec_op(3, pr)?.p[0].cast()
                            }
                        }
                        JBV_BOOL => {
                            if kout.i32s[1] != 0 {
                                c"true".as_ptr()
                            } else {
                                c"false".as_ptr()
                            }
                        }
                        JBV_NUMERIC | JBV_BINARY => {
                            need_free = true;
                            kout.p[0].cast()
                        }
                        _ => ptr::null(),
                    };
                    if !cstr.is_null() {
                        put_cstr_cast(f, rv, c, k, cx, ev, cstr, error)?;
                        if need_free {
                            mcxt_pfree(cstr.cast_mut().cast())?;
                        }
                    }
                }
            }
            if (*rv.need_val || !(*error).is_null()) && !(*rv.val).is_null() {
                *(*rv.val).add(k as usize) = jb_datum;
                *(*rv.val_null).add(k as usize) = false;
            }
        }
        Ok(())
    }
}

unsafe fn each_value(
    f: *mut c_void,
    rv: &RecFnView,
    null_cast_raises: bool,
    k: u32,
    cx: *mut c_void,
    ev: *mut CSiftVec,
    error: &mut *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: valid `rv`, `ev`.
    unsafe {
        let mut d = *(*rv.val).add(k as usize);
        let vread = *rv.vread;
        if *(*rv.val_null).add(k as usize)
            || (vread == SAGG_V_NUMBER && json_type_inner(d)? != JBV_NUMERIC)
        {
            return Ok(());
        }
        if vread == SAGG_V_RAW {
            put_cell(cx, &mut *ev.add(1), *rv.r#type.add(1), k, d, false)?;
        } else if vread == SAGG_V_NUMERIC {
            let mut ir = SiftUnPgReq::default();
            ir.i32s[0] = 0;
            ir.u64s[0] = d;
            let info = exec_op(9, ir)?;
            let jt = info.i32s[1];
            let is_scalar = (info.u32s[0] & 4) != 0;
            if !is_scalar || (jt != JBV_NUMERIC && jt != JBV_NULL) {
                *error = json_cast_error(f, d, cx)?;
            } else if jt == JBV_NULL {
                if null_cast_raises {
                    *error = json_cast_error(f, d, cx)?;
                }
            } else {
                let num_ptr = info.p[1];
                let num_datum = num_ptr as usize as u64;
                let mut fr = SiftUnPgReq::default();
                fr.i32s[0] = 3;
                fr.p[0] = num_ptr;
                let mut fv = exec_op(4, fr)?.f64s[0];
                let mut iv = 0i64;
                if sift_rs_un_numeric_f8_needs_tiebreak(fv)
                    && !sift_col_numeric_key_exact(0, num_datum as usize, &mut iv)
                {
                    let mut cr = SiftUnPgReq::default();
                    cr.i32s[0] = 4;
                    cr.u64s[0] = num_datum;
                    cr.i64s[0] = fv as i64;
                    let cmp = exec_op(4, cr)?.i32s[0];
                    fv = sift_rs_un_numeric_f8_tiebreak(fv, cmp);
                }
                put_cell(
                    cx,
                    &mut *ev.add(1),
                    *rv.r#type.add(1),
                    k,
                    fv.to_bits(),
                    false,
                )?;
            }
        } else if vread >= SAGG_V_CAST {
            let mut xr = SiftUnPgReq::default();
            xr.i32s[0] = 12;
            xr.p[0] = f;
            xr.p[1] = cx;
            xr.u64s[0] = d;
            let xout = exec_op(8, xr)?;
            if xout.u32s[0] == SAGG_JX_VALUE {
                put_cell(
                    cx,
                    &mut *ev.add(1),
                    *rv.r#type.add(1),
                    k,
                    xout.u64s[0],
                    false,
                )?;
            } else if xout.u32s[0] == SAGG_JX_RAISES || null_cast_raises {
                *error = json_cast_error(f, d, cx)?;
            }
        } else {
            if *rv.r#fn == SAGG_E_EACH {
                let mut er = SiftUnPgReq::default();
                er.i32s[0] = 11;
                er.p[0] = f;
                er.u64s[0] = d;
                let eout = exec_op(8, er)?;
                if eout.u64s[0] == 0 {
                    return Ok(());
                }
                d = eout.u64s[1];
            }
            let cstr = text_datum_to_cstr(d)?;
            put_cstr_cast(f, rv, 1, k, cx, ev, cstr, error)?;
        }
        Ok(())
    }
}

pub(crate) unsafe fn recfn_values_inner(
    f: *mut c_void,
    keep: *const u64,
    cx: *mut c_void,
    ev: *mut CSiftVec,
    n: u32,
    late: *mut *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: valid pointers.
    unsafe {
        let rv = recfn_view(f)?;
        let fn_kind = *rv.r#fn;
        if fn_kind < SAGG_E_MEMBERS || (fn_kind >= SAGG_E_EACH && *rv.vread == SAGG_V_NONE) {
            return Ok(());
        }
        let (_, _, _, _, null_cast_raises) = pg_globals()?;
        let jbv_sz = if fn_kind == SAGG_E_MEMBERS {
            let mut r = SiftUnPgReq::default();
            r.i32s[0] = 7;
            exec_op(9, r)?.u64s[0] as usize
        } else {
            0
        };
        let old = mcxt_switch(cx)?;
        let res = (|| -> Result<(), SiftError> {
            for k in 0..n {
                if !keep.is_null() && ((*keep.add((k >> 6) as usize) >> (k & 63)) & 1) == 0 {
                    continue;
                }
                let err_slot = &mut *late.add(k as usize);
                if fn_kind == SAGG_E_MEMBERS {
                    member_casts(f, &rv, jbv_sz, k, cx, ev, err_slot)?;
                } else {
                    each_value(f, &rv, null_cast_raises, k, cx, ev, err_slot)?;
                }
            }
            Ok(())
        })();
        let _ = mcxt_switch(old);
        res
    }
}

/// Exported C-ABI replacement for `sift_agg_recfn_values`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_recfn_values(
    f: *mut c_void,
    keep: *const u64,
    cx: *mut c_void,
    ev: *mut CSiftVec,
    n: u32,
    late: *mut *mut c_void,
) {
    pg_call(|| {
        // SAFETY: valid pointers.
        unsafe { recfn_values_inner(f, keep, cx, ev, n, late) }
    });
}
