use crate::abi::spec::{CSiftAggPipe, CSiftAggPipeGate};
use crate::common::spec_nvec;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::views::PipeView;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub fn sift_agg_gate_reads(g: &CSiftAggPipeGate) -> bool {
    let g = &*g;
    let mut reads = g.raise_groups
        || !g.raise_jexpr.is_null()
        || !g.filter_col.is_null()
        || !g.exists_err.is_null();
    for &first in &g.first {
        reads |= first != 0;
    }
    for &kcol in &g.key_col {
        reads |= kcol != 0;
    }
    reads
}
pub unsafe fn sift_rs_pipe_bind_cells(
    p: *mut CSiftAggPipe,
    fact: *const *mut CSiftVec,
    dist_agg: i32,
    dist_arg: *mut CSiftVec,
) -> bool {
    unsafe {
        let p = &mut *p;
        if p.njoined != 0 || !p.sink.is_null() || !p.rows.is_null() {
            return false;
        }
        let pv = PipeView::new(p);
        let Some(spec) = pv.spec() else {
            return false;
        };
        let nkeys = spec.nkeys.max(0) as usize;
        let nvec = spec_nvec(spec).max(0) as usize;
        let fact_s = opt_slice(fact, pv.nfact());
        let key_slots = pv.key_slots();
        let arg_slots = pv.arg_slots(nvec);
        let keyvec = opt_slice_mut(p.keyvec, nkeys);
        for (dst, &s) in keyvec.iter_mut().zip(key_slots) {
            *dst = fact_s[s as usize];
        }
        let argvec = opt_slice_mut(p.argvec, nvec);
        for (dst, &s) in argvec.iter_mut().zip(arg_slots) {
            *dst = if s < 0 {
                core::ptr::null_mut()
            } else {
                fact_s[s as usize]
            };
        }
        if dist_agg >= 0 {
            argvec[dist_agg as usize] = dist_arg;
        }
        true
    }
}
