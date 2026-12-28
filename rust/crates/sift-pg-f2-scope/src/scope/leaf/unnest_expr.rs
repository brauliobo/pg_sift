use crate::f2::scope::unnest::run::abi::CUnRun;
use crate::host::{call_c, pg_list_len, pg_list_nth, pg_mcxt_current, pg_mcxt_switch, pg_pfree};
use crate::shared::{CSiftAggSpec, CSiftAggStreamIn, CSiftBatchSel, CSiftVec, F2AggLeafArgs};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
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
    let ur = unsafe { &mut *u };
    let old = unsafe { pg_mcxt_current() };
    let mut ce = leaf::custom_scan::CreateExecutorState::default();
    let st = unsafe { ce.call(err) };
    sift_pg_base::try_status!(st);
    ur.estate = ce.arg0.cast();
    let mut ei = leaf::preaggregate::EsQueryCxt::new(ur.estate.cast());
    unsafe {
        ei.call(err);
        pg_mcxt_switch(ei.arg0.cast());
    }
    let sp = unsafe { &*ur.spec };
    ur.hqual = unsafe { (*sp.exec.cast::<CSiftAggExec>()).heap_qual };
    let mut rm = leaf::primitives::RelationGetDescr::new(heap.cast());
    let mut st = unsafe { rm.call(err) };
    if st == SiftStatus::Ok {
        let mut sl = leaf::custom_scan::MakeSingleTupleTableSlot::new(rm.arg1);
        st = unsafe { sl.call(err) };
        ur.hrow = sl.arg0.cast();
    }
    if st == SiftStatus::Ok {
        let mut ec = leaf::custom_scan::AggExecContext::new(ur.spec.cast_mut().cast());
        st = unsafe { ec.call(err) };
        ur.econtext = ec.arg0.cast();
    }
    unsafe { pg_mcxt_switch(old) };
    st
}
pub(crate) unsafe fn u_pg_prep_in_estate(
    es: *mut c_void,
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if op == 0 {
        let (st, r) = unsafe { leaf::custom_scan::AggRecfnNew::new(a0, b0).with_status(err) };
        if st == SiftStatus::Ok {
            unsafe { *out = r.arg0 };
        }
        return st;
    }
    let (_, ei) = unsafe { leaf::preaggregate::EsQueryCxt::new(es).with_status(err) };
    let old = unsafe { pg_mcxt_switch(ei.arg0.cast()) };
    let mut a = F2AggLeafArgs::default();
    a.s[0] = if op == 1 { 19 } else { 20 };
    a.p[0] = a0;
    a.p[1] = if op == 1 { es } else { b0 };
    a.p[2] = es;
    a.p[3] = c0;
    let st = unsafe { call_c(203, &mut a, err) };
    unsafe { pg_mcxt_switch(old) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p[0] };
    }
    st
}
pub(crate) unsafe fn u_pg_free_exec(
    es: *mut sift_abi::PgExecutorState,
    ec: *mut sift_abi::PgExprContext,
    slot: *mut sift_abi::HostSlot,
    rec: *mut c_void,
) {
    for (op, w, s, p) in [
        (200u32, 9u32, 16i32, slot.cast::<c_void>()),
        (201, 2, 15, ec.cast()),
        (203, 0, 16, es.cast()),
        (203, 0, 21, rec),
    ] {
        if !p.is_null() {
            let _ = unsafe { crate::host::qc(op, w, s, &[p]) };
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
    let mut a =
        leaf::custom_scan::AggRowTestsOpenExec::new(u.cast(), cb as usize as *mut c_void, arg);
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
    let mut pv = leaf::preaggregate::AggPgexprVars::new(ke);
    if unsafe { pv.call(ptr::null_mut()) } != SiftStatus::Ok
        || !pv.flag0
        || unsafe { pg_list_len(pv.arg1.cast()) } != 1
    {
        return -1;
    }
    let vu = unsafe { node_view(pg_list_nth(pv.arg1.cast(), 0), false) };
    vu.attno - 1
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
    let old = unsafe { pg_mcxt_switch(cx) };
    let mut pv = leaf::preaggregate::AggPgexprVars::new(ke);
    let mut st = unsafe { pv.call(err) };
    let mut pin = crate::shared::CSiftAggPgIn {
        typid: it,
        scale: 0,
    };
    let mut op = F2AggLeafArgs::default();
    if st == SiftStatus::Ok {
        op.w[0] = 2;
        op.s[0] = 3;
        op.s[1] = 1;
        op.p[0] = cx.cast();
        op.p[2] = ke;
        op.p[3] = pv.arg1;
        op.p[4] = (&raw mut pin).cast();
        st = unsafe { call_c(202, &mut op, err) };
    }
    if st == SiftStatus::Ok {
        let mut et = leaf::primitives::ExprType::new(3, ke);
        st = unsafe { et.call(err) };
        let mut bt = leaf::primitives::GetBaseType::new(et.oid0);
        if st == SiftStatus::Ok {
            st = unsafe { bt.call(err) };
        }
        let restype = bt.oid0;
        if st == SiftStatus::Ok {
            let pgr = op.p[0].cast::<crate::shared::CSiftAggPgExpr>();
            unsafe { (*pgr).restype = restype };
            let mut vx = leaf::custom_scan::VxOutInit::new(vx_out, cx.cast());
            st = unsafe { vx.call(err) };
        }
        if st == SiftStatus::Ok {
            let native = crate::host::sift_agg_type_native(restype);
            let vt = crate::host::sift_agg_result_vec_type(restype);
            *kt = if native { vt } else { SVEC_DATUM };
            let mut ti = leaf::primitives::GetTyplenbyval::new(restype);
            st = unsafe { ti.call(err) };
            if st == SiftStatus::Ok {
                unsafe {
                    *tl = ti.index0 as i16;
                    *tbv = ti.flag0;
                    *pg_out = op.p[0];
                }
            }
        }
    }
    unsafe { pg_mcxt_switch(old) };
    st
}
pub(crate) unsafe fn u_pg_pgexpr_derive(
    pg: *mut c_void,
    in_p: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::preaggregate::AggPgexprDerive::new(
        pg,
        in_p.cast_mut().cast(),
        bs.cast_mut().cast(),
        out,
    );
    unsafe { a.call(err) }
}
pub(crate) struct UPgJsonExcArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) cls: c_int,
    pub(crate) fin: f64,
    pub(crate) res_out: &'a0 mut c_int,
    pub(crate) iout: *mut i64,
    pub(crate) fout: &'a1 mut f64,
    pub(crate) tout: &'a2 mut *const c_char,
    pub(crate) tlen: &'a3 mut u32,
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
    }: UPgJsonExcArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([3, typid, len])
        .bs_arr([jcast])
        .ss_arr([mode, 0, cls])
        .fs_arr([fin])
        .ptrs((pay.cast_mut(), cx));
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok && mode != 1 {
        unsafe {
            *res_out = a.s[1];
            if a.s[1] == 1 {
                if mode == 2 && !iout.is_null() {
                    *iout = a.i[0];
                } else if mode == 0 {
                    if cls == SAGG_C_F64 as i32 {
                        *fout = a.f[0];
                    } else if cls == SAGG_C_TEXT as i32 {
                        *tout = a.p[2].cast();

                        *tlen = a.w[3];
                    } else if !iout.is_null() {
                        *iout = a.i[0];
                    }
                }
            }
        }
    }
    st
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
    let a = unsafe {
        leaf::custom_scan::AggMemberPath {
            index0: jmember,
            arg0: spec.cast_mut().cast(),
            ..Default::default()
        }
        .query()
    };
    let path = a.arg0;
    let key: *const c_char = if length {
        c"".as_ptr()
    } else {
        let sv = unsafe {
            leaf::primitives::StrVal::new(pg_list_nth(path.cast(), pg_list_len(path.cast()) - 1))
                .query()
        };
        sv.arg0.cast()
    };
    unsafe {
        *path_out = path;
        *nm_out = a.arg1;
        *key_out = key;
        *klen_out = CStr::from_ptr(key).to_bytes().len() as i32;
    }
}
pub(crate) struct UPgDocPayloadArgs<'a0, 'a1, 'a2> {
    pub(crate) u: *mut CUnRun,
    pub(crate) i: c_int,
    pub(crate) tid: u64,
    pub(crate) from_slot: bool,
    pub(crate) pay_out: &'a0 mut *const c_char,
    pub(crate) len_out: &'a1 mut u32,
    pub(crate) found_out: &'a2 mut bool,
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
    }: UPgDocPayloadArgs<'_, '_, '_>,
) -> SiftStatus {
    let ur = unsafe { &mut *u };
    let old = unsafe { pg_mcxt_switch(ur.bcx) };
    let c = unsafe { &*ur.cols.add(i as usize) };
    let jb = if from_slot {
        let slot = ur.vet.slot;
        let mut ga = leaf::custom_scan::SlotGetattr::new(i32::from(c.heap_att), slot);
        let st = unsafe { ga.call(err) };
        if st != SiftStatus::Ok {
            unsafe { pg_mcxt_switch(old) };
            return st;
        }
        if ga.flag0 {
            ptr::null_mut()
        } else {
            let mut dj = leaf::primitives::DatumGetJsonbP::new(7, ga.value0);
            let st = unsafe { dj.call(err) };
            if st != SiftStatus::Ok {
                unsafe { pg_mcxt_switch(old) };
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
        let st = unsafe { dc.call(err) };
        if st != SiftStatus::Ok {
            unsafe { pg_mcxt_switch(old) };
            return st;
        }
        dc.arg0
    };
    let mut found = false;
    let mut st = SiftStatus::Ok;
    if !jb.is_null() {
        let vsz = (unsafe { *jb.cast::<u32>() }) >> 2;
        let mut pm = leaf::custom_scan::AggJsonPayloadMember::new(vsz, jb, c.path, ur.bcx.cast());
        st = unsafe { pm.call(err) };
        if st == SiftStatus::Ok && pm.flag0 {
            found = true;

            *pay_out = pm.arg3.cast();
            *len_out = pm.oid2;
        }
    }
    unsafe {
        *found_out = found;
        pg_mcxt_switch(old);
    }
    st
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
    let mut a = F2AggLeafArgs::ws(0, if raise { 31 } else { 30 })
        .ws_arr([0, len])
        .ptrs((pay.cast_mut(), cx));
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok && !raise {
        *n_out = a.i[0];
        *ok_out = a.b[0];
    }
    st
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
    let wr = unsafe { &*w.cast::<CSiftScopeWeightsPrefix>() };
    let v = match sift_pg_agg_plan::plan::node::datum::vec_datum_res(
        unsafe { &*member },
        row,
        wr.col.typid,
        0,
    ) {
        Ok((v, false)) => v as usize,
        Ok((_, true)) => return false,
        Err(e) => {
            unsafe { sift_pg_base::guard::write_error(err, &e) };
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
        let mut fc = leaf::primitives::DatumGetUint32::new(C_COLLATION_OID, wr.hash, v as u64);
        if unsafe { fc.call(err) } != SiftStatus::Ok {
            return false;
        }
        fc.oid0 & wr.mask
    };
    loop {
        let e = unsafe { &*wr.entries.add(idx as usize) };
        if e.count == 0 {
            break;
        }
        let eq = if wr.hash.is_null() {
            e.member == v
        } else {
            let mut fc = leaf::primitives::DatumGetInt32::new(
                C_COLLATION_OID,
                wr.cmp,
                e.member as u64,
                v as u64,
            );
            if unsafe { fc.call(err) } != SiftStatus::Ok {
                return false;
            }
            fc.index0 == 0
        };
        if eq {
            break;
        }
        idx = (idx + 1) & wr.mask;
    }
    let wanted = unsafe { (*wr.entries.add(idx as usize)).count != 0 };
    if !wr.byval && unsafe { (*member).r#type } != SVEC_DATUM {
        unsafe { pg_pfree(v as *mut c_void) };
    }
    wanted
}
