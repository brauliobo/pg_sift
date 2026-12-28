use crate::hooks::sift_distinct_f64_bits;
use crate::plan::abi::star::{
    CSiftStarRow, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_F64, SSC_STR, star_period,
};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::shells::CSiftGraceJoin;
use crate::plan::bridge::support::{
    err_sqlstate, in_parallel_worker, join_dsm_add_stats, join_dsm_add_worker, join_dsm_bytes,
    join_dsm_claim_build, join_dsm_fields, join_dsm_has_error, join_dsm_init, join_dsm_is_shared,
    join_dsm_publish, join_dsm_read_stats, join_dsm_set_error, sift_f2_tid, sift_f4_datum_wide,
    sift_hash_budget, sift_stat_add,
};
use crate::plan::join::grace::{CSiftGraceStats, sift_rs_gjoin_build};
use crate::plan::join::par::{
    SiftRsJparBufAppendArgs, SiftRsJparNextRecArgs, sift_rs_jpar_atomic_max_u32,
    sift_rs_jpar_atomic_max_u64, sift_rs_jpar_buf_append, sift_rs_jpar_buf_cap,
    sift_rs_jpar_next_rec, sift_rs_jpar_worker_budget,
};
use crate::plan::star::row::{
    SiftRsStarNormPeriodArgs, SiftRsStarShapeBuildArgs, sift_rs_star_cls_from_flags,
    sift_rs_star_norm_period, sift_rs_star_shape_build,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{FLOAT4OID, NUMERICOID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_agg_abi::plan_star::CSiftStarShape;
use sift_pg_base::pg::frame::global as pg_global;
pub const SJPAR_SHARED_READY: u32 = 0;
pub const SJPAR_LOCAL_FALLBACK: u32 = 1;
pub const SJPAR_ABORTED: u32 = 2;
pub const SIFT_STAT_WORKERS: c_int = 1;
pub use crate::abi::consts::F_INT2EQ;
pub use crate::abi::consts::F_INT4EQ;
pub use crate::abi::consts::F_INT8EQ;
pub use crate::plan::consts::F_TEXTEQ;
pub use crate::plan::consts::{
    ACCESS_SHARE_LOCK_LONG as ACCESS_SHARE_LOCK, ROW_EXCLUSIVE_LOCK_LONG as ROW_EXCLUSIVE_LOCK,
    UUID_LEN_ID as UUID_LEN,
};
pub const F_DATE_EQ: u32 = 1086;
pub const F_TIMESTAMPTZ_EQ: u32 = 1152;
pub const F_TIMESTAMP_EQ: u32 = 2052;
pub const F_UUID_EQ: u32 = 2956;
/* ---- 1. Parallel Hash Join DSM IPC ---- */
#[derive(Copy, Clone, Debug)]
pub struct JparGuard {
    pub dsm: *mut sift_abi::PgNode,
    pub attached: *mut bool,
    pub is_builder: bool,
}
#[derive(Debug)]
pub struct JparGuards {
    pub hooked: bool,
    pub ev: u32,
    pub depth: usize,
    pub stack: [JparGuard; 16],
}
sift_pg_base::pg_backend_local! {
    static JPAR_GUARDS: RefCell<JparGuards> = const {
        RefCell::new(JparGuards {
            hooked: false,
            ev: 0,
            depth: 0,
            stack: [JparGuard { dsm: ptr::null_mut(), attached: ptr::null_mut(), is_builder: false }; 16],
        })
    };
}
pub fn jpar_barrier_event() -> Result<u32, SiftError> {
    let cur = JPAR_GUARDS.with(|g| g.borrow().ev);
    if cur != 0 {
        return Ok(cur);
    }
    let mut a = planner::WaitEventExtensionNew::default();
    a.execute()?;
    let ev = a.value0 as u32;
    JPAR_GUARDS.with(|g| g.borrow_mut().ev = ev);
    Ok(ev)
}
pub unsafe extern "C" fn sift_rs_plan_jpar_guard_exit() {
    unsafe {
        loop {
            let top = JPAR_GUARDS.with(|g| {
                let mut g = g.borrow_mut();
                if g.depth == 0 {
                    None
                } else {
                    g.depth -= 1;
                    Some(g.stack[g.depth])
                }
            });
            let Some(entry) = top else {
                break;
            };
            if entry.is_builder {
                sift_jpar_mark_error(entry.dsm);
            }
            sift_jpar_detach(entry.dsm, entry.attached);
        }
    }
}
pub unsafe extern "C" fn sift_jpar_dsm_estimate(est_build_bytes: u64, nworkers: c_int) -> usize {
    let npart = (nworkers + 1).max(1) as u32;
    let hdr = join_dsm_bytes() as usize;
    let budget = unsafe { sift_hash_budget() };
    hdr + sift_rs_jpar_buf_cap(est_build_bytes, budget, npart) as usize
}
pub unsafe extern "C" fn sift_jpar_dsm_init(
    coordinate: *mut c_void,
    est_build_bytes: u64,
    nworkers: c_int,
) {
    let npart = (nworkers + 1).max(1) as u32;
    let cap = sift_rs_jpar_buf_cap(est_build_bytes, unsafe { sift_hash_budget() }, npart);
    let args = [cap, u64::from(npart)];
    let _ = join_dsm_init(coordinate.cast_const().cast(), args.as_ptr().cast());
}
pub unsafe extern "C" fn sift_jpar_dsm_reinit(coordinate: *mut c_void) {
    let mut info = [0u64; 10];
    let _ = join_dsm_fields(coordinate.cast_const().cast(), info.as_mut_ptr().cast());
    let args = [info[1], info[0]];
    let _ = join_dsm_init(coordinate.cast_const().cast(), args.as_ptr().cast());
}
pub unsafe extern "C" fn sift_jpar_worker_work_mem(dsm: *const c_void) -> u64 {
    let npart = if dsm.is_null() {
        1
    } else {
        let mut info = [0u64; 10];
        let _ = join_dsm_fields(dsm.cast(), info.as_mut_ptr().cast());
        info[0] as u32
    };
    sift_rs_jpar_worker_budget(unsafe { sift_hash_budget() }, npart)
}
pub unsafe fn sift_jpar_attach(dsm: *mut sift_abi::PgNode, attached: &mut bool) -> c_int {
    *attached = true;
    let mut phase = 0;
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::BarrierAttach::default();
        a.arg0 = dsm;
        a.execute()?;
        phase = a.number1 as i32;
        Ok(())
    });
    phase
}
pub unsafe fn sift_jpar_detach(dsm: *mut sift_abi::PgNode, attached: *mut bool) {
    if dsm.is_null() || !unsafe { *attached } {
        return;
    }
    unsafe { *attached = false };
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::BarrierDetach::default();
        a.arg0 = dsm;
        a.execute()
    });
}
pub unsafe fn sift_jpar_guard_push(
    dsm: *mut sift_abi::PgNode,
    attached: *mut bool,
    is_builder: bool,
) {
    let need_hook = JPAR_GUARDS.with(|g| !g.borrow().hooked);
    if need_hook {
        unsafe {
            pg_global::result(|| {
                let mut a = planner::ShmRegisterBeforeExit::default();
                a.execute()
            });
        }
        JPAR_GUARDS.with(|g| g.borrow_mut().hooked = true);
    }
    JPAR_GUARDS.with(|g| {
        let mut g = g.borrow_mut();
        if g.depth < g.stack.len() {
            let idx = g.depth;
            g.stack[idx] = JparGuard {
                dsm,
                attached,
                is_builder,
            };
            g.depth += 1;
        }
    });
}
pub fn sift_jpar_guard_pop() {
    JPAR_GUARDS.with(|g| {
        let mut g = g.borrow_mut();
        if g.depth > 0 {
            g.depth -= 1;
        }
    });
}
pub fn sift_jpar_try_claim_build(dsm: *mut sift_abi::PgNode) -> bool {
    !dsm.is_null() && join_dsm_claim_build(dsm) != 0
}
pub fn sift_jpar_mark_error(dsm: *mut sift_abi::PgNode) {
    if !dsm.is_null() {
        let _ = join_dsm_set_error(dsm, ptr::null());
    }
}
pub fn sift_jpar_has_error(dsm: *const sift_abi::PgNode) -> bool {
    !dsm.is_null() && join_dsm_has_error(dsm) != 0
}
pub unsafe extern "C" fn sift_jpar_buf_append(
    dsm: *mut c_void,
    key: *const c_void,
    klen: u32,
    key_null: bool,
    payload: *const c_void,
    plen: u32,
) -> bool {
    if dsm.is_null() {
        return false;
    }
    let mut info = [0u64; 10];
    let _ = join_dsm_fields(dsm.cast_const().cast(), info.as_mut_ptr().cast());
    unsafe {
        sift_rs_jpar_buf_append(SiftRsJparBufAppendArgs {
            data_base: dsm.cast::<u8>().add(info[9] as usize),
            buf_cap: info[1],
            buf_used: info[4] as usize as *mut u64,
            rec_count: info[5] as usize as *mut u64,
            key: key.cast(),
            klen,
            key_null,
            payload: payload.cast(),
            plen,
        })
    }
}
pub fn sift_jpar_publish(dsm: *mut sift_abi::PgNode, shared_ok: bool) {
    if !dsm.is_null() {
        let flag = if shared_ok {
            1usize as *const sift_abi::PgNode
        } else {
            ptr::null()
        };
        let _ = join_dsm_publish(dsm, flag);
    }
}
pub unsafe extern "C" fn sift_jpar_run_build(
    dsm: *mut c_void,
    gj: *mut CSiftGraceJoin,
    cx: *mut c_void,
    build_fn: *const c_void,
    arg: *mut c_void,
    is_builder: *mut bool,
) {
    unsafe {
        crate::plan::bridge::support::pg_call(|| {
            let mut attached = false;
            let phase = sift_jpar_attach(dsm.cast(), &mut attached);
            let claimed = phase == 0
                && !sift_jpar_has_error(dsm.cast_const().cast())
                && sift_jpar_try_claim_build(dsm.cast());
            sift_jpar_guard_push(dsm.cast(), &mut attached, claimed);
            let body = (|| -> Result<u32, SiftError> {
                if claimed {
                    let mut info = [0u64; 10];
                    let _ = join_dsm_fields(dsm.cast_const().cast(), info.as_mut_ptr().cast());
                    *is_builder = true;
                    let mut a = planner::SiftJparBuildFn::default();
                    a.arg0 = build_fn.cast_mut().cast();
                    a.arg1 = arg.cast();
                    a.value0 = u64::from(info[1] > 0);
                    a.execute()?;
                    sift_jpar_publish(dsm.cast(), a.value1 != 0);
                }
                if join_dsm_has_error(dsm.cast_const().cast()) != 0 {
                    return Ok(SJPAR_ABORTED);
                }
                if phase == 0 {
                    let ev = jpar_barrier_event()?;
                    let mut ba = planner::BarrierArriveAndWait::default();
                    ba.arg0 = dsm.cast();
                    ba.value0 = u64::from(ev);
                    ba.execute()?;
                }
                let ready = join_dsm_is_shared(dsm.cast_const().cast()) != 0;
                if join_dsm_has_error(dsm.cast_const().cast()) != 0 {
                    return Ok(SJPAR_ABORTED);
                }
                Ok(if ready {
                    SJPAR_SHARED_READY
                } else {
                    SJPAR_LOCAL_FALLBACK
                })
            })();
            match body {
                Err(e) => {
                    if claimed {
                        let _ = join_dsm_set_error(dsm.cast_const().cast(), ptr::null());
                    }
                    sift_jpar_guard_pop();
                    if attached {
                        let mut da = planner::BarrierDetach::default();
                        da.arg0 = dsm.cast();
                        let _ = da.execute();
                    }
                    return Err(e);
                }
                Ok(pstate) => {
                    sift_jpar_guard_pop();
                    if attached {
                        let mut da = planner::BarrierDetach::default();
                        da.arg0 = dsm.cast();
                        da.execute()?;
                    }
                    if pstate == SJPAR_ABORTED {
                        return Err(err_sqlstate(
                            b"57014",
                            "parallel hash join build aborted by peer worker".to_owned(),
                            "",
                            "",
                        ));
                    }
                    if !claimed {
                        if pstate == SJPAR_SHARED_READY {
                            let mut sa = planner::MemoryContextSwitchTo::default();
                            sa.arg0 = cx.cast();
                            sa.execute()?;
                            let old = sa.value0 as usize as *mut sift_abi::PgNode;
                            let r = replay_into_impl(dsm.cast_const().cast(), gj);
                            let mut ra = planner::MemoryContextSwitchTo::default();
                            ra.arg0 = old;
                            let _ = ra.execute();
                            r?;
                        } else {
                            let is_pw = in_parallel_worker() != 0;
                            *is_builder = !is_pw;
                            let mut a = planner::SiftJparBuildFn::default();
                            a.arg0 = build_fn.cast_mut().cast();
                            a.arg1 = arg.cast();
                            a.value0 = 0;
                            a.execute()?;
                        }
                    }
                }
            }
            Ok(())
        });
    }
}
pub fn replay_into_impl(
    dsm: *const sift_abi::PgNode,
    gj: *mut CSiftGraceJoin,
) -> Result<(), SiftError> {
    unsafe {
        let mut info = [0u64; 10];
        let _ = join_dsm_fields(dsm, info.as_mut_ptr().cast());
        let buf_used = info[2];
        let rec_count = info[3];
        let base = dsm.cast::<u8>().add(info[9] as usize);
        let mut off = 0u64;
        for _ in 0..rec_count {
            if off >= buf_used {
                break;
            }
            sift_pg_base::pg::check_interrupts()?;
            let (mut key, mut pay) = (ptr::null(), ptr::null());
            let (mut klen, mut plen) = (0u32, 0u32);
            let mut key_null = false;
            if !sift_rs_jpar_next_rec(SiftRsJparNextRecArgs {
                data_base: base,
                buf_used,
                off_io: &mut off,
                key_out: &mut key,
                klen_out: &mut klen,
                key_null_out: &mut key_null,
                pay_out: &mut pay,
                plen_out: &mut plen,
            }) {
                break;
            }
            sift_pg_base::host_result!(sift_rs_gjoin_build(
                (*gj).rs,
                key,
                klen,
                key_null,
                pay,
                plen
            ))?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_jpar_record_stats(
    dsm: *mut c_void,
    st: *const CSiftGraceStats,
    is_builder: bool,
) {
    if dsm.is_null() {
        return;
    }
    let mut info = [ptr::null_mut::<sift_abi::PgNode>(); 10];
    let _ = join_dsm_fields(dsm.cast_const().cast(), info.as_mut_ptr().cast());
    let _ = join_dsm_add_stats(dsm.cast_const().cast(), st.cast());
    unsafe {
        let s = &*st;
        if is_builder {
            sift_rs_jpar_atomic_max_u64(info[6].cast(), s.build_rows);
        }
        sift_rs_jpar_atomic_max_u64(info[7].cast(), s.peak_bytes);
        sift_rs_jpar_atomic_max_u32(info[8].cast(), s.partitions);
    }
}
pub unsafe extern "C" fn sift_jpar_read_stats(dsm: *const c_void, out: *mut CSiftGraceStats) {
    if !dsm.is_null() {
        let _ = join_dsm_read_stats(dsm.cast(), out.cast());
    }
}
pub unsafe extern "C" fn sift_jpar_worker_attach(coordinate: *mut c_void) -> *mut c_void {
    if !coordinate.is_null() {
        let _ = join_dsm_add_worker(coordinate.cast_const().cast());
    }
    coordinate
}
pub unsafe extern "C" fn sift_jpar_finish_stats(dsm: *const c_void, out: *mut CSiftGraceStats) {
    if dsm.is_null() {
        return;
    }
    let workers = join_dsm_read_stats(dsm.cast(), out.cast()) as u32;
    if workers > 0 {
        sift_stat_add(SIFT_STAT_WORKERS, i64::from(workers));
    }
}
/* ---- 2. Star Row & Shape ---- */
/// Mirror of `StarCell` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStarCell {
    pub cls: u32,
    pub typid: u32,
    pub native: bool,
    pub _pad0: u8,
    pub typlen: i16,
}
/// Mirror of `StarRead` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStarRead {
    pub shape: CSiftStarShape,
    pub key: [CStarCell; SIFT_STAR_MAX_KEYS],
    pub pay: [CStarCell; SIFT_STAR_MAX_PAY],
    pub range_tc: *mut c_void,
}
pub fn star_type_info(typid: u32) -> Result<(bool, bool, u32, i16), SiftError> {
    let mut a = planner::AggTypeNative::default();
    a.value0 = u64::from(typid);
    a.execute()?;
    Ok((
        a.value1 != 0,
        a.value2 != 0,
        a.value3 as u32,
        a.number1 as i16,
    ))
}
pub fn sift_star_cls_of_type(typid: u32) -> u32 {
    let mut cls = 0u32;
    crate::plan::bridge::support::pg_call(|| {
        let (nat, byval, agg_cls, _) = star_type_info(typid)?;
        cls = sift_rs_star_cls_from_flags(nat, byval, agg_cls);
        Ok(())
    });
    cls
}
#[derive(Debug)]
pub struct PutCellImplArgs<'a0> {
    pub c: &'a0 CStarCell,
    pub v: usize,
    pub isnull: bool,
    pub is_key: bool,
    pub date_to_ts: bool,
    pub i_out: *mut i64,
    pub p_out: *mut *const c_char,
    pub len_out: *mut u32,
    pub null_out: *mut bool,
}
pub fn put_cell_impl(
    PutCellImplArgs {
        c,
        v,
        isnull,
        is_key,
        date_to_ts,
        i_out,
        p_out,
        len_out,
        null_out,
    }: PutCellImplArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        *null_out = isnull;
        if isnull {
            return Ok(());
        }
        if is_key && c.typid == NUMERICOID {
            let mut a = planner::DistinctNumericWire::default();
            a.value0 = v as u64;
            a.execute()?;
            *p_out = a.arg1.cast();
            *len_out = a.value1 as u32;
        } else if c.cls == SSC_STR && !c.native {
            if c.typlen == -1 {
                let mut a = planner::PgDetoastDatum::default();
                a.value0 = v as u64;
                a.execute()?;
                *p_out = a.arg1.cast();
                *len_out = a.value1 as u32;
            } else {
                *p_out = v as *const c_char;
                *len_out = c.typlen as u32;
            }
        } else if c.cls == SSC_STR {
            let mut a = planner::PgDetoastDatumPacked::default();
            a.value0 = v as u64;
            a.execute()?;
            *p_out = a.arg1.cast();
            *len_out = a.value1 as u32;
        } else if c.cls == SSC_F64 {
            let f = if c.typid == FLOAT4OID {
                sift_f4_datum_wide(v)
            } else {
                f64::from_bits(v as u64)
            };
            let bits = if is_key {
                sift_distinct_f64_bits(f)
            } else {
                f.to_bits()
            };
            *i_out = bits as i64;
        } else if is_key && date_to_ts {
            *i_out = crate::plan::abi::star::star_date_to_ts_key(v as i32);
        } else {
            let mut a = planner::IntKey::default();
            a.value0 = v as u64;
            a.value1 = u64::from(c.typid);
            a.execute()?;
            *i_out = a.number1;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_star_put_cell(
    c: *const CStarCell,
    v: usize,
    isnull: bool,
    is_key: bool,
    date_to_ts: bool,
    i_out: *mut i64,
    p_out: *mut *const c_char,
    len_out: *mut u32,
    null_out: *mut bool,
) {
    crate::plan::bridge::support::pg_call(|| {
        let cell = unsafe { &*c };
        put_cell_impl(PutCellImplArgs {
            c: cell,
            v,
            isnull,
            is_key,
            date_to_ts,
            i_out,
            p_out,
            len_out,
            null_out,
        })
    });
}
pub fn shape_of_impl(
    x: &CSiftAggExt,
    d: usize,
    budget: u64,
    sh: *mut CSiftStarShape,
) -> Result<(), SiftError> {
    let xd = &x.dim[d];
    let mut kcls = [0u32; SIFT_STAR_MAX_KEYS];
    let mut pcls = [0u32; SIFT_STAR_MAX_PAY];
    for k in 0..(xd.nkeys as usize) {
        let (nat, bv, ac, _) = star_type_info(xd.ktype[k])?;
        kcls[k] = sift_rs_star_cls_from_flags(nat, bv, ac);
    }
    for c in 0..(xd.npay as usize) {
        let (nat, bv, ac, _) = star_type_info(xd.ptype[c])?;
        pcls[c] = sift_rs_star_cls_from_flags(nat, bv, ac);
    }
    unsafe {
        sift_rs_star_shape_build(SiftRsStarShapeBuildArgs {
            mode: xd.mode,
            nkeys: xd.nkeys,
            null_safe: xd.null_safe,
            npay: xd.npay,
            budget,
            has_on: !x.on[d].is_null(),
            sparse: xd.sparse,
            span: xd.span,
            plan_rows: xd.plan_rows,
            ftype: xd.ftype.as_ptr(),
            ktype: xd.ktype.as_ptr(),
            kcls: kcls.as_ptr(),
            ptype: xd.ptype.as_ptr(),
            pcls: pcls.as_ptr(),
            sh_out: sh,
        });
    }
    Ok(())
}
pub unsafe extern "C" fn sift_star_shape_of(
    x: *const CSiftAggExt,
    d: c_int,
    budget: u64,
    sh: *mut CSiftStarShape,
) {
    crate::plan::bridge::support::pg_call(|| shape_of_impl(unsafe { &*x }, d as usize, budget, sh));
}
pub unsafe extern "C" fn sift_star_read_of(
    x: *const CSiftAggExt,
    d: c_int,
    budget: u64,
    rd: *mut CStarRead,
) {
    crate::plan::bridge::support::pg_call(|| {
        let (ext, r) = unsafe { (&*x, &mut *rd) };
        let xd = &ext.dim[d as usize];
        shape_of_impl(ext, d as usize, budget, &mut r.shape)?;
        for k in 0..(xd.nkeys as usize) {
            let (nat, _, _, tl) = star_type_info(xd.ktype[k])?;
            r.key[k] = CStarCell {
                cls: r.shape.kcls[k],
                typid: xd.ktype[k],
                native: nat,
                _pad0: 0,
                typlen: tl,
            };
        }
        for c in 0..(xd.npay as usize) {
            let (nat, _, _, tl) = star_type_info(xd.ptype[c])?;
            r.pay[c] = CStarCell {
                cls: r.shape.pcls[c],
                typid: xd.ptype[c],
                native: nat,
                _pad0: 0,
                typlen: tl,
            };
        }
        if star_period(xd.mode) {
            let mut a = planner::LookupTypeCache66::default();
            a.value0 = u64::from(xd.ktype[0]);
            a.execute()?;
            r.range_tc = (a.value0 as usize as *mut sift_abi::PgNode).cast();
        } else {
            r.range_tc = ptr::null_mut();
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_star_take_row(
    x: *const CSiftAggExt,
    d: c_int,
    rd: *const CStarRead,
    slot: *mut sift_abi::HostSlot,
    preserve_nulls: bool,
    row: *mut CSiftStarRow,
) -> bool {
    unsafe {
        let mut anynull = false;
        crate::plan::bridge::support::pg_call(|| {
            let (xd, r, rw) = (&(*x).dim[d as usize], &*rd, &mut *row);
            let is_per = star_period(xd.mode);
            for k in 0..(xd.nkeys as usize) {
                let mut ga = planner::SlotGetattr::default();
                ga.arg0 = slot.cast();
                ga.number1 = i64::from(xd.kcol[k]);
                ga.execute()?;
                let (v, isnull) = (ga.value0 as usize, ga.value1 != 0);
                if is_per {
                    let (mut empty, mut lo_inf, mut lo_inc, mut hi_inf, mut hi_inc) =
                        (isnull, false, false, false, false);
                    let (mut lo_k, mut hi_k) = (0i64, 0i64);
                    if !isnull {
                        let mut ra = planner::IntKey97::default();
                        ra.arg0 = r.range_tc.cast();
                        ra.value0 = v as u64;
                        ra.value1 = u64::from(xd.ftype[0]);
                        ra.execute()?;
                        let f = ra.value2;
                        empty = (f & 1) != 0;
                        lo_inf = (f & 2) != 0;
                        lo_inc = (f & 4) != 0;
                        hi_inf = (f & 8) != 0;
                        hi_inc = (f & 16) != 0;
                        lo_k = ra.number1;
                        hi_k = ra.number2;
                    }
                    rw.key_null[0] = isnull;
                    if empty
                        || !sift_rs_star_norm_period(SiftRsStarNormPeriodArgs {
                            lo_inf,
                            lo_inc,
                            lo_val: lo_k,
                            hi_inf,
                            hi_inc,
                            hi_val: hi_k,
                            lo_out: &mut rw.lo,
                            hi_out: &mut rw.hi,
                        })
                    {
                        rw.lo_null = true;
                        rw.hi_null = true;
                    } else {
                        rw.lo_null = false;
                        rw.hi_null = false;
                        rw.key_i[0] = rw.lo;
                    }
                } else {
                    put_cell_impl(PutCellImplArgs {
                        c: &r.key[k],
                        v,
                        isnull,
                        is_key: true,
                        date_to_ts: ((r.shape.dim_date_to_ts_mask >> k) & 1) != 0,
                        i_out: &mut rw.key_i[k],
                        p_out: &mut rw.key_p[k],
                        len_out: &mut rw.key_len[k],
                        null_out: &mut rw.key_null[k],
                    })?;
                }
                anynull |= isnull && (is_per || ((xd.null_safe >> k) & 1) == 0);
            }
            if anynull && !preserve_nulls {
                return Ok(());
            }
            for c in 0..(xd.npay as usize) {
                let mut ga = planner::SlotGetattr::default();
                ga.arg0 = slot.cast();
                ga.number1 = i64::from(xd.pcol[c]);
                ga.execute()?;
                let (v, isnull) = (ga.value0 as usize, ga.value1 != 0);
                if (xd.prow_ref & (1u32 << c)) != 0 {
                    rw.pay_null[c] = isnull;
                    rw.pay_i[c] = if isnull {
                        0
                    } else {
                        (sift_f2_tid(v as *const sift_abi::PgNode)) as i64
                    };
                    continue;
                }
                put_cell_impl(PutCellImplArgs {
                    c: &r.pay[c],
                    v,
                    isnull,
                    is_key: false,
                    date_to_ts: false,
                    i_out: &mut rw.pay_i[c],
                    p_out: &mut rw.pay_p[c],
                    len_out: &mut rw.pay_len[c],
                    null_out: &mut rw.pay_null[c],
                })?;
            }
            Ok(())
        });
        anynull
    }
}
pub use crate::plan::scope::keymap::*;
