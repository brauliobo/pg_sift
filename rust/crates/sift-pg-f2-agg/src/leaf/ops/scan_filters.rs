use crate::common::host_arg;
use crate::consts::{F_JSONB_ARRAY_LENGTH, SAGG_JX_VALUE};
use crate::leaf::preaggregate;
use crate::scan::fill::array::ScanArray;
use crate::scan::fill::pg_scan::CF2ScanRelMeta;
use crate::scan::fill::{CAggCol, CAggMember, CAggScan};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::filter_eval::CSiftClause;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mem::context_ptr;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard};
use sift_pg_f2_storage::storage::leaf::{custom_scan, primitives};
use sift_pg_f2_storage::storage::leaf::{node_view, pg_list_len, pg_list_nth, pg_mcxt_alloc};

pub(crate) unsafe fn sift_pg_scan_rel_meta(rel: *mut HostRel, is_table: bool) -> Result<CF2ScanRelMeta, SiftError> {
    unsafe {
        let mut rm = primitives::RelationGetDescr::new(rel.cast());
        pg_try(|eb| rm.call(eb))?;
        let mut sm = primitives::F2StoreOpen::new(rel.cast(), is_table);
        pg_try(|eb| sm.call(eb))?;
        let natts = if is_table {
            (*sm.arg3.cast::<sift_pg_table::types::CSiftF2Store>()).natts
        } else {
            (*sm.arg6.cast::<sift_pg_col::am::index_options::CSiftColRel>()).natts
        };
        Ok(CF2ScanRelMeta {
            natts: natts as usize,
            schema: sm.arg1.cast(),
            first: sm.arg2.cast(),
            store: if is_table { sm.arg3.cast() } else { ptr::null_mut() },
            desc: rm.arg1.cast(),
            relid: rm.oid0,
            indrelid: if is_table { 0 } else { rm.oid2 },
            locator: CRelFileLocator { spc_oid: rm.oid3, db_oid: rm.oid4, rel_number: rm.oid5 },
            schema_hash: sm.oid0,
            ncols: sm.index0,
            timed: sm.flag1,
            headerless: is_table && sm.flag2,
        })
    }
}

pub(crate) fn sift_pg_sf_quals_read(s: &CAggScan<'_>, c: &CAggCol) -> bool {
    let a = unsafe { preaggregate::AggMemberVatt::new(host_arg(s.spec), host_arg(c)).query() };
    a.flag0
}

pub(crate) fn sift_pg_sf_bind_gates(sr: &mut CAggScan<'_>, any_only: bool) -> Result<bool, SiftError> {
    unsafe {
        let mut a9 =
            preaggregate::AggSpecNvec::new(9, ptr::null_mut(), ptr::null_mut::<u8>().cast(), host_arg(sr.spec));
        pg_try(|eb| a9.call(eb))?;
        let nflt = a9.index1 as usize;
        let flt_list = a9.arg1;
        let mut clauses = ScanArray::<CSiftClause>::zeroed_in(McxtRef::from_raw(ptr::null_mut()), nflt)?;
        for (f, flt_expr) in (list_iter_ptr::<c_void>(flt_list.cast())).take(nflt).enumerate() {
            let ok = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_agg_plan::plan::s1::exports::sift_agg_clause_bind(
                    sift_pg_base::pg::mcxt_current().cast(),
                    flt_expr.cast(),
                    ptr::from_ref(sr.spec).cast(),
                    ptr::from_mut(&mut clauses[f]).cast(),
                )
            })?;
            if !ok {
                if any_only {
                    let mut inv = primitives::SiftInvariant {
                        arg0: c"FILTER clause of aggregate scan is not compiled".as_ptr().cast_mut(),
                        ..Default::default()
                    };
                    pg_try(|eb| inv.call(eb))?;
                }
                return Ok(false);
            }
        }
        sr.gate_clause = clauses;
        Ok(true)
    }
}

pub(crate) fn sift_pg_sf_stat_op(kind: c_int, id: c_int, n: u64, mask: c_int) {
    unsafe {
        match kind {
            0 => primitives::sift_el_add(n, id, ptr::null_mut()),
            1 => primitives::sift_testing(mask, ptr::null_mut()),
            _ => primitives::stat_add(n, id, ptr::null_mut()),
        }
    };
}

