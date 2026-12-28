use crate::f2::scope::unnest::run::abi::CUnRun;
use crate::host::{pg_list_len, pg_list_nth, pg_mcxt_current, pg_mcxt_switch, pg_pfree};
use crate::shared::{CSiftAggSpec, CSiftAggStreamIn, CSiftBatchSel, CSiftVec};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use leaf::custom_scan as scan;
use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT, SVEC_DATUM};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec;
use sift_pg_base::abi::consts_shared::C_COLLATION_OID;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
pub(crate) unsafe fn u_pg_estate_open(
    u: *mut CUnRun,
    heap: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ur = { &mut *u };
        let old = { pg_mcxt_current() };
        let mut ce = leaf::custom_scan::CreateExecutorState::default();
        let st = { ce.call(err) };
        sift_pg_base::try_status!(st);
        ur.estate = ce.arg0.cast();
        let mut ei = leaf::preaggregate::EsQueryCxt::new(ur.estate.cast());
        {
            ei.call(err);
            pg_mcxt_switch(ei.arg0.cast());
        }
        let sp = { &*ur.spec };
        ur.hqual = (*sp.exec.cast::<CSiftAggExec>()).heap_qual;
        let mut rm = leaf::primitives::RelationGetDescr::new(heap.cast());
        let mut st = { rm.call(err) };
        if st == SiftStatus::Ok {
            let mut sl = leaf::custom_scan::MakeSingleTupleTableSlot::new(rm.arg1.cast());
            st = sl.call(err);
            ur.hrow = sl.arg0.cast();
        }
        if st == SiftStatus::Ok {
            let mut ec = leaf::custom_scan::AggExecContext::new(ur.spec.cast_mut().cast());
            st = ec.call(err);
            ur.econtext = ec.arg0.cast();
        }
        {
            pg_mcxt_switch(old)
        };
        st
    }
}
pub(crate) unsafe fn u_pg_prep_in_estate(
    es: *mut sift_abi::PgExplainState,
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if op == 0 {
            let (st, r) = { leaf::custom_scan::AggRecfnNew::new(a0, b0.cast()).with_status(err) };
            if st == SiftStatus::Ok {
                {
                    *out = r.arg0
                };
            }
            return st;
        }
        let (_, ei) = { leaf::preaggregate::EsQueryCxt::new(es.cast()).with_status(err) };
        let old = { pg_mcxt_switch(ei.arg0.cast()) };
        let (st, result) = if op == 1 {
            let (status, prepared) =
                { scan::PrepareExpr::new(a0.cast(), es.cast()).with_status(err) };
            (status, prepared.expr)
        } else {
            let (status, probe) = {
                scan::OpenLateProbe::new(a0.cast(), b0.cast(), es.cast(), c0.cast())
                    .with_status(err)
            };
            (status, probe.keys.cast())
        };
        {
            pg_mcxt_switch(old)
        };
        if st.is_ok() {
            {
                *out = result.cast()
            };
        }
        st
    }
}
pub(crate) unsafe fn u_pg_free_exec(
    es: *mut sift_abi::PgExecutorState,
    ec: *mut sift_abi::PgExprContext,
    slot: *mut sift_abi::HostSlot,
    rec: *mut c_void,
) {
    use leaf::custom_scan::{
        ExecDropSingleTupleTableSlot, FreeExecutorState, FreeExprContext, FreeRecordFunction,
    };
    unsafe {
        if !slot.is_null() {
            ExecDropSingleTupleTableSlot::new(slot.cast()).query();
        }
        if !ec.is_null() {
            FreeExprContext::new(ec.cast()).query();
        }
        if !es.is_null() {
            FreeExecutorState::new(es.cast()).query();
        }
        if !rec.is_null() {
            FreeRecordFunction::new(rec.cast()).query();
        }
    }
}
pub(crate) unsafe fn u_pg_row_tests_open(
    u: *mut CUnRun,
    cb: unsafe extern "C" fn(
        *mut c_void,
        *const crate::f2::scope::unnest::run::abi::CSiftAggCol,
    ) -> c_int,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggRowTestsOpenExec::new(
        u.cast(),
        core::ptr::with_exposed_provenance_mut(cb as usize),
        arg,
    );
    unsafe { a.call(err) }
}
pub(crate) unsafe fn u_pg_row_tests_eval(
    u: *mut CUnRun,
    in_p: *const CSiftAggStreamIn,
    rem: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggRowTestsEvalMask::new(rem, u.cast(), in_p.cast_mut().cast());
    unsafe { a.call(err) }
}
pub(crate) unsafe fn u_pg_kexpr_var(ke: *mut c_void) -> c_int {
    unsafe {
        let mut pv = leaf::preaggregate::AggPgexprVars::new(ke.cast());
        if { pv.call(ptr::null_mut()) } != SiftStatus::Ok || !pv.flag0 || {
            pg_list_len(pv.arg1.cast())
        } != 1
        {
            return -1;
        }
        let vu = { node_view(pg_list_nth(pv.arg1.cast(), 0).cast(), false) };
        vu.attno - 1
    }
}
pub(crate) struct UPgKexprOpenArgs<'a0, 'a1, 'a2> {
    pub(crate) cx: *mut sift_abi::HostMemCtx,
    pub(crate) ke: *mut c_void,
    pub(crate) it: u32,
    pub(crate) pg_out: *mut *mut c_void,
    pub(crate) vx_out: *mut c_void,
    pub(crate) kt: &'a0 mut u32,
    pub(crate) tl: &'a1 mut i16,
    pub(crate) tbv: &'a2 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_kexpr_open(
    UPgKexprOpenArgs {
        cx,
        ke,
        it,
        pg_out,
        vx_out,
        kt,
        tl,
        tbv,
        err,
    }: UPgKexprOpenArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let old = { pg_mcxt_switch(cx) };
        let mut pv = leaf::preaggregate::AggPgexprVars::new(ke.cast());
        let mut st = { pv.call(err) };
        let mut pin = crate::shared::CSiftAggPgIn {
            typid: it,
            scale: 0,
        };
        let mut op = leaf::custom_scan::AggPgexprOpen::default();
        if st == SiftStatus::Ok {
            op.index1 = 1;
            op.arg0 = cx.cast();
            op.arg2 = ke.cast();
            op.arg3 = pv.arg1.cast();
            op.arg4 = (&raw mut pin).cast();
            st = op.call(err);
        }
        if st == SiftStatus::Ok {
            let mut et = leaf::primitives::ExprType::new(3, ke.cast());
            st = et.call(err);
            let mut bt = leaf::primitives::GetBaseType::new(et.oid0);
            if st == SiftStatus::Ok {
                st = bt.call(err);
            }
            let restype = bt.oid0;
            if st == SiftStatus::Ok {
                let pgr = op.arg0.cast::<crate::shared::CSiftAggPgExpr>();
                {
                    (*pgr).restype = restype
                };
                let mut vx = leaf::custom_scan::VxOutInit::new(vx_out.cast(), cx.cast());
                st = vx.call(err);
            }
            if st == SiftStatus::Ok {
                let native = crate::host::sift_agg_type_native(restype);
                let vt = crate::host::sift_agg_result_vec_type(restype);
                *kt = if native { vt } else { SVEC_DATUM };
                let mut ti = leaf::primitives::GetTyplenbyval::new(restype);
                st = ti.call(err);
                if st == SiftStatus::Ok {
                    {
                        *tl = ti.index0 as i16;
                        *tbv = ti.flag0;
                        *pg_out = op.arg0.cast();
                    }
                }
            }
        }
        {
            pg_mcxt_switch(old)
        };
        st
    }
}
pub(crate) unsafe fn u_pg_pgexpr_derive(
    pg: *mut c_void,
    in_p: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::preaggregate::AggPgexprDerive::new(
        pg.cast(),
        in_p.cast_mut().cast(),
        bs.cast_mut().cast(),
        out.cast(),
    );
    unsafe { a.call(err) }
}
pub(crate) struct UPgJsonExcArgs<'a0, 'a1> {
    pub(crate) cls: c_int,
    pub(crate) fin: f64,
    pub(crate) res_out: &'a0 mut c_int,
    pub(crate) iout: *mut i64,
    pub(crate) fout: *mut f64,
    pub(crate) tout: *mut *const c_char,
    pub(crate) tlen: &'a1 mut u32,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_json_exc(
    typid: u32,
    jcast: bool,
    pay: *const c_char,
    len: u32,
    cx: *mut sift_abi::HostMemCtx,
    mode: c_int,
    UPgJsonExcArgs {
        cls,
        fin,
        res_out,
        iout,
        fout,
        tout,
        tlen,
        err,
    }: UPgJsonExcArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let payload = pay.cast_mut().cast();
        match mode {
            1 => {
                return {
                    scan::AggJsonExceptionRaise::new(typid, len, jcast, payload, cx.cast())
                        .call(err)
                };
            }
            2 => {
                let (status, conversion) = { scan::JsonFloatInt::new(typid, fin).with_status(err) };
                if status.is_ok() {
                    *res_out = conversion.result;
                    if conversion.result == 1 && !iout.is_null() {
                        {
                            *iout = conversion.integer
                        };
                    }
                }
                return status;
            }
            3 => {
                let (status, check) = { scan::JsonFloatCheck::new(typid, fin).with_status(err) };
                if status.is_ok() {
                    *res_out = check.result;
                }
                return status;
            }
            _ => {}
        }
        let (status, value) = {
            scan::ReadJson::new(payload.cast(), cx.cast(), typid, len, cls, jcast, fin)
                .with_status(err)
        };
        if status.is_ok() {
            *res_out = value.result;
            if mode == 0 && value.result == 1 {
                if cls == SAGG_C_F64 as c_int && !fout.is_null() {
                    {
                        *fout = value.float
                    };
                } else if cls == SAGG_C_TEXT as c_int {
                    if !tout.is_null() {
                        {
                            *tout = value.text.cast()
                        };
                    }
                    *tlen = value.text_length;
                } else if !iout.is_null() {
                    {
                        *iout = value.integer
                    };
                }
            }
        }
        status
    }
}
pub(crate) unsafe fn u_pg_member_meta(
    spec: *const CSiftAggSpec,
    jmember: c_int,
    length: bool,
    path_out: &mut *mut c_void,
    nm_out: &mut *const c_void,
    key_out: &mut *const c_char,
    klen_out: &mut c_int,
) {
    unsafe {
        let a = {
            sift_pg_base::req!(leaf::custom_scan::AggMemberPath; index0: jmember, arg0: spec.cast_mut().cast())
        .query()
        };
        let path = a.arg0;
        let key: *const c_char = if length {
            c"".as_ptr()
        } else {
            let sv = {
                leaf::primitives::StrVal::new(
                    pg_list_nth(path.cast(), pg_list_len(path.cast()) - 1).cast(),
                )
                .query()
            };
            sv.arg0.cast()
        };
        {
            *path_out = path;
            *nm_out = a.arg1.cast();
            *key_out = key;
            *klen_out = CStr::from_ptr(key).to_bytes().len() as c_int;
        }
    }
}
pub(crate) struct UPgDocPayloadArgs<'a0, 'a1> {
    pub(crate) u: *mut CUnRun,
    pub(crate) i: c_int,
    pub(crate) tid: u64,
    pub(crate) from_slot: bool,
    pub(crate) pay_out: *mut *const c_char,
    pub(crate) len_out: &'a0 mut u32,
    pub(crate) found_out: &'a1 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_doc_payload(
    UPgDocPayloadArgs {
        u,
        i,
        tid,
        from_slot,
        pay_out,
        len_out,
        found_out,
        err,
    }: UPgDocPayloadArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let ur = { &mut *u };
        let old = { pg_mcxt_switch(ur.bcx) };
        let c = { &*ur.cols.add(i as usize) };
        let jb = if from_slot {
            let slot = ur.vet.slot;
            let mut ga = leaf::custom_scan::SlotGetattr::new(i32::from(c.heap_att), slot.cast());
            let st = { ga.call(err) };
            if st != SiftStatus::Ok {
                {
                    pg_mcxt_switch(old)
                };
                return st;
            }
            if ga.flag0 {
                ptr::null_mut()
            } else {
                let mut dj = leaf::primitives::DatumGetJsonbP::new(7, ga.value0);
                let st = { dj.call(err) };
                if st != SiftStatus::Ok {
                    {
                        pg_mcxt_switch(old)
                    };
                    return st;
                }
                dj.arg0
            }
        } else {
            let mut dc = leaf::custom_scan::F2AggDocCacheGet::new(
                i32::from(c.heap_att),
                tid,
                u.cast(),
                ur.bcx.cast(),
            );
            let st = { dc.call(err) };
            if st != SiftStatus::Ok {
                {
                    pg_mcxt_switch(old)
                };
                return st;
            }
            dc.arg0.cast()
        };
        let mut found = false;
        let mut st = SiftStatus::Ok;
        if !jb.is_null() {
            let vsz = ({ *jb.cast::<u32>() }) >> 2;
            let mut pm = leaf::custom_scan::AggJsonPayloadMember::new(
                vsz,
                jb.cast(),
                c.path.cast(),
                ur.bcx.cast(),
            );
            st = pm.call(err);
            if st == SiftStatus::Ok && pm.flag0 {
                found = true;
                {
                    *pay_out = pm.arg3.cast();
                    *len_out = pm.oid2;
                }
            }
        }
        {
            *found_out = found;
            pg_mcxt_switch(old);
        }
        st
    }
}
pub(crate) unsafe fn u_pg_json_arr_len(
    pay: *const c_char,
    len: u32,
    cx: *mut sift_abi::HostMemCtx,
    raise: bool,
    n_out: &mut i64,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let payload = pay.cast_mut().cast();
    if raise {
        return unsafe { scan::AggJsonArrayLengthRaise::new(len, payload, cx.cast()).call(err) };
    }
    let (status, array) =
        unsafe { scan::AggJsonArrayLength::new(len, payload, cx.cast()).with_status(err) };
    if status.is_ok() {
        *n_out = array.number0;
        *ok_out = array.flag0;
    }
    status
}
#[repr(C)]
struct CSiftScopeWeightEntry {
    member: usize,
    count: u32,
    _pad: u32,
}
#[repr(C)]
struct CSiftScopeWeightsPrefix {
    col: crate::shared::CSiftAggCol,
    cmp: *mut c_void,
    hash: *mut c_void,
    entries: *const CSiftScopeWeightEntry,
    mask: u32,
    typlen: i16,
    byval: bool,
    sorted: *const i64,
    nsorted: u32,
}
pub(crate) unsafe fn u_pg_scope_row_wanted(
    w: *const c_void,
    member: *const CSiftVec,
    row: u16,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let wr = { &*w.cast::<CSiftScopeWeightsPrefix>() };
        let v = match sift_pg_agg_plan::plan::node::datum::vec_datum_res(
            &*member,
            row,
            wr.col.typid,
            0,
        ) {
            Ok((v, false)) => v as usize,
            Ok((_, true)) => return false,
            Err(e) => {
                {
                    sift_pg_base::guard::write_error(err, &e)
                };
                return false;
            }
        };
        let mut idx = if wr.hash.is_null() {
            let mut x = v as u64;
            x ^= x >> 33;
            x = x.wrapping_mul(0xff51afd7ed558ccd);
            x ^= x >> 33;
            x = x.wrapping_mul(0xc4ceb9fe1a85ec53);
            x ^= x >> 33;
            (x as u32) & wr.mask
        } else {
            let mut fc =
                leaf::primitives::DatumGetUint32::new(C_COLLATION_OID, wr.hash.cast(), v as u64);
            if { fc.call(err) } != SiftStatus::Ok {
                return false;
            }
            fc.oid0 & wr.mask
        };
        loop {
            let e = { &*wr.entries.add(idx as usize) };
            if e.count == 0 {
                break;
            }
            let eq = if wr.hash.is_null() {
                e.member == v
            } else {
                let mut fc = leaf::primitives::DatumGetInt32::new(
                    C_COLLATION_OID,
                    wr.cmp.cast(),
                    e.member as u64,
                    v as u64,
                );
                if { fc.call(err) } != SiftStatus::Ok {
                    return false;
                }
                fc.index0 == 0
            };
            if eq {
                break;
            }
            idx = (idx + 1) & wr.mask;
        }
        let wanted = { (*wr.entries.add(idx as usize)).count != 0 };
        if !wr.byval && { (*member).r#type } != SVEC_DATUM {
            {
                pg_pfree((v as *mut u8).cast())
            };
        }
        wanted
    }
}
