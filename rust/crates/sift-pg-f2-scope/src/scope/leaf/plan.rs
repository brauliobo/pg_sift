use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::f2::scope::common::Datum;
use crate::f2::scope::exec::run::abi::{CSiftScopeDerivedDim, CSiftScopeDerivedInput};
use crate::host::{
    call_a, call_c, pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_switch, sift_host_pg_mcxt_delete,
};
use crate::shared::{
    A_MEM_TRACKER, A_REL_META, A_REL_OPEN_CLOSE, A_STORE_META, F2AggLeafArgs, SIFT_MEM_GEN_BLOCK,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INT4OID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::leaf;
pub(crate) unsafe fn open_relation(
    oid: u32,
    f0: bool,
    f1: bool,
    p0: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = if f1 {
        if f0 { 3 } else { 4 }
    } else if f0 {
        0
    } else {
        1
    };
    a.w[1] = oid;
    a.s[0] = 1;
    let st = unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *p0 = a.p[0] };
    }
    st
}
pub(crate) unsafe fn close_relation(f0: bool, f1: bool, rel: *mut HostRel) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    if !rel.is_null() {
        a.w[0] = if f0 { 8 } else { 7 };
        a.s[0] = i32::from(f1);
        a.p[0] = rel.cast();
        unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, ptr::null_mut()) };
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn relation_identity(
    rel: *mut HostRel,
    d_out: *mut Datum,
    k_out: *mut i64,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    a.p[0] = rel.cast();
    unsafe {
        call_a(A_REL_META, &mut a, ptr::null_mut());
        *k_out = i64::from((a.s[1] as u8) != b'i');
        *d_out = a.w[0] as usize;
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn relation_store_shape(
    f0: bool,
    rel: *mut HostRel,
    p0: *mut *mut c_void,
    p1: *mut *mut c_void,
    p2: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    a.p[0] = rel.cast();
    a.b[0] = f0;
    crate::try_status!(unsafe { call_a(A_STORE_META, &mut a, err) });
    let sc = unsafe { &*a.p[1].cast::<crate::shared::SiftColSchema>() };
    unsafe {
        *p0 = sc.cols.cast();
        *p1 = a.p[2];
    }
    if !p2.is_null() {
        if f0 {
            unsafe { *p2 = ptr::null_mut() };
        } else {
            let mut rm = leaf::primitives::RelationGetDescr::new(rel.cast());
            unsafe {
                rm.call(err);
                *p2 = rm.arg3;
            }
        }
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn encode_scope_key(
    oid: u32,
    km: *mut c_void,
    d: Datum,
    k_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::ScopeKeyCode::new(oid, km, d as u64);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *k_out = a.number0 };
    }
    st
}
pub(crate) unsafe fn decode_scope_key(
    oid: u32,
    km: *mut c_void,
    k: i64,
    d_out: *mut Datum,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::ScopeKeyDatum::new(oid, km, k);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *d_out = a.value0 as usize };
    }
    st
}
pub(crate) unsafe fn plan_keymap(
    oid: u32,
    rel: *mut HostRel,
    ord: i32,
    p0: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::F2ScopePlanKeymap::new(oid, ord, rel.cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *p0 = a.arg0 };
    }
    st
}
pub(crate) unsafe fn release_relation(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 8;
    a.p[0] = rel.cast();
    unsafe { call_a(A_REL_META, &mut a, err) }
}
pub(crate) unsafe fn repeatable_read_state(
    p0: *mut *mut c_void,
    k_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    let mut env = leaf::primitives::Catalog231::new(1);
    unsafe { env.call(err) };
    if !env.flag1 {
        unsafe { *k_out = 0 };
        return SiftStatus::Ok;
    }
    a.w[0] = 3;
    a.s[0] = 15;
    a.p[0] = unsafe { *p0 };
    let st = unsafe { call_c(201, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *k_out = i64::from(a.b[0]) };
    }
    st
}