pub(crate) fn sf_json_exception_read(
    typid: u32,
    jcast: bool,
    cls: u32,
    payload: &[u8],
    cx: Option<&HostMemCtx>,
    i_out: &mut i64,
    f_out: &mut f64,
    s_out: &mut CSiftStrView,
) -> Result<c_int, SiftError> {
    unsafe {
        let (st, val) = McxtRef::from_raw(context_ptr(cx))
            .switch(|| sift_pg_agg_plan::plan::host::exec::bridge::extract_json(payload, typid, jcast))?;
        let kind = st as c_int;
        if kind == SAGG_JX_VALUE {
            if cls == SAGG_C_TEXT || typid == TEXTOID {
                *s_out = sift_pg_agg_exec::expr_str::sift_vx_strview(val.text.cast(), val.tlen);
            } else if cls == SAGG_C_F64 {
                *f_out = if typid == sift_abi::pg::FLOAT4OID {
                    sift_pg_base::pg::float4::wide(f32::from_bits(val.value as u32))
                } else {
                    f64::from_bits(val.value)
                };
            } else {
                *i_out = match typid {
                    INT2OID => i64::from(val.value as i16),
                    INT4OID => i64::from(val.value as i32),
                    INT8OID => val.value as i64,
                    _ => i64::from((val.value & 0xff) != 0),
                };
            }
        }
        Ok(kind)
    }
}

pub(crate) fn sf_json_float_int(
    typid: u32,
    cls: u32,
    fval: f64,
    i_out: &mut i64,
    f_out: &mut f64,
) -> Result<c_int, SiftError> {
    let (st, val) = sift_pg_agg_plan::plan::pb::qual_fuse::json_float_int_rs(typid, fval)?;
    let kind = st as c_int;
    if kind == SAGG_JX_VALUE {
        if cls == SAGG_C_F64 {
            *f_out = fval;
        } else {
            let d = val.unwrap_or(0);
            *i_out = match typid {
                INT2OID => i64::from(d as i16),
                INT4OID => i64::from(d as i32),
                INT8OID => d as i64,
                _ => i64::from((d & 0xff) != 0),
            };
        }
    }
    Ok(kind)
}

pub(crate) fn sf_json_array_length(payload: &[u8], cx: Option<&HostMemCtx>) -> Result<Option<i64>, SiftError> {
    let mut a = custom_scan::AggJsonArrayLength::new(
        payload.len() as u32,
        payload.as_ptr().cast_mut().cast(),
        context_ptr(cx).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0.then_some(a.number0))
}

pub(crate) fn sf_json_exception_raise(
    typid: u32,
    jcast: bool,
    payload: &[u8],
    cx: Option<&HostMemCtx>,
) -> Result<(), SiftError> {
    unsafe {
        McxtRef::from_raw(context_ptr(cx))
            .switch(|| sift_pg_agg_plan::plan::host::exec::bridge::check_json_cast(payload, typid, jcast))
    }
}

pub(crate) fn sf_json_array_length_raise(payload: &[u8], cx: Option<&HostMemCtx>) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_plan::plan::fuse::show::sift_agg_json_array_length_raise(
                payload.as_ptr().cast(),
                payload.len() as u32,
                context_ptr(cx),
            );
        })
    }
}

pub(crate) fn sf_json_float_int_raise(typid: u32, fval: f64) -> Result<(), SiftError> {
    let mut a = preaggregate::AggJsonFloatIntRaise::new(typid, fval);
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) fn sift_pg_mem_init_info(sr: &CAggScan<'_>, cr: &CSiftAggCol, mr: &mut CAggMember) -> Result<(), SiftError> {
    unsafe {
        let spec_p = core::ptr::from_ref(sr.spec).cast_mut();
        let path = sift_pg_base::pg::borrow::PgRefOpt::as_ptr(super::preagg_direct::member_path(
            &*spec_p.cast(),
            i32::from(cr.jmember),
        )?);
        let mut nm = preaggregate::AggMemberNumericMatch::new(i32::from(cr.jmember), spec_p.cast());
        pg_try(|eb| nm.call(eb))?;
        mr.path = path.cast();
        mr.doc_att = if sr.is_table {
            cr.attno as i16
        } else {
            let mut ik = primitives::RdIndex::new(
                i32::from(cr.attno),
                sr.host.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
            );
            pg_try(|eb| ik.call(eb))?;
            ik.index1 as i16
        };
        if !mr.length {
            let plen = pg_list_len(path.cast::<PgList>().as_ref());
            let mut sv =
                primitives::StrVal::new((pg_list_nth(path.cast::<PgList>().as_ref(), plen - 1).as_ptr()).cast());
            pg_try(|eb| sv.call(eb))?;
            let name: *const c_char = sv.arg0.cast();
            mr.name = name;
            mr.len = sift_pg_base::cstr::cstr_bytes(name).len() as u32;
            mr.numeric_match = nm.arg0.cast();
            if cr.typid == BOOLOID && !cr.jsonb_cast && nm.arg0.is_null() {
                let mut ct = primitives::CstringToText { flag0: true, arg0: name.cast_mut(), ..Default::default() };
                pg_try(|eb| ct.call(eb))?;
                mr.key_datum = ptr::with_exposed_provenance_mut(ct.value0 as usize);
            }
        }
        Ok(())
    }
}

