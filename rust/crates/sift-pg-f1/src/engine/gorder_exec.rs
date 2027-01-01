use crate::abi::ws::SiftF1ScanC;
use crate::col::pg_prim::sift_cpg_mcxt_current;
use crate::engine::pg::gorder::SiftRowsKeepC;
use crate::engine::pg::gorder::{SiftF1GOrdKeepC, WalkShape, Winners};
use crate::engine::pg::gorder_op;
use crate::engine::pg::gorder_op::{OrderScan, OrderSource};
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
pub(crate) unsafe fn sift_rs_f1_gwalk_exec(
    cx: &HostMemCtx,
    sh: &WalkShape<'_>,
    heap: &HostRel,
    index: &HostRel,
    snap: Option<&HostSnap>,
    keep: Option<&mut SiftF1GOrdKeepC>,
) -> Result<(bool, Winners), SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        gorder_op::run_walk(sh, heap, index, snap, keep)
    }
}
pub(crate) unsafe fn sift_rs_f1_order_scan_rows(
    order: OrderScan<'_>,
    next_chunk: Option<impl FnMut(&mut SiftF1ScanC) -> Result<bool, SiftError>>,
    keep: Option<&mut SiftRowsKeepC>,
) -> Result<(), SiftError> {
    unsafe {
        let caller = McxtRef::from_raw(sift_cpg_mcxt_current());
        if let OrderSource::Index(index, keys) = order.source
            && order.totals.is_none()
            && order.star.is_none()
            && next_chunk.is_none()
            && gorder_op::can_use_gorder(order.spec, keys)
        {
            let cx = PgMemCtx::growing(caller, c"sift f1 gorder")?;
            let result = (|| -> Result<bool, SiftError> {
                let (sh, keep) = gorder_op::prepare_rows(cx.mcxt(), order.spec, index, keys, keep)?;
                let (answered, w) = sift_rs_f1_gwalk_exec(cx.mcxt(), &sh, order.heap, index, order.snap, keep)?;
                gorder_op::release_rows(order.rows, order.stats, &w, sh.keys.len(), answered)?;
                Ok(answered)
            })();
            if result? {
                return Ok(());
            }
        }
        let cx = PgMemCtx::growing(caller, c"sift f1 rows")?;
        gorder_op::finish_order(cx.mcxt(), order, next_chunk)
    }
}
