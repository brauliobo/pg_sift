#[cfg(feature = "host-pg")]
pub mod exports;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::hooks::sift_gather_width;
use crate::hooks::{sift_agg_pipe_gather_payload, sift_agg_pipe_null_payload, sift_agg_pipe_pairs_batch};
use crate::plan::abi::star::{CSiftStarCursor, CSiftStarProbe, SIFT_STAR_MAX_KEYS};
use crate::plan::bridge::shells::sift_star_probe;
use crate::plan::join::lookup_found::{sift_agg_found_apply, sift_agg_lookup_mark, sift_agg_lookup_unmatched};
use crate::plan::star::probe::{sift_star_apply, sift_star_probe_part};
use crate::plan::star::probe_batch::{
    sift_star_cursor_done, sift_star_cursor_free, sift_star_cursor_init, sift_star_expand,
};
use sift_pg_agg_exec::pipe::exec::{Gate, PipeSeriesCur};
use sift_pg_base::pg::borrow::PgRef;
type Pipe<'a> = PgRef<'a, CSiftAggPipe>;
type Batch<'a> = PgRef<'a, CSiftAggPipeBatch>;
use core::ptr;
pub use sift_abi::agg::{SAGG_ARG_MAX, SAGG_ARG_MIN};
use sift_abi::agg::{SAGG_COUNT_STAR, SAGG_GEN_PG, SAGG_GROUPING, SAGG_OSA};
use sift_agg_vexpr::pipe::{
    DimMeta, PIPE_MAX_DIMS, PipeHost, PipeMeta, collect_unmatched_rows, count_active, fill_active_mask, filter_by_hit,
    gather_pre_match_rows, mark_kept_extract, mode_only_marks, semi_once_filter,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggPipe, CSiftAggPipeBatch};
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec, CSiftVecParts};
use sift_vec::{VEC_LEN, VEC_WORDS};
#[inline]
fn stop_dim_of(pipe: Pipe<'_>) -> usize {
    unsafe {
        let p = &*pipe.as_ptr();
        if !p.spec.is_null() {
            let sp = &*p.spec;
            if !sp.ext.is_null() {
                let x = &*sp.ext;
                if !x.elem.semi {
                    return x.nmain.max(0) as usize;
                }
            }
        }
        p.ndims.max(0) as usize
    }
}
#[inline]
fn update_bs_count(bs: &mut CSiftBatchSel) -> u16 {
    let (active, all) = count_active(&bs.mask, bs.n_raw);
    bs.n_active = active;
    bs.all_active = all;
    bs.has_sel = false;
    active
}
struct Expansion(CSiftStarCursor);
impl Drop for Expansion {
    fn drop(&mut self) {
        sift_star_cursor_free(Some(&mut self.0));
    }
}
#[derive(Debug)]
struct PipeBridge<'a> {
    pipe: Pipe<'a>,
    allow_pg: bool,
    probes: [CSiftStarProbe; PIPE_MAX_DIMS],
}
impl<'a> PipeBridge<'a> {
    fn new(pipe: Pipe<'a>, allow_pg: bool) -> Self {
        let empty_probe = CSiftStarProbe { key: [ptr::null(); SIFT_STAR_MAX_KEYS], n: 0, active: ptr::null() };
        Self { pipe, allow_pg, probes: [empty_probe; PIPE_MAX_DIMS] }
    }
    fn p(&self) -> &CSiftAggPipe {
        unsafe { &*self.pipe.as_ptr() }
    }
}
impl<'a> PipeHost for PipeBridge<'a> {
    type Err = SiftError;
    type Cursor = Expansion;
    type Series = PipeSeriesCur<'a>;
    type Batch = Batch<'a>;
    type Dimension = PgRef<'a, CSiftStarDim>;
    type Input = (&'a [Option<PgRef<'a, CSiftVec>>], PgRef<'a, CSiftBatchSel>);
    fn dimension(&self, d: usize) -> Option<Self::Dimension> {
        unsafe { PgRef::from_raw(self.p().dim[d]) }
    }
    fn pipe_meta(&self) -> PipeMeta {
        unsafe {
            let p = self.p();
            let (sp, g) = (&*p.spec, &*p.gate);
            let (nmain, elem_semi, probe_empty) = if !sp.ext.is_null() {
                let x = &*sp.ext;
                (x.nmain.max(0) as usize, x.elem.semi, x.probe_empty as i32)
            } else {
                (p.ndims.max(0) as usize, false, 0)
            };
            PipeMeta {
                stop_dim: stop_dim_of(self.pipe),
                pass_dim: p.pass_dim.max(0) as usize,
                nmain,
                njoined: p.njoined.max(0) as usize,
                row_jexpr: p.row_jexpr,
                pre_mask: p.pre_mask,
                has_series: !p.series_lo.is_null(),
                has_semi_seen: !p.semi_seen.is_null(),
                elem_semi,
                has_gate_raise: !g.raise.is_null(),
                has_gate_reach: !g.reach.is_null(),
                has_gate_raise_jexpr: !g.raise_jexpr.is_null(),
                gate_raise_groups: g.raise_groups,
                gate_groups_col: g.groups_col,
                gate_has_filter_col: !g.filter_col.is_null(),
                gate_has_late_row: !g.late_row.is_null(),
                gate_has_exists_err: !g.exists_err.is_null(),
                gate_exists_stage: g.exists_stage,
                gate_first_join: g.first[0],
                gate_first_col_join: g.first_col[0],
                probe_empty,
                held_mask: p.held,
            }
        }
    }
    fn dim_meta(&self, d: usize) -> DimMeta {
        unsafe {
            let p = self.p();
            let (sp, g) = (&*p.spec, &*p.gate);
            let dim = p.dim[d].as_ref();
            let shape = sp.ext.as_ref().map(|ext| &ext.dim[d]);
            let has_kexpr = shape.is_some_and(|x| {
                let nk = (x.nkeys.max(0) as usize).min(SIFT_STAR_MAX_KEYS);
                p.kexpr[d][..nk].iter().any(|key| !key.is_null())
            });
            DimMeta {
                has_dim: dim.is_some(),
                has_found: !p.found[d].is_null(),
                has_lazy: dim.is_some_and(|dr| !dr.lazy.is_null()),
                has_matched: dim.is_some_and(|dr| !dr.matched.is_null()),
                unique_keys: dim.is_some_and(|dr| dr.unique_keys),
                has_kexpr,
                nrows: dim.map_or(0, |dr| dr.nrows),
                nnull: dim.map_or(0, |dr| dr.nnull),
                nparts: p.nparts[d],
                mode: dim.map_or_else(|| shape.map_or(0, |x| x.mode as i32), |dr| dr.shape.mode as i32),
                nkeys: dim.map_or(0, |dr| dr.shape.nkeys),
                resid_below: p.resid_below[d],
                gate_key_col: g.key_col[d],
                gate_first_on: g.first[d + 1],
                gate_first_col_on: g.first_col[d + 1],
            }
        }
    }
    fn init_lvl0_fact(&mut self, (fact, bs): Self::Input) -> Result<Self::Batch, Self::Err> {
        unsafe {
            let b = crate::hooks::pipe_level(self.pipe, 0)?;
            let batch = &mut *b.as_ptr();
            let dst = opt_slice_mut(batch.vec, fact.len());
            for (slot, src) in dst.iter_mut().zip(fact) {
                let src = src.ok_or_else(|| SiftError::invariant("missing pipe fact vector"))?;
                *slot = *src.as_ptr();
            }
            batch.bs = bs.as_ptr();
            Ok(b)
        }
    }
    fn series_begin(&mut self, b: Self::Batch) -> Result<Self::Series, Self::Err> {
        PipeSeriesCur::begin(self.pipe, b)
    }
    fn series_next(&mut self, series: &mut Self::Series) -> Result<Option<Self::Batch>, Self::Err> {
        series.next_batch()
    }
    fn resid_has(&self, slot: i32) -> bool {
        let resid = self.p().resid;
        crate::plan::join::lookup_found::resid_has(
            unsafe { resid.cast::<crate::plan::join::lookup_found::CSiftAggResid>().as_ref() },
            slot,
        )
    }
    fn resid_filter_head(
        &mut self,
        slot: i32,
        limit: i32,
        b: Self::Batch,
        reach_copy_only: bool,
    ) -> Result<u16, Self::Err> {
        crate::hooks::pipe_filter_residual(self.pipe, b, slot, Some(limit), reach_copy_only)
    }
    fn resid_filter(&mut self, slot: i32, b: Self::Batch) -> Result<u16, Self::Err> {
        crate::hooks::pipe_filter_residual(self.pipe, b, slot, None, false)
    }
    fn gate_raise(&mut self, col: i32) -> Result<(), Self::Err> {
        crate::hooks::pipe_raise_gate(self.pipe, Gate::Column(col))
    }
    fn gate_raise_jexpr(&mut self, b: Self::Batch) -> Result<(), Self::Err> {
        crate::hooks::pipe_raise_gate(self.pipe, Gate::Expression(b))
    }
    fn throw_late_row(&mut self) -> Result<(), Self::Err> {
        crate::hooks::pipe_raise_gate(self.pipe, Gate::LateRow)
    }
    fn throw_exists_err(&mut self) -> Result<(), Self::Err> {
        crate::hooks::pipe_raise_gate(self.pipe, Gate::Exists)
    }
    fn semi_once(&mut self, b: Self::Batch) -> u16 {
        let p = self.p();
        let slot = p.semi_slot as usize;
        unsafe {
            let batch = &mut *b.as_ptr();
            let bs = &mut *batch.bs;
            let row_ptr = opt_slice(batch.vec, p.nslots as usize)[slot].data_mut_ptr().cast::<i64>();
            let rows = opt_slice(row_ptr, bs.n_raw as usize);
            let seen = opt_slice_mut(p.semi_seen, VEC_WORDS);
            let (active, all) = semi_once_filter(&mut bs.mask, bs.n_raw, rows, seen);
            bs.n_active = active;
            bs.all_active = all;
            bs.has_sel = false;
            active
        }
    }
    fn check_filter_raises(&mut self, b: Self::Batch) -> Result<(), Self::Err> {
        crate::hooks::pipe_check_filter_raises(self.pipe, b)
    }
    fn reach_groups_eval_and_update(&mut self, b: Self::Batch, rowwise: bool) -> Result<(), Self::Err> {
        if !self.allow_pg {
            unsafe { crate::hooks::pipe_call_sink_rs(&mut *self.pipe.as_ptr(), &mut *b.as_ptr()) };
            return Ok(());
        }
        crate::hooks::pipe_reach_groups(self.pipe, b, rowwise)
    }
    fn found_apply(&mut self, d: usize, b: Self::Batch) -> u16 {
        let p = self.p();
        unsafe {
            let batch = &mut *b.as_ptr();
            let bs = &mut *batch.bs;
            let fslot = p.fslot[d][0] as usize;
            let found_slot = p.found_slot[d] as usize;
            let vectors = opt_slice_mut(batch.vec, p.nslots as usize);
            sift_agg_found_apply(&*p.found[d].cast(), &vectors[found_slot], &vectors[fslot], &mut *bs);
            let spec = &*p.spec;
            let ext = &*spec.ext;
            let npay = ext.dim[d].npay.max(0) as usize;
            let pay0 = p.pay_slot[d] as usize;
            let src_vec = vectors[fslot];
            vectors[pay0..pay0 + npay].fill(src_vec);
            update_bs_count(bs)
        }
    }
    fn null_payload(&mut self, d: usize, b: Self::Batch) -> Result<(), Self::Err> {
        let p = self.pipe.as_ptr();
        unsafe {
            let batch = b.as_ptr();
            let selection = &*(&*batch).bs;
            let n = u32::from(selection.n_raw);
            sift_agg_pipe_null_payload(&*p, d as i32, &mut *batch, n)
        }
    }
    fn probe_prepare(&mut self, d: usize, b: Self::Batch) -> Result<u16, Self::Err> {
        unsafe {
            let dim = self.p().dim[d];
            let (n_raw, mask_ptr, nkeys, nparts, part, vec_base) = {
                let batch = &*b.as_ptr();
                let bs = &*batch.bs;
                (
                    bs.n_raw,
                    bs.mask.as_ptr(),
                    ((&*dim).shape.nkeys.max(0) as usize).min(SIFT_STAR_MAX_KEYS),
                    self.p().nparts[d],
                    self.p().part[d],
                    batch.vec,
                )
            };
            let mut keys = [ptr::null::<CSiftVec>(); SIFT_STAR_MAX_KEYS];
            for (k, slot) in keys.iter_mut().enumerate().take(nkeys) {
                if let Some(key) = crate::hooks::pipe_evaluate_key(self.pipe, b, d, k)? {
                    *slot = key.as_ptr();
                } else {
                    let fslot = self.p().fslot[d][k] as usize;
                    *slot = vec_base.add(fslot);
                }
            }
            self.probes[d] = CSiftStarProbe { key: keys, n: n_raw, active: mask_ptr };
            if nparts > 1 {
                let pr_ptr = &self.probes[d] as *const CSiftStarProbe;
                {
                    let bs = &mut *(*b.as_ptr()).bs;
                    for r in 0..u32::from(bs.n_raw) {
                        let w = (r >> 6) as usize;
                        let bit = 1u64 << (r & 63);
                        if (bs.mask[w] & bit) != 0 && sift_star_probe_part(&(&*dim).shape, &*pr_ptr, r, nparts) != part
                        {
                            bs.mask[w] &= !bit;
                        }
                    }
                    let active = update_bs_count(bs);
                    return Ok(active);
                }
            }
            let active = self.batch_n_active(b);
            Ok(active)
        }
    }
    fn probe_direct(&mut self, d: usize, b: Self::Batch, use_pre: bool) -> Result<bool, Self::Err> {
        let pipe_ptr = self.pipe.as_ptr();
        unsafe {
            let p = &mut *pipe_ptr;
            let batch = &mut *b.as_ptr();
            let bs = &mut *batch.bs;
            let dim = p.dim[d];
            let match_ptr: *const u32 = if use_pre {
                if ptr::eq(batch, p.lvl[0]) {
                    p.pre_match[d]
                } else {
                    let pm = opt_slice(p.pre_match[d], VEC_LEN);
                    let om = opt_slice_mut(p.r#match, bs.n_raw as usize);
                    gather_pre_match_rows(&bs.mask, bs.n_raw, &batch.root_idx, pm, om);
                    p.r#match
                }
            } else {
                p.dim_probes += u64::from(bs.n_active);
                let pr_ptr = &self.probes[d] as *const CSiftStarProbe;
                sift_star_probe(dim, pr_ptr, p.r#match);
                p.r#match
            };
            sift_star_apply((&*dim).shape.mode, opt_slice(match_ptr, usize::from(bs.n_raw)), &mut bs.mask);
            if !(&*dim).matched.is_null() {
                sift_agg_lookup_mark(&*dim, opt_slice(match_ptr, u32::from(bs.n_raw) as usize));
            }
            let active = update_bs_count(bs);
            if active == 0 || mode_only_marks((&*dim).shape.mode as i32) {
                return Ok(false);
            }
            let rows = opt_slice(match_ptr, bs.n_raw as usize);
            sift_agg_pipe_gather_payload(p, d as i32, &*dim, batch, rows)?;
            Ok(true)
        }
    }
    fn expand_begin(&mut self, d: usize) -> Expansion {
        let mut cur = Expansion(sift_pg_base::zero::FromZeros::new_zeroed());
        sift_star_cursor_init(unsafe { self.p().dim[d].as_ref() }, Some(&mut cur.0));
        cur
    }
    fn expand_next(
        &mut self,
        d: usize,
        b: Self::Batch,
        cur: &mut Self::Cursor,
        mark_and_skip: bool,
        out_idx: &mut [u32; VEC_LEN],
    ) -> Result<Option<(u32, Self::Batch)>, Self::Err> {
        let pipe_ptr = self.pipe.as_ptr();
        let dim = self.p().dim[d];
        let pr_ptr = &self.probes[d] as *const CSiftStarProbe;
        unsafe {
            let p = &*pipe_ptr;
            let pr_n = self.probes[d].n;
            while !sift_star_cursor_done(&cur.0, pr_n) {
                let m = sift_star_expand(
                    dim.as_ref(),
                    pr_ptr.as_ref(),
                    ptr::null(),
                    Some(&mut cur.0),
                    p.fact_idx,
                    p.dim_row,
                    VEC_LEN as u32,
                );
                if m == 0 {
                    return Ok(None);
                }
                if mark_and_skip {
                    if !(&*dim).matched.is_null() {
                        sift_agg_lookup_mark(&*dim, opt_slice(p.dim_row, m as usize));
                    }
                    if mode_only_marks((&*dim).shape.mode as i32) {
                        continue;
                    }
                }
                let fidx = opt_slice(p.fact_idx, m as usize);
                for (dst, &src) in out_idx.iter_mut().zip(fidx.iter()) {
                    *dst = u32::from(src);
                }
                let rows = opt_slice(p.dim_row, m as usize);
                let nb =
                    sift_agg_pipe_pairs_batch(&mut *pipe_ptr, d as i32, &*b.as_ptr(), &out_idx[..m as usize], rows)?;
                return Ok(PgRef::from_raw(nb).map(|batch| (m, batch)));
            }
        }
        Ok(None)
    }
    fn expand_on_record_hits(
        &mut self,
        d: usize,
        nb: Self::Batch,
        m: u32,
        idx: &[u32],
        hit: &mut [u8],
        mark_matched: bool,
    ) {
        let p = self.p();
        unsafe {
            let batch = &*nb.as_ptr();
            let mask = &batch.own.mask;
            for (i, &r) in idx.iter().enumerate().take(m as usize) {
                let bit = ((mask[i >> 6] >> (i & 63)) & 1) as u8;
                if (r as usize) < hit.len() {
                    hit[r as usize] |= bit;
                }
            }
            if mark_matched {
                let dr = opt_slice(p.dim_row, m as usize);
                let om = opt_slice_mut(p.r#match, m as usize);
                mark_kept_extract(mask, dr, om);
                sift_agg_lookup_mark(&*p.dim[d], opt_slice(p.r#match, m as usize));
            }
        }
    }
    fn expand_on_filter_rows(&mut self, b: Self::Batch, _n: u32, hit: &[u8], want: bool) -> u16 {
        unsafe {
            let bs = &mut *(*b.as_ptr()).bs;
            let (active, all) = filter_by_hit(&mut bs.mask, bs.n_raw, hit, want);
            bs.n_active = active;
            bs.all_active = all;
            bs.has_sel = false;
            active
        }
    }
    fn expand_on_unmatched_batch(
        &mut self,
        d: usize,
        b: Self::Batch,
        hit: &[u8],
    ) -> Result<Option<Self::Batch>, Self::Err> {
        unsafe {
            let pr = &self.probes[d];
            let active = opt_slice(pr.active, VEC_WORDS);
            let mut idx = Vec::new();
            collect_unmatched_rows(active, u32::from(pr.n), hit, &mut idx);
            if idx.is_empty() {
                return Ok(None);
            }
            let none = vec![0u32; idx.len()];
            let nb = sift_agg_pipe_pairs_batch(&mut *self.pipe.as_ptr(), d as i32, &*b.as_ptr(), &idx, &none)?;
            Ok(PgRef::from_raw(nb))
        }
    }
    fn unmatched_next(
        &mut self,
        d: usize,
        dim: Self::Dimension,
        next_pos: &mut u32,
    ) -> Result<Option<Self::Batch>, Self::Err> {
        let pipe_ptr = self.pipe.as_ptr();
        let dim = dim.as_ptr();
        unsafe {
            let dim_row = self.p().dim_row;
            let m = sift_agg_lookup_unmatched(&*dim, next_pos, opt_slice_mut(dim_row, VEC_LEN));
            if m == 0 {
                return Ok(None);
            }
            let batch_ref = crate::hooks::pipe_level(self.pipe, (d + 1) as i32)?;
            let nb = batch_ref.as_ptr();
            let p = self.p();
            let pay_d = p.pay_slot[d].max(0) as usize;
            let batch = &mut *nb;
            let data = opt_slice(batch.data, pay_d);
            let vectors = opt_slice_mut(batch.vec, pay_d);
            let types = opt_slice(p.r#type, pay_d);
            for (s, &ty) in types.iter().enumerate() {
                let valid = batch.valid.add(s * VEC_WORDS);
                sift_pg_base::guard::opt_slice_mut(valid, VEC_WORDS).fill(0);
                let data_ptr = data[s];
                let w = sift_gather_width(ty);
                sift_pg_base::guard::opt_slice_mut(data_ptr.cast::<u8>(), VEC_LEN * w).fill(0);
                vectors[s] = CSiftVec::from_parts(CSiftVecParts {
                    data: data_ptr.cast(),
                    valid,
                    nan: ptr::null_mut(),
                    sel: ptr::null_mut(),
                    dict: ptr::null(),
                    len: m as u16,
                    all_valid: false,
                    dense: true,
                    r#type: ty,
                    scale: 0,
                    typid: 0,
                    typlen: 0,
                    typbyval: false,
                })?;
            }
            sift_agg_pipe_gather_payload(&*pipe_ptr, d as i32, &*dim, batch, opt_slice(dim_row, m as usize))?;
            let own = &mut (&mut *nb).own;
            fill_active_mask(&mut own.mask, m);
            own.n_raw = m as u16;
            own.n_active = m as u16;
            own.all_active = true;
            own.has_sel = false;
            Ok(Some(batch_ref))
        }
    }
    fn finish_free_resid(&mut self) -> Result<(), Self::Err> {
        crate::hooks::pipe_free_residuals(self.pipe)
    }
    fn batch_n_active(&self, b: Self::Batch) -> u16 {
        unsafe { (*(*b.as_ptr()).bs).n_active }
    }
    fn batch_n_raw(&self, b: Self::Batch) -> u16 {
        unsafe { (*(*b.as_ptr()).bs).n_raw }
    }
}
pub use crate::plan::node::pipe::exports::*;
pub fn agg_kind_reads_col(kind: u32) -> bool {
    kind != SAGG_COUNT_STAR && kind != SAGG_GROUPING
}
pub fn agg_is_gen(kind: u32) -> bool {
    kind == SAGG_GEN_PG || kind == SAGG_OSA
}