pub(crate) fn sift_pg_mem_fetch_jsonb<V>(
    vet: &mut V,
    batch_cx: Option<&HostMemCtx>,
    att: i16,
    tid: u64,
    need_fetch: bool,
) -> Result<(*mut c_void, bool), SiftError> {
    let vet = ptr::from_mut(vet);
    unsafe {
        if need_fetch {
            let mut ft = preaggregate::AggVetFetch::new(tid, vet.cast());
            pg_try(|eb| ft.call(eb))?;
            if !ft.flag0 {
                let mut inv = primitives::SiftInvariant {
                    arg0: c"kept aggregate row missing on member read".as_ptr().cast_mut(),
                    ..Default::default()
                };
                pg_try(|eb| inv.call(eb))?;
                return Ok((ptr::null_mut(), false));
            }
        }
        let slot = sift_pg_base::guard::opt_slice(vet.cast::<*mut c_void>(), 4)[3];
        let mut ga = custom_scan::SlotGetattr::new(i32::from(att), slot.cast());
        pg_try(|eb| ga.call(eb))?;
        if ga.flag0 {
            return Ok((ptr::null_mut(), true));
        }
        let mut jb = primitives::DatumGetJsonbP::new(7, ga.value0);
        let _old_mcxt = PgMcxtGuard::switch(context_ptr(batch_cx));
        pg_try(|eb| jb.call(eb))?;
        Ok((jb.arg0.cast(), false))
    }
}

pub(crate) fn mem_jb_test_key<J>(jb: &J, c: &CAggCol) -> Result<bool, SiftError> {
    unsafe {
        let mem = &*c.member;
        let mut a =
            primitives::DatumGetBool337 { arg0: host_arg(jb), arg1: mem.key_datum.cast(), ..Default::default() };
        pg_try(|eb| a.call(eb))?;
        Ok(a.flag0)
    }
}

pub(crate) fn mem_jb_numeric_int<J>(jb: &J, c: &CAggCol) -> Result<Option<i64>, SiftError> {
    unsafe {
        let mem = &*c.member;
        if c.jsonb_cast
            || (c.typid != INT2OID && c.typid != INT4OID && c.typid != INT8OID)
            || pg_list_len(mem.path.cast::<PgList>().as_ref()) != 1
        {
            return Ok(None);
        }
        let mut a = primitives::NumericInt8 {
            oid1: mem.len,
            arg0: host_arg(jb),
            arg1: mem.name.cast_mut(),
            ..Default::default()
        };
        pg_try(|eb| a.call(eb))?;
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
}

pub(crate) fn mem_jb_payload_member(
    c: Option<&CAggCol>,
    name_opt: Option<&core::ffi::CStr>,
    payload: &[u8],
    cx: Option<&HostMemCtx>,
) -> Result<Option<(*const c_char, u32)>, SiftError> {
    unsafe {
        let path = if let Some(c) = c {
            (*c.member).path
        } else {
            let mut ms = primitives::MakeString {
                arg0: name_opt.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut()),
                ..Default::default()
            };
            pg_try(|eb| ms.call(eb))?;
            let mut list = primitives::ListMake1::new(1, ms.arg0.cast(), ptr::null_mut());
            pg_try(|eb| list.call(eb))?;
            list.arg0.cast()
        };
        let mut a = custom_scan::AggJsonPayloadMember {
            oid1: payload.len() as u32,
            arg0: payload.as_ptr().cast_mut().cast(),
            arg1: path.cast(),
            arg2: context_ptr(cx).cast(),
            ..Default::default()
        };
        pg_try(|eb| a.call(eb))?;
        Ok(a.flag0.then_some((a.arg3.cast(), a.oid2)))
    }
}

pub(crate) fn mem_jb_not_array_payload(
    is_obj: bool,
    cx: Option<&HostMemCtx>,
) -> Result<(*const c_char, u32), SiftError> {
    unsafe {
        let mut a = primitives::DatumGetJsonbP337 { oid0: 7, flag0: is_obj, ..Default::default() };
        let _old_mcxt = PgMcxtGuard::switch(context_ptr(cx));
        pg_try(|eb| a.call(eb))?;
        Ok((a.arg0.cast(), a.oid0))
    }
}

pub(crate) fn mem_jb_make_array_length_expr(payload: &[u8], cx: Option<&HostMemCtx>) -> Result<*mut c_void, SiftError> {
    unsafe {
        let cp = pg_mcxt_alloc(cx, payload.len(), 0, false)?.into_raw().cast::<core::ffi::c_void>();
        if cp.is_null() {
            return Ok(ptr::null_mut());
        }
        sift_pg_base::guard::copy_opt(payload.as_ptr(), cp.cast::<u8>(), payload.len());
        let mut mc = primitives::MakeConst {
            oid1: JSONBOID,
            index0: -1,
            index1: -1,
            value0: cp as usize as u64,
            ..Default::default()
        };
        pg_try(|eb| mc.call(eb))?;
        let mut list = primitives::ListMake1::new(1, mc.arg0.cast(), ptr::null_mut());
        pg_try(|eb| list.call(eb))?;
        let mut mf = primitives::MakeFuncExpr::new(F_JSONB_ARRAY_LENGTH, INT4OID, list.arg0.cast());
        pg_try(|eb| mf.call(eb))?;
        Ok(mf.arg0.cast())
    }
}

