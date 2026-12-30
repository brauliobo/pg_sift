use crate::col::pg_prim::sift_cpg_mcxt_current;
use crate::engine::gorder::sift_rs_f1_gwalk_run;
use crate::engine::pg::gorder::{SiftF1GOrdKeepC, SiftF1GWalkShapeC, SiftF1GWinnersC};
use crate::engine::pg::gorder_op;
use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
pub(crate) unsafe fn sift_rs_f1_gwalk_exec(
    cx: *mut HostMemCtx,
    sh: &SiftF1GWalkShapeC,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
    keep: Option<&mut SiftF1GOrdKeepC>,
) -> Result<(bool, SiftF1GWinnersC), SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let close_reader = keep.is_none();
        let Some((mut host, spec, reader)) = gorder_op::begin_walk(sh, heap, index, snap, keep)?
        else {
            return Ok((false, SiftF1GWinnersC::default()));
        };
        let result = sift_rs_f1_gwalk_run(&spec, &mut host);
        gorder_op::end_walk(&host, reader, close_reader);
        result
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f1_order_scan_rows(
    spec: *const sift_abi::handles::SiftAggSpec,
    rows: *mut c_void,
    totals: *mut c_void,
    star: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    quals: *const sift_abi::PgList,
    snap: *mut HostSnap,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    keep: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut answered = false;
        let caller = sift_cpg_mcxt_current();
        let simple = totals.is_null() && star.is_null() && next_chunk.is_null();
        if gorder_op::can_use_gorder(spec, index, keys, nkeys, simple) {
            let cx = create_context(caller, c"sift f1 gorder", false)?;
            let r = (|| -> Result<(), SiftError> {
                let (sh, keep) = gorder_op::prepare_rows(cx, spec, index, keys, keep, nkeys)?;
                let (ok, w) = sift_rs_f1_gwalk_exec(cx, &sh, heap, index, snap, keep.as_mut())?;
                answered = ok;
                gorder_op::release_rows(rows, stats, &w, answered)
            })();
            let dr = host_mcxt_delete(cx);
            r.and(dr)?;
        }
        if !answered {
            let cx = create_context(caller, c"sift f1 rows", false)?;
            let r = gorder_op::finish_order(
                cx, spec, rows, totals, star, heap, index, keys, nkeys, quals, snap, stats,
                next_chunk, chunk_arg,
            );
            let dr = host_mcxt_delete(cx);
            r.and(dr)?;
        }
        Ok(())
    }
}
