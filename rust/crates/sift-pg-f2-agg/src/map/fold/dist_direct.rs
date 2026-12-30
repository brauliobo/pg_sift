use super::dist_plan::{
    DistGroupPrep, build_dist_vtypes, cell_nn_meas_zero, cell_passes_bin_mask, cell_rows,
    for_each_cell_row, prepare_dist_group,
};
use super::{
    DIST_SRC_DIM, DIST_SRC_LIST, SIFT_PAG_NBINS, SIFT_PDIST_EMPTY, SIFT_PDIST_MODE_MASK, SVEC_I32,
    SVEC_I64, batch_reset_impl, dist_values_buf_rs, prep_batch_rs, sift_pg_map_dist_batch_read,
};
use crate::common::err_failed;
use crate::map::abi::{CMapCellPlan, CMapPreagg};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::live::{CLiveDistRef, CLiveGran};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_pg_agg_exec::abi::vec::{CSiftAggSlot64, CSiftBatchSel};
use sift_pg_agg_exec::group::abi::{CAggSet, CSiftAggGroup, group_dist_tiers};
use sift_pg_agg_exec::group::cells::sift_rs_group_table_only;
use sift_pg_agg_exec::group::dist::sift_rs_group_dist_plain;
use sift_pg_agg_exec::group::dist_fused::{
    sift_rs_group_dist_fused_direct_slice, sift_rs_group_dist_fused_group_arms,
    sift_rs_group_dist_fused_plain_arms,
};
use sift_pg_agg_exec::group::dist_ops::sift_rs_group_dist_group_rows;
use sift_pg_agg_exec::leaf::{
    sift_r3_cells_enter_pg, sift_r3_cells_grouped_slots, sift_r3_cells_leave_pg,
};
use sift_pg_agg_exec::spill::group_ops::group_batch_chunk_cap;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_vec::VEC_LEN;

struct ResolvedCells {
    cell_off: Vec<u32>,
    slots: Vec<*mut CSiftAggSlot64>,
    nk: i32,
}

#[inline]
unsafe fn exec_status(
    res: Result<(), sift_host::SiftError>,
    err: *mut SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe { crate::guard::run_ffi(err, || res) }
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
    m: *mut CMapPreagg,
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
    n: u32,
    row_cells: &[u32; VEC_LEN],
    resolved: &mut Vec<(u32, *mut CSiftAggSlot64, u32)>,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        prep_batch_rs(m, n, true, err);
        if err_failed(err) {
            return false;
        }
        let mr = &*m;
        let bs = (*mr.u).em.obs;
        let bsr = &*bs;
        if bsr.n_active == 0 {
            return true;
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
            return true;
        }
        let mut keyvec = mr.keyvec.cast_const();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let mut old_cx = ptr::null_mut();
        let st = exec_status(
            sift_r3_cells_enter_pg(g, bs, &mut keyvec, ptr::null(), 0, false, &mut old_cx),
            err,
        );
        if !st.is_ok() {
            return false;
        }
        let gr = &mut *g;
        gr.filters_active = false;
        gr.codes_in_flight = !gr.gkeys.is_null();
        let st = exec_status(sift_rs_group_table_only(g, set0), err);
        if !st.is_ok() {
            (*g).codes_in_flight = false;
            return false;
        }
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
        let row_cap = usize::from(group_batch_chunk_cap(g.cast())).max(1);
        for chunk_rows in active_rows[..n_act].chunks(row_cap) {
            let chunk = chunk_rows.len();
            sift_pg_base::guard::copy_opt(chunk_rows.as_ptr(), (*g).sel.as_mut_ptr(), chunk);
            let st = exec_status(
                sift_r3_cells_grouped_slots(g, set0, chunk as u16, keyvec),
                err,
            );
            if !st.is_ok() {
                (*g).codes_in_flight = false;
                return false;
            }
            let gr = &*g;
            for k in 0..chunk {
                let r = usize::from(gr.sel[k]);
                let slot = gr.slots[k];
                resolved.push((row_cells[r], slot, (*slot).ext_idx));
            }
        }
        (*g).codes_in_flight = false;
        let st = sift_r3_cells_leave_pg(g, _mcxt, err);
        st.is_ok() && !(*g).spilled
    }
}

