use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::f2::scope::common::Datum;
use crate::f2::scope::exec::run::abi::{CSiftScopeDerivedDim, CSiftScopeDerivedInput};
use crate::host::{pg_mcxt_alloc, pg_mcxt_current, sift_host_pg_mcxt_delete};
use crate::shared::SIFT_MEM_GEN_BLOCK;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INT4OID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
pub(crate) unsafe fn open_relation(
    oid: u32,
    f0: bool,
    f1: bool,
    p0: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, relation) = unsafe {
        match (f0, f1) {
            (true, true) => {
                let (st, r) = leaf::primitives::TryOpenRelation::new(oid, 1).with_status(err);
                (st, r.relation.cast())
            }
            (false, true) => {
                let (st, r) = leaf::primitives::TryOpenIndex::new(oid, 1).with_status(err);
                (st, r.index.cast())
            }
            (true, false) => {
                let (st, r) = leaf::primitives::TableOpen::new(oid, 1).with_status(err);
                (st, r.arg0.cast())
            }
            (false, false) => {
                let (st, r) = leaf::primitives::IndexOpen::new(oid, 1).with_status(err);
                (st, r.arg0.cast())
            }
        }
    };
    if st.is_ok() {
        unsafe { *p0 = relation };
    }
    st
}
#[inline]
pub(crate) unsafe fn close_relation(f0: bool, f1: bool, rel: *mut HostRel) -> SiftStatus {
    unsafe {
        if !rel.is_null() {
            let lock = i32::from(f1);

            if f0 {
                leaf::primitives::RelationClose {
                    arg0: rel.cast(),
                    index0: lock,
                }
                .query();
            } else {
                leaf::primitives::IndexClose::new(lock, rel.cast()).query();
            }
        }
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn relation_identity(
    rel: *mut HostRel,
    d_out: *mut Datum,
    k_out: *mut i64,
) -> SiftStatus {
    {
        let mut a = leaf::primitives::RelationGetDescr::default();
        a.arg0 = rel.cast();
        unsafe {
            a.call(ptr::null_mut());
            *k_out = i64::from((a.index1 as u8) != b'i');
            *d_out = a.oid0 as usize;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn relation_store_shape(
    f0: bool,
    rel: *mut HostRel,
    p0: *mut *mut u8,
    p1: *mut *mut u8,
    p2: *mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a = leaf::primitives::F2StoreOpen::new(rel.cast(), f0);
        crate::try_status!(unsafe { a.call(err) });
        let sc = unsafe { &*a.arg1.cast::<crate::shared::SiftColSchema>() };
        unsafe {
            *p0 = sc.cols.cast();
            *p1 = a.arg2.cast();
        }
        if !p2.is_null() {
            if f0 {
                unsafe { *p2 = ptr::null_mut() };
            } else {
                let mut rm = leaf::primitives::RelationGetDescr::new(rel.cast());
                unsafe {
                    rm.call(err);
                    *p2 = rm.arg3.cast();
                }
            }
        }
        SiftStatus::Ok
    })
}
#[inline]
pub(crate) unsafe fn encode_scope_key(
    oid: u32,
    km: *mut u8,
    d: Datum,
    k_out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::ScopeKeyCode::new(oid, km.cast(), d as u64);
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *k_out = a.number0;
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn decode_scope_key(
    oid: u32,
    km: *mut u8,
    k: i64,
    d_out: *mut Datum,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::ScopeKeyDatum::new(oid, km.cast(), k);
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *d_out = a.value0 as usize;
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn plan_keymap(
    oid: u32,
    rel: *mut HostRel,
    ord: i32,
    p0: *mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::F2ScopePlanKeymap::new(oid, ord, rel.cast());
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *p0 = a.arg0.cast();
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn release_relation(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::primitives::PgstatCountIndexScan::default();
            a.arg0 = rel.cast();
            a.call(err)
        })
    }
}
pub(crate) unsafe fn repeatable_read_state(
    p0: *mut *mut u8,
    k_out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a = leaf::custom_scan::EsSnapshot::default();
        let mut env = leaf::primitives::Catalog231::new(1);
        unsafe { env.call(err) };
        if !env.flag1 {
            unsafe { *k_out = 0 };
            return SiftStatus::Ok;
        }
        a.arg0 = unsafe { (*p0).cast() };
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            unsafe { *k_out = i64::from(a.flag0) };
        }
        st
    })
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
    de: *mut u8,
    dd: *mut CSiftScopeDerivedDim,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut iv = F2sVarFind {
            ninputs: 0,
            max_dim: 0,
            inputs: [CSiftScopeDerivedInput::default(); 32],
            bad: false,
        };
        let mut w = leaf::custom_scan::F2SFindVarWalk::new(de.cast(), (&raw mut iv).cast());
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
        let estate = unsafe { *ps.cast::<*mut u8>().add(2) };
        let mut ec = leaf::custom_scan::CreateStandaloneExprContext {
            arg0: estate.cast(),
            ..Default::default()
        };
        crate::try_status!(unsafe { ec.call(err) });
        let mut se = leaf::custom_scan::EcxtScantuple::new(ec.arg0.cast(), sl.arg0.cast());
        unsafe { se.call(err) };
        let mut ie = leaf::custom_scan::ExecInitExpr::new(de.cast(), ps);
        crate::try_status!(unsafe { ie.call(err) });
        let in_bytes = (iv.ninputs as usize) * size_of::<CSiftScopeDerivedInput>();
        let in_buf = unsafe { pg_mcxt_alloc(ptr::null_mut(), in_bytes, 0, false, err) };
        if in_buf.is_null() {
            return SiftStatus::ErrOom;
        }
        unsafe {
            sift_pg_base::guard::copy_opt(iv.inputs.as_ptr(), in_buf.cast(), iv.ninputs as usize);
            *dd = CSiftScopeDerivedDim {
                state: ie.arg0.cast(),
                slot: sl.arg0.cast(),
                ectx: ec.arg0.cast(),
                ninputs: iv.ninputs,
                inputs: in_buf.cast(),
            };
        }
        SiftStatus::Ok
    })
}
use crate::f2::scope::store::impact_members::{CSiftF2MemberRead, CSiftF2MemberRow};
pub(crate) unsafe fn f2s_pg_live_key_members(
    base: *mut u8,
    owner: *mut u8,
    is_table: bool,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    km: *mut u8,
    key: i64,
    out: &mut *mut i64,
    nout: &mut i32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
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
        let mut ss = leaf::custom_scan::ScopeSpecs::new(ord, owner.cast());
        let mut st = ss.call(err);
        let sspec = ss.arg0;
        if st == SiftStatus::Ok && !use_snap.is_null() && !sspec.is_null() {
            let heap = if is_table {
                base
            } else {
                let mut rm = leaf::primitives::RelationGetDescr::new(base.cast());
                rm.call(err);
                let mut to = leaf::primitives::TableOpen::new(rm.oid2, 1);
                st = to.call(err);
                to.arg0.cast()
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
                    let mut mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(cx));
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
                    let mut r = CSiftF2MemberRead {
                        mem: crate::shared::CSiftMemTracker {
                            name: ptr::null(),
                            root_cx: ptr::null_mut(),
                            cls: 0,
                            budget: 0,
                            soft_limit: 0,
                            hard_limit: 0,
                            peak_bytes: 0,
                            checks: 0,
                            sample_mask: 0,
                            sample_cnt: 0,
                            last_used: 0,
                            admitted_bytes: 0,
                            admit_denied: false,
                            owns_cx: false,
                            parent: ptr::null_mut(),
                            base: 0,
                        },
                        out: sm.as_mut_ptr().cast(),
                        keys: &raw const key,
                        nkeys: 1,
                        _pad132: [0; 4],
                        rows: ptr::null_mut(),
                        last: Default::default(),
                        total: 0,
                        limit: 0,
                        map: ptr::null_mut(),
                        by_key: false,
                        _pad177: [0; 7],
                        key: 0,
                    };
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
                        r.rows = sb.arg0.cast();
                    }
                    if st == SiftStatus::Ok {
                        let _scx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scx);
                        let mut rm2 = leaf::custom_scan::F2SReadMembers::new(
                            (&raw mut r).cast(),
                            heap.cast(),
                            owner.cast(),
                            sspec.cast(),
                            use_snap.cast(),
                            km.cast(),
                        );
                        st = rm2.call(err);
                        drop(_scx_mcxt);
                        sift_host_pg_mcxt_delete(scx, ptr::null_mut());
                    }
                    if st == SiftStatus::Ok && r.total <= r.limit {
                        if r.last.weight > 0 {
                            let mut sw = leaf::custom_scan::SpoolBudget::new(
                                1,
                                r.rows.cast(),
                                (&raw mut r.last).cast(),
                                size_of::<CSiftF2MemberRow>() as u64,
                            );
                            let _ = sw.call(err);
                        }
                        mcxt.take();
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
                                    arg0: r.rows.cast(),
                                    ..Default::default()
                                };
                                let _ = rw.call(err);
                                for i in 0..r.total as usize {
                                    let mut row = CSiftF2MemberRow::default();
                                    let mut rd = leaf::custom_scan::SpoolBudget::new(
                                        3,
                                        r.rows.cast(),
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
                            arg0: r.rows.cast(),
                            ..Default::default()
                        }
                        .query();
                    }
                    let memory = (&raw mut r.mem).cast();
                    leaf::primitives::MemUsed::new(memory).query();
                    leaf::primitives::MemEnd::new(memory).query();
                    mcxt.take();
                    sift_host_pg_mcxt_delete(cx, ptr::null_mut());
                }
                if !is_table {
                    let _tc = leaf::primitives::TableClose::new(heap.cast()).query();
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
    })
}
