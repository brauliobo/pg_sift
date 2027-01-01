use super::dist_plan::{
    DistGroup, cell_nn_meas_zero, cell_passes_bin_mask, cell_rows, cell_value, for_each_cell_row, next_dist_group,
};
use super::{
    SIFT_PAG_NBINS, SIFT_PDIST_EMPTY, SIFT_PDIST_MODE_MASK, SVEC_I32, SVEC_I64, batch_reset_impl, dist_values_buf_rs,
    prep_batch_rs,
};
use crate::map::abi::{CMapCellPlan, CMapPreagg};
use crate::preagg::cells::view::{PreaggCells, StoredCell};
use crate::preagg::elem::dicts::put_dict_vals;
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggDistRef;
use sift_pg_f2_storage::storage::preagg::v2_read::section::distinct_values_batch;

use crate::preagg::scope::CSiftKeyDict;
use core::ptr;
use sift_f2_agg::bound_agg::DistSource;
use sift_pg_agg_exec::abi::vec::{CSiftAggSlot64, CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::group::abi::{CAggSet, CSiftAggGroup, group_dist_tiers};
use sift_pg_agg_exec::group::cells::sift_rs_group_table_only;
use sift_pg_agg_exec::group::dist::sift_rs_group_dist_plain;
use sift_pg_agg_exec::group::dist_fused::{
    sift_rs_group_dist_fused_direct_slice, sift_rs_group_dist_fused_group_arms, sift_rs_group_dist_fused_plain_arms,
};
use sift_pg_agg_exec::group::dist_ops::sift_rs_group_dist_group_rows;
use sift_pg_agg_exec::leaf::{sift_r3_cells_enter_pg, sift_r3_cells_grouped_slots};
use sift_pg_agg_exec::spill::group_ops::{group_batch_chunk_cap, sift_rs_group_spill_if_over};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_vec::VEC_LEN;

struct ResolvedCells {
    cell_off: Vec<u32>,
    slots: Vec<*mut CSiftAggSlot64>,
    nk: i32,
}

#[inline]
unsafe fn collect_fused_arms(g: &CSiftAggGroup, fused_id: i32, aggs: &[i32], pos: usize) -> u64 {
    let mut mask = 0u64;
    for (idx, &a) in aggs.iter().enumerate() {
        let ds = unsafe { *g.dslot.add(a as usize) } as usize;
        if unsafe { *g.dfused.add(ds) } == fused_id {
            if idx < pos {
                return 0;
            }
            mask |= 1u64 << (unsafe { *g.dfused_arm.add(ds) } as u32);
        }
    }
    mask
}

unsafe fn resolve_batch_slots(
    mr: &mut CMapPreagg<'_>,
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
    n: u32,
    row_cells: &[u32; VEC_LEN],
    resolved: &mut Vec<(u32, *mut CSiftAggSlot64, u32)>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        prep_batch_rs(mr, n, true)?;
        let bs = mr.run.out().batch();
        let bsr = &*bs;
        if bsr.n_active == 0 {
            return Ok(true);
        }
        let nw = usize::from(bsr.n_raw).div_ceil(64);
        let gr = &mut *g;
        let s0 = &mut *set0;
        if s0.nk == 0 {
            s0.plain_row |= (*gr.spec).constant_groups;
            let mut last_ci = u32::MAX;
            for wi in 0..nw {
                let mut bits = bsr.mask[wi];
                let base = wi << 6;
                while bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let ci = row_cells[base + tz];
                    if ci != last_ci {
                        resolved.push((ci, ptr::null_mut(), 0));
                        last_ci = ci;
                    }
                }
            }
            return Ok(true);
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let keys = opt_slice(mr.keyvec.cast(), (&*gr.spec).keys.len());
        let keyvec = sift_r3_cells_enter_pg(gr, bsr, keys, &[], 0)?;
        let gr = &mut *g;
        gr.filters_active = false;
        gr.codes_in_flight = !gr.gkeys.is_null();
        let taken = push_active_slots(g, set0, bsr, keyvec, row_cells, resolved);
        (*g).codes_in_flight = false;
        taken?;
        sift_rs_group_spill_if_over(&mut *g)?;
        drop(_mcxt);
        Ok(!(*g).spilled)
    }
}

