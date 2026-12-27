use crate::plan::common::write_opt;
use core::ffi::c_void;
use sift_agg_vexpr::stream::{
    RawAggInfo, RawKeyInfo, StreamHost, StreamSpecState, build_stream_spec, run_stream_upper_paths,
};
use sift_host::SiftError;
pub use sift_pg_agg_exec::shared::plan::node_stream::{
    CStreamAggSpec, CStreamArgs, CStreamBinSpec, CStreamValSpec,
};
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum StreamNodeOp {
    PlanEligible = 1,
    PlanNsources = 2,
    PlanSrcUsable = 3,
    PlanTrySrc = 4,
    SpecCounts = 5,
    SpecAlloc = 6,
    SpecReadKey = 7,
    SpecReadAgg = 8,
    SpecInternFilter = 9,
    SpecCommit = 10,
}
#[inline]
fn stream_op(ctx: *mut c_void, op: u32, a: &mut CStreamArgs) -> Result<(), SiftError> {
    a.ctx = ctx;
    unsafe { crate::hooks::stream_host_rs(op, a) }
}
struct StreamBridge {
    ctx: *mut c_void,
}
impl StreamHost for StreamBridge {
    type Err = SiftError;
    fn plan_eligible(&mut self) -> Result<bool, Self::Err> {
        let mut a = CStreamArgs::default();
        stream_op(self.ctx, StreamNodeOp::PlanEligible as u32, &mut a)?;
        Ok(a.flag_a)
    }
    fn plan_nsources(&mut self) -> Result<usize, Self::Err> {
        let mut a = CStreamArgs::default();
        stream_op(self.ctx, StreamNodeOp::PlanNsources as u32, &mut a)?;
        Ok(a.i32_a.max(0) as usize)
    }
    fn plan_source_usable_ordered(&mut self, idx: usize) -> Result<bool, Self::Err> {
        let mut a = CStreamArgs {
            i32_a: idx as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, StreamNodeOp::PlanSrcUsable as u32, &mut a)?;
        Ok(a.flag_a)
    }
    fn plan_try_source(&mut self, idx: usize) -> Result<(), Self::Err> {
        let mut a = CStreamArgs {
            i32_a: idx as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, StreamNodeOp::PlanTrySrc as u32, &mut a)
    }
    fn spec_counts(&mut self) -> Result<(usize, usize), Self::Err> {
        let mut a = CStreamArgs::default();
        stream_op(self.ctx, StreamNodeOp::SpecCounts as u32, &mut a)?;
        Ok((a.i32_a.max(0) as usize, a.i32_b.max(0) as usize))
    }
    fn spec_alloc(&mut self, nkeys: usize, naggs: usize) -> Result<(), Self::Err> {
        let mut a = CStreamArgs {
            i32_a: nkeys as i32,
            i32_b: naggs as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, StreamNodeOp::SpecAlloc as u32, &mut a)
    }
    fn spec_read_key(&mut self, i: usize) -> Result<Option<RawKeyInfo>, Self::Err> {
        let mut a = CStreamArgs {
            i32_a: i as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, StreamNodeOp::SpecReadKey as u32, &mut a)?;
        if !a.flag_a {
            return Ok(None);
        }
        let bin = if a.flag_b {
            Some((a.i64_a, a.i64_b))
        } else {
            None
        };
        Ok(Some(RawKeyInfo {
            slot: a.i32_b,
            vec_type: a.u32_a,
            typid: a.u32_b,
            bin,
        }))
    }
    fn spec_read_agg(&mut self, j: usize) -> Result<Option<RawAggInfo>, Self::Err> {
        let mut a = CStreamArgs {
            i32_a: j as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, StreamNodeOp::SpecReadAgg as u32, &mut a)?;
        if !a.flag_a {
            return Ok(None);
        }
        Ok(Some(RawAggInfo {
            kind: a.i32_b,
            restype: a.u32_a,
            nargs: a.i32_c,
            filter_ptr: a.ptr_a as usize,
            arg_slot: a.i32_d,
            arg_vec_type: a.u32_b,
            arg_typid: a.u32_c,
            arg_scale: a.i64_a as i32,
        }))
    }
    fn spec_intern_filter(&mut self, filter_ptr: usize) -> Result<i32, Self::Err> {
        let mut a = CStreamArgs {
            ptr_a: filter_ptr as *mut c_void,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, StreamNodeOp::SpecInternFilter as u32, &mut a)?;
        Ok(a.i32_a)
    }
    fn spec_commit(&mut self, st: &StreamSpecState) -> Result<(), Self::Err> {
        let bins: Vec<CStreamBinSpec> = st.bins.iter().map(CStreamBinSpec::from).collect();
        let vals: Vec<CStreamValSpec> = st.vals.iter().map(CStreamValSpec::from).collect();
        let aggs: Vec<CStreamAggSpec> = st.aggs.iter().map(CStreamAggSpec::from).collect();
        let mut commit_ptrs: [*const c_void; 5] = [
            st.key_slots.as_ptr().cast::<c_void>(),
            st.key_typids.as_ptr().cast::<c_void>(),
            bins.as_ptr().cast::<c_void>(),
            vals.as_ptr().cast::<c_void>(),
            aggs.as_ptr().cast::<c_void>(),
        ];
        let mut a = CStreamArgs {
            ptr_a: commit_ptrs.as_mut_ptr().cast::<c_void>(),
            i32_a: st.key_slots.len() as i32,
            i32_b: bins.len() as i32,
            i32_c: vals.len() as i32,
            i32_d: aggs.len() as i32,
            ..CStreamArgs::default()
        };
        stream_op(self.ctx, StreamNodeOp::SpecCommit as u32, &mut a)
    }
}
pub unsafe fn sift_rs_stream_build_spec(
    ctx: *mut c_void,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    let mut host = StreamBridge { ctx };
    let ok = build_stream_spec(&mut host)?;
    unsafe { write_opt(ok_out, ok) };
    Ok(())
}
pub unsafe fn sift_rs_stream_upper_paths(ctx: *mut c_void) -> Result<(), SiftError> {
    let mut host = StreamBridge { ctx };
    run_stream_upper_paths(&mut host)
}