#[repr(C)]
struct F2sVarFind {
    ninputs: c_int,
    max_dim: c_int,
    inputs: [CSiftScopeDerivedInput; 32],
    bad: bool,
}
pub(crate) unsafe fn f2s_pg_derived_init(
    css: *mut sift_abi::PgCustomScanState,
    de: *mut c_void,
    dd: *mut CSiftScopeDerivedDim,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut iv: F2sVarFind = FromZeros::new_zeroed();
    let mut w = leaf::custom_scan::F2SFindVarWalk::new(de, (&raw mut iv).cast());
    crate::try_status!(unsafe { w.call(err) });
    let ok = !iv.bad && iv.ninputs > 0;
    *ok_out = ok;
    if !ok {
        return SiftStatus::Ok;
    }
    let mut td = leaf::custom_scan::CreateTemplateTupleDesc::new(iv.max_dim + 1);
    let st = unsafe { td.call(err) };
    sift_pg_base::try_status!(st);
    let desc = td.arg0;
    for a_idx in 0..=iv.max_dim {
        let mut e = leaf::custom_scan::TupleDescInitEntry::new(INT4OID, a_idx + 1, -1, desc);
        let _ = unsafe { e.call(err) };
    }
    for i in 0..iv.ninputs as usize {
        let inp = iv.inputs[i];
        let att = inp.dim + 1;
        let mut e =
            leaf::custom_scan::TupleDescInitEntry::new(inp.in_type, att, inp.in_typmod, desc);
        let _ = unsafe { e.call(err) };
        if inp.in_collid != 0 {
            let mut co =
                leaf::custom_scan::TupleDescInitEntryCollation::new(inp.in_collid, att, desc);
            let _ = unsafe { co.call(err) };
        }
    }
    let _ = unsafe { leaf::custom_scan::TupdescFinalize::new(desc).with_status(err) };
    let (st, sl) =
        unsafe { leaf::custom_scan::MakeSingleTupleTableSlot::new(desc).with_status(err) };
    sift_pg_base::try_status!(st);
    let mut m = leaf::custom_scan::Spec::new(css.cast());
    unsafe { m.call(err) };
    let ps = m.arg6;
    let estate = unsafe { *ps.cast::<*mut c_void>().add(2) };
    let mut ec = leaf::custom_scan::CreateStandaloneExprContext {
        arg0: estate,
        ..Default::default()
    };
    crate::try_status!(unsafe { ec.call(err) });
    let mut se = leaf::custom_scan::EcxtScantuple::new(ec.arg0, sl.arg0);
    unsafe { se.call(err) };
    let mut ie = leaf::custom_scan::ExecInitExpr::new(de, ps);
    crate::try_status!(unsafe { ie.call(err) });
    let in_bytes = (iv.ninputs as usize) * size_of::<CSiftScopeDerivedInput>();
    let in_buf = unsafe { pg_mcxt_alloc(ptr::null_mut(), in_bytes, 0, false, err) };
    if in_buf.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe {
        ptr::copy_nonoverlapping(iv.inputs.as_ptr(), in_buf.cast(), iv.ninputs as usize);
        *dd = CSiftScopeDerivedDim {
            state: ie.arg0,
            slot: sl.arg0,
            ectx: ec.arg0,
            ninputs: iv.ninputs,
            inputs: in_buf.cast(),
        };
    }
    SiftStatus::Ok
}
use crate::f2::scope::store::impact_members::{CSiftF2MemberRead, CSiftF2MemberRow};
pub(crate) struct F2sPgLiveKeyMembersArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) base: *mut c_void,
    pub(crate) owner: *mut c_void,
    pub(crate) is_table: bool,
    pub(crate) ord: i32,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) km: *mut c_void,
    pub(crate) key: i64,
    pub(crate) out: &'a0 mut *mut i64,
    pub(crate) nout: &'a1 mut i32,
    pub(crate) ok_out: &'a2 mut bool,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
