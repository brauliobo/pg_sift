//! Live C-ABI replacement for `src/agg/pipe_gate.c` (95 LOC).
//!
//! Pure gate inspection and pre-aggregate cell vector wiring live in Rust;
//! `PG_TRY`/`PG_FINALLY` and group-table cell entrypoints stay in `aex_shells.c`.

use crate::common::spec_nvec;
use crate::shared::exec_abi_vec::CSiftVec;

use crate::abi::spec::{CSiftAggPipe, CSiftAggPipeGate};

/// Returns whether `SiftAggPipeGate` has any active read/raise gate configured.
///
/// # Safety
/// `g` must point to a valid `SiftAggPipeGate`.
pub unsafe fn sift_agg_gate_reads(g: *const CSiftAggPipeGate) -> bool {
    // SAFETY: `g` points to a valid `SiftAggPipeGate`.
    let g = unsafe { &*g };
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

/// Validates pipe cell invariants and populates `p->keyvec` and `p->argvec` from `fact`.
/// Returns `true` when invariants hold, `false` otherwise.
///
/// # Safety
/// `p` and `fact` must be valid pointers.
pub unsafe fn sift_rs_pipe_bind_cells(
    p: *mut CSiftAggPipe,
    fact: *const *mut CSiftVec,
    dist_agg: i32,
    dist_arg: *mut CSiftVec,
) -> bool {
    // SAFETY: `p` points to a valid `SiftAggPipe` and `fact` covers all referenced slots.
    unsafe {
        let p = &mut *p;
        if p.njoined != 0 || !p.sink.is_null() || !p.rows.is_null() {
            return false;
        }
        let spec = &*p.spec;
        let nkeys = spec.nkeys as usize;
        let nvec = spec_nvec(p.spec.cast()) as usize;
        for i in 0..nkeys {
            let s = *p.key_slot.add(i) as usize;
            *p.keyvec.add(i) = *fact.add(s);
        }
        for (j, &s) in sift_pg_base::guard::opt_slice(p.arg_slot, nvec)
            .iter()
            .enumerate()
        {
            *p.argvec.add(j) = if s < 0 {
                core::ptr::null_mut()
            } else {
                *fact.add(s as usize)
            };
        }
        if dist_agg >= 0 {
            *p.argvec.add(dist_agg as usize) = dist_arg;
        }
        true
    }
}
