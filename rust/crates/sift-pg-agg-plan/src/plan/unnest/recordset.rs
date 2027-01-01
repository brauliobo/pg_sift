use crate::hooks::{
    SiftRsUnRecfnLayoutArgs, agg_class_of_oid, make_strview, sift_agg_elem_fn_oid, sift_agg_elem_late,
    sift_col_numeric_key_exact, sift_gather_width, sift_rs_un_numeric_f8_needs_tiebreak,
    sift_rs_un_numeric_f8_tiebreak, sift_rs_un_recfn_cast_fn, sift_rs_un_recfn_col_type, sift_rs_un_recfn_layout,
};
use crate::pg::NodeOpt;
use crate::plan::abi::unnest::{
    F_JSONB_ARRAY_ELEMENTS, JBV_BINARY, JBV_BOOL, JBV_NULL, JBV_NUMERIC, JBV_STRING, MCXT_ALLOC_ZERO, SAGG_E_MEMBERS,
    SAGG_JX_RAISES, SAGG_JX_VALUE, SAGG_V_CAST, SAGG_V_NONE, SAGG_V_NUMBER, SAGG_V_NUMERIC, SAGG_V_RAW, SAGG_V_TEXT,
    SIFT_ELEM_KIND_JNULL, SIFT_ELEM_KIND_VALUE, SIFT_VEC_ALIGN, SIFT_VEC_PAD, WJB_ELEM, elem_ord_slot,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::{DEFAULT_COLLATION_OID, F_JSONB_EXTRACT_PATH_TEXT, SAGG_E_EACH};
use crate::plan::unnest::host::{
    alloc_if, check_stack_and_interrupts, get_typlenbyvalalign, mcxt_alloc, mcxt_alloc_aligned, mcxt_pfree,
    node_inspect, pg_globals, requests, text_datum_to_cstr,
};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{SAGG_C_TEXT, SVEC_DATUM};
use sift_abi::pg::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NUMERICOID, TEXTOID, VARCHAROID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggXElem;
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
#[derive(Copy, Clone, Debug)]
pub struct RecFnView {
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
    pub member: *mut *mut PgNode,
    pub mkey: *mut *const c_char,
    pub mkeylen: *mut c_int,
    pub has_late: *mut bool,
    pub need_val: *mut bool,
    pub jb: *mut *mut PgNode,
    pub jit: *mut *mut PgNode,
    pub jrem: *mut u32,
    pub elem_jbv: *mut *mut PgNode,
    pub val: *mut *mut u64,
    pub val_null: *mut *mut bool,
    pub key: *mut *mut u64,
    pub desc: *mut sift_abi::PgTupleDesc,
}
pub fn recfn_view(f: NodeOpt<'_>) -> Result<RecFnView, SiftError> {
    let mut ptrs = [ptr::null_mut::<u8>(); 23];
    let mut r = requests::RecordFunction::default();
    r.i32s[0] = 13;
    r.arg0 = f.as_ptr();
    r.arg1 = ptrs.as_mut_ptr().cast();
    r.execute()?;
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
        desc: ptrs[22].cast(),
    })
}
fn td_init_entry(
    f: NodeOpt<'_>,
    attno: i32,
    name: Option<&core::ffi::CStr>,
    typid: u32,
    coll: u32,
) -> Result<(), SiftError> {
    let mut r = requests::RecordFunction::default();
    r.i32s[0] = 1;
    r.i32s[1] = attno;
    r.arg0 = f.as_ptr();
    r.arg1 = name.map_or(ptr::null_mut(), |n| n.as_ptr().cast_mut().cast());
    r.u32s[0] = typid;
    r.u32s[1] = coll;
    r.execute()?;
    Ok(())
}
pub unsafe extern "C" fn sift_agg_recfn_new(
    cx: *mut sift_abi::HostMemCtx,
    e_ptr: *const CSiftAggXElem,
    names: *const sift_abi::PgList,
) -> *mut sift_abi::handles::SiftAggRecFn {
    pg_call_ret(ptr::null_mut(), || unsafe {
        let e = &*e_ptr;
        McxtRef::from_raw(cx)
            .switch(|| -> Result<*mut PgNode, SiftError> {
                let ord_slot = elem_ord_slot(e);
                let mut kind_slot: c_int = -1;
                let mut desc_natts: c_int = 0;
                let mut has_late = false;
                sift_rs_un_recfn_layout(SiftRsUnRecfnLayoutArgs {
                    fn_kind: e.r#fn,
                    ncols: e.ncols,
                    ord_slot,
                    col_types: &e.col_type[..e.ncols as usize],
                    col_kinds: &e.col_kind[..e.ncols as usize],
                    kind_slot_out: &mut kind_slot,
                    desc_natts_out: &mut desc_natts,
                    has_late_out: &mut has_late,
                });
                let mut ar = requests::RecordFunction::default();
                ar.i32s[0] = 0;
                ar.i32s[1] = desc_natts;
                let f = ar.execute()?.arg0;
                let rv = recfn_view(PgRef::from_raw(f))?;
                *rv.ncols = e.ncols;
                *rv.ord_slot = ord_slot;
                *rv.kind_slot = kind_slot;
                *rv.r#fn = e.r#fn;
                *rv.vread = e.vread;
                *rv.has_late = has_late;
                if e.r#fn >= SAGG_E_EACH {
                    td_init_entry(PgRef::from_raw(f), 1, Some(c"key"), TEXTOID, 0)?;
                    td_init_entry(
                        PgRef::from_raw(f),
                        2,
                        Some(c"value"),
                        if e.r#fn == SAGG_E_EACH { JSONBOID } else { TEXTOID },
                        0,
                    )?;
                }
                if e.r#fn == SAGG_E_MEMBERS {
                    td_init_entry(PgRef::from_raw(f), 1, Some(c"value"), JSONBOID, 0)?;
                }
                let (mut c, mut dc) = (0, 0);
                for item in crate::plan::unnest::host::list_ptrs(names.cast()) {
                    let s = node_inspect(item)?.cstr;
                    if c == ord_slot {
                        c += 1;
                        continue;
                    }
                    if e.r#fn == SAGG_E_MEMBERS {
                        let slen = sift_pg_base::cstr::cstr_bytes(s).len() as i32;
                        let mut tr = requests::Datum::default();
                        tr.i32s[0] = 3;
                        tr.i32s[1] = slen;
                        tr.arg0 = s as *mut PgNode;
                        let txt = tr.execute()?.arg0;
                        crate::guard::opt_slice_mut(rv.member, e.ncols as usize)[c as usize] = txt;
                        let mut dr = requests::Datum::default();
                        dr.i32s[0] = 5;
                        dr.u64s[0] = (txt) as usize as u64;
                        let det = dr.execute()?;
                        crate::guard::opt_slice_mut(rv.mkey, e.ncols as usize)[c as usize] = det.arg0.cast();
                        crate::guard::opt_slice_mut(rv.mkeylen, e.ncols as usize)[c as usize] = det.u32s[0] as c_int;
                    } else {
                        let typ = if e.col_kind[c as usize] { JSONBOID } else { e.col_type[c as usize] };
                        let coll = if agg_class_of_oid(e.col_type[c as usize]) == SAGG_C_TEXT {
                            DEFAULT_COLLATION_OID
                        } else {
                            0
                        };
                        td_init_entry(
                            PgRef::from_raw(f),
                            dc + 1,
                            (!s.is_null()).then(|| core::ffi::CStr::from_ptr(s)),
                            typ,
                            coll,
                        )?;
                        dc += 1;
                    }
                    c += 1;
                }
                for ci in 0..e.ncols as usize {
                    let t = e.col_type[ci];
                    crate::guard::opt_slice_mut(rv.r#type, e.ncols as usize)[ci] = t;
                    if t != 0 {
                        let (len, bv, _) = get_typlenbyvalalign(t)?;
                        crate::guard::opt_slice_mut(rv.typlen, e.ncols as usize)[ci] = len;
                        crate::guard::opt_slice_mut(rv.typbyval, e.ncols as usize)[ci] = bv;
                    }
                    crate::guard::opt_slice_mut(rv.present, e.ncols as usize)[ci] = e.col_kind[ci];
                    if sift_agg_elem_late(e, ci as c_int) {
                        let mut ir = requests::RecordFunction::default();
                        ir.i32s[0] = 2;
                        ir.i32s[1] = ci as i32;
                        ir.u32s[0] = t;
                        ir.arg0 = f;
                        ir.execute()?;
                    }
                }
                let mut fr = requests::RecordFunction::default();
                fr.i32s[0] = 3;
                fr.arg0 = f;
                if e.r#fn >= SAGG_E_EACH {
                    fr.u32s[0] = if e.vread >= SAGG_V_CAST {
                        sift_rs_un_recfn_cast_fn(e.vread, e.col_type[1])
                    } else {
                        F_JSONB_EXTRACT_PATH_TEXT
                    };
                    fr.i32s[1] = i32::from(e.r#fn == SAGG_E_EACH && e.vread == SAGG_V_TEXT);
                }
                fr.u32s[1] =
                    if e.r#fn == SAGG_E_MEMBERS { F_JSONB_ARRAY_ELEMENTS } else { sift_agg_elem_fn_oid(e.r#fn) };
                fr.execute()?;
                Ok(f)
            })
            .map(|p| p.cast())
    })
}
unsafe fn put_cell(
    cx: McxtRef<'_>,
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
    unsafe {
        crate::guard::opt_slice_mut(v.valid_mut_ptr(), (ku >> 6) + 1)[ku >> 6] |= 1u64 << (ku & 63);
        match typid {
            TEXTOID | VARCHAROID => {
                let mut dr = requests::Datum::default();
                dr.i32s[0] = 5;
                dr.u64s[0] = d;
                let det = dr.execute()?;
                let len = det.u32s[0] as usize;
                let copy = mcxt_alloc(Some(cx), len.max(1), false)?.cast::<u8>();
                if len > 0 {
                    sift_pg_base::guard::copy_opt(det.arg0.cast::<u8>(), copy, len);
                }
                crate::guard::opt_slice_mut::<CSiftStrView>(v.data_mut_ptr().cast(), ku + 1)[ku] =
                    make_strview(crate::guard::opt_slice(copy, len));
            }
            NUMERICOID => ptr::write_unaligned(v.data_mut_ptr().cast::<u64>().add(ku), d),
            FLOAT8OID => ptr::write_unaligned(v.data_mut_ptr().cast::<f64>().add(ku), f64::from_bits(d)),
            FLOAT4OID => {
                let mut fr = requests::Datum::default();
                fr.i32s[0] = 8;
                fr.u64s[0] = d;
                ptr::write_unaligned(v.data_mut_ptr().cast::<f64>().add(ku), fr.execute()?.f64s[0]);
            }
            BOOLOID => ptr::write_unaligned(v.data_mut_ptr().cast::<i64>().add(ku), i64::from((d & 0xff) != 0)),
            INT2OID => ptr::write_unaligned(v.data_mut_ptr().cast::<i64>().add(ku), i64::from(d as i16)),
            INT4OID => ptr::write_unaligned(v.data_mut_ptr().cast::<i64>().add(ku), i64::from(d as i32)),
            _ => ptr::write_unaligned(v.data_mut_ptr().cast::<i64>().add(ku), d as i64),
        }
        Ok(())
    }
}
pub fn json_type_inner(d: u64) -> Result<i32, SiftError> {
    let mut r = requests::JsonValue::default();
    r.i32s[0] = 0;
    r.u64s[0] = d;
    Ok(r.execute()?.i32s[1])
}
unsafe fn recfn_open_inner(f: NodeOpt<'_>, doc: u64, cx: McxtRef<'_>, err: *mut *mut PgNode) -> Result<(), SiftError> {
    unsafe {
        let rv = recfn_view(f)?;
        *rv.ord = 0;
        *rv.jb = ptr::null_mut();
        *rv.jit = ptr::null_mut();
        *rv.jrem = 0;
        let mut r = requests::RecordFunction::default();
        r.i32s[0] = 4;
        r.i32s[1] = i32::from(*rv.r#fn == SAGG_E_MEMBERS);
        r.arg0 = f.as_ptr();
        r.arg1 = cx.as_ptr().cast();
        r.arg2 = err.cast();
        r.u64s[0] = doc;
        r.execute()?;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_agg_recfn_open(
    f: *mut sift_abi::handles::SiftAggRecFn,
    doc: u64,
    cx: *mut sift_abi::HostMemCtx,
    err: *mut *mut sift_abi::PgErrorData,
) {
    pg_call(|| unsafe { recfn_open_inner(PgRef::from_raw(f.cast()), doc, McxtRef::from_raw(cx), err.cast()) });
}
unsafe fn recfn_next_inner(f: NodeOpt<'_>, cx: McxtRef<'_>, ev: *mut CSiftVec, max: u32) -> Result<u32, SiftError> {
    check_stack_and_interrupts()?;
    unsafe {
        let rv = recfn_view(f)?;
        let fn_kind = *rv.r#fn;
        let (ncols, ord_slot, kind_slot) = (*rv.ncols as usize, *rv.ord_slot, *rv.kind_slot);
        let ev = crate::guard::opt_slice_mut(ev, ncols);
        let types = crate::guard::opt_slice(rv.r#type, ncols);
        let mut tsr = requests::RecordFunction::default();
        tsr.i32s[0] = 5;
        tsr.arg0 = f.as_ptr();
        let ts_out = tsr.execute()?;
        let ts_ptr = ts_out.arg0;
        let ts_cnt = ts_out.u64s[0];
        let room = if fn_kind == SAGG_E_MEMBERS {
            (*rv.jrem).min(max)
        } else if ts_ptr.is_null() {
            0
        } else {
            ts_cnt.min(u64::from(max)) as u32
        };
        cx.switch(|| -> Result<u32, SiftError> {
            for c in 0..ncols {
                let ct = types[c];
                let vtype = sift_rs_un_recfn_col_type(ct);
                let e = &mut ev[c];
                let w = sift_gather_width(vtype);
                let data = (mcxt_alloc_aligned(
                    Some(cx),
                    (room.max(1) as usize) * w + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    MCXT_ALLOC_ZERO,
                )?)
                .cast();
                let valid = mcxt_alloc(Some(cx), (room.div_ceil(64) as usize + 1) * size_of::<u64>(), true)?.cast();
                *e = CSiftVec::from_parts(CSiftVecParts {
                    data,
                    valid,
                    r#type: vtype,
                    all_valid: false,
                    typid: if vtype == SVEC_DATUM { ct } else { 0 },
                    typlen: if vtype == SVEC_DATUM { crate::guard::opt_slice(rv.typlen, ncols)[c] } else { 0 },
                    typbyval: vtype == SVEC_DATUM && crate::guard::opt_slice(rv.typbyval, ncols)[c],
                    ..e.parts()
                })?;
            }
            let jbv_sz = {
                let mut r = requests::JsonValue::default();
                r.i32s[0] = 7;
                r.execute()?.u64s[0] as usize
            };
            if fn_kind >= SAGG_E_MEMBERS {
                let need_vals = !(fn_kind == SAGG_E_MEMBERS && !*rv.has_late && !*rv.need_val);
                let n = room.max(1) as usize;
                *rv.val = alloc_if(cx, need_vals, n, true)?;
                *rv.val_null = alloc_if(cx, need_vals, n, true)?;
                *rv.key = alloc_if(cx, fn_kind >= SAGG_E_EACH, n, false)?;
                *rv.elem_jbv = if fn_kind == SAGG_E_MEMBERS && (*rv.has_late || *rv.need_val) {
                    mcxt_alloc(Some(cx), (room.max(1) as usize) * jbv_sz, false)?
                } else {
                    ptr::null_mut()
                };
            }
            let mut k = 0u32;
            if fn_kind == SAGG_E_MEMBERS {
                let ejbv_base = (*rv.elem_jbv).cast::<u8>();
                for idx in 0..room {
                    let dst = if !ejbv_base.is_null() {
                        ejbv_base.add((idx as usize) * jbv_sz).cast()
                    } else {
                        ptr::null_mut()
                    };
                    let mut nr = requests::JsonValue::default();
                    nr.i32s[0] = 2;
                    nr.i32s[1] = 1;
                    nr.arg0 = *rv.jit;
                    nr.arg1 = dst;
                    let nout = nr.execute()?;
                    *rv.jit = nout.arg0;
                    if nout.i32s[0] != WJB_ELEM {
                        return Err(SiftError::invariant(
                            "direct jsonb_array_elements iterator yields an element".to_owned(),
                        ));
                    }
                    *rv.ord += 1;
                    if ord_slot >= 0 {
                        put_cell(cx, &mut ev[ord_slot as usize], INT8OID, idx, *rv.ord, false)?;
                    }
                    if nout.i32s[1] == JBV_BINARY && (nout.u32s[0] & 1) != 0 {
                        let cont = nout.arg1;
                        for c in 0..ncols {
                            if c as c_int != ord_slot && types[c] == TEXTOID {
                                let mut kr = requests::JsonValue::default();
                                kr.i32s[0] = 3;
                                kr.i32s[1] = crate::guard::opt_slice(rv.mkeylen, ncols)[c];
                                kr.arg0 = cont;
                                kr.arg1 = (crate::guard::opt_slice(rv.mkey, ncols)[c]) as *mut PgNode;
                                let kout = kr.execute()?;
                                let ftype = kout.i32s[0];
                                if ftype >= 0 && ftype != JBV_NULL {
                                    let v = &mut ev[c];
                                    let ku = idx as usize;
                                    crate::guard::opt_slice_mut(v.valid_mut_ptr(), (ku >> 6) + 1)[ku >> 6] |=
                                        1u64 << (ku & 63);
                                    match ftype {
                                        JBV_STRING => {
                                            let sl = sift_pg_base::guard::opt_slice(
                                                kout.arg0.cast::<u8>(),
                                                kout.i32s[1].max(0) as usize,
                                            );
                                            crate::guard::opt_slice_mut::<CSiftStrView>(
                                                v.data_mut_ptr().cast(),
                                                ku + 1,
                                            )[ku] = make_strview(sl);
                                        }
                                        JBV_BOOL => {
                                            let b = if kout.i32s[1] != 0 {
                                                b"true".as_slice()
                                            } else {
                                                b"false".as_slice()
                                            };
                                            crate::guard::opt_slice_mut::<CSiftStrView>(
                                                v.data_mut_ptr().cast(),
                                                ku + 1,
                                            )[ku] = make_strview(b);
                                        }
                                        JBV_NUMERIC | JBV_BINARY => {
                                            let sptr = kout.arg0.cast::<c_char>();
                                            let sl = sift_pg_base::cstr::cstr_bytes(sptr);
                                            crate::guard::opt_slice_mut::<CSiftStrView>(
                                                v.data_mut_ptr().cast(),
                                                ku + 1,
                                            )[ku] = make_strview(sl);
                                            if sl.len() <= 12 {
                                                mcxt_pfree(kout.arg0.cast())?;
                                            }
                                        }
                                        _ => {
                                            crate::guard::opt_slice_mut(v.valid_mut_ptr(), (ku >> 6) + 1)[ku >> 6] &=
                                                !(1u64 << (ku & 63));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                k = room;
                *rv.jrem -= k;
                if *rv.jrem == 0 {
                    *rv.jit = ptr::null_mut();
                    *rv.jb = ptr::null_mut();
                }
            } else if !ts_ptr.is_null() {
                for idx in 0..max {
                    let mut gr = requests::RecordFunction::default();
                    gr.i32s[0] = 6;
                    gr.arg0 = f.as_ptr();
                    let gout = gr.execute()?;
                    if gout.u64s[0] == 0 {
                        break;
                    }
                    k = idx + 1;
                    let width = if fn_kind >= SAGG_E_EACH { 2 } else { ncols - usize::from(ord_slot >= 0) };
                    let vals = crate::guard::opt_slice::<u64>(gout.arg0.cast(), width);
                    let nulls = crate::guard::opt_slice(gout.arg1.cast::<bool>(), width);
                    *rv.ord += 1;
                    if ord_slot >= 0 {
                        put_cell(cx, &mut ev[ord_slot as usize], INT8OID, idx, *rv.ord, false)?;
                    }
                    if fn_kind >= SAGG_E_EACH {
                        put_cell(cx, &mut ev[0], TEXTOID, idx, vals[0], nulls[0])?;
                        let mut cr = requests::Datum::default();
                        cr.i32s[0] = 0;
                        cr.u64s[0] = vals[0];
                        cr.i32s[1] = 0;
                        cr.i32s[2] = -1;
                        crate::guard::opt_slice_mut(*rv.key, room as usize)[idx as usize] = cr.execute()?.u64s[0];
                        let vn = nulls[1];
                        crate::guard::opt_slice_mut(*rv.val_null, room as usize)[idx as usize] = vn;
                        let val = if vn {
                            0
                        } else {
                            let mut vr = requests::Datum::default();
                            vr.i32s[0] = 0;
                            vr.u64s[0] = vals[1];
                            vr.i32s[1] = 0;
                            vr.i32s[2] = -1;
                            vr.execute()?.u64s[0]
                        };
                        crate::guard::opt_slice_mut(*rv.val, room as usize)[idx as usize] = val;
                        if kind_slot >= 0 {
                            let jt = json_type_inner(val)?;
                            let kd = if jt == JBV_NULL { SIFT_ELEM_KIND_JNULL } else { SIFT_ELEM_KIND_VALUE };
                            put_cell(cx, &mut ev[kind_slot as usize], INT8OID, idx, kd as u64, false)?;
                        }
                        continue;
                    }
                    let mut dc = 0usize;
                    for c in 0..ncols {
                        if c as c_int == ord_slot {
                            continue;
                        }
                        let is_pres = crate::guard::opt_slice(rv.present, ncols)[c];
                        let val_d = if is_pres { 1u64 } else { vals[dc] };
                        let val_n = if is_pres { false } else { nulls[dc] };
                        put_cell(cx, &mut ev[c], types[c], idx, val_d, val_n)?;
                        dc += 1;
                    }
                }
            }
            let col_len = k.min(u32::from(u16::MAX)) as u16;
            for col in ev {
                *col = CSiftVec::from_parts(CSiftVecParts { len: col_len, ..col.parts() })?;
            }
            if k < max {
                let mut er = requests::RecordFunction::default();
                er.i32s[0] = 7;
                er.arg0 = f.as_ptr();
                er.execute()?;
            }
            Ok(k)
        })
    }
}
pub unsafe extern "C" fn sift_agg_recfn_next(
    f: *mut sift_abi::handles::SiftAggRecFn,
    cx: *mut sift_abi::HostMemCtx,
    ev: *mut CSiftVec,
    max: u32,
) -> u32 {
    pg_call_ret(0, || unsafe { recfn_next_inner(PgRef::from_raw(f.cast()), McxtRef::from_raw(cx), ev, max) })
}
pub unsafe extern "C" fn sift_agg_recfn_call(
    f: *mut sift_abi::handles::SiftAggRecFn,
    doc: u64,
    cx: *mut sift_abi::HostMemCtx,
    ev: *mut CSiftVec,
    err: *mut *mut sift_abi::PgErrorData,
) -> u32 {
    pg_call_ret(0, || unsafe {
        recfn_open_inner(PgRef::from_raw(f.cast()), doc, McxtRef::from_raw(cx), err.cast())?;
        let rv = recfn_view(PgRef::from_raw(f.cast()))?;
        let max = if *rv.r#fn == SAGG_E_MEMBERS {
            *rv.jrem
        } else {
            let mut tsr = requests::RecordFunction::default();
            tsr.i32s[0] = 5;
            tsr.arg0 = f.cast();
            let out = tsr.execute()?;
            if out.arg0.is_null() { 0 } else { out.u64s[0] as u32 + 1 }
        };
        recfn_next_inner(PgRef::from_raw(f.cast()), McxtRef::from_raw(cx), ev, max)
    })
}
pub unsafe extern "C" fn sift_agg_recfn_free(f: *mut sift_abi::handles::SiftAggRecFn) {
    pg_call(|| unsafe {
        let rv = recfn_view(PgRef::from_raw(f.cast()))?;
        *rv.jb = ptr::null_mut();
        *rv.jit = ptr::null_mut();
        *rv.jrem = 0;
        let mut r = requests::RecordFunction::default();
        r.i32s[0] = 8;
        r.arg0 = f.cast();
        r.execute()?;
        Ok(())
    });
}
fn json_cast_error(
    f: *mut sift_abi::handles::SiftAggRecFn,
    value: u64,
    cx: McxtRef<'_>,
) -> Result<*mut sift_abi::PgErrorData, SiftError> {
    let mut r = requests::RecordFunction::default();
    r.i32s[0] = 9;
    r.arg0 = f.cast();
    r.arg1 = cx.as_ptr().cast();
    r.u64s[0] = value;
    Ok(r.execute()?.arg0.cast())
}
unsafe fn put_cstr_cast(
    f: NodeOpt<'_>,
    rv: &RecFnView,
    c: usize,
    k: u32,
    cx: McxtRef<'_>,
    ev: &mut [CSiftVec],
    cstr: &core::ffi::CStr,
    error: &mut *mut PgNode,
) -> Result<(), SiftError> {
    let mut r = requests::RecordFunction::default();
    r.i32s[0] = 10;
    r.i32s[1] = c as i32;
    r.arg0 = f.as_ptr();
    r.arg1 = cstr.as_ptr().cast_mut().cast();
    let out = r.execute()?;
    if out.u64s[0] != 0 {
        unsafe {
            let typ = crate::guard::opt_slice(rv.r#type, ev.len())[c];
            put_cell(cx, &mut ev[c], typ, k, out.u64s[1], false)?
        };
    } else if (*error).is_null() {
        *error = out.arg0;
    }
    Ok(())
}
unsafe fn member_casts(
    f: NodeOpt<'_>,
    rv: &RecFnView,
    jbv_sz: usize,
    n: usize,
    k: u32,
    cx: McxtRef<'_>,
    ev: &mut [CSiftVec],
    error: &mut *mut PgNode,
) -> Result<(), SiftError> {
    unsafe {
        let ev_jbv: *mut u8 = if !(*rv.elem_jbv).is_null() {
            (*rv.elem_jbv).byte_add((k as usize) * jbv_sz).cast()
        } else {
            ptr::null_mut()
        };
        if !ev_jbv.is_null() {
            let mut vr = requests::JsonValue::default();
            vr.i32s[0] = 4;
            vr.arg0 = ev_jbv.cast();
            let jb_datum = vr.execute()?.u64s[0];
            let mut ir = requests::JsonValue::default();
            ir.i32s[0] = 0;
            ir.u64s[0] = jb_datum;
            let info = ir.execute()?;
            if (info.u32s[0] & 2) != 0 {
                let (cont, ncols, ord_slot) = (info.arg0, *rv.ncols as usize, *rv.ord_slot);
                for c in 0..ncols {
                    if c as c_int == ord_slot || crate::guard::opt_slice(rv.r#type, ev.len())[c] == TEXTOID {
                        continue;
                    }
                    let mut kr = requests::JsonValue::default();
                    kr.i32s[0] = 3;
                    kr.i32s[1] = crate::guard::opt_slice(rv.mkeylen, ev.len())[c];
                    kr.arg0 = cont;
                    kr.arg1 = (crate::guard::opt_slice(rv.mkey, ev.len())[c]) as *mut PgNode;
                    let kout = kr.execute()?;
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
                                    sift_pg_base::guard::copy_opt(kout.arg0.cast::<u8>(), stack.as_mut_ptr(), slen);
                                }
                                stack[slen] = 0;
                                stack.as_ptr().cast()
                            } else {
                                need_free = true;
                                let mut pr = requests::Datum::default();
                                pr.i32s[0] = 4;
                                pr.i32s[1] = slen as i32;
                                pr.arg0 = kout.arg0;
                                pr.execute()?.arg0.cast()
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
                            kout.arg0.cast()
                        }
                        _ => ptr::null(),
                    };
                    if !cstr.is_null() {
                        put_cstr_cast(f, rv, c, k, cx, ev, core::ffi::CStr::from_ptr(cstr), error)?;
                        if need_free {
                            mcxt_pfree(cstr as *mut PgNode)?;
                        }
                    }
                }
            }
            if (*rv.need_val || !(*error).is_null()) && !(*rv.val).is_null() {
                crate::guard::opt_slice_mut(*rv.val, n)[k as usize] = jb_datum;
                crate::guard::opt_slice_mut(*rv.val_null, n)[k as usize] = false;
            }
        }
        Ok(())
    }
}
unsafe fn each_value(
    f: NodeOpt<'_>,
    rv: &RecFnView,
    null_cast_raises: bool,
    n: usize,
    k: u32,
    cx: McxtRef<'_>,
    ev: &mut [CSiftVec],
    error: &mut *mut PgNode,
) -> Result<(), SiftError> {
    unsafe {
        let typ = crate::guard::opt_slice(rv.r#type, ev.len())[1];
        let mut d = crate::guard::opt_slice(*rv.val, n)[k as usize];
        let vread = *rv.vread;
        if crate::guard::opt_slice(*rv.val_null, n)[k as usize]
            || (vread == SAGG_V_NUMBER && json_type_inner(d)? != JBV_NUMERIC)
        {
            return Ok(());
        }
        if vread == SAGG_V_RAW {
            put_cell(cx, &mut ev[1], typ, k, d, false)?;
        } else if vread == SAGG_V_NUMERIC {
            let mut ir = requests::JsonValue::default();
            ir.i32s[0] = 0;
            ir.u64s[0] = d;
            let info = ir.execute()?;
            let jt = info.i32s[1];
            let is_scalar = (info.u32s[0] & 4) != 0;
            if !is_scalar || (jt != JBV_NUMERIC && jt != JBV_NULL) {
                *error = json_cast_error(f.as_ptr().cast(), d, cx)?.cast();
            } else if jt == JBV_NULL {
                if null_cast_raises {
                    *error = json_cast_error(f.as_ptr().cast(), d, cx)?.cast();
                }
            } else {
                let num_ptr = info.arg1;
                let num_datum = (num_ptr) as usize as u64;
                let mut fr = requests::Array::default();
                fr.i32s[0] = 3;
                fr.arg0 = num_ptr;
                let mut fv = fr.execute()?.f64s[0];
                if sift_rs_un_numeric_f8_needs_tiebreak(fv)
                    && sift_col_numeric_key_exact(0, num_datum as usize).is_none()
                {
                    let mut cr = requests::Array::default();
                    cr.i32s[0] = 4;
                    cr.u64s[0] = num_datum;
                    cr.i64s[0] = fv as i64;
                    let cmp = cr.execute()?.i32s[0];
                    fv = sift_rs_un_numeric_f8_tiebreak(fv, cmp);
                }
                put_cell(cx, &mut ev[1], typ, k, fv.to_bits(), false)?;
            }
        } else if vread >= SAGG_V_CAST {
            let mut xr = requests::RecordFunction::default();
            xr.i32s[0] = 12;
            xr.arg0 = f.as_ptr();
            xr.arg1 = cx.as_ptr().cast();
            xr.u64s[0] = d;
            let xout = xr.execute()?;
            if xout.u32s[0] == SAGG_JX_VALUE {
                put_cell(cx, &mut ev[1], typ, k, xout.u64s[0], false)?;
            } else if xout.u32s[0] == SAGG_JX_RAISES || null_cast_raises {
                *error = json_cast_error(f.as_ptr().cast(), d, cx)?.cast();
            }
        } else {
            if *rv.r#fn == SAGG_E_EACH {
                let mut er = requests::RecordFunction::default();
                er.i32s[0] = 11;
                er.arg0 = f.as_ptr();
                er.u64s[0] = d;
                let eout = er.execute()?;
                if eout.u64s[0] == 0 {
                    return Ok(());
                }
                d = eout.u64s[1];
            }
            let cstr = text_datum_to_cstr(d)?;
            if cstr.is_null() {
                return Err(SiftError::invariant("missing text output"));
            }
            put_cstr_cast(f, rv, 1, k, cx, ev, core::ffi::CStr::from_ptr(cstr), error)?;
        }
        Ok(())
    }
}
pub unsafe fn recfn_values_inner(
    f: NodeOpt<'_>,
    keep: Option<&[u64]>,
    cx: McxtRef<'_>,
    ev: *mut CSiftVec,
    errors: &mut [*mut PgNode],
) -> Result<(), SiftError> {
    unsafe {
        let rv = recfn_view(f)?;
        let fn_kind = *rv.r#fn;
        if fn_kind < SAGG_E_MEMBERS || (fn_kind >= SAGG_E_EACH && *rv.vread == SAGG_V_NONE) {
            return Ok(());
        }
        let (_, _, _, _, null_cast_raises) = pg_globals()?;
        let jbv_sz = if fn_kind == SAGG_E_MEMBERS {
            let mut r = requests::JsonValue::default();
            r.i32s[0] = 7;
            r.execute()?.u64s[0] as usize
        } else {
            0
        };
        cx.switch(|| -> Result<(), SiftError> {
            let ev = crate::guard::opt_slice_mut(ev, *rv.ncols as usize);
            let n = errors.len() as u32;
            for k in 0..n {
                if let Some(words) = keep
                    && ((words[(k >> 6) as usize] >> (k & 63)) & 1) == 0
                {
                    continue;
                }
                let err_slot = &mut errors[k as usize];
                if fn_kind == SAGG_E_MEMBERS {
                    member_casts(f, &rv, jbv_sz, n as usize, k, cx, ev, err_slot)?;
                } else {
                    each_value(f, &rv, null_cast_raises, n as usize, k, cx, ev, err_slot)?;
                }
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_recfn_values(
    f: *mut sift_abi::handles::SiftAggRecFn,
    keep: *const u64,
    cx: *mut sift_abi::HostMemCtx,
    ev: *mut CSiftVec,
    n: u32,
    late: *mut *mut sift_abi::PgErrorData,
) {
    pg_call(|| unsafe {
        recfn_values_inner(
            PgRef::from_raw(f.cast()),
            (!keep.is_null()).then(|| crate::guard::opt_slice(keep, n.div_ceil(64) as usize)),
            McxtRef::from_raw(cx),
            ev,
            crate::guard::opt_slice_mut(late.cast(), n as usize),
        )
    });
}
