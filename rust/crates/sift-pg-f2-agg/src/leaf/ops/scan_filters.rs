use crate::consts::{F_JSONB_ARRAY_LENGTH, SAGG_JX_VALUE};
use crate::scan::fill::pg_scan::CF2ScanRelMeta;
use crate::scan::fill::{CAggCol, CAggMember, CAggScan};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{
    node_view, pg_list_len, pg_list_nth, pg_mcxt_alloc, pg_mcxt_switch,
};
pub(crate) unsafe fn sift_pg_scan_rel_meta(
    rel: *mut HostRel,
    is_table: bool,
    out: &mut CF2ScanRelMeta,
    err: *mut SiftErrBuf,
) -> bool {
    *out = CF2ScanRelMeta::default();
    let mut rm = leaf::primitives::RelationGetDescr::new(rel.cast());
    if unsafe { rm.call(err) } != SiftStatus::Ok {
        return false;
    }
    let mut sm = leaf::primitives::F2StoreOpen::new(rel.cast(), is_table);
    if unsafe { sm.call(err) } != SiftStatus::Ok {
        return false;
    }
    *out = CF2ScanRelMeta {
        schema: sm.arg1.cast(),
        first: sm.arg2.cast(),
        store: if is_table {
            sm.arg3.cast()
        } else {
            ptr::null_mut()
        },
        f2rel: if is_table { ptr::null() } else { sm.arg3 },
        desc: rm.arg1.cast(),
        relid: rm.oid0,
        indrelid: if is_table { 0 } else { rm.oid2 },
        locator: CRelFileLocator {
            spc_oid: rm.oid3,
            db_oid: rm.oid4,
            rel_number: rm.oid5,
        },
        schema_hash: sm.oid0,
        ncols: sm.index0,
        is_table,
        timed: sm.flag1,
        headerless: is_table && sm.flag2,
    };
    true
}
pub(crate) unsafe fn sift_pg_sf_quals_read(s: *const CAggScan, c: *const CAggCol) -> bool {
    let a = unsafe {
        leaf::preaggregate::AggMemberVatt::new(s.cast_mut().cast(), c.cast_mut().cast()).query()
    };
    a.flag0
}
pub(crate) unsafe fn sift_pg_sf_bind_gates(
    s: &mut CAggScan,
    any_only: bool,
    err: &mut SiftErrBuf,
) -> bool {
    let sr = &mut *s;
    let mut a9 = leaf::preaggregate::AggSpecNvec::new(
        9,
        ptr::null_mut(),
        ptr::null_mut::<u8>().cast::<u8>().cast(),
        sr.spec.cast_mut().cast(),
    );
    unsafe { a9.call(err) };
    let nflt = a9.index1 as usize;
    let cl_sz = a9.value0 as usize;
    let flt_list = a9.arg1;
    let arr = unsafe { pg_mcxt_alloc(ptr::null_mut(), nflt.max(1) * cl_sz, 0, false, err) };
    if arr.is_null() {
        return false;
    }
    sr.gate_clause = arr.cast();
    for f in 0..nflt {
        let mut ba = leaf::preaggregate::AggClauseBind::new(
            unsafe { (pg_list_nth(flt_list.cast(), f as c_int)).cast() },
            sr.spec.cast_mut().cast(),
            (unsafe { arr.cast::<u8>().add(f * cl_sz) }).cast(),
        );
        if unsafe { ba.call(err) } != SiftStatus::Ok {
            return false;
        }
        if !ba.flag0 {
            if any_only {
                let mut inv = leaf::primitives::SiftInvariant::default();
                inv.arg0 = c"FILTER clause of aggregate scan is not compiled"
                    .as_ptr()
                    .cast_mut()
                    .cast();
                unsafe { inv.call(err) };
            }
            sr.gate_clause = ptr::null_mut();
            return false;
        }
    }
    true
}
pub(crate) fn sift_pg_sf_stat_op(kind: c_int, id: c_int, n: u64, mask: c_int) {
    unsafe {
        match kind {
            0 => leaf::primitives::sift_el_add(n, id, ptr::null_mut()),
            1 => leaf::primitives::sift_testing(mask, ptr::null_mut()),
            _ => leaf::primitives::stat_add(n, id, ptr::null_mut()),
        }
    };
}
pub(crate) unsafe fn sift_pg_sf_batch_op(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *const c_void,
    n: c_int,
    err: &mut SiftErrBuf,
) -> bool {
    let mut matched = false;
    let status = unsafe {
        match op {
            0 => leaf::preaggregate::agg_bq_filter(a0, b0, err),
            1 => leaf::preaggregate::agg_derived_eval(a0, b0, err),
            2 => leaf::preaggregate::agg_refuse_nan(a0, b0, err),
            3 => leaf::preaggregate::load_leaves(a0, b0, c0.cast_mut().cast(), n, err),
            4 => leaf::preaggregate::load_elems(a0, b0, c0.cast_mut(), n, err),
            _ => leaf::preaggregate::leaf_zone(a0, b0, c0.cast_mut().cast(), n, &mut matched, err),
        }
    };
    status == SiftStatus::Ok && (op != 5 || matched)
}
pub(crate) struct SiftPgSfJsonOpArgs<'a0> {
    pub(crate) fval: f64,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) i_out: *mut i64,
    pub(crate) f_out: *mut f64,
    pub(crate) s_out: *mut CSiftStrView,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