unsafe fn push_active_slots(
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
    bsr: &CSiftBatchSel,
    keyvec: &[Option<&CSiftVec>],
    row_cells: &[u32; VEC_LEN],
    resolved: &mut Vec<(u32, *mut CSiftAggSlot64, u32)>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let index = sift_pg_agg_exec::spill::group::SetIndex::of(&*g, set0);
        sift_rs_group_table_only(&mut *g, index)?;
        let nw = usize::from(bsr.n_raw).div_ceil(64);
        let mut active_rows = [0u16; VEC_LEN];
        let mut n_act = 0usize;
        for wi in 0..nw {
            let mut bits = bsr.mask[wi];
            let base = wi << 6;
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                active_rows[n_act] = (base + tz) as u16;
                n_act += 1;
            }
        }
        let row_cap = usize::from(group_batch_chunk_cap(&*g)).max(1);
        for chunk_rows in active_rows[..n_act].chunks(row_cap) {
            let chunk = chunk_rows.len();
            sift_pg_base::guard::copy_opt(chunk_rows.as_ptr(), (*g).sel.as_mut_ptr(), chunk);
            sift_r3_cells_grouped_slots(&mut *g, &mut *set0, chunk as u16, keyvec)?;
            let gr = &*g;
            for k in 0..chunk {
                let r = usize::from(gr.sel[k]);
                let slot = gr.slots[k];
                resolved.push((row_cells[r], slot, (*slot).ext_idx));
            }
        }
        Ok(())
    }
}

unsafe fn resolve_cell_targets(
    mr: &mut CMapPreagg<'_>,
    cells: PreaggCells<'_>,
    pl: &CMapCellPlan,
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
) -> Result<Option<ResolvedCells>, sift_host::SiftError> {
    unsafe {
        let nc = pl.ncells as usize;
        let pl_cells = opt_slice(pl.cells, nc);
        let nk = (*set0).nk;
        let gen_initial = (*set0).ht.gen_id();
        let mut resolved: Vec<(u32, *mut CSiftAggSlot64, u32)> = Vec::with_capacity(nc);
        let mut row_cells = [0u32; VEC_LEN];
        let mut n = 0u32;
        batch_reset_impl(mr);
        for (ci, &cell_idx) in pl_cells.iter().enumerate() {
            let cell = cells.get(cell_idx);
            let rows = cell_rows(mr, pl, cells.len(), ci);
            let ok = for_each_cell_row(mr, rows, |mr| {
                crate::map_helpers::map_cell_dims_rs(mr, cell, n)?;
                row_cells[n as usize] = ci as u32;
                n += 1;
                if (n as usize) == VEC_LEN {
                    if !resolve_batch_slots(mr, g, set0, n, &row_cells, &mut resolved)? {
                        return Ok(false);
                    }
                    batch_reset_impl(mr);
                    n = 0;
                }
                Ok(true)
            })?;
            if !ok {
                mr.has_period_row = false;
                return Ok(None);
            }
        }
        if n > 0 && !resolve_batch_slots(mr, g, set0, n, &row_cells, &mut resolved)? {
            mr.has_period_row = false;
            return Ok(None);
        }
        mr.has_period_row = false;
        let s0 = &*set0;
        if nk > 0 && s0.ht.gen_id() != gen_initial {
            let ht = &s0.ht;
            let mut by_gid = vec![ptr::null_mut::<CSiftAggSlot64>(); ht.ext_used().max(1) as usize];
            for at in ht.occupied() {
                let s = ht.slot_ptr(at);
                by_gid[(*s).ext_idx as usize] = s;
            }
            for entry in &mut resolved {
                entry.1 = by_gid[entry.2 as usize];
            }
        }
        let mut cell_off = vec![0u32; nc + 1];
        let mut slots = Vec::with_capacity(resolved.len());
        let mut rest = resolved.as_slice();
        for (ci, off_slot) in cell_off[..nc].iter_mut().enumerate() {
            *off_slot = slots.len() as u32;
            let start = slots.len();
            let take = rest.iter().take_while(|r| r.0 as usize == ci).count();
            let (group, tail) = rest.split_at(take);
            rest = tail;
            for &(_, s, _) in group {
                if nk == 0 {
                    if slots.len() == start {
                        slots.push(ptr::null_mut());
                    }
                } else if !slots[start..].contains(&s) {
                    slots.push(s);
                }
            }
        }
        cell_off[nc] = slots.len() as u32;
        Ok(Some(ResolvedCells { cell_off, slots, nk }))
    }
}

