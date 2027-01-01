use crate::abi::ws::SiftF1ScanC;
use crate::col::pg_prim::sift_cpg_mcxt_current;
use crate::engine::pg::gorder::SiftRowsKeepC;
use crate::engine::pg::gorder::{SiftF1GOrdKeepC, WalkShape, Winners};
use crate::engine::pg::gorder_op;
use crate::engine::pg::gorder_op::{OrderScan, OrderSource};
use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_delete;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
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
        let caller = sift_cpg_mcxt_current();
        if let OrderSource::Index(index, keys) = order.source
            && order.totals.is_none()
            && order.star.is_none()
            && next_chunk.is_none()
            && gorder_op::can_use_gorder(order.spec, keys)
        {
            let cx = create_context(caller, c"sift f1 gorder", false)?;
            let result = (|| -> Result<bool, SiftError> {
                let (sh, keep) = gorder_op::prepare_rows(McxtRef::from_raw(cx), order.spec, index, keys, keep)?;
                let (answered, w) =
                    sift_rs_f1_gwalk_exec(sift_pg_base::pg::context(cx), &sh, order.heap, index, order.snap, keep)?;
                gorder_op::release_rows(order.rows, order.stats, &w, sh.keys.len(), answered)?;
                Ok(answered)
            })();
            let deleted = host_mcxt_delete(cx);
            let answered = result?;
            deleted?;
            if answered {
                return Ok(());
            }
        }
        let cx = create_context(caller, c"sift f1 rows", false)?;
        let r = gorder_op::finish_order(McxtRef::from_raw(cx), order, next_chunk);
        r.and(host_mcxt_delete(cx))
    }
}
