use super::{host_call, host_run, mut_raw, opt_raw, pg_safe_fns, ref_raw, slice_raw};
use crate::f2::scope::unnest::run::abi::CUnRun;
use crate::host::{pg_list_len, pg_list_nth};
use crate::shared::CSiftAggPgExpr;
use crate::shared::{CSiftAggSpec, CSiftAggStreamIn, CSiftBatchSel, CSiftVec};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use leaf::custom_scan as scan;
use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT, SVEC_DATUM};
use sift_abi::{HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
pg_safe_fns! {
pub(crate) fn u_pg_estate_open(ur: &mut CUnRun, heap: &HostRel) -> Result<(), SiftError> {
            ur.estate = host_call!(leaf::custom_scan::CreateExecutorState::default())?.arg0.cast();
        let ei = leaf::preaggregate::EsQueryCxt::new(ur.estate.cast()).query();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ei.arg0.cast());
        let sp = &*ur.spec;
        ur.hqual = (*sp.exec.cast::<CSiftAggExec>()).heap_qual;
        let rm = host_call!(leaf::primitives::RelationGetDescr::new(heap.as_ptr().cast()))?;
        ur.hrow = host_call!(leaf::custom_scan::MakeSingleTupleTableSlot::new(rm.arg1.cast()))?.arg0.cast();
        ur.econtext = host_call!(leaf::custom_scan::AggExecContext::new(ur.spec as *mut _))?.arg0.cast();
        drop(_mcxt);
        Ok(())

}
pub(crate) fn u_pg_prep_in_estate(
    es: Option<&sift_abi::PgExplainState>,
    op: c_int,
    a0: Option<&c_void>,
    b0: Option<&c_void>,
    c0: Option<&c_void>,
    out: &mut *mut c_void,
) -> Result<(), SiftError> {
    let (es_p, a0_p, b0_p, c0_p): (*mut c_void, *mut c_void, *mut c_void, *mut c_void) =
        (opt_raw(es), opt_raw(a0), opt_raw(b0), opt_raw(c0));
    sift_pg_base::guard::call_host(|err| {
        if op == 0 {
            let (st, r) = leaf::custom_scan::AggRecfnNew::new(a0_p, b0_p.cast()).with_status(err);
            if st == SiftStatus::Ok {
                *out = r.arg0;
            }
            return st;
        }
        let (_, ei) = leaf::preaggregate::EsQueryCxt::new(es_p.cast()).with_status(err);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ei.arg0.cast());
        let (st, result) = if op == 1 {
            let (status, prepared) = scan::PrepareExpr::new(a0_p.cast(), es_p.cast()).with_status(err);
            (status, prepared.expr)
        } else {
            let (status, probe) =
                scan::OpenLateProbe::new(a0_p.cast(), b0_p.cast(), es_p.cast(), c0_p.cast()).with_status(err);
            (status, probe.keys.cast())
        };
        drop(_mcxt);
        if st.is_ok() {
            *out = result.cast();
        }
        st
    })
}
pub(crate) fn u_pg_free_exec(
    es: Option<&sift_abi::PgExecutorState>,
    ec: Option<&sift_abi::PgExprContext>,
    slot: Option<&sift_abi::HostSlot>,
    rec: Option<&c_void>,
) {
    use leaf::custom_scan::{ExecDropSingleTupleTableSlot, FreeExecutorState, FreeExprContext, FreeRecordFunction};
    {
        let _ = slot.map(|s| ExecDropSingleTupleTableSlot::new(s.as_ptr().cast()).query());
        let _ = ec.map(|e| FreeExprContext::new(e.as_ptr().cast()).query());
        let _ = es.map(|e| FreeExecutorState::new(e.as_ptr().cast()).query());
        let _ = rec.map(|r| FreeRecordFunction::new(ref_raw(r)).query());
    }
}
pub(crate) fn u_pg_row_tests_open<T>(
    u: &mut CUnRun,
    cb: unsafe extern "C" fn(*mut c_void, *const crate::f2::scope::unnest::run::abi::CSiftAggCol) -> c_int,
    arg: &mut T,
) -> Result<(), SiftError> {
            host_run!(leaf::custom_scan::AggRowTestsOpenExec::new(
            mut_raw(u),
            core::ptr::with_exposed_provenance_mut(cb as usize),
            mut_raw(arg),
        ))

}
pub(crate) fn u_pg_row_tests_eval(u: &mut CUnRun, in_p: &[CSiftAggStreamIn], rem: u32) -> Result<(), SiftError> {
    { host_run!(leaf::custom_scan::AggRowTestsEvalMask::new(rem, mut_raw(u), slice_raw(in_p),)) }
}
pub(crate) fn u_pg_kexpr_var(ke: &c_void) -> c_int {
    let mut vars: *mut sift_abi::PgList = ptr::null_mut();
    let ok = sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_vars(ref_raw(ke), 1, 0, &raw mut vars);
    if !ok || pg_list_len(vars.as_ref()) != 1 {
        return -1;
    }
    let vu = node_view(pg_list_nth(vars.as_ref(), 0).as_ptr().cast::<sift_abi::PgNode>().as_ref(), false);
    vu.attno - 1
}
pub(crate) fn u_pg_kexpr_open(
    cx: &sift_abi::HostMemCtx,
    ke: &c_void,
    it: u32,
    pg_out: &mut *mut c_void,
    vx_out: &mut [u8],
    kt: &mut u32,
    tl: &mut i16,
    tbv: &mut bool,
) -> Result<(), SiftError> {
    let cx_p = cx.as_ptr();
    let ke_p: *mut c_void = ref_raw(ke);
    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx_p);
    let mut vars: *mut sift_abi::PgList = ptr::null_mut();
    sift_pg_base::pg::pg_try_call(|| {
        sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_vars(ke_p, 1, 0, &raw mut vars)
    })?;
    let res = sift_pg_base::guard::call_host(|err| {
        let mut pin = crate::shared::CSiftAggPgIn { typid: it, scale: 0 };
        let mut op = leaf::custom_scan::AggPgexprOpen::default();
        op.index1 = 1;
        op.arg0 = cx_p.cast();
        op.arg2 = ke_p.cast();
        op.arg3 = vars;
        op.arg4 = (&raw mut pin).cast();
        let mut st = op.call(err);
        if st == SiftStatus::Ok {
            let mut et = leaf::primitives::ExprType::new(3, ke_p.cast());
            st = et.call(err);
            let mut bt = leaf::primitives::GetBaseType::new(et.oid0);
            if st == SiftStatus::Ok {
                st = bt.call(err);
            }
            let restype = bt.oid0;
            if st == SiftStatus::Ok {
                (*op.arg0.cast::<CSiftAggPgExpr>()).restype = restype;
                let mut vx = leaf::custom_scan::VxOutInit::new(vx_out.as_mut_ptr().cast(), cx_p.cast());
                st = vx.call(err);
            }
            if st == SiftStatus::Ok {
                let native = crate::host::sift_agg_type_native(restype);
                let vt = crate::host::sift_agg_result_vec_type(restype);
                *kt = if native { vt } else { SVEC_DATUM };
                let mut ti = leaf::primitives::GetTyplenbyval::new(restype);
                st = ti.call(err);
                if st == SiftStatus::Ok {
                    *tl = ti.index0 as i16;
                    *tbv = ti.flag0;
                    *pg_out = op.arg0.cast();
                }
            }
        }
        st
    });
    drop(_mcxt);
    res
}
pub(crate) fn u_pg_pgexpr_derive(
    pg: &mut c_void,
    in_p: &[*const CSiftVec],
    bs: &CSiftBatchSel,
    out: &mut c_void,
) -> Result<(), SiftError> {
    sift_pg_base::pg::pg_try_call(|| {
        sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_derive(
            mut_raw(pg),
            slice_raw(in_p),
            ref_raw(bs),
            mut_raw(out),
        );
    })
}
pub(crate) fn u_pg_json_exc(
    typid: u32,
    jcast: bool,
    pay: &[u8],
    cx: &sift_abi::HostMemCtx,
    mode: c_int,
    cls: c_int,
    fin: f64,
    res_out: &mut c_int,
    iout: &mut i64,
    fout: &mut f64,
    tout: &mut *const c_char,
    tlen: &mut u32,
) -> Result<(), SiftError> {
    use sift_pg_base::pg::{McxtOps as _, McxtRef};
    let json_int = |d: u64| match typid {
        sift_abi::pg::INT2OID => i64::from(d as i16),
        sift_abi::pg::INT4OID => i64::from(d as i32),
        sift_abi::pg::INT8OID => d as i64,
        _ => i64::from((d & 0xff) != 0),
    };
    let json_float = |d: u64| {
        if typid == sift_abi::pg::FLOAT4OID {
            sift_pg_base::pg::float4::wide(f32::from_bits(d as u32))
        } else {
            f64::from_bits(d)
        }
    };
    match mode {
        1 => {
            let cx_r = McxtRef::from_raw(cx.as_ptr());
            return cx_r.switch(|| sift_pg_agg_plan::plan::host::exec::bridge::check_json_cast(pay, typid, jcast));
        }
        2 => {
            let (st, val) = sift_pg_agg_plan::plan::pb::qual_fuse::json_float_int_rs(typid, fin)?;
            *res_out = st as c_int;
            if st == 1 {
                *iout = json_int(val.unwrap_or(0));
            }
            return Ok(());
        }
        3 => {
            let (st, _) = sift_pg_agg_plan::plan::pb::qual_fuse::json_float_int_rs(typid, fin)?;
            *res_out = st as c_int;
            return Ok(());
        }
        _ => {}
    }
    let cx_r = McxtRef::from_raw(cx.as_ptr());
    let (st, val) = cx_r.switch(|| sift_pg_agg_plan::plan::host::exec::bridge::extract_json(pay, typid, jcast))?;
    *res_out = st as c_int;
    if mode == 0 && st == 1 {
        if cls == SAGG_C_F64 as c_int {
            *fout = json_float(val.value);
        } else if cls == SAGG_C_TEXT as c_int {
            *tout = val.text.cast();
            *tlen = val.tlen;
        } else {
            *iout = json_int(val.value);
        }
    }
    Ok(())
}
pub(crate) fn u_pg_member_meta(
    spec: *const CSiftAggSpec,
    jmember: c_int,
    length: bool,
    path_out: &mut *mut c_void,
    nm_out: &mut *const c_void,
    key_out: &mut *const c_char,
    klen_out: &mut c_int,
) {
    let m = pg_list_nth((*spec).jmembers.cast::<sift_abi::PgList>().as_ref(), jmember - 1).as_ptr();
    let m_len = pg_list_len(m.cast::<sift_abi::PgList>().as_ref());
    let last = if m_len > 0 { pg_list_nth(m.cast::<sift_abi::PgList>().as_ref(), m_len - 1).as_ptr() } else { ptr::null_mut() };
    let last_is_const = !last.is_null() && (*last.cast::<sift_pg_sys::pg::Node>()).type_ == sift_pg_sys::pg::NodeTag::T_Const;
    let nm: *const c_void = if last_is_const { last.cast() } else { ptr::null() };
    let mut path: *mut c_void = sift_pg_sys::pg::list_copy_tail(m.cast(), 3).cast();
    if !path.is_null() {
        let plen = pg_list_len(path.cast::<sift_abi::PgList>().as_ref());
        if plen > 0 {
            let plast = pg_list_nth(path.cast::<sift_abi::PgList>().as_ref(), plen - 1).as_ptr();
            if !plast.is_null() && (*plast.cast::<sift_pg_sys::pg::Node>()).type_ == sift_pg_sys::pg::NodeTag::T_Const {
                path = sift_pg_sys::pg::list_truncate(path.cast(), plen - 1).cast();
            }
        }
    }
    let key: *const c_char = if length {
        c"".as_ptr()
    } else {
        leaf::primitives::StrVal::new(
            pg_list_nth(
                path.cast::<sift_abi::PgList>().as_ref(),
                pg_list_len(path.cast::<sift_abi::PgList>().as_ref()) - 1,
            )
            .as_ptr()
            .cast(),
        )
        .query()
        .arg0
        .cast()
    };
    *path_out = path;
    *nm_out = nm;
    *key_out = key;
    *klen_out = sift_pg_base::cstr::cstr_bytes(key).len() as c_int;
}
pub(crate) fn u_pg_doc_payload(
    ur: &mut CUnRun,
    i: c_int,
    tid: u64,
    from_slot: bool,
    pay_out: &mut *const c_char,
    len_out: &mut u32,
    found_out: &mut bool,
) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ur.bcx);
        let c = &ur.slices().cols[i as usize];
        let jb = if from_slot {
            let slot = ur.vet.slot;
            let mut ga = leaf::custom_scan::SlotGetattr::new(i32::from(c.heap_att), slot.cast());
            let st = ga.call(err);
            if st != SiftStatus::Ok {
                return st;
            }
            if ga.flag0 {
                ptr::null_mut()
            } else {
                let mut dj = leaf::primitives::DatumGetJsonbP::new(7, ga.value0);
                let st = dj.call(err);
                if st != SiftStatus::Ok {
                    return st;
                }
                dj.arg0
            }
        } else {
            let mut dc =
                leaf::custom_scan::F2AggDocCacheGet::new(i32::from(c.heap_att), tid, mut_raw(ur), ur.bcx.cast());
            let st = dc.call(err);
            if st != SiftStatus::Ok {
                return st;
            }
            dc.arg0.cast()
        };
        let mut found = false;
        let mut st = SiftStatus::Ok;
        if !jb.is_null() {
            let vsz = jb.cast::<u32>().read_unaligned() >> 2;
            let mut pm = leaf::custom_scan::AggJsonPayloadMember::new(vsz, jb.cast(), c.path.cast(), ur.bcx.cast());
            st = pm.call(err);
            if st == SiftStatus::Ok && pm.flag0 {
                found = true;
                *pay_out = pm.arg3.cast();
                *len_out = pm.oid2;
            }
        }
        *found_out = found;
        drop(_mcxt);
        st
    })
}
pub(crate) fn u_pg_json_arr_len(
    pay: &[u8],
    cx: &sift_abi::HostMemCtx,
    raise: bool,
    n_out: &mut i64,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    let payload = if pay.is_empty() { ptr::null_mut() } else { slice_raw(pay) };
    let len = pay.len() as u32;
    let cx_p = cx.as_ptr();
    if raise {
        return sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_plan::plan::fuse::show::sift_agg_json_array_length_raise(payload, len, cx_p);
        });
    }
    sift_pg_base::guard::call_host(|err| {
        let (status, array) = scan::AggJsonArrayLength::new(len, payload, cx_p.cast()).with_status(err);
        if status.is_ok() {
            *n_out = array.number0;
            *ok_out = array.flag0;
        }
        status
    })
}
}