unsafe fn flush_direct_batch(
    mr: &mut CMapPreagg<'_>,
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
    aggs: &[i32],
    n: u32,
) -> Result<(), sift_host::SiftError> {
    if n == 0 {
        return Ok(());
    }
    unsafe {
        if let Ok(v) =
            sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts { len: n as u16, ..mr.dv.parts() })
        {
            mr.dv = v;
        }
        for &agg in aggs {
            *mr.argvec.add(agg as usize) = ptr::addr_of_mut!(mr.dv);
        }
        let tiers = group_dist_tiers(&*g);
        let index = sift_pg_agg_exec::spill::group::SetIndex::of(&*g, set0);
        let plain = (*set0).nk == 0;
        let mut bs: CSiftBatchSel = FromZeros::new_zeroed();
        if plain {
            bs.n_raw = n as u16;
            bs.n_active = n as u16;
            bs.all_active = true;
            let full_words = (n as usize) >> 6;
            for w in 0..full_words {
                bs.mask[w] = !0u64;
            }
            let rem = (n as usize) & 63;
            if rem != 0 {
                bs.mask[full_words] = (1u64 << rem) - 1;
            }
        }
        for (i, &agg) in aggs.iter().enumerate() {
            let f = if tiers { *(*g).dfused.add(*(*g).dslot.add(agg as usize) as usize) } else { -1 };
            if f >= 0 {
                let arms = collect_fused_arms(&*g, f, aggs, i);
                if arms == 0 {
                    continue;
                }
                if plain {
                    sift_rs_group_dist_fused_plain_arms(&mut *g, index, f, &mr.dv, arms, &bs, None)?;
                } else {
                    sift_rs_group_dist_fused_group_arms(&mut *g, index, f, &mr.dv, arms, n as u16)?;
                }
            } else if plain {
                sift_rs_group_dist_plain(&mut *g, index, agg, n as u16, bs.mask.as_ptr(), mr.argvec)?;
            } else {
                sift_rs_group_dist_group_rows(&mut *g, index, agg, mr.argvec, n as u16)?;
            }
        }
        Ok(())
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn push_direct_vals(
    mr: &mut CMapPreagg<'_>,
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
    aggs: &[i32],
    dict: *const CSiftKeyDict,
    vals: &[i64],
    targets: &[*mut CSiftAggSlot64],
    nk: i32,
    n: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for &slot in targets {
            let mut rest = vals;
            while !rest.is_empty() {
                let row = *n as usize;
                let (head, tail) = rest.split_at(rest.len().min(VEC_LEN - row));
                let end = row + head.len();
                put_dict_vals(&mr.dv, dict, head, row)?;
                if nk > 0 {
                    let gr = &mut *g;
                    for idx in row..end {
                        gr.sel[idx] = idx as u16;
                        gr.slots[idx] = slot;
                    }
                }
                (*n, rest) = (end as u32, tail);
                if end == VEC_LEN {
                    flush_direct_batch(mr, g, set0, aggs, *n)?;
                    *n = 0;
                }
            }
        }
        Ok(())
    }
}