pub(crate) fn mem_jb_numeric_match_val(c: &CAggCol) -> i64 {
    unsafe {
        let nm = (*c.member).numeric_match;
        (node_view(nm.cast::<sift_abi::PgNode>().as_ref(), false)).value as i64
    }
}

pub(crate) fn mem_jb_array_layout_from_lengths<L>(
    lengths: &[i64],
    cx: Option<&HostMemCtx>,
    isnull: &[bool],
    lay_out: &mut L,
) -> Result<(), SiftError> {
    unsafe {
        let mut a = preaggregate::ArrayLayoutFromLengths {
            oid1: lengths.len() as u32,
            arg0: lengths.as_ptr().cast_mut().cast(),
            arg1: isnull.as_ptr().cast_mut().cast(),
            arg2: ptr::from_mut(lay_out).cast(),
            ..Default::default()
        };
        let _old_mcxt = PgMcxtGuard::switch(context_ptr(cx));
        pg_try(|eb| a.call(eb))
    }
}

pub(crate) unsafe fn sflt_late_jexpr_raise(
    p: *mut sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggPipe,
    b: *mut c_void,
    batch_cx: *mut HostMemCtx,
    arg: *const c_void,
    cb_i: *const c_void,
    cb_e: *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let pp = &*p;
        let jexpr = (*(*pp.spec).ext).jexpr;
        for je in list_iter_ptr::<c_void>(jexpr.cast()) {
            let mut vc = primitives::PullVarClause::new(je.cast());
            pg_try(|eb| vc.call(eb))?;
            let mut hit = false;
            for var in list_iter_ptr::<c_void>(vc.arg0.cast()) {
                let nu = node_view(var.cast::<sift_abi::PgNode>().as_ref(), false);
                if nu.attno > 0 {
                    let mut chk = preaggregate::LeafBLateJexprMut::new(
                        pp.rslot[(nu.attno - 1) as usize],
                        true,
                        ptr::null_mut::<u8>().cast(),
                        cb_i.cast_mut(),
                        ptr::null_mut(),
                        arg.cast_mut(),
                    );
                    pg_try(|eb| chk.call(eb))?;
                    if chk.index1 >= 0 {
                        hit = true;
                        break;
                    }
                }
            }
            if hit {
                let mut mt = preaggregate::LeafBLateJexprMut {
                    arg0: je.cast(),
                    arg1: cb_i.cast_mut(),
                    arg2: cb_e.cast_mut(),
                    arg3: arg.cast_mut(),
                    arg4: pp.rslot.as_ptr().cast_mut(),
                    ..Default::default()
                };
                let res = {
                    let _mcxt = PgMcxtGuard::switch(batch_cx);
                    pg_try(|eb| mt.call(eb))
                };
                res?;
                let mut ev = preaggregate::AggPipeEvalExpr::new(p.cast(), b.cast(), mt.arg0.cast());
                pg_try(|eb| ev.call(eb))?;
            }
        }
        Ok(())
    }
}

pub(crate) fn sflt_pull_var_attnos(
    a0: Option<&sift_abi::PgNode>,
    b0: Option<&sift_abi::PgNode>,
    out: &mut [c_int],
) -> Result<usize, SiftError> {
    let a0 = a0.map_or(ptr::null_mut(), |n| ptr::from_ref(n).cast_mut());
    let b0 = b0.map_or(ptr::null_mut(), |n| ptr::from_ref(n).cast_mut());
    unsafe {
        let node = if !b0.is_null() {
            let mut lm = primitives::ListMake1::new(2, a0.cast(), b0.cast());
            pg_try(|eb| lm.call(eb))?;
            lm.arg0
        } else {
            a0.cast()
        };
        let mut vc = primitives::PullVarClause::new(node.cast());
        pg_try(|eb| vc.call(eb))?;
        let len = ((pg_list_len(vc.arg0.cast::<PgList>().as_ref())).max(0) as usize).min(out.len());
        for (i, slot) in out.iter_mut().enumerate().take(len) {
            *slot = (node_view(
                pg_list_nth(vc.arg0.cast::<PgList>().as_ref(), i as c_int).as_ptr().cast::<sift_abi::PgNode>().as_ref(),
                false,
            ))
            .attno;
        }
        Ok(len)
    }
}
