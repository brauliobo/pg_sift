use crate::agg::plan::ir::shape_refuse as shape;
use core::ffi::c_char;
use sift_pg_agg_exec::host::PlanIrHooks;
pub const PLAN_IR: PlanIrHooks = PlanIrHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_star_reads: |x, d, rows, width, passes| unsafe {
        let Some(ext) = x.as_ref() else { return 1.0 };
        let (reads, count) = crate::agg::plan::ir::emit_cost::sift_agg_star_reads(ext, d, rows, width);
        if let Some(n) = count
            && !passes.is_null()
        {
            passes.write(n)
        }
        reads
    },
    sift_agg_refusal_row: refusal_row,
    sift_shape_datebin: |s, out| unsafe {
        let Some(sh) = s.as_ref() else { return 18 };
        let mut bin = shape::SiftDateBin::default();
        let verdict = shape::sift_shape_datebin(sh, &mut bin);
        if !out.is_null() {
            out.write(bin)
        }
        verdict
    },
    sift_shape_winx: |a0| unsafe {
        let Some(sh) = a0.cast::<shape::SiftWinShape>().as_ref() else { return 25 };
        let funcs = sift_pg_base::guard::opt_slice(sh.func, sh.nfuncs.max(0) as usize);
        shape::sift_shape_winx(funcs, sh.frame_from_start, sh.window_mode, sh.topk)
    },
};

pub(crate) unsafe fn refusal_row(
    i: i32,
    slug: *mut *const c_char,
    text: *mut *const c_char,
    action: *mut *const c_char,
    limit: *mut bool,
) -> bool {
    let Some(row) = shape::sift_agg_refusal_row(i) else { return false };
    unsafe {
        for (dst, value) in [(slug, row.slug), (text, row.text), (action, row.action)] {
            if !dst.is_null() {
                dst.write(value.as_ptr())
            }
        }
        if !limit.is_null() {
            limit.write(row.limit)
        }
    }
    true
}