impl<'a0> SiftPgSfJsonOpArgs<'a0> {
    #[inline(always)]
    pub(crate) fn new(
        fval: f64,
        cx: *mut HostMemCtx,
        i_out: *mut i64,
        f_out: *mut f64,
        s_out: *mut CSiftStrView,
        err: &'a0 mut SiftErrBuf,
    ) -> Self {
        Self {
            fval,
            cx,
            i_out,
            f_out,
            s_out,
            err,
        }
    }
}

pub(crate) unsafe fn sift_pg_sf_json_op(
    op: c_int,
    typid: u32,
    jcast: bool,
    cls: u32,
    pay: *const c_char,
    plen: u32,
    SiftPgSfJsonOpArgs {
        fval,
        cx,
        i_out,
        f_out,
        s_out,
        err,
    }: SiftPgSfJsonOpArgs<'_>,
) -> c_int {
    let mut a = leaf::preaggregate::ShredHeldInt::default();
    match op {
        0 => {
            let old = unsafe { pg_mcxt_switch(cx) };
            a.arg0 = pay.cast_mut().cast();
            a.oid1 = plen;
            let st = unsafe { a.call(err) };
            unsafe { pg_mcxt_switch(old) };
            if st == SiftStatus::Ok && a.flag0 {
                unsafe { *i_out = a.number0 };
                1
            } else {
                0
            }
        }
        1 | 2 => {
            let mut text = ptr::null_mut();
            let mut length = 0;
            let mut kind = 0;
            let mut integer = 0;
            let mut number = fval;
            let class = if op == 1 && typid == TEXTOID {
                SAGG_C_TEXT as c_int
            } else {
                cls as c_int
            };
            let status = unsafe {
                if op == 1 {
                    leaf::custom_scan::agg_json_exception_read(
                        pay.cast_mut().cast(),
                        cx.cast(),
                        &mut text,
                        &mut integer,
                        typid,
                        plen,
                        &mut length,
                        &mut kind,
                        class,
                        jcast,
                        &mut number,
                        err,
                    )
                } else {
                    leaf::custom_scan::agg_json_float_int(&mut integer, typid, &mut kind, fval, err)
                }
            };
            if status != SiftStatus::Ok {
                return 0;
            }
            if kind == SAGG_JX_VALUE {
                if op == 1 && (cls == SAGG_C_TEXT || typid == TEXTOID) {
                    unsafe {
                        *s_out = sift_pg_agg_exec::expr_str::sift_vx_strview(text.cast(), length);
                    }
                } else if cls == SAGG_C_F64 {
                    unsafe { *f_out = number };
                } else {
                    unsafe { *i_out = integer };
                }
            }
            kind
        }
        3 => {
            let mut a =
                leaf::custom_scan::AggJsonArrayLength::new(plen, pay.cast_mut().cast(), cx.cast());
            if unsafe { a.call(err) } == SiftStatus::Ok && a.flag0 {
                unsafe { *i_out = a.number0 };
                1
            } else {
                0
            }
        }
        4 => {
            let mut a = leaf::custom_scan::AggJsonExceptionRaise::new(
                typid,
                plen,
                jcast,
                pay.cast_mut().cast(),
                cx.cast(),
            );
            unsafe { a.call(err) };
            0
        }
        5 => {
            let mut a = leaf::custom_scan::AggJsonArrayLengthRaise::new(
                plen,
                pay.cast_mut().cast(),
                cx.cast(),
            );
            unsafe { a.call(err) };
            0
        }
        _ => {
            let mut a = leaf::preaggregate::AggJsonFloatIntRaise::new(typid, fval);
            unsafe { a.call(err) };
            0
        }
    }
}
pub(crate) unsafe fn sift_pg_mem_init_info(
    s: &CAggScan,
    c: &CSiftAggCol,
    m: &mut CAggMember,
    err: *mut SiftErrBuf,
) -> bool {
    let (sr, cr, mr) = (s, c, &mut *m);
    let mut mp =
        leaf::preaggregate::AggMemberPath::new(i32::from(cr.jmember), sr.spec.cast_mut().cast());
    if unsafe { mp.call(err) } != SiftStatus::Ok {
        return false;
    }
    let path = mp.arg0;
    let mut nm = leaf::preaggregate::AggMemberNumericMatch::new(
        i32::from(cr.jmember),
        sr.spec.cast_mut().cast(),
    );
    unsafe { nm.call(err) };
    mr.path = path.cast();
    mr.doc_att = if sr.is_table {
        cr.attno as i16
    } else {
        let mut ik = leaf::primitives::RdIndex::new(i32::from(cr.attno), sr.host.cast());
        unsafe { ik.call(err) };
        ik.index1 as i16
    };
    if !mr.length {
        let plen = unsafe { pg_list_len(path.cast()) };
        let mut sv =
            leaf::primitives::StrVal::new(unsafe { pg_list_nth(path.cast(), plen - 1).cast() });
        unsafe { sv.call(err) };
        let name: *const c_char = sv.arg0.cast();
        mr.name = name;
        mr.len = unsafe { CStr::from_ptr(name).to_bytes().len() as u32 };
        mr.numeric_match = nm.arg0.cast();
        if cr.typid == BOOLOID && !cr.jsonb_cast && nm.arg0.is_null() {
            let mut ct = sift_pg_base::req!(leaf::primitives::CstringToText; flag0: true, arg0: name.cast_mut().cast());
            if unsafe { ct.call(err) } != SiftStatus::Ok {
                return false;
            }
            mr.key_datum = core::ptr::with_exposed_provenance_mut(ct.value0 as usize);
        }
    }
    true
}
pub(crate) unsafe fn sift_pg_mem_fetch_jsonb(
    vet: *mut c_void,
    batch_cx: *mut HostMemCtx,
    att: i16,
    tid: u64,
    need_fetch: bool,
    isnull_out: &mut bool,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    if need_fetch {
        let mut ft = leaf::preaggregate::AggVetFetch::new(tid, vet.cast());
        if unsafe { ft.call(err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        if !ft.flag0 {
            let mut inv = leaf::primitives::SiftInvariant::default();
            inv.arg0 = c"kept aggregate row missing on member read"
                .as_ptr()
                .cast_mut()
                .cast();
            unsafe { inv.call(err) };
            return ptr::null_mut();
        }
    }
    let slot = unsafe { *(vet.cast::<*mut c_void>().add(3)) };
    let mut ga = leaf::custom_scan::SlotGetattr::new(i32::from(att), slot.cast());
    if unsafe { ga.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    *isnull_out = ga.flag0;
    if ga.flag0 {
        return ptr::null_mut();
    }
    let old = unsafe { pg_mcxt_switch(batch_cx) };
    let mut jb = leaf::primitives::DatumGetJsonbP::new(7, ga.value0);
    let st = unsafe { jb.call(err) };
    unsafe { pg_mcxt_switch(old) };
    if st != SiftStatus::Ok {
        return ptr::null_mut();
    }
    jb.arg0.cast()
}
pub(crate) struct SiftPgMemJbOpArgs {
    pub(crate) i_out: *mut i64,
    pub(crate) pay_out: *mut *const c_char,
    pub(crate) plen_out: *mut u32,
    pub(crate) expr_out: *mut *mut c_void,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_mem_jb_op(
    op: c_int,
    jb: *mut c_void,
    c: *const CAggCol,
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
    SiftPgMemJbOpArgs {
        i_out,
        pay_out,
        plen_out,
        expr_out,
        err,
    }: SiftPgMemJbOpArgs,
) -> bool {
    let singleton = |item| {
        let mut list = leaf::primitives::ListMake1::new(1, item, ptr::null_mut());
        (unsafe { list.call(err) } == SiftStatus::Ok).then_some(list.arg0)
    };
    match op {
        0 => {
            let mut a = leaf::primitives::DatumGetBool337::default();
            let mem = unsafe { &*(*c).member };
            a.arg0 = jb.cast();
            a.arg1 = mem.key_datum.cast();
            unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
        }
        1 => {
            let mut a = leaf::primitives::NumericInt8::default();
            let cr = unsafe { &*c };
            let mem = unsafe { &*cr.member };
            if cr.jsonb_cast
                || (cr.typid != INT2OID && cr.typid != INT4OID && cr.typid != INT8OID)
                || unsafe { pg_list_len(mem.path.cast()) } != 1
            {
                return false;
            }
            a.oid1 = mem.len;
            a.arg0 = jb.cast();
            a.arg1 = mem.name.cast_mut().cast();
            if unsafe { a.call(err) } != SiftStatus::Ok || !a.flag0 {
                return false;
            }
            let v = a.number0;
            unsafe { *i_out = v };
            cr.typid == INT8OID
                || (if cr.typid == INT4OID {
                    (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&v)
                } else {
                    (i64::from(i16::MIN)..=i64::from(i16::MAX)).contains(&v)
                })
        }
        2 => {
            let mut a = leaf::custom_scan::AggJsonPayloadMember::default();
            let path = if !c.is_null() {
                unsafe { (*(*c).member).path }
            } else {
                let mut ms = leaf::primitives::MakeString {
                    arg0: (unsafe { *pay_out }.cast_mut()).cast(),
                    ..Default::default()
                };
                if unsafe { ms.call(err) } != SiftStatus::Ok {
                    return false;
                }
                let Some(path) = singleton(ms.arg0.cast()) else {
                    return false;
                };
                path.cast()
            };
            a.oid1 = plen;
            a.arg0 = pay.cast_mut().cast();
            a.arg1 = path.cast();
            a.arg2 = cx.cast();
            if unsafe { a.call(err) } != SiftStatus::Ok || !a.flag0 {
                return false;
            }
            unsafe {
                *pay_out = a.arg3.cast();
                *plen_out = a.oid2;
            }
            true
        }
        3 => {
            let mut a = leaf::primitives::DatumGetJsonbP337::default();
            let old = unsafe { pg_mcxt_switch(cx) };
            a.oid0 = 7;
            a.flag0 = unsafe { *i_out } != 0;
            let st = unsafe { a.call(err) };
            unsafe { pg_mcxt_switch(old) };
            if st != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *pay_out = a.arg0.cast();
                *plen_out = a.oid0;
            }
            true
        }
        4 => {
            let cp = unsafe { pg_mcxt_alloc(cx, plen as usize, 0, false, err) };
            if cp.is_null() {
                return false;
            }
            unsafe { ptr::copy_nonoverlapping(pay.cast::<u8>(), cp.cast::<u8>(), plen as usize) };
            let mut mc = sift_pg_base::req!(leaf::primitives::MakeConst; oid1: JSONBOID, index0: -1, index1: -1, value0: cp as usize as u64);
            if unsafe { mc.call(err) } != SiftStatus::Ok {
                return false;
            }
            let Some(args) = singleton(mc.arg0.cast()) else {
                return false;
            };
            let mut mf =
                leaf::primitives::MakeFuncExpr::new(F_JSONB_ARRAY_LENGTH, INT4OID, args.cast());
            if unsafe { mf.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *expr_out = mf.arg0.cast() };
            true
        }
        6 => {
            let nm = unsafe { (*(*c).member).numeric_match };
            let nu = unsafe { node_view(nm.cast_mut().cast(), false) };
            unsafe { *i_out = nu.value as i64 };
            true
        }
        _ => {
            let mut a = leaf::preaggregate::ArrayLayoutFromLengths::default();
            let old = unsafe { pg_mcxt_switch(cx) };
            a.oid1 = plen;
            a.arg0 = pay.cast_mut().cast();
            a.arg1 = unsafe { *pay_out }.cast_mut().cast();
            a.arg2 = expr_out.cast();
            let st = unsafe { a.call(err) };
            unsafe { pg_mcxt_switch(old) };
            st == SiftStatus::Ok
        }
    }
}
pub(crate) struct SiftPgSfltPipeOpArgs<'a0> {
    pub(crate) op: c_int,
    pub(crate) p: *mut sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggPipe,
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *const c_void,
    pub(crate) cb_i: *const c_void,
    pub(crate) cb_e: *const c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_sflt_pipe_op(
    SiftPgSfltPipeOpArgs {
        op,
        p,
        a0,
        b0,
        c0,
        cb_i,
        cb_e,
        err,
    }: SiftPgSfltPipeOpArgs<'_>,
) -> *mut c_void {
    match op {
        0..=2 => {
            let mut result = p;
            let mut count = 0;
            let status = unsafe {
                match op {
                    0 => leaf::preaggregate::agg_pipe_filter_raising(
                        (&raw mut result).cast(),
                        a0,
                        cb_i.cast_mut(),
                        err,
                    ),
                    1 => leaf::preaggregate::agg_pipe_run_gated(
                        p.cast(),
                        a0.cast(),
                        b0,
                        c0.cast_mut(),
                        err,
                    ),
                    _ => leaf::preaggregate::star_probe(p.cast(), a0, b0.cast(), &mut count, err),
                }
            };
            if status != SiftStatus::Ok {
                return ptr::null_mut();
            }
            if op == 2 {
                core::ptr::with_exposed_provenance_mut(count as usize)
            } else {
                result.cast()
            }
        }
        3 => {
            let pp = unsafe { &*p };
            let jexpr = unsafe { (*(*pp.spec).ext).jexpr };
            let nj = unsafe { pg_list_len(jexpr.cast()) };
            for i in 0..nj {
                let je = unsafe { pg_list_nth(jexpr.cast(), i) };
                let mut vc = leaf::primitives::PullVarClause::new(je.cast());
                if unsafe { vc.call(err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                let nv = unsafe { pg_list_len(vc.arg0.cast()) };
                let mut hit = false;
                for vi in 0..nv {
                    let nu = unsafe { node_view(pg_list_nth(vc.arg0.cast(), vi).cast(), false) };
                    let att = nu.attno;
                    if att > 0 {
                        let mut chk = leaf::preaggregate::LeafBLateJexprMut::new(
                            pp.rslot[(att - 1) as usize],
                            true,
                            ptr::null_mut::<u8>().cast::<u8>().cast(),
                            cb_i.cast_mut(),
                            ptr::null_mut(),
                            c0.cast_mut(),
                        );
                        if unsafe { chk.call(err) } == SiftStatus::Ok && chk.index1 >= 0 {
                            hit = true;
                            break;
                        }
                    }
                }
                if hit {
                    let old = unsafe { pg_mcxt_switch(b0.cast()) };
                    let mut mt = sift_pg_base::req!(leaf::preaggregate::LeafBLateJexprMut; arg0: je.cast(), arg1: cb_i.cast_mut(), arg2: cb_e.cast_mut(), arg3: c0.cast_mut(), arg4: pp.rslot.as_ptr().cast_mut().cast());
                    let st = unsafe { mt.call(err) };
                    unsafe { pg_mcxt_switch(old) };
                    if st != SiftStatus::Ok {
                        return ptr::null_mut();
                    }
                    let mut ev = leaf::preaggregate::AggPipeEvalExpr::new(
                        p.cast(),
                        a0.cast(),
                        mt.arg0.cast(),
                    );
                    let _ = unsafe { ev.call(err) };
                }
            }
            ptr::null_mut()
        }
        _ => {
            let node = if !b0.is_null() {
                let mut m2 = leaf::primitives::ListMake1::new(2, a0.cast(), b0);
                if unsafe { m2.call(err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                m2.arg0
            } else {
                a0.cast()
            };
            let mut vc = leaf::primitives::PullVarClause::new(node.cast());
            if unsafe { vc.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let vars = vc.arg0;
            let cap = p as usize as c_int;
            let out = c0.cast_mut().cast::<c_int>();
            let len = unsafe { pg_list_len(vars.cast()) };
            let mut n = 0i32;
            for i in 0..len {
                if n >= cap {
                    break;
                }
                let nu = unsafe { node_view(pg_list_nth(vars.cast(), i).cast(), false) };
                unsafe { *out.add(n as usize) = nu.attno };
                n += 1;
            }
            core::ptr::with_exposed_provenance_mut(n as usize)
        }
    }
}
