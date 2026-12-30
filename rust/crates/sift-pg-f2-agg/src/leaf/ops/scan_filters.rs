use crate::consts::{F_JSONB_ARRAY_LENGTH, SAGG_JX_VALUE};
use crate::scan::fill::pg_scan::CF2ScanRelMeta;
use crate::scan::fill::{CAggCol, CAggMember, CAggScan};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{node_view, pg_list_len, pg_list_nth, pg_mcxt_alloc};

pub(crate) unsafe fn sift_pg_scan_rel_meta(
    rel: *mut HostRel,
    is_table: bool,
) -> Result<CF2ScanRelMeta, SiftError> {
    let mut rm = leaf::primitives::RelationGetDescr::new(rel.cast());
    pg_try(|eb| unsafe { rm.call(eb) })?;
    let mut sm = leaf::primitives::F2StoreOpen::new(rel.cast(), is_table);
    pg_try(|eb| unsafe { sm.call(eb) })?;
    Ok(CF2ScanRelMeta {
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
    })
}

pub(crate) unsafe fn sift_pg_sf_quals_read(s: *const CAggScan, c: *const CAggCol) -> bool {
    let a = unsafe {
        leaf::preaggregate::AggMemberVatt::new(
            crate::common::host_arg(s),
            crate::common::host_arg(c),
        )
        .query()
    };
    a.flag0
}

pub(crate) unsafe fn sift_pg_sf_bind_gates(
    sr: &mut CAggScan,
    any_only: bool,
) -> Result<bool, SiftError> {
    let mut a9 = leaf::preaggregate::AggSpecNvec::new(
        9,
        ptr::null_mut(),
        ptr::null_mut::<u8>().cast(),
        crate::common::host_arg(sr.spec),
    );
    pg_try(|eb| unsafe { a9.call(eb) })?;
    let nflt = a9.index1 as usize;
    let cl_sz = a9.value0 as usize;
    let flt_list = a9.arg1;
    let arr = crate::common::call_eb(|eb| unsafe {
        pg_mcxt_alloc(ptr::null_mut(), nflt.max(1) * cl_sz, 0, false, eb)
    })?;
    if arr.is_null() {
        return Ok(false);
    }
    sr.gate_clause = arr.cast();
    for (f, flt_expr) in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(flt_list.cast()) }
        .take(nflt)
        .enumerate()
    {
        let mut ba = leaf::preaggregate::AggClauseBind::new(
            flt_expr.cast(),
            crate::common::host_arg(sr.spec),
            unsafe { arr.cast::<u8>().add(f * cl_sz) }.cast(),
        );
        pg_try(|eb| unsafe { ba.call(eb) })?;
        if !ba.flag0 {
            if any_only {
                let mut inv = leaf::primitives::SiftInvariant {
                    arg0: c"FILTER clause of aggregate scan is not compiled"
                        .as_ptr()
                        .cast_mut(),
                    ..Default::default()
                };
                pg_try(|eb| unsafe { inv.call(eb) })?;
            }
            sr.gate_clause = ptr::null_mut();
            return Ok(false);
        }
    }
    Ok(true)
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

pub(crate) unsafe fn sf_json_held_int(
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
) -> Result<Option<i64>, SiftError> {
    let mut a = leaf::preaggregate::ShredHeldInt {
        arg0: pay.cast_mut(),
        oid1: plen,
        ..Default::default()
    };
    let res = {
        let _old_mcxt = unsafe { PgMcxtGuard::switch(cx) };
        pg_try(|eb| unsafe { a.call(eb) })
    };
    res?;
    Ok(a.flag0.then_some(a.number0))
}

pub(crate) unsafe fn sf_json_exception_read(
    typid: u32,
    jcast: bool,
    cls: u32,
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
    i_out: *mut i64,
    f_out: *mut f64,
    s_out: *mut CSiftStrView,
) -> Result<c_int, SiftError> {
    let mut text = ptr::null_mut();
    let mut length = 0;
    let mut kind = 0;
    let mut integer = 0;
    let mut number = 0.0;
    let class = if typid == TEXTOID {
        SAGG_C_TEXT as c_int
    } else {
        cls as c_int
    };
    pg_try(|eb| unsafe {
        leaf::custom_scan::agg_json_exception_read(
            crate::common::host_arg(pay),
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
            eb,
        )
    })?;
    if kind == SAGG_JX_VALUE {
        if cls == SAGG_C_TEXT || typid == TEXTOID {
            unsafe {
                *s_out = sift_pg_agg_exec::expr_str::sift_vx_strview(text.cast(), length);
            }
        } else if cls == SAGG_C_F64 {
            unsafe { *f_out = number };
        } else {
            unsafe { *i_out = integer };
        }
    }
    Ok(kind)
}