const DIRECT_FUSED_CAP: usize = 2048;

struct DirectFusedBuf {
    gids: Vec<u32>,
    vals: Vec<u64>,
    masks: Vec<u64>,
    slots: Vec<*mut CSiftAggSlot64>,
    len: usize,
}

impl DirectFusedBuf {
    fn new() -> Self {
        Self {
            gids: vec![0u32; DIRECT_FUSED_CAP],
            vals: vec![0u64; DIRECT_FUSED_CAP],
            masks: vec![0u64; DIRECT_FUSED_CAP],
            slots: vec![ptr::null_mut(); DIRECT_FUSED_CAP],
            len: 0,
        }
    }

    #[inline]
    fn prep_arms(&mut self, arms: u64) {
        self.len = 0;
        if self.masks[0] != arms {
            self.masks.fill(arms);
        }
    }

    unsafe fn flush(
        &mut self,
        g: &mut CSiftAggGroup,
        index: sift_pg_agg_exec::spill::group::SetIndex,
        f: i32,
    ) -> Result<(), sift_host::SiftError> {
        let n = core::mem::take(&mut self.len);
        if n == 0 {
            return Ok(());
        }
        unsafe {
            sift_rs_group_dist_fused_direct_slice(
                g,
                index,
                f,
                &self.gids[..n],
                &self.vals[..n],
                &self.masks[..n],
                &self.slots[..n],
            )
        }
    }
}

#[inline]
unsafe fn single_fused_group(g: &CSiftAggGroup, aggs: &[i32]) -> Option<(i32, u64)> {
    if aggs.is_empty() || !group_dist_tiers(g) {
        return None;
    }
    let f0 = unsafe { *g.dfused.add(*g.dslot.add(aggs[0] as usize) as usize) };
    if f0 < 0 {
        return None;
    }
    let mut arms = 0u64;
    for &a in aggs {
        let ds = unsafe { *g.dslot.add(a as usize) } as usize;
        if unsafe { *g.dfused.add(ds) } != f0 {
            return None;
        }
        arms |= 1u64 << (unsafe { *g.dfused_arm.add(ds) } as u32);
    }
    (arms != 0).then_some((f0, arms))
}

struct DistDirectCtx<'a, 'r> {
    mr: &'a mut CMapPreagg<'r>,
    cells: PreaggCells<'a>,
    pl: &'a CMapCellPlan,
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
    rc: &'a ResolvedCells,
    refs: Vec<*const SiftPreaggDistRef>,
    bufs: Vec<*const u8>,
    active_cis: Vec<usize>,
    fused_buf: DirectFusedBuf,
}

