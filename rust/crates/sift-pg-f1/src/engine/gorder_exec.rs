use crate::col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
use crate::engine::gorder::{GWalkHostCbs, GWalkRunSpec, GWalkWinnersOut, sift_rs_f1_gwalk_run};
use crate::engine::pg::gorder_op;
use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
#[derive(Debug)]
pub struct SiftRsF1GwalkExecArgs<'a0> {
    pub cx: *mut HostMemCtx,
    pub sh: *const c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub snap: *mut HostSnap,
    pub keep: *mut c_void,
    pub w_out: *mut GWalkWinnersOut,
    pub out_ok: &'a0 mut bool,
}
pub unsafe fn sift_rs_f1_gwalk_exec(
    SiftRsF1GwalkExecArgs {
        cx,
        sh,
        heap,
        index,
        snap,
        keep,
        w_out,
        out_ok,
    }: SiftRsF1GwalkExecArgs<'_>,
) -> Result<(), SiftError> {
    let old = unsafe { sift_cpg_mcxt_switch(cx) };
    let res = (|| -> Result<bool, SiftError> {
        let mut spec = GWalkRunSpec::default();
        let mut c = gorder_op::BeginWalk {
            arg0: sh.cast_mut(),
            arg1: heap.cast(),
            arg2: index.cast(),
            arg3: snap,
            arg4: keep,
            arg5: (&raw mut spec).cast(),
            ..Default::default()
        };
        unsafe { c.execute() }?;
        if !c.flag0 {
            return Ok(false);
        }
        let host = c.arg0;
        let cbs = c.arg1.cast::<GWalkHostCbs>();
        let reader = c.arg2;
        let mut answered = false;
        let run_r = unsafe { sift_rs_f1_gwalk_run(&spec, host, &*cbs, w_out, &mut answered) };
        let mut ec = gorder_op::EndWalk {
            arg0: host,
            arg1: reader,
            flag0: keep.is_null(),
        };
        let end_r = unsafe { ec.execute() };
        run_r.and(end_r)?;
        Ok(answered)
    })();
    unsafe { sift_cpg_mcxt_switch(old) };
    let ok = res?;
    *out_ok = ok;
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsF1OrderScanRowsArgs {
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub rows: *mut c_void,
    pub totals: *mut c_void,
    pub star: *mut c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub keys: *mut c_void,
    pub nkeys: c_int,
    pub quals: *const sift_abi::PgList,
    pub snap: *mut HostSnap,
    pub stats: *mut sift_abi::handles::SiftAggScanStats,
    pub next_chunk: *const c_void,
    pub chunk_arg: *mut c_void,
    pub keep: *mut c_void,
}
pub unsafe fn sift_rs_f1_order_scan_rows(
    SiftRsF1OrderScanRowsArgs {
        spec,
        rows,
        totals,
        star,
        heap,
        index,
        keys,
        nkeys,
        quals,
        snap,
        stats,
        next_chunk,
        chunk_arg,
        keep,
    }: SiftRsF1OrderScanRowsArgs,
) -> Result<(), SiftError> {
    let mut answered = false;
    let caller = unsafe { sift_cpg_mcxt_current() };
    let mut try_gord = gorder_op::OrderKeys {
        arg0: spec.cast_mut().cast(),
        arg1: index.cast(),
        arg2: keys,
        number0: i64::from(nkeys),
        flag0: totals.is_null() && star.is_null() && next_chunk.is_null(),
        ..Default::default()
    };
    unsafe { try_gord.execute() }?;
    if try_gord.flag1 {
        let cx = unsafe { create_context(caller, c"sift f1 gorder", false) }?;
        let mut w = GWalkWinnersOut::default();
        let r = (|| -> Result<(), SiftError> {
            let mut pc = gorder_op::PrepareRows {
                arg0: cx.cast(),
                arg1: spec.cast_mut().cast(),
                arg2: index.cast(),
                arg3: keys,
                arg4: keep,
                number0: i64::from(nkeys),
                ..Default::default()
            };
            unsafe { pc.execute() }?;
            let (sh_p, keep_p) = (pc.arg0, pc.arg1);
            unsafe {
                sift_rs_f1_gwalk_exec(SiftRsF1GwalkExecArgs {
                    cx,
                    sh: sh_p,
                    heap,
                    index,
                    snap,
                    keep: keep_p,
                    w_out: &mut w,
                    out_ok: &mut answered,
                })
            }?;
            let mut ec = gorder_op::ReleaseRows {
                arg0: rows,
                arg1: stats.cast(),
                arg2: (&raw mut w).cast(),
                arg3: spec.cast_mut().cast(),
                flag0: answered,
                ..Default::default()
            };
            unsafe { ec.execute() }
        })();
        let dr = unsafe { host_mcxt_delete(cx) };
        r.and(dr)?;
    }
    if !answered {
        let cx = unsafe { create_context(caller, c"sift f1 rows", false) }?;
        let r = (|| -> Result<(), SiftError> {
            let mut fc = gorder_op::FinishOrder {
                arg0: cx.cast(),
                arg1: spec.cast_mut().cast(),
                arg2: rows,
                arg3: totals,
                arg4: star,
                arg5: heap.cast(),
                value0: index as usize as u64,
                value1: keys as usize as u64,
                value2: quals as usize as u64,
                value3: snap as usize as u64,
                value4: stats as usize as u64,
                value5: next_chunk as usize as u64,
                number0: i64::from(nkeys),
                number1: chunk_arg as usize as i64,
                ..Default::default()
            };
            unsafe { fc.execute() }
        })();
        let dr = unsafe { host_mcxt_delete(cx) };
        r.and(dr)?;
    }
    Ok(())
}