pub(crate) unsafe fn f2s_pg_live_key_members(
    F2sPgLiveKeyMembersArgs {
        base,
        owner,
        is_table,
        ord,
        snap,
        km,
        key,
        out,
        nout,
        ok_out,
        err,
    }: F2sPgLiveKeyMembersArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        *nout = 0;
        *ok_out = false;
        let use_snap = if !snap.is_null() {
            snap
        } else {
            let mut sn = leaf::custom_scan::F2SFreshSnapshot::new(true);
            crate::try_status!(sn.call(err));
            sn.arg0.cast()
        };
        let mut ss = leaf::custom_scan::ScopeSpecs::new(ord, owner);
        let mut st = ss.call(err);
        let sspec = ss.arg0;
        if st == SiftStatus::Ok && !use_snap.is_null() && !sspec.is_null() {
            let heap = if is_table {
                base
            } else {
                let mut rm = leaf::primitives::RelationGetDescr::new(base);
                rm.call(err);
                let mut to = leaf::primitives::TableOpen::new(rm.oid2, 1);
                st = to.call(err);
                to.arg0
            };
            if st == SiftStatus::Ok && !heap.is_null() {
                let old = pg_mcxt_current();
                let mut c1 = leaf::primitives::MemAllocsetExactCreate::new(
                    old.cast(),
                    (c"sift scope cover members".as_ptr().cast_mut()).cast(),
                );
                st = c1.call(err);
                let cx: *mut HostMemCtx = c1.arg0.cast();
                if st == SiftStatus::Ok {
                    pg_mcxt_switch(cx);
                    let mut c2 = leaf::primitives::MemAllocsetExactCreate::new(
                        cx.cast(),
                        (c"sift cover cursor".as_ptr().cast_mut()).cast(),
                    );
                    st = c2.call(err);
                    let scx: *mut HostMemCtx = c2.arg0.cast();
                    let mut mb = leaf::primitives::MemBudgetBytes::new(SIFT_BUDGET_WORK_MEM, 1, 1);
                    mb.call(err);
                    let share = ((mb.value0 as usize) / 4).max(SIFT_MEM_GEN_BLOCK);
                    let mut sm = [0u64; 16];
                    let mut r: CSiftF2MemberRead = FromZeros::new_zeroed();
                    r.out = sm.as_mut_ptr().cast();
                    r.keys = &raw const key;
                    r.nkeys = 1;
                    let mut ms = leaf::primitives::MemInitSub::new(
                        (&raw mut r.mem).cast(),
                        (c"agg_scope_dedup".as_ptr().cast_mut()).cast(),
                        cx.cast(),
                        share as u64,
                    );
                    ms.call(err);
                    r.limit = (share / (size_of::<i64>() + size_of::<u32>()))
                        .min((i32::MAX - 1) as usize) as u32;
                    let mut sb = leaf::custom_scan::SpoolBudget {
                        value0: (share / 16) as u64,
                        ..Default::default()
                    };
                    if st == SiftStatus::Ok {
                        st = sb.call(err);
                        r.rows = sb.arg0;
                    }
                    if st == SiftStatus::Ok {
                        pg_mcxt_switch(scx);
                        let mut rm2 = leaf::custom_scan::F2SReadMembers::new(
                            (&raw mut r).cast(),
                            heap,
                            owner,
                            sspec,
                            use_snap.cast(),
                            km,
                        );
                        st = rm2.call(err);
                        pg_mcxt_switch(cx);
                        sift_host_pg_mcxt_delete(scx, ptr::null_mut());
                    }
                    if st == SiftStatus::Ok && r.total <= r.limit {
                        if r.last.weight > 0 {
                            let mut sw = leaf::custom_scan::SpoolBudget::new(
                                1,
                                r.rows,
                                (&raw mut r.last).cast(),
                                size_of::<CSiftF2MemberRow>() as u64,
                            );
                            let _ = sw.call(err);
                        }
                        pg_mcxt_switch(old);
                        *nout = r.total as i32;
                        if r.total > 0 {
                            let buf = pg_mcxt_alloc(
                                ptr::null_mut(),
                                (r.total as usize) * size_of::<i64>(),
                                0,
                                false,
                                err,
                            )
                            .cast::<i64>();
                            if !buf.is_null() {
                                *out = buf;
                                let mut rw = leaf::custom_scan::SpoolBudget {
                                    index1: 2,
                                    arg0: r.rows,
                                    ..Default::default()
                                };
                                let _ = rw.call(err);
                                for i in 0..r.total as usize {
                                    let mut row = CSiftF2MemberRow::default();
                                    let mut rd = leaf::custom_scan::SpoolBudget::new(
                                        3,
                                        r.rows,
                                        (&raw mut row).cast(),
                                        size_of::<CSiftF2MemberRow>() as u64,
                                    );
                                    let _ = rd.call(err);
                                    *buf.add(i) = row.id;
                                }
                            }
                        }
                        *ok_out = true;
                    }
                    if !r.rows.is_null() {
                        let _cl = leaf::custom_scan::SpoolBudget {
                            index1: 4,
                            arg0: r.rows,
                            ..Default::default()
                        }
                        .query();
                    }
                    let mut mu = F2AggLeafArgs::ws(5, 0).ptrs((&raw mut r.mem,));
                    call_a(A_MEM_TRACKER, &mut mu, ptr::null_mut());
                    mu.w[0] = 1;
                    call_a(A_MEM_TRACKER, &mut mu, ptr::null_mut());
                    pg_mcxt_switch(old);
                    sift_host_pg_mcxt_delete(cx, ptr::null_mut());
                }
                if !is_table {
                    let _tc = leaf::primitives::TableClose::new(heap).query();
                }
            }
        }
        if snap.is_null() && !use_snap.is_null() {
            let _ur = leaf::custom_scan::F2SFreshSnapshot {
                arg0: use_snap.cast(),
                ..Default::default()
            }
            .query();
        }
        st
    }
}

sift_pg_base::from_zeros!(F2sVarFind);
