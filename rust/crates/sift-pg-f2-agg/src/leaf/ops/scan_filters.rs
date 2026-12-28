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
use sift_pg_agg_exec::compat::execution_kernels::agg_abi;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
use sift_pg_f2_storage::storage::leaf::{
    A_FUNC_TZ_OP, A_STAT_PHASE, F2AggLeafArgs, call_a, call_b, call_c, pg_list_len, pg_list_nth,
    pg_mcxt_alloc, pg_mcxt_switch,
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
        desc: rm.arg1,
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
        ptr::null_mut::<c_void>(),
        ptr::null_mut::<c_void>(),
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
            unsafe { pg_list_nth(flt_list.cast(), f as i32) },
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
    let mut a = F2AggLeafArgs::default();
    a.w[0] = match kind {
        0 => 1,
        1 => 2,
        _ => 3,
    };
    a.s[0] = if kind == 1 { mask } else { id };
    a.u[0] = n;
    unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
}
pub(crate) unsafe fn sift_pg_sf_batch_op(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *const c_void,
    n: c_int,
    err: &mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ss_arr([op + 1, n])
        .ptrs((a0, b0, c0.cast_mut()));
    let ok = unsafe { call_b(108, &mut a, err) == SiftStatus::Ok };
    ok && (op != 5 || a.b[0])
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
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let old = unsafe { pg_mcxt_switch(cx) };
            a.s[0] = 7;
            a.p[0] = pay.cast_mut().cast();
            a.w[1] = plen;
            let st = unsafe { call_b(108, &mut a, err) };
            unsafe { pg_mcxt_switch(old) };
            if st == SiftStatus::Ok && a.b[0] {
                unsafe { *i_out = a.i[0] };
                1
            } else {
                0
            }
        }
        1 | 2 => {
            let mut a = F2AggLeafArgs::default()
                .ws_arr([3, typid, plen])
                .bs_arr([jcast])
                .ss_arr([if op == 1 { 0 } else { 2 }]);
            a.s[2] = if op == 1 && typid == TEXTOID {
                SAGG_C_TEXT as i32
            } else {
                cls as i32
            };
            a.f[0] = fval;
            a.p[0] = pay.cast_mut().cast();
            a.p[1] = cx.cast();
            if unsafe { call_c(203, &mut a, err) } != SiftStatus::Ok {
                return 0;
            }
            if a.s[1] == SAGG_JX_VALUE {
                if op == 1 && (cls == SAGG_C_TEXT || typid == TEXTOID) {
                    unsafe {
                        *s_out = sift_pg_agg_exec::expr_str::sift_vx_strview(a.p[2].cast(), a.w[3]);
                    }
                } else if cls == SAGG_C_F64 {
                    unsafe { *f_out = a.f[0] };
                } else {
                    unsafe { *i_out = a.i[0] };
                }
            }
            a.s[1]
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
    mr.path = path;
    mr.doc_att = if sr.is_table {
        cr.attno as i16
    } else {
        let mut ik = leaf::primitives::RdIndex::new(i32::from(cr.attno), sr.host);
        unsafe { ik.call(err) };
        ik.index1 as i16
    };
    if !mr.length {
        let plen = unsafe { pg_list_len(path.cast()) };
        let mut sv = leaf::primitives::StrVal::new(unsafe { pg_list_nth(path.cast(), plen - 1) });
        unsafe { sv.call(err) };
        let name: *const c_char = sv.arg0.cast();
        mr.name = name;
        mr.len = unsafe { CStr::from_ptr(name).to_bytes().len() as u32 };
        mr.numeric_match = nm.arg0;
        if cr.typid == BOOLOID && !cr.jsonb_cast && nm.arg0.is_null() {
            let mut ct = leaf::primitives::CstringToText {
                flag0: true,
                arg0: name.cast_mut().cast(),
                ..Default::default()
            };
            if unsafe { ct.call(err) } != SiftStatus::Ok {
                return false;
            }
            mr.key_datum = ct.value0 as usize as *mut c_void;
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
        let mut ft = leaf::preaggregate::AggVetFetch::new(tid, vet);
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
    let mut ga = leaf::custom_scan::SlotGetattr::new(i32::from(att), slot);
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
    jb.arg0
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
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let mem = unsafe { &*(*c).member };
            a.w[0] = 7;
            a.p[0] = jb;
            a.p[1] = mem.key_datum;
            unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        1 => {
            let cr = unsafe { &*c };
            let mem = unsafe { &*cr.member };
            if cr.jsonb_cast
                || (cr.typid != INT2OID && cr.typid != INT4OID && cr.typid != INT8OID)
                || unsafe { pg_list_len(mem.path.cast()) } != 1
            {
                return false;
            }
            a.w[0] = 7;
            a.s[0] = 2;
            a.w[1] = mem.len;
            a.p[0] = jb;
            a.p[1] = mem.name.cast_mut().cast();
            if unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
                return false;
            }
            let v = a.i[0];
            unsafe { *i_out = v };
            cr.typid == INT8OID
                || (if cr.typid == INT4OID {
                    (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&v)
                } else {
                    (i64::from(i16::MIN)..=i64::from(i16::MAX)).contains(&v)
                })
        }
        2 => {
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
                let Some(path) = singleton(ms.arg0) else {
                    return false;
                };
                path
            };
            a.s[0] = 29;
            a.w[1] = plen;
            a.p[0] = pay.cast_mut().cast();
            a.p[1] = path;
            a.p[2] = cx.cast();
            if unsafe { call_c(203, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
                return false;
            }
            unsafe {
                *pay_out = a.p[3].cast();
                *plen_out = a.w[2];
            }
            true
        }
        3 => {
            let old = unsafe { pg_mcxt_switch(cx) };
            a.w[0] = 7;
            a.s[0] = 1;
            a.b[0] = unsafe { *i_out } != 0;
            let st = unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) };
            unsafe { pg_mcxt_switch(old) };
            if st != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *pay_out = a.p[0].cast();
                *plen_out = a.w[0];
            }
            true
        }
        4 => {
            let cp = unsafe { pg_mcxt_alloc(cx, plen as usize, 0, false, err) };
            if cp.is_null() {
                return false;
            }
            unsafe { ptr::copy_nonoverlapping(pay.cast::<u8>(), cp.cast::<u8>(), plen as usize) };
            let mut mc = leaf::primitives::MakeConst {
                oid1: JSONBOID,
                index0: -1,
                index1: -1,
                value0: (cp) as usize as u64,
                ..Default::default()
            };
            if unsafe { mc.call(err) } != SiftStatus::Ok {
                return false;
            }
            let Some(args) = singleton(mc.arg0) else {
                return false;
            };
            let mut mf = leaf::primitives::MakeFuncExpr::new(F_JSONB_ARRAY_LENGTH, INT4OID, args);
            if unsafe { mf.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *expr_out = mf.arg0 };
            true
        }
        6 => {
            let nm = unsafe { (*(*c).member).numeric_match };
            let nu = unsafe { node_view(nm.cast_mut(), false) };
            unsafe { *i_out = nu.value as i64 };
            true
        }
        _ => {
            let old = unsafe { pg_mcxt_switch(cx) };
            a.s[0] = 8;
            a.w[1] = plen;
            a.p[0] = pay.cast_mut().cast();
            a.p[1] = unsafe { *pay_out }.cast_mut().cast();
            a.p[2] = expr_out.cast();
            let st = unsafe { call_b(108, &mut a, err) };
            unsafe { pg_mcxt_switch(old) };
            st == SiftStatus::Ok
        }
    }
}
pub(crate) struct SiftPgSfltPipeOpArgs<'a0> {
    pub(crate) op: c_int,
    pub(crate) p: *mut c_void,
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
            let mut a = F2AggLeafArgs::ws(0, 9 + op).ptrs((
                p,
                a0,
                if op == 0 { cb_i.cast_mut() } else { b0 },
                c0.cast_mut(),
            ));
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            if op == 2 {
                a.u[0] as usize as *mut c_void
            } else {
                a.p[0]
            }
        }
        3 => {
            let pp = unsafe { &*p.cast::<agg_abi::CSiftAggPipe>() };
            let jexpr = unsafe { (*(*pp.spec).ext).jexpr };
            let nj = unsafe { pg_list_len(jexpr.cast()) };
            for i in 0..nj {
                let je = unsafe { pg_list_nth(jexpr.cast(), i) };
                let mut vc = leaf::primitives::PullVarClause::new(je);
                if unsafe { vc.call(err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                let nv = unsafe { pg_list_len(vc.arg0.cast()) };
                let mut hit = false;
                for vi in 0..nv {
                    let nu = unsafe { node_view(pg_list_nth(vc.arg0.cast(), vi), false) };
                    let att = nu.attno;
                    if att > 0 {
                        let mut chk = leaf::preaggregate::LeafBLateJexprMut::new(
                            pp.rslot[(att - 1) as usize],
                            true,
                            ptr::null_mut::<c_void>(),
                            cb_i.cast_mut(),
                            ptr::null_mut::<c_void>(),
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
                    let mut mt = leaf::preaggregate::LeafBLateJexprMut {
                        arg0: je,
                        arg1: cb_i.cast_mut(),
                        arg2: cb_e.cast_mut(),
                        arg3: c0.cast_mut(),
                        arg4: pp.rslot.as_ptr().cast_mut().cast(),
                        ..Default::default()
                    };
                    let st = unsafe { mt.call(err) };
                    unsafe { pg_mcxt_switch(old) };
                    if st != SiftStatus::Ok {
                        return ptr::null_mut();
                    }
                    let mut ev = leaf::preaggregate::AggPipeEvalExpr::new(p, a0, mt.arg0);
                    let _ = unsafe { ev.call(err) };
                }
            }
            ptr::null_mut()
        }
        _ => {
            let node = if !b0.is_null() {
                let mut m2 = leaf::primitives::ListMake1::new(2, a0, b0);
                if unsafe { m2.call(err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                m2.arg0
            } else {
                a0
            };
            let mut vc = leaf::primitives::PullVarClause::new(node);
            if unsafe { vc.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let vars = vc.arg0;
            let cap = p as usize as i32;
            let out = c0.cast_mut().cast::<c_int>();
            let len = unsafe { pg_list_len(vars.cast()) };
            let mut n = 0i32;
            for i in 0..len {
                if n >= cap {
                    break;
                }
                let nu = unsafe { node_view(pg_list_nth(vars.cast(), i), false) };
                unsafe { *out.add(n as usize) = nu.attno };
                n += 1;
            }
            n as usize as *mut c_void
        }
    }
}
