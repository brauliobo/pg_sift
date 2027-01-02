use crate::abi::spec::{CSiftAggPipe, CSiftAggPipeGate};
use crate::shared::exec_abi_vec::CSiftVec;
use sift_pg_base::pg::borrow::PgRef;
pub fn sift_agg_gate_reads(g: &CSiftAggPipeGate) -> bool {
    let g = &*g;
    let mut reads = g.raise_groups || !g.raise_jexpr.is_null() || !g.filter_col.is_null() || !g.exists_err.is_null();
    for &first in &g.first {
        reads |= first != 0;
    }
    for &kcol in &g.key_col {
        reads |= kcol != 0;
    }
    reads
}
pub fn sift_rs_pipe_bind_cells(p: &CSiftAggPipe, fact_s: &[Option<PgRef<'_, CSiftVec>>]) -> bool {
    if p.njoined != 0 || !p.sink.is_null() || !p.rows.is_null() {
        return false;
    }
    crate::pipe::exec::bind_pipe_vecs(p, |s| usize::try_from(s).ok().and_then(|i| fact_s.get(i)).copied().flatten())
}