pub(crate) unsafe fn sf_json_float_int(
    typid: u32,
    cls: u32,
    fval: f64,
    i_out: *mut i64,
    f_out: *mut f64,
) -> Result<c_int, SiftError> {
    let mut kind = 0;
    let mut integer = 0;
    pg_try(|eb| unsafe {
        leaf::custom_scan::agg_json_float_int(&mut integer, typid, &mut kind, fval, eb)
    })?;
    if kind == SAGG_JX_VALUE {
        if cls == SAGG_C_F64 {
            unsafe { *f_out = fval };
        } else {
            unsafe { *i_out = integer };
        }
    }
    Ok(kind)
}

pub(crate) unsafe fn sf_json_array_length(
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
) -> Result<Option<i64>, SiftError> {
    let mut a = leaf::custom_scan::AggJsonArrayLength::new(plen, pay.cast_mut(), cx.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0.then_some(a.number0))
}

pub(crate) unsafe fn sf_json_exception_raise(
    typid: u32,
    jcast: bool,
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    let mut a = leaf::custom_scan::AggJsonExceptionRaise::new(
        typid,
        plen,
        jcast,
        pay.cast_mut(),
        cx.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn sf_json_array_length_raise(
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    let mut a = leaf::custom_scan::AggJsonArrayLengthRaise::new(plen, pay.cast_mut(), cx.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn sf_json_float_int_raise(typid: u32, fval: f64) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::AggJsonFloatIntRaise::new(typid, fval);
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn sift_pg_mem_init_info(
    sr: &CAggScan,
    cr: &CSiftAggCol,
    mr: &mut CAggMember,
) -> Result<(), SiftError> {
    let spec_p = sr.spec.cast_mut();
    let mut mp = leaf::preaggregate::AggMemberPath::new(i32::from(cr.jmember), spec_p.cast());
    pg_try(|eb| unsafe { mp.call(eb) })?;
    let path = mp.arg0;
    let mut nm =
        leaf::preaggregate::AggMemberNumericMatch::new(i32::from(cr.jmember), spec_p.cast());
    let _ = pg_try(|eb| unsafe { nm.call(eb) });
    mr.path = path.cast();
    mr.doc_att = if sr.is_table {
        cr.attno as i16
    } else {
        let mut ik = leaf::primitives::RdIndex::new(i32::from(cr.attno), sr.host.cast());
        let _ = pg_try(|eb| unsafe { ik.call(eb) });
        ik.index1 as i16
    };
    if !mr.length {
        let plen = unsafe { pg_list_len(path.cast()) };
        let mut sv =
            leaf::primitives::StrVal::new(unsafe { pg_list_nth(path.cast(), plen - 1) }.cast());
        let _ = pg_try(|eb| unsafe { sv.call(eb) });
        let name: *const c_char = sv.arg0.cast();
        mr.name = name;
        mr.len = unsafe { sift_pg_base::cstr::cstr_bytes(name).len() as u32 };
        mr.numeric_match = nm.arg0.cast();
        if cr.typid == BOOLOID && !cr.jsonb_cast && nm.arg0.is_null() {
            let mut ct = leaf::primitives::CstringToText {
                flag0: true,
                arg0: name.cast_mut(),
                ..Default::default()
            };
            pg_try(|eb| unsafe { ct.call(eb) })?;
            mr.key_datum = ptr::with_exposed_provenance_mut(ct.value0 as usize);
        }
    }
    Ok(())
}

pub(crate) unsafe fn sift_pg_mem_fetch_jsonb(
    vet: *mut c_void,
    batch_cx: *mut HostMemCtx,
    att: i16,
    tid: u64,
    need_fetch: bool,
) -> Result<(*mut c_void, bool), SiftError> {
    if need_fetch {
        let mut ft = leaf::preaggregate::AggVetFetch::new(tid, vet.cast());
        pg_try(|eb| unsafe { ft.call(eb) })?;
        if !ft.flag0 {
            let mut inv = leaf::primitives::SiftInvariant {
                arg0: c"kept aggregate row missing on member read"
                    .as_ptr()
                    .cast_mut(),
                ..Default::default()
            };
            pg_try(|eb| unsafe { inv.call(eb) })?;
            return Ok((ptr::null_mut(), false));
        }
    }
    let slot = unsafe { *(vet.cast::<*mut c_void>().add(3)) };
    let mut ga = leaf::custom_scan::SlotGetattr::new(i32::from(att), slot.cast());
    pg_try(|eb| unsafe { ga.call(eb) })?;
    if ga.flag0 {
        return Ok((ptr::null_mut(), true));
    }
    let mut jb = leaf::primitives::DatumGetJsonbP::new(7, ga.value0);
    let res = {
        let _old_mcxt = unsafe { PgMcxtGuard::switch(batch_cx) };
        pg_try(|eb| unsafe { jb.call(eb) })
    };
    res?;
    Ok((jb.arg0.cast(), false))
}

pub(crate) unsafe fn mem_jb_test_key(jb: *mut c_void, c: &CAggCol) -> Result<bool, SiftError> {
    let mem = unsafe { &*c.member };
    let mut a = leaf::primitives::DatumGetBool337 {
        arg0: jb.cast(),
        arg1: mem.key_datum.cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}

pub(crate) unsafe fn mem_jb_numeric_int(
    jb: *mut c_void,
    c: &CAggCol,
) -> Result<Option<i64>, SiftError> {
    let mem = unsafe { &*c.member };
    if c.jsonb_cast
        || (c.typid != INT2OID && c.typid != INT4OID && c.typid != INT8OID)
        || unsafe { pg_list_len(mem.path.cast()) } != 1
    {
        return Ok(None);
    }
    let mut a = leaf::primitives::NumericInt8 {
        oid1: mem.len,
        arg0: jb.cast(),
        arg1: mem.name.cast_mut(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    if !a.flag0 {
        return Ok(None);
    }
    let v = a.number0;
    let fits = c.typid == INT8OID
        || if c.typid == INT4OID {
            (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&v)
        } else {
            (i64::from(i16::MIN)..=i64::from(i16::MAX)).contains(&v)
        };
    Ok(fits.then_some(v))
}

pub(crate) unsafe fn mem_jb_payload_member(
    c: *const CAggCol,
    name_opt: *const c_char,
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
) -> Result<Option<(*const c_char, u32)>, SiftError> {
    let path = if !c.is_null() {
        unsafe { (*(*c).member).path }
    } else {
        let mut ms = leaf::primitives::MakeString {
            arg0: name_opt.cast_mut(),
            ..Default::default()
        };
        pg_try(|eb| unsafe { ms.call(eb) })?;
        let mut list = leaf::primitives::ListMake1::new(1, ms.arg0.cast(), ptr::null_mut());
        pg_try(|eb| unsafe { list.call(eb) })?;
        list.arg0.cast()
    };
    let mut a = leaf::custom_scan::AggJsonPayloadMember {
        oid1: plen,
        arg0: pay.cast_mut(),
        arg1: path.cast(),
        arg2: cx.cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0.then_some((a.arg3.cast(), a.oid2)))
}

pub(crate) unsafe fn mem_jb_not_array_payload(
    is_obj: bool,
    cx: *mut HostMemCtx,
) -> Result<(*const c_char, u32), SiftError> {
    let mut a = leaf::primitives::DatumGetJsonbP337 {
        oid0: 7,
        flag0: is_obj,
        ..Default::default()
    };
    let res = {
        let _old_mcxt = unsafe { PgMcxtGuard::switch(cx) };
        pg_try(|eb| unsafe { a.call(eb) })
    };
    res?;
    Ok((a.arg0.cast(), a.oid0))
}

pub(crate) unsafe fn mem_jb_make_array_length_expr(
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    let cp =
        crate::common::call_eb(|eb| unsafe { pg_mcxt_alloc(cx, plen as usize, 0, false, eb) })?;
    if cp.is_null() {
        return Ok(ptr::null_mut());
    }
    unsafe { sift_pg_base::guard::copy_opt(pay.cast::<u8>(), cp.cast::<u8>(), plen as usize) };
    let mut mc = leaf::primitives::MakeConst {
        oid1: JSONBOID,
        index0: -1,
        index1: -1,
        value0: cp as usize as u64,
        ..Default::default()
    };
    pg_try(|eb| unsafe { mc.call(eb) })?;
    let mut list = leaf::primitives::ListMake1::new(1, mc.arg0.cast(), ptr::null_mut());
    pg_try(|eb| unsafe { list.call(eb) })?;
    let mut mf =
        leaf::primitives::MakeFuncExpr::new(F_JSONB_ARRAY_LENGTH, INT4OID, list.arg0.cast());
    pg_try(|eb| unsafe { mf.call(eb) })?;
    Ok(mf.arg0.cast())
}

pub(crate) unsafe fn mem_jb_numeric_match_val(c: &CAggCol) -> i64 {
    let nm = unsafe { (*c.member).numeric_match };
    unsafe { node_view(nm.cast(), false) }.value as i64
}

pub(crate) unsafe fn mem_jb_array_layout_from_lengths(
    lengths: *const c_char,
    gran_n: u32,
    cx: *mut HostMemCtx,
    isnull: *const c_char,
    lay_out: *mut c_void,
) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::ArrayLayoutFromLengths {
        oid1: gran_n,
        arg0: crate::common::host_arg(lengths),
        arg1: crate::common::host_arg(isnull),
        arg2: lay_out.cast(),
        ..Default::default()
    };
    let _old_mcxt = unsafe { PgMcxtGuard::switch(cx) };
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn sflt_late_jexpr_raise(
    p: *mut sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggPipe,
    b: *mut c_void,
    batch_cx: *mut HostMemCtx,
    arg: *const c_void,
    cb_i: *const c_void,
    cb_e: *const c_void,
) -> Result<(), SiftError> {
    let pp = unsafe { &*p };
    let jexpr = unsafe { (*(*pp.spec).ext).jexpr };
    for je in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(jexpr.cast()) } {
        let mut vc = leaf::primitives::PullVarClause::new(je.cast());
        pg_try(|eb| unsafe { vc.call(eb) })?;
        let mut hit = false;
        for var in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(vc.arg0.cast()) } {
            let nu = unsafe { node_view(var.cast(), false) };
            if nu.attno > 0 {
                let mut chk = leaf::preaggregate::LeafBLateJexprMut::new(
                    pp.rslot[(nu.attno - 1) as usize],
                    true,
                    ptr::null_mut::<u8>().cast(),
                    cb_i.cast_mut(),
                    ptr::null_mut(),
                    arg.cast_mut(),
                );
                if pg_try(|eb| unsafe { chk.call(eb) }).is_ok() && chk.index1 >= 0 {
                    hit = true;
                    break;
                }
            }
        }
        if hit {
            let mut mt = leaf::preaggregate::LeafBLateJexprMut {
                arg0: je.cast(),
                arg1: cb_i.cast_mut(),
                arg2: cb_e.cast_mut(),
                arg3: arg.cast_mut(),
                arg4: pp.rslot.as_ptr().cast_mut(),
                ..Default::default()
            };
            let res = {
                let _mcxt = unsafe { PgMcxtGuard::switch(batch_cx) };
                pg_try(|eb| unsafe { mt.call(eb) })
            };
            res?;
            let mut ev = leaf::preaggregate::AggPipeEvalExpr::new(p.cast(), b.cast(), mt.arg0.cast());
            let _ = pg_try(|eb| unsafe { ev.call(eb) });
        }
    }
    Ok(())
}

pub(crate) unsafe fn sflt_pull_var_attnos(
    a0: *mut c_void,
    b0: *mut c_void,
    out: &mut [c_int],
) -> Result<usize, SiftError> {
    let node = if !b0.is_null() {
        let mut lm = leaf::primitives::ListMake1::new(2, a0.cast(), b0);
        pg_try(|eb| unsafe { lm.call(eb) })?;
        lm.arg0
    } else {
        a0.cast()
    };
    let mut vc = leaf::primitives::PullVarClause::new(node.cast());
    pg_try(|eb| unsafe { vc.call(eb) })?;
    let len = (unsafe { pg_list_len(vc.arg0.cast()) }.max(0) as usize).min(out.len());
    for (i, slot) in out.iter_mut().enumerate().take(len) {
        *slot = unsafe { node_view(pg_list_nth(vc.arg0.cast(), i as c_int).cast(), false) }.attno;
    }
    Ok(len)
}
