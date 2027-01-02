use crate::agg::plan::ir::shape_refuse as shape;
use sift_pg_agg_exec::host::PlanIrHooks;
pub const PLAN_IR: PlanIrHooks = PlanIrHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_star_reads: |x, d, rows, width| {
        x.map_or((1.0, None), |ext| crate::agg::plan::ir::emit_cost::sift_agg_star_reads(ext, d, rows, width))
    },
    sift_agg_refusal_row: |i| shape::sift_agg_refusal_row(i).map(|row| row.slug),
    sift_shape_datebin: shape::sift_shape_datebin,
    sift_shape_winx: |a0| unsafe {
        let sh = &*core::ptr::from_ref(a0).cast::<shape::SiftWinShape>();
        let funcs = sift_pg_base::guard::opt_slice(sh.func, sh.nfuncs.max(0) as usize);
        shape::sift_shape_winx(funcs, sh.frame_from_start, sh.window_mode, sh.topk)
    },
};