impl<'a> DistDirectCtx<'a, '_> {
    fn cell(&self, ci: usize) -> StoredCell<'a> {
        self.cells.get(unsafe { *self.pl.cells.add(ci) })
    }

    unsafe fn push_list_bin(
        &mut self,
        slot: usize,
        aggs: &[i32],
        dict: *const CSiftKeyDict,
        cap: u32,
        nn_meas: i32,
        n: &mut u32,
    ) -> Result<(), sift_host::SiftError> {
        unsafe {
            self.refs.clear();
            self.active_cis.clear();
            let nc = self.pl.ncells as usize;
            for ci in 0..nc {
                if self.rc.cell_off[ci] == self.rc.cell_off[ci + 1] {
                    continue;
                }
                let cell = self.cell(ci);
                if cell_nn_meas_zero(cell, nn_meas) {
                    continue;
                }
                let rref = cell.dist(slot);
                if (rref.mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY {
                    continue;
                }
                self.refs.push(rref);
                self.active_cis.push(ci);
            }
            if self.refs.is_empty() {
                return Ok(());
            }
            self.bufs.resize(self.refs.len(), ptr::null::<u8>());
            distinct_values_batch(self.cells.gran(), &self.refs, &mut self.bufs)?;
            let vtype = self.mr.dv.ty();
            let fast_fused = if (vtype == SVEC_I64 || vtype == SVEC_I32) && self.rc.nk > 0 {
                single_fused_group(&*self.g, aggs)
            } else {
                None
            };
            if let Some((f_id, arms)) = fast_fused {
                let index = sift_pg_agg_exec::spill::group::SetIndex::of(&*self.g, self.set0);
                self.fused_buf.prep_arms(arms);
                for ri in 0..self.active_cis.len() {
                    let ci = self.active_cis[ri];
                    let nv = dist_values_buf_rs(self.refs[ri], self.bufs[ri], self.mr.dvals, cap)?;
                    let s0 = self.rc.cell_off[ci] as usize;
                    let s1 = self.rc.cell_off[ci + 1] as usize;
                    let vals = opt_slice(self.mr.dvals, nv as usize);
                    for &slot in &self.rc.slots[s0..s1] {
                        let gid = (*slot).ext_idx;
                        let mut rest = vals;
                        while !rest.is_empty() {
                            let avail = DIRECT_FUSED_CAP - self.fused_buf.len;
                            let (chunk, tail) = rest.split_at(rest.len().min(avail));
                            let take = chunk.len();
                            let dst0 = self.fused_buf.len;
                            self.fused_buf.gids[dst0..dst0 + take].fill(gid);
                            self.fused_buf.slots[dst0..dst0 + take].fill(slot);
                            if vtype == SVEC_I32 {
                                for (dst, &v) in self.fused_buf.vals[dst0..dst0 + take].iter_mut().zip(chunk) {
                                    *dst = i64::from(v as i32) as u64;
                                }
                            } else {
                                sift_pg_base::guard::copy_opt(
                                    chunk.as_ptr().cast::<u64>(),
                                    self.fused_buf.vals.as_mut_ptr().add(dst0),
                                    take,
                                );
                            }
                            self.fused_buf.len += take;
                            rest = tail;
                            if self.fused_buf.len == DIRECT_FUSED_CAP {
                                self.fused_buf.flush(&mut *self.g, index, f_id)?;
                            }
                        }
                    }
                }
                return self.fused_buf.flush(&mut *self.g, index, f_id);
            }
            for ri in 0..self.active_cis.len() {
                let ci = self.active_cis[ri];
                let nv = dist_values_buf_rs(self.refs[ri], self.bufs[ri], self.mr.dvals, cap)?;
                let s0 = self.rc.cell_off[ci] as usize;
                let s1 = self.rc.cell_off[ci + 1] as usize;
                let vals = opt_slice(self.mr.dvals, nv as usize);
                let targets = &self.rc.slots[s0..s1];
                push_direct_vals(self.mr, self.g, self.set0, aggs, dict, vals, targets, self.rc.nk, n)?;
            }
            Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn push_nonlist_cells(
        &mut self,
        dist: DistSource,
        dict: *const CSiftKeyDict,
        zval: i64,
        aggs: &[i32],
        bm: Option<u8>,
        nn_meas: i32,
    ) -> Result<(), sift_host::SiftError> {
        unsafe {
            let nc = self.pl.ncells as usize;
            let mut n = 0u32;
            for ci in 0..nc {
                let s0 = self.rc.cell_off[ci] as usize;
                let s1 = self.rc.cell_off[ci + 1] as usize;
                if s0 == s1 {
                    continue;
                }
                let cell = self.cell(ci);
                if cell_nn_meas_zero(cell, nn_meas) {
                    continue;
                }
                let Some(value) = cell_value(cell, dist, zval) else {
                    continue;
                };
                if let Some(mask) = bm
                    && !cell_passes_bin_mask(cell, self.mr.pb.where_bin_mask, mask)
                {
                    continue;
                }
                let targets = &self.rc.slots[s0..s1];
                push_direct_vals(self.mr, self.g, self.set0, aggs, dict, &[value], targets, self.rc.nk, &mut n)?;
            }
            flush_direct_batch(self.mr, self.g, self.set0, aggs, n)
        }
    }
}

/// Single-pass `cell -> group_slot` resolution + direct distinct-set insertion.
/// Returns `true` if handled (or errored); `false` to fall back to the legacy path.
pub(super) unsafe fn try_fold_dist_cells_direct_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cells: PreaggCells<'_>,
    pl: &CMapCellPlan,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let g = mr.run.group().cast::<CSiftAggGroup>();
        let Some(gr) = g.as_mut() else {
            return Ok(false);
        };
        if gr.frozen || gr.spilled || gr.nsets() != 1 {
            return Ok(false);
        }
        if !mr.pb.bin_direct && (mr.pb.bcol >= 0 || gr.nfilters > 0) {
            return Ok(false);
        }
        let set0 = gr.set_ptr(0);
        let g_cx = gr.cx;
        let Some(rc) = resolve_cell_targets(mr, cells, pl, g, set0)? else {
            return Ok(false);
        };
        if rc.slots.is_empty() {
            return Ok(true);
        }
        let bound = mr.pb.aggs;
        let aggs = bound.as_slice();
        let nb = if cells.cube().bin_meas != 0 { SIFT_PAG_NBINS + 1 } else { 1 };
        opt_slice_mut(mr.dist_seen, aggs.len()).fill(false);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(g_cx.cast());
        {
            let gr = &mut *g;
            gr.filters_active = false;
            gr.codes_in_flight = false;
        }
        let mut ctx = DistDirectCtx {
            mr,
            cells,
            pl,
            g,
            set0,
            rc: &rc,
            refs: Vec::new(),
            bufs: Vec::new(),
            active_cis: Vec::new(),
            fused_buf: DirectFusedBuf::new(),
        };
        let mut sub_aggs = Vec::with_capacity(aggs.len());
        for j in 0..aggs.len() {
            let Some(DistGroup { agg, zval, ndist, cap, dict }) = next_dist_group(ctx.mr, o, aggs, j)? else {
                continue;
            };
            let group: Vec<i32> = opt_slice(ctx.mr.dist_aggs, ndist).to_vec();
            if ctx.mr.pb.bin_direct {
                let DistSource::List(d) = agg.dist else {
                    let mut handled = 0u64;
                    for &k in &group {
                        let bm = aggs[k as usize].bin_mask & 0x3F;
                        if bm == 0 || ((handled >> bm) & 1) != 0 {
                            continue;
                        }
                        handled |= 1u64 << bm;
                        sub_aggs.clear();
                        sub_aggs.extend(group.iter().filter(|&&k| aggs[k as usize].bin_mask & 0x3F == bm));
                        ctx.push_nonlist_cells(agg.dist, dict, zval, &sub_aggs, Some(bm), -1)?;
                    }
                    continue;
                };
                for b in 0..nb {
                    sub_aggs.clear();
                    sub_aggs.extend(group.iter().filter(|&&k| aggs[k as usize].reads_bin(b)));
                    if sub_aggs.is_empty() {
                        continue;
                    }
                    let mut n = 0u32;
                    ctx.push_list_bin(d as usize * nb + b, &sub_aggs, dict, cap, -1, &mut n)?;
                    flush_direct_batch(ctx.mr, g, set0, &sub_aggs, n)?;
                }
                continue;
            }
            if let DistSource::List(d) = agg.dist {
                let mut n = 0u32;
                for b in 0..nb {
                    ctx.push_list_bin(d as usize * nb + b, &group, dict, cap, agg.nn_meas, &mut n)?;
                }
                flush_direct_batch(ctx.mr, g, set0, &group, n)?;
            } else {
                ctx.push_nonlist_cells(agg.dist, dict, zval, &group, None, agg.nn_meas)?;
            }
        }
        sift_rs_group_spill_if_over(&mut *g.cast())?;
        Ok(true)
    }
}
