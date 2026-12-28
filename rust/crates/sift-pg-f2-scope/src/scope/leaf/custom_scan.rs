use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::f2::scope::common::Datum;
use crate::f2::scope::exec::run::abi::CScopeStateTail;
use crate::host::{
    call_a, call_c, pg_mcxt_alloc, pg_mcxt_switch, pg_pfree, sift_host_pg_mcxt_delete,
};
use crate::shared::{
    A_DATUM_OP, A_ERR_OP, A_FUNC_TZ_OP, F2AggLeafArgs, INT4_LESS_OP, SiftScopeShapeC,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{BYTEAOID, INT4OID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::consts_shared::C_COLLATION_OID;
use sift_pg_f2_storage::storage::leaf;
#[repr(C)]
pub struct F2sMergePgCtx {
    pub cx: *mut HostMemCtx,
    pub buffer: *mut HostMemCtx,
    pub grp_cx: *mut HostMemCtx,
    pub compare: *mut c_void,
    pub key_lt: u32,
    pub sort: *mut c_void,
    pub desc: *mut c_void,
    pub put: *mut c_void,
    pub get: *mut c_void,
}
pub(crate) unsafe fn f2s_pg_state_tail(
    st: *mut sift_abi::PgCustomScanState,
) -> *mut CScopeStateTail {
    let a = unsafe { leaf::custom_scan::Spec::new(st.cast()).query() };
    a.arg0.cast()
}
pub(crate) unsafe fn f2s_pg_scope_view(
    sc: *const sift_abi::HostScope,
    ptrs: *mut *const c_void,
    shape: *mut SiftScopeShapeC,
    ints: *mut i32,
) {
    let _a = unsafe {
        leaf::custom_scan::Entity::new(sc.cast_mut().cast(), ptrs.cast(), shape.cast(), ints.cast())
            .query()
    };
}
pub(crate) fn f2s_pg_phase_visit(id: u32) {
    if id < 10 {
        let _a = unsafe { leaf::primitives::LeafAPhaseVisit::new(50 + (id as i32)).query() };
    }
}
pub(crate) unsafe fn store_result_row(
    st: *mut sift_abi::PgCustomScanState,
    v: *mut Datum,
    n: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m = leaf::custom_scan::Spec::new(st.cast());
    unsafe { m.call(err) };
    let tail: *mut CScopeStateTail = m.arg0.cast();
    let scan_slot = m.arg8;

    let tr = unsafe { &mut *tail };

    let old = unsafe { pg_mcxt_switch(tr.rcx) };
    let mut sl = leaf::custom_scan::TtsValues::new(21, scan_slot);
    unsafe { sl.call(err) };
    let td = sl.arg2;
    if tr.ts.is_null() {
        let mut ts = leaf::custom_scan::TuplestoreBeginHeap::default();
        let st1 = unsafe { ts.call(err) };
        if st1 != SiftStatus::Ok {
            unsafe { pg_mcxt_switch(old) };
            return st1;
        }
        tr.ts = ts.arg0;
        let mut mk = leaf::custom_scan::MakeSingleTupleTableSlot {
            flag0: true,
            arg0: td,
        };
        let st2 = unsafe { mk.call(err) };
        if st2 != SiftStatus::Ok {
            unsafe { pg_mcxt_switch(old) };
            return st2;
        }
        tr.ts_slot = mk.arg0;
    }
    let mut pv = leaf::custom_scan::TuplestorePutvalues::new(tr.ts, td, v.cast(), n.cast());
    let st3 = unsafe { pv.call(err) };
    if st3 == SiftStatus::Ok {
        tr.nrows += 1;
        if (tr.nrows & 255) == 0 && tr.mt_init {
            let mut mu = leaf::primitives::MemUsed::new((&raw mut tr.mt).cast());
            unsafe { mu.call(err) };
        }
    }
    unsafe { pg_mcxt_switch(old) };
    st3
}
pub(crate) unsafe fn scan_column_type(
    st: *mut sift_abi::PgCustomScanState,
    i0: i32,
    oid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m = leaf::custom_scan::Spec::new(st.cast());
    unsafe { m.call(err) };
    let scan_slot = m.arg8;

    let mut sl = leaf::custom_scan::TtsValues::new(21, scan_slot);
    unsafe { sl.call(err) };
    let mut at = leaf::primitives::TupleDescAttr::new(9, i0 + 1, sl.arg2);
    unsafe {
        at.call(err);
        *oid_out = at.oid0;
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn fallback_reason(
    st: *mut sift_abi::PgCustomScanState,
    f0: bool,
    f1: bool,
    s_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m = leaf::custom_scan::Spec::new(st.cast());
    unsafe { m.call(err) };

    let mut r = leaf::custom_scan::AggScopeRepairReason::new(f0, f1);
    unsafe {
        r.call(err);
        *s_out = r.arg0.cast();
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn start_memory_tracking(
    st: *mut sift_abi::PgCustomScanState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m = leaf::custom_scan::Spec::new(st.cast());
    unsafe { m.call(err) };
    let tail: *mut CScopeStateTail = m.arg0.cast();

    let tr = unsafe { &mut *tail };

    if true && !tr.mt_init {
        let mut mi = leaf::primitives::MemInit {
            arg0: (&raw mut tr.mt).cast(),
            arg1: (c"agg_scope_summary".as_ptr().cast_mut()).cast(),
            arg2: tr.rcx.cast(),
            index0: SIFT_BUDGET_WORK_MEM,
            index1: 1,
            index2: 1,
            ..Default::default()
        };
        crate::try_status!(unsafe { mi.call(err) });
        tr.mt_init = true;
    }
    SiftStatus::Ok
}

pub(crate) struct F2sPgMergeOpArgs {
    pub(crate) p_out: *mut *mut c_void,
    pub(crate) sz_out: *mut usize,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn f2s_pg_merge_op(
    ptr_io: &mut *mut c_void,
    op: i32,
    flag: bool,
    key_type: u32,
    key_len: *mut i16,
    key_byval: *mut bool,
    F2sPgMergeOpArgs { p_out, sz_out, err }: F2sPgMergeOpArgs,
) -> SiftStatus {
    let mc: *mut F2sMergePgCtx = { (*ptr_io).cast() };
    if op == 0 {
        if !mc.is_null() {
            let r = unsafe { &*mc };
            if !r.sort.is_null() {
                let mut a = F2AggLeafArgs::ws(9, 13).ptrs((r.sort,));
                unsafe { call_c(200, &mut a, ptr::null_mut()) };
                a.s[0] = 16;
                a.p[0] = r.put;
                unsafe { call_c(200, &mut a, ptr::null_mut()) };
                a.p[0] = r.get;
                unsafe { call_c(200, &mut a, ptr::null_mut()) };
                let _ft = unsafe { leaf::custom_scan::FreeTupleDesc::new(r.desc).query() };
            }
            unsafe { sift_host_pg_mcxt_delete(r.cx, ptr::null_mut()) };
        }
        return SiftStatus::Ok;
    }
    if op == 1 {
        let r = unsafe { &*mc };
        unsafe {
            *p_out = r.buffer.cast();
            *p_out.add(1) = r.grp_cx.cast();
            *p_out.add(2) = r.compare;
        }
        return SiftStatus::Ok;
    }
    if op == 2 {
        let mut c1 = leaf::primitives::MemAllocsetCreate::new(
            ptr::null_mut::<core::ffi::c_void>(),
            (c"sift scope merge".as_ptr().cast_mut()).cast(),
        );
        crate::try_status!(unsafe { c1.call(err) });
        let cx: *mut HostMemCtx = c1.arg0.cast();
        let m: *mut F2sMergePgCtx =
            unsafe { pg_mcxt_alloc(cx, size_of::<F2sMergePgCtx>(), 0, true, err) }.cast();
        if m.is_null() {
            return SiftStatus::ErrOom;
        }
        let mut c2 = leaf::primitives::MemAllocsetCreate::new(
            cx.cast(),
            (c"sift scope buffered rows".as_ptr().cast_mut()).cast(),
        );
        crate::try_status!(unsafe { c2.call(err) });
        let mut mb = leaf::primitives::MemBudgetBytes::new(SIFT_BUDGET_WORK_MEM, 1, 2);
        unsafe {
            mb.call(err);
            (*m).cx = cx;
            (*m).buffer = c2.arg0.cast();
            *sz_out = mb.value0 as usize;
            *key_len = 0;
            *key_byval = true;
        }
        if flag {
            let mut tc = leaf::primitives::LookupTypeCache306::new(6, key_type);
            crate::try_status!(unsafe { tc.call(err) });
            let mut ti = leaf::primitives::GetTyplenbyval::new(key_type);
            crate::try_status!(unsafe { ti.call(err) });
            unsafe {
                (*m).compare = tc.arg0;
                (*m).key_lt = tc.oid0;
                *key_len = ti.index0 as i16;
                *key_byval = ti.flag0;
            }
        }
        *ptr_io = m.cast();
        return SiftStatus::Ok;
    }
    if op == 3 {
        let r = unsafe { &mut *mc };
        let old = unsafe { pg_mcxt_switch(r.cx) };
        let mut td_a = leaf::custom_scan::CreateTemplateTupleDesc::new(if flag { 3 } else { 2 });
        let st = unsafe { td_a.call(err) };
        if st != SiftStatus::Ok {
            unsafe { pg_mcxt_switch(old) };
            return st;
        }
        r.desc = td_a.arg0;
        let mut c = 0i32;
        if flag {
            c += 1;
            let mut e = leaf::custom_scan::TupleDescInitEntry {
                oid1: key_type,
                index1: c,
                index2: -1,
                arg0: r.desc,
                arg1: (c"key".as_ptr().cast_mut()).cast(),
            };
            let _ = unsafe { e.call(err) };
        }
        c += 1;
        let mut e = F2AggLeafArgs::default()
            .ws_arr([2, INT4OID])
            .ss_arr([10, c, -1])
            .ptrs((r.desc, c"month".as_ptr().cast_mut()));
        let _ = unsafe { call_c(201, &mut e, err) };
        c += 1;
        e.s[1] = c;
        e.w[1] = BYTEAOID;
        e.p[1] = c"state".as_ptr().cast_mut().cast();
        let _ = unsafe { call_c(201, &mut e, err) };
        let mut fin = leaf::custom_scan::TupdescFinalize::new(r.desc);
        let _ = unsafe { fin.call(err) };
        let cols: [i16; 2] = [1, 2];
        let ops: [u32; 2] = [if flag { r.key_lt } else { INT4_LESS_OP }, INT4_LESS_OP];
        let coll: [u32; 2] = [if flag { C_COLLATION_OID } else { 0 }, 0];
        let nf: [bool; 2] = [false, false];
        let env = unsafe { leaf::primitives::Catalog230::default().query() };
        let wm = (env.index0 / 2).max(64);
        let mut ts = leaf::custom_scan::TuplesortBeginHeap {
            index1: if flag { 2 } else { 1 },
            index2: wm,
            arg0: r.desc,
            arg1: cols.as_ptr().cast_mut().cast(),
            arg2: ops.as_ptr().cast_mut().cast(),
            arg3: coll.as_ptr().cast_mut().cast(),
            arg4: nf.as_ptr().cast_mut().cast(),
        };
        let st = unsafe { ts.call(err) };
        if st != SiftStatus::Ok {
            unsafe { pg_mcxt_switch(old) };
            return st;
        }
        r.sort = ts.arg0;
        let mut mk = F2AggLeafArgs::ws(9, 15).bs_arr([false]).ptrs((r.desc,));
        let _ = unsafe { call_c(200, &mut mk, err) };
        r.put = mk.p[0];
        mk.p[0] = r.desc;
        mk.b[0] = true;
        let _ = unsafe { call_c(200, &mut mk, err) };
        r.get = mk.p[0];
        let mut gc = leaf::primitives::MemAllocsetCreate::new(
            r.cx.cast(),
            (c"sift scope merge grp".as_ptr().cast_mut()).cast(),
        );
        let st = unsafe { gc.call(err) };
        r.grp_cx = gc.arg0.cast();
        unsafe { pg_mcxt_switch(old) };
        return st;
    }
    let r = unsafe { &*mc };
    let mut pf = leaf::custom_scan::TuplesortPerformsort::new(r.sort);
    unsafe { pf.call(err) }
}
pub(crate) struct F2sPgMergeSortIoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) ptr_in: *mut F2sMergePgCtx,
    pub(crate) is_put: bool,
    pub(crate) has_key: bool,
    pub(crate) key_io: &'a0 mut Datum,
    pub(crate) mo_io: &'a1 mut i32,
    pub(crate) pay_io: &'a2 mut *const u8,
    pub(crate) pay_len_io: &'a3 mut usize,
    pub(crate) got_out: &'a4 mut bool,
    pub(crate) err: &'a5 mut SiftErrBuf,
}
pub(crate) unsafe fn f2s_pg_merge_sort_io(
    F2sPgMergeSortIoArgs {
        ptr_in,
        is_put,
        has_key,
        key_io,
        mo_io,
        pay_io,
        pay_len_io,
        got_out,
        err,
    }: F2sPgMergeSortIoArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    let mc = unsafe { &*ptr_in };
    if is_put {
        let plen = *pay_len_io;
        let b = unsafe { pg_mcxt_alloc(mc.cx, 4 + plen, 0, false, err) };
        if b.is_null() {
            return SiftStatus::ErrOom;
        }
        unsafe {
            *b.cast::<u32>() = ((4 + plen) as u32) << 2;
            if plen > 0 {
                ptr::copy_nonoverlapping(*pay_io, b.cast::<u8>().add(4), plen);
            }
        }
        let mut cl = leaf::custom_scan::ExecClearTuple::new(mc.put);
        unsafe { cl.call(err) };
        let mut sl = leaf::custom_scan::TtsValues::new(21, mc.put);
        unsafe { sl.call(err) };
        let vals: *mut usize = sl.arg0.cast();
        let nulls: *mut bool = sl.arg1.cast();
        let mut c = 0usize;
        unsafe {
            if has_key {
                *vals.add(c) = *key_io;
                *nulls.add(c) = false;
                c += 1;
            }
            *vals.add(c) = (*mo_io as u32) as usize;
            *nulls.add(c) = false;
            c += 1;
            *vals.add(c) = b as usize;
            *nulls.add(c) = false;
        }
        let mut sv = leaf::custom_scan::ExecStoreVirtualTuple::new(mc.put);
        unsafe { sv.call(err) };
        let mut pt = leaf::custom_scan::TuplesortPuttupleslot::new(mc.sort, mc.put);
        let st = unsafe { pt.call(err) };
        unsafe { pg_pfree(b) };
        return st;
    }
    let mut gt = leaf::custom_scan::TuplesortGettupleslot::new(mc.sort, mc.get);
    let st = unsafe { gt.call(err) };
    sift_pg_base::try_status!(st);
    *got_out = gt.flag0;
    if gt.flag0 {
        let mut c = 0i32;
        if has_key {
            c += 1;
            let (st, val, _) = unsafe { crate::host::pg_slot_getattr(mc.get.cast(), c, err) };
            sift_pg_base::try_status!(st);
            *key_io = val as usize;
        } else {
            *key_io = 0;
        }
        c += 1;
        let (st, mo_val, _) = unsafe { crate::host::pg_slot_getattr(mc.get.cast(), c, err) };
        sift_pg_base::try_status!(st);
        *mo_io = mo_val as i32;
        c += 1;
        let (st, pay_val, _) = unsafe { crate::host::pg_slot_getattr(mc.get.cast(), c, err) };
        sift_pg_base::try_status!(st);
        let mut g3 = F2AggLeafArgs::default();
        g3.u[0] = pay_val;
        let mut dt = leaf::primitives::PgDetoastDatumPacked::new(3, g3.u[0]);
        crate::try_status!(unsafe { dt.call(err) });

        *pay_io = dt.arg0.cast();
        *pay_len_io = dt.oid0 as usize;
    }
    SiftStatus::Ok
}
pub(crate) struct F2sPgDatumOpArgs<'a0> {
    pub(crate) op: i32,
    pub(crate) fval: f64,
    pub(crate) lo: u64,
    pub(crate) hi: i64,
    pub(crate) i0: i32,
    pub(crate) i1: i32,
    pub(crate) k0: i64,
    pub(crate) s: *const c_char,
    pub(crate) out: &'a0 mut Datum,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn f2s_pg_datum_op(
    F2sPgDatumOpArgs {
        op,
        fval,
        lo,
        hi,
        i0,
        i1,
        k0,
        s,
        out,
        err,
    }: F2sPgDatumOpArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut a = F2AggLeafArgs::default();
        if op == 6 {
            a.w[0] = 5;
            return call_a(A_ERR_OP, &mut a, err);
        }
        if op == 7 {
            a.w[0] = 2;
            a.p[0] = s.cast_mut().cast();
            a.s[0] = i0;
            let st = call_a(A_DATUM_OP, &mut a, err);
            if st == SiftStatus::Ok {
                *out = a.u[0] as usize;
            }
            return st;
        }
        a.w[0] = 4;
        a.s[0] = op;
        a.s[1] = i0;
        a.s[2] = i1;
        a.f[0] = fval;
        a.u[0] = lo;
        a.i[0] = hi;
        a.i[1] = k0;
        let st = call_a(A_FUNC_TZ_OP, &mut a, err);
        if st == SiftStatus::Ok {
            *out = a.u[0] as usize;
        }
        st
    }
}
pub(crate) struct F2sPgTzOpArgs<'a0> {
    pub(crate) op: i32,
    pub(crate) a_in: i64,
    pub(crate) b_in: i32,
    pub(crate) c_in: i32,
    pub(crate) o0: *mut i64,
    pub(crate) o1: *mut i64,
    pub(crate) o2: *mut i64,
    pub(crate) oi: &'a0 mut i32,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn f2s_pg_tz_op(
    F2sPgTzOpArgs {
        op,
        a_in,
        b_in,
        c_in,
        o0,
        o1,
        o2,
        oi,
        err,
    }: F2sPgTzOpArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut a = F2AggLeafArgs::default();
        if op == -1 {
            a.w[0] = 1;
            call_a(23, &mut a, ptr::null_mut());
            *oi = i32::from(a.b[0]);
            return SiftStatus::Ok;
        }
        a.w[0] = 5;
        a.s[0] = op;
        a.s[1] = b_in;
        a.s[2] = c_in;
        a.i[0] = a_in;
        if op == 4 && !o0.is_null() {
            a.i[1] = *o0;
        }
        let st = call_a(A_FUNC_TZ_OP, &mut a, err);
        if st == SiftStatus::Ok {
            if op == 4 {
                *o1 = a.i[2];
            } else if op == 5 {
                *o0 = a.i[0];
                *o1 = a.i[1];
                *o2 = a.i[2];
            } else {
                *o0 = a.i[0];
            }
            *oi = a.s[0];
        }
        st
    }
}