unsafe fn resolve_cell_targets(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    pl: &CMapCellPlan,
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
    err: *mut SiftErrBuf,
) -> Option<ResolvedCells> {
    unsafe {
        let nc = pl.ncells as usize;
        let pl_cells = opt_slice(pl.cells, nc);
        let gr = &*gran;
        let csize = (*cd).cell_size();
        let nk = (*set0).nk;
        let ht_slots_initial = if nk > 0 {
            (*set0).ht.slots
        } else {
            ptr::null_mut()
        };
        let mut resolved: Vec<(u32, *mut CSiftAggSlot64, u32)> = Vec::with_capacity(nc);
        let mut row_cells = [0u32; VEC_LEN];
        let mut n = 0u32;
        batch_reset_impl(m);
        for (ci, &cell_idx) in pl_cells.iter().enumerate() {
            let grp = gr
                .cells
                .add((cell_idx as usize) * csize)
                .cast::<CSiftPreaggGroupHdr>();
            let rows = cell_rows(m, pl, gr.ncells, ci);
            let ok = for_each_cell_row(m, rows, |m| {
                crate::map_helpers::map_cell_dims_rs(m, grp, n, err);
                if err_failed(err) {
                    return false;
                }
                row_cells[n as usize] = ci as u32;
                n += 1;
                if (n as usize) == VEC_LEN {
                    if !resolve_batch_slots(m, g, set0, n, &row_cells, &mut resolved, err) {
                        return false;
                    }
                    batch_reset_impl(m);
                    n = 0;
                }
                true
            });
            if !ok {
                (*m).has_period_row = false;
                return None;
            }
        }
        if n > 0 && !resolve_batch_slots(m, g, set0, n, &row_cells, &mut resolved, err) {
            (*m).has_period_row = false;
            return None;
        }
        (*m).has_period_row = false;
        let s0 = &*set0;
        if nk > 0 && s0.ht.slots != ht_slots_initial {
            let ht = &s0.ht;
            let mut by_gid = vec![ptr::null_mut::<CSiftAggSlot64>(); ht.ext_used.max(1) as usize];
            for (pos, &ctrl) in opt_slice(ht.ctrl, ht.capacity as usize).iter().enumerate() {
                if (ctrl & 0x80) != 0 {
                    let s = ht.slots.add(pos);
                    by_gid[(*s).ext_idx as usize] = s;
                }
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
        Some(ResolvedCells {
            cell_off,
            slots,
            nk,
        })
    }
}

unsafe fn flush_direct_batch(
    mr: &mut CMapPreagg,
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
    aggs: &[i32],
    n: u32,
    err: *mut SiftErrBuf,
) -> bool {
    if n == 0 {
        return true;
    }
    unsafe {
        mr.dv.len = n as u16;
        for &agg in aggs {
            *mr.argvec.add(agg as usize) = ptr::addr_of_mut!(mr.dv);
        }
        let g_ref = &*g;
        let tiers = group_dist_tiers(g_ref);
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
            let f = if tiers {
                *g_ref.dfused.add(*g_ref.dslot.add(agg as usize) as usize)
            } else {
                -1
            };
            let st = if f >= 0 {
                let arms = collect_fused_arms(g_ref, f, aggs, i);
                if arms == 0 {
                    continue;
                }
                if plain {
                    exec_status(
                        sift_rs_group_dist_fused_plain_arms(
                            g,
                            set0,
                            f,
                            ptr::addr_of!(mr.dv),
                            arms,
                            ptr::addr_of!(bs),
                            ptr::null(),
                        ),
                        err,
                    )
                } else {
                    exec_status(
                        sift_rs_group_dist_fused_group_arms(
                            g,
                            set0,
                            f,
                            ptr::addr_of!(mr.dv),
                            arms,
                            n as u16,
                        ),
                        err,
                    )
                }
            } else if plain {
                sift_rs_group_dist_plain(g, set0, agg, n as u16, bs.mask.as_ptr(), mr.argvec, err)
            } else {
                sift_rs_group_dist_group_rows(g, set0, agg, mr.argvec, n as u16, err)
            };
            if !st.is_ok() || err_failed(err) {
                return false;
            }
        }
        true
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn push_direct_vals(
    mr: &mut CMapPreagg,
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
    aggs: &[i32],
    dict: *const CSiftKeyDict,
    vals: &[i64],
    targets: &[*mut CSiftAggSlot64],
    nk: i32,
    n: &mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let vtype = mr.dv.r#type;
        for &slot in targets {
            for &val in vals {
                let idx = *n as usize;
                if vtype == SVEC_I64 {
                    ptr::write_unaligned(mr.dv.data.cast::<i64>().add(idx), val);
                } else if vtype == SVEC_I32 {
                    ptr::write_unaligned(mr.dv.data.cast::<i32>().add(idx), val as i32);
                } else {
                    crate::preagg::elem::dicts::sift_agg_preagg_dict_str_vec(
                        ptr::addr_of_mut!(mr.dv),
                        dict,
                        val,
                        *n,
                    );
                }
                if nk > 0 {
                    let gr = &mut *g;
                    gr.sel[idx] = idx as u16;
                    gr.slots[idx] = slot;
                }
                *n += 1;
                if (*n as usize) == VEC_LEN {
                    if !flush_direct_batch(mr, g, set0, aggs, *n, err) {
                        return false;
                    }
                    *n = 0;
                }
            }
        }
        true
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
        g: *mut CSiftAggGroup,
        set0: *mut CAggSet,
        f: i32,
        err: *mut SiftErrBuf,
    ) -> bool {
        let n = self.len;
        if n == 0 {
            return true;
        }
        let st = unsafe {
            exec_status(
                sift_rs_group_dist_fused_direct_slice(
                    g,
                    set0,
                    f,
                    self.gids.as_ptr(),
                    self.vals.as_ptr(),
                    self.masks.as_ptr(),
                    self.slots.as_ptr(),
                    n as u32,
                ),
                err,
            )
        };
        self.len = 0;
        st.is_ok() && !err_failed(err)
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

struct DistDirectCtx<'a> {
    mr: &'a mut CMapPreagg,
    cd: &'a CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    pl: &'a CMapCellPlan,
    g: *mut CSiftAggGroup,
    set0: *mut CAggSet,
    rc: &'a ResolvedCells,
    refs: Vec<*const CLiveDistRef>,
    bufs: Vec<*const u8>,
    active_cis: Vec<usize>,
    fused_buf: DirectFusedBuf,
    err: *mut SiftErrBuf,
}

impl DistDirectCtx<'_> {
    #[inline]
    unsafe fn cell_grp(&self, ci: usize) -> *const CSiftPreaggGroupHdr {
        unsafe {
            (*self.gran)
                .cells
                .add((*self.pl.cells.add(ci) as usize) * self.cd.cell_size())
                .cast::<CSiftPreaggGroupHdr>()
        }
    }

    unsafe fn push_list_bin(
        &mut self,
        offset: usize,
        aggs: &[i32],
        dict: *const CSiftKeyDict,
        cap: u32,
        nn_meas: i32,
        n: &mut u32,
    ) -> bool {
        unsafe {
            self.refs.clear();
            self.active_cis.clear();
            let nc = self.pl.ncells as usize;
            for ci in 0..nc {
                if self.rc.cell_off[ci] == self.rc.cell_off[ci + 1] {
                    continue;
                }
                let grp = self.cell_grp(ci);
                if cell_nn_meas_zero(grp, nn_meas) {
                    continue;
                }
                let rref = grp.cast::<u8>().add(offset).cast::<CLiveDistRef>();
                if ((*rref).mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY {
                    continue;
                }
                self.refs.push(rref);
                self.active_cis.push(ci);
            }
            if self.refs.is_empty() {
                return true;
            }
            self.bufs.resize(self.refs.len(), ptr::null::<u8>());
            crate::common::or_err(
                self.err,
                sift_pg_map_dist_batch_read(
                    self.gran,
                    self.refs.as_ptr(),
                    self.refs.len() as i32,
                    self.bufs.as_mut_ptr(),
                ),
                (),
            );
            if err_failed(self.err) {
                return false;
            }
            let vtype = self.mr.dv.r#type;
            let fast_fused = if (vtype == SVEC_I64 || vtype == SVEC_I32) && self.rc.nk > 0 {
                single_fused_group(&*self.g, aggs)
            } else {
                None
            };
            if let Some((f_id, arms)) = fast_fused {
                self.fused_buf.prep_arms(arms);
                for ri in 0..self.active_cis.len() {
                    let ci = self.active_cis[ri];
                    let nv = dist_values_buf_rs(
                        self.refs[ri],
                        self.bufs[ri],
                        self.mr.dvals,
                        cap,
                        self.err,
                    );
                    if err_failed(self.err) {
                        return false;
                    }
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
                                for (dst, &v) in
                                    self.fused_buf.vals[dst0..dst0 + take].iter_mut().zip(chunk)
                                {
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
                            if self.fused_buf.len == DIRECT_FUSED_CAP
                                && !self.fused_buf.flush(self.g, self.set0, f_id, self.err)
                            {
                                return false;
                            }
                        }
                    }
                }
                return self.fused_buf.flush(self.g, self.set0, f_id, self.err);
            }
            for ri in 0..self.active_cis.len() {
                let ci = self.active_cis[ri];
                let nv =
                    dist_values_buf_rs(self.refs[ri], self.bufs[ri], self.mr.dvals, cap, self.err);
                if err_failed(self.err) {
                    return false;
                }
                let s0 = self.rc.cell_off[ci] as usize;
                let s1 = self.rc.cell_off[ci + 1] as usize;
                let vals = opt_slice(self.mr.dvals, nv as usize);
                if !push_direct_vals(
                    self.mr,
                    self.g,
                    self.set0,
                    aggs,
                    dict,
                    vals,
                    &self.rc.slots[s0..s1],
                    self.rc.nk,
                    n,
                    self.err,
                ) {
                    return false;
                }
            }
            true
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn push_nonlist_cells(
        &mut self,
        mode: u8,
        d: i32,
        dim_dict: *const CSiftKeyDict,
        zval: i64,
        aggs: &[i32],
        bm: Option<u8>,
        nn_meas: i32,
    ) -> bool {
        unsafe {
            let nc = self.pl.ncells as usize;
            let mut n = 0u32;
            for ci in 0..nc {
                let s0 = self.rc.cell_off[ci] as usize;
                let s1 = self.rc.cell_off[ci + 1] as usize;
                if s0 == s1 {
                    continue;
                }
                let grp = self.cell_grp(ci);
                let gr = &*grp;
                if cell_nn_meas_zero(grp, nn_meas) {
                    continue;
                }
                if mode == DIST_SRC_DIM && ((gr.dim_null_mask >> (d as u32)) & 1) != 0 {
                    continue;
                }
                if let Some(mask) = bm
                    && !cell_passes_bin_mask(
                        grp,
                        self.cd.nmeasures,
                        self.mr.pb.where_bin_mask,
                        mask,
                    )
                {
                    continue;
                }
                let val = if mode == DIST_SRC_DIM {
                    gr.keys[d as usize]
                } else {
                    zval
                };
                if !push_direct_vals(
                    self.mr,
                    self.g,
                    self.set0,
                    aggs,
                    dim_dict,
                    &[val],
                    &self.rc.slots[s0..s1],
                    self.rc.nk,
                    &mut n,
                    self.err,
                ) {
                    return false;
                }
            }
            n == 0 || flush_direct_batch(self.mr, self.g, self.set0, aggs, n, self.err)
        }
    }
}

/// Single-pass `cell -> group_slot` resolution + direct distinct-set insertion.
/// Returns `true` if handled (or errored); `false` to fall back to the legacy path.
pub(super) unsafe fn try_fold_dist_cells_direct_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    pl: &CMapCellPlan,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mr = &mut *m;
        let p = &*(*mr.u).em.pipe;
        let g = p.group.cast::<CSiftAggGroup>();
        let Some(gr) = g.as_mut() else {
            return false;
        };
        if gr.frozen || gr.spilled || gr.nsets != 1 {
            return false;
        }
        if !mr.pb.bin_direct && (mr.pb.bcol >= 0 || gr.nfilters > 0) {
            return false;
        }
        let set0 = gr.set;
        let g_cx = gr.cx;
        let Some(rc) = resolve_cell_targets(m, cd, gran, pl, g, set0, err) else {
            return err_failed(err);
        };
        if rc.slots.is_empty() {
            return true;
        }
        let cdr = &*cd;
        let naggs = (*mr.spec).naggs.max(0) as usize;
        let nb = if cdr.bin_meas != 0 {
            SIFT_PAG_NBINS + 1
        } else {
            1
        };
        let vtypes = build_dist_vtypes(mr, naggs);
        let nn_meas_by_agg = opt_slice(mr.pb.dist_nn_meas, naggs);
        let bin_masks = opt_slice(mr.pb.bin_mask, if mr.pb.bin_direct { naggs } else { 0 });
        opt_slice_mut(mr.dist_seen, naggs).fill(false);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(g_cx.cast());
        {
            let gr = &mut *g;
            gr.filters_active = false;
            gr.codes_in_flight = false;
        }
        let mut ctx = DistDirectCtx {
            mr: &mut *m,
            cd: cdr,
            gran,
            pl,
            g,
            set0,
            rc: &rc,
            refs: Vec::new(),
            bufs: Vec::new(),
            active_cis: Vec::new(),
            fused_buf: DirectFusedBuf::new(),
            err,
        };
        let mut sub_aggs = Vec::with_capacity(naggs);
        let mut ok = true;
        'aggs: for j in 0..naggs {
            let Some(DistGroupPrep {
                mode,
                d,
                is_str,
                nn_meas,
                zval,
                ndist,
                cap,
            }) = prepare_dist_group(m, o, j, naggs, &vtypes, nn_meas_by_agg)
            else {
                continue;
            };
            let group_aggs: Vec<i32> = opt_slice(ctx.mr.dist_aggs, ndist).to_vec();
            let dim_dict = if mode == DIST_SRC_DIM && is_str {
                ptr::addr_of!(ctx.mr.pb.dict[d as usize])
            } else {
                ptr::null()
            };
            let list_dict = if is_str {
                ptr::addr_of!(ctx.mr.pb.ddict[d as usize])
            } else {
                ptr::null()
            };
            if ctx.mr.pb.bin_direct {
                if mode != DIST_SRC_LIST {
                    let mut handled = 0u64;
                    for &ga in &group_aggs {
                        let bm = bin_masks[ga as usize] & 0x3F;
                        if bm == 0 || ((handled >> bm) & 1) != 0 {
                            continue;
                        }
                        handled |= 1u64 << bm;
                        sub_aggs.clear();
                        for &ga2 in &group_aggs {
                            if (bin_masks[ga2 as usize] & 0x3F) == bm {
                                sub_aggs.push(ga2);
                            }
                        }
                        if !sub_aggs.is_empty()
                            && !ctx.push_nonlist_cells(
                                mode,
                                d,
                                dim_dict,
                                zval,
                                &sub_aggs,
                                Some(bm),
                                -1,
                            )
                        {
                            ok = false;
                            break 'aggs;
                        }
                    }
                    continue;
                }
                let mut umask = 0u8;
                for &ga in &group_aggs {
                    umask |= bin_masks[ga as usize];
                }
                for b in 0..nb {
                    if ((umask >> b) & 1) == 0 {
                        continue;
                    }
                    sub_aggs.clear();
                    for &ga in &group_aggs {
                        if ((bin_masks[ga as usize] >> b) & 1) != 0 {
                            sub_aggs.push(ga);
                        }
                    }
                    if sub_aggs.is_empty() {
                        continue;
                    }
                    let mut n = 0u32;
                    let offset = cdr.dist_offset(d as usize * nb + b);
                    if !ctx.push_list_bin(offset, &sub_aggs, list_dict, cap, -1, &mut n)
                        || (n > 0 && !flush_direct_batch(ctx.mr, g, set0, &sub_aggs, n, err))
                    {
                        ok = false;
                        break 'aggs;
                    }
                }
                continue;
            }
            if mode == DIST_SRC_LIST {
                let mut n = 0u32;
                for b in 0..nb {
                    let slot_idx = if cdr.bin_meas != 0 {
                        (d as usize) * 6 + b
                    } else {
                        d as usize
                    };
                    if !ctx.push_list_bin(
                        cdr.dist_offset(slot_idx),
                        &group_aggs,
                        list_dict,
                        cap,
                        nn_meas,
                        &mut n,
                    ) {
                        ok = false;
                        break 'aggs;
                    }
                }
                if n > 0 && !flush_direct_batch(ctx.mr, g, set0, &group_aggs, n, err) {
                    ok = false;
                    break 'aggs;
                }
            } else if !ctx.push_nonlist_cells(mode, d, dim_dict, zval, &group_aggs, None, nn_meas) {
                ok = false;
                break 'aggs;
            }
        }
        if ok && !err_failed(err) {
            let _ = sift_r3_cells_leave_pg(g, _mcxt, err);
        } else {
            drop(_mcxt);
        }
        true
    }
}
