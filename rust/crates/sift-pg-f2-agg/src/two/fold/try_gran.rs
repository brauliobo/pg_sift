use super::fused_dist::{FusedDistGroup, build_fused_dist_groups};
use super::par::{TwoFoldGran, two_agg_desc_at, two_preagg_cell_accs_with_descs, two_preagg_scale_accs};
use crate::common::set_batch_rows;
use crate::preagg::cells::view::PreaggCells;

use crate::preagg::elem::dicts::put_dict_vals;
use crate::preagg::elem::sift_agg_preagg_dict_str_vec;
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, set_period};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::two::core::abi::{
    CTwoKeyValue, CTwoPreaggCtx, TWO_MAX_AGGS, TWO_PDIST_EMPTY, TWO_PDIST_MODE_MASK, TWO_STAR_MAX_DIMS, TWO_SVEC_I32,
    TWO_VEC_WORDS, two_preagg_cell_fcnt,
};
use crate::two::core::comp::two_preagg_lookup_rows;
use crate::two::core::jexpr_memo::{
    PeriodRowCache, TwoJexprMemoGuard, lookup_init_mult_cached, lookup_next_cached, write_key_val,
};
use crate::two::core::pg::{
    sift_f2pg_two_chunk_cx, sift_f2pg_two_exact_float, sift_f2pg_two_pfree, sift_preagg_dist_values,
};
use crate::two::core::spine::{
    two_preagg_probe_spine, two_preagg_probe_spine_cached, two_preagg_put_ext_keys, two_preagg_put_month_key,
};
use crate::two::shared::cache::{two_preagg_dist_cap, two_preagg_month_matches};

use core::ptr;
use sift_abi::acc::Acc;
use sift_f2_agg::bound_agg::{BoundAgg, DistSource};
use sift_f2_agg::two_preagg::comp_exec::two_bin_count_sum;
use sift_f2_agg::two_preagg::fold_engine::{TwoFoldHost, run_emit_reduced, run_fold_cells, run_fold_dist};
use sift_f2_agg::two_preagg::par_reduce::fill_dense_sel_mask;
use sift_host::SiftError;
use sift_pg_agg_abi::svec_typed::SvecMut;
use sift_pg_agg_exec::CSiftBatchSel;
use sift_pg_agg_exec::compat::execution_kernels::group_cells::{
    SiftRsCellsUpdateWithDistArgs, sift_rs_cells_dist_update, sift_rs_cells_update, sift_rs_cells_update_with_dist,
};
use sift_pg_agg_exec::compat::execution_kernels::two_hash::{CTwoHash, sift_two_hash_slot_at, two_hash_next};
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::leaf::primitives::{float_overflow_error, sift_fail_corrupt};
use sift_pg_f2_storage::storage::preagg::v2_read::section::distinct_values;
const EMPTY_AGG_DESC: sift_f2_agg::two_preagg::fold_engine::TwoAggDesc =
    sift_f2_agg::two_preagg::fold_engine::TwoAggDesc {
        src: 0,
        outer_kind: 0,
        arg_cls: 0,
        ecol: 0,
        meas: -1,
        fclause: 0,
        bin_mask: 0,
        rewrite_dist_id: false,
    };
use crate::two::core::spine::set_valid_bit;
#[inline]
unsafe fn set_argvec(ctx: &CTwoPreaggCtx, aggs: &[i32], val: Option<ptr::NonNull<sift_pg_agg_exec::CSiftVec>>) {
    let av_len = unsafe { (*ctx.outer_spec).vectors() }.max(1);
    let av = unsafe { opt_slice_mut(ctx.argvec, av_len) };
    for &a in aggs {
        if let Some(slot) = av.get_mut(a as usize) {
            *slot = val.map_or(ptr::null_mut(), ptr::NonNull::as_ptr);
        }
    }
}
pub(super) struct RsTwoFoldHost<'a> {
    pub(super) ctx: &'a mut CTwoPreaggCtx,
    pub(super) o: GranuleOffer<'a>,
    pub(super) cd: *const CSiftPreaggCubeDesc,
    pub(super) f: *const TwoFoldGran,
    reduced: Option<&'a sift_f2_agg::two_preagg::worker_pool::TwoParWorkerState>,
    rows: *const u32,
    pub(super) first: [u32; TWO_STAR_MAX_DIMS],
    sp_offset: u32,
    sp_slot: *mut sift_abi::HostSlot,
    scalar_val: i64,
    cur_vals: *const i64,
    cur_dict: *const CSiftKeyDict,
    pub(super) has_spine: bool,
    pub(super) spine_depends_expand: bool,
    pub(super) exact_float: bool,
    pub(super) naggs: usize,
    pub(super) agg_descs: [sift_f2_agg::two_preagg::fold_engine::TwoAggDesc; TWO_MAX_AGGS],
    cur_acc_cell: u32,
    cur_acc_ok: bool,
    cur_acc: [Acc; TWO_MAX_AGGS],
    pub(super) fused_dist: Vec<FusedDistGroup>,
    fused_dist_aggs: Vec<i32>,
    pub(super) memo: TwoJexprMemoGuard,
    need_elem_mask: u64,
    shared_dim_mask: u32,
    period_cache: PeriodRowCache,
}
impl RsTwoFoldHost<'_> {
    pub(super) unsafe fn batch_reset_impl(&mut self) -> Result<(), SiftError> {
        unsafe {
            if !self.ctx.sp.batch_cx.is_null() {
                sift_pg_base::pg::mcxt::host_mcxt_reset(self.ctx.sp.batch_cx)?;
            }
            for c in 0..((&*self.ctx.u).nel.max(0) as usize) {
                opt_slice_mut(self.ctx.ev[c].valid_mut_ptr(), TWO_VEC_WORDS).fill(0);
            }
            for i in 0..(&*self.ctx.outer_spec).keys.len() {
                if !self.ctx.kv_buf[i].valid_mut_ptr().is_null() {
                    opt_slice_mut(self.ctx.kv_buf[i].valid_mut_ptr(), TWO_VEC_WORDS).fill(0);
                }
                if self.ctx.rpay[i] >= 0 {
                    self.ctx.rvec[i].all_valid = false;
                    opt_slice_mut(self.ctx.rvec[i].valid_mut_ptr(), TWO_VEC_WORDS).fill(0);
                }
            }
            for fg in &mut self.fused_dist {
                fg.valid.fill(0);
            }
        }
        Ok(())
    }
    unsafe fn prep_batch_sel(&mut self, n: u32, bs: &mut CSiftBatchSel) -> Result<(), SiftError> {
        unsafe {
            for c in 0..((&*self.ctx.u).nel.max(0) as usize) {
                set_batch_rows(&mut self.ctx.ev[c], n)?;
            }
            for i in 0..(&*self.ctx.outer_spec).keys.len() {
                set_batch_rows(&mut *self.ctx.keyvec[i], n)?;
            }
            *bs = FromZeros::new_zeroed();
            bs.n_raw = n as u16;
            bs.n_active = n as u16;
            bs.all_active = true;
            fill_dense_sel_mask(n, &mut bs.mask);
            Ok(())
        }
    }
    pub(super) unsafe fn cell_dims(
        &mut self,
        grp: &CSiftPreaggGroupHdr,
        cell: u32,
        sp_slot: Option<ptr::NonNull<sift_abi::HostSlot>>,
        n: u32,
    ) -> Result<(), SiftError> {
        unsafe {
            let f = &*self.f;
            let nkeys = (&*self.ctx.outer_spec).keys.len();
            let nc = f.gran.ncells as usize;
            let mut staged = if !f.keys.is_null() { f.key_mask } else { 0 };
            if staged != 0 {
                if !opt_slice(f.key_ok, nc).get(cell as usize).copied().unwrap_or(false) {
                    if let Some(e) = &f.key_err {
                        return Err(e.clone());
                    }
                    return pg_try(|eb| {
                        sift_fail_corrupt(c"sift: a dictionary code is past its dictionary".as_ptr().cast_mut(), eb)
                    });
                }
                let fk = f.nkeys.max(0) as usize;
                let row_keys = opt_slice(f.keys, nc * fk);
                let base = (cell as usize) * fk;
                let kv = opt_slice(f.key_valid, nc).get(cell as usize).copied().unwrap_or(0);
                let (mut k_idx, mut m) = (0usize, staged);
                while m != 0 {
                    let i = m.trailing_zeros() as usize;
                    m &= m - 1;
                    if ((kv >> (i as u32)) & 1) != 0
                        && let Some(src) = row_keys.get(base + k_idx)
                    {
                        write_key_val(&mut *(self.ctx.keyvec[i]), n, src)?;
                    }
                    k_idx += 1;
                }
            } else {
                let mut sm = self.shared_dim_mask;
                while sm != 0 {
                    let i = sm.trailing_zeros() as usize;
                    sm &= sm - 1;
                    let sd =
                        f.shared_dim[i].as_ref().ok_or_else(|| SiftError::invariant("missing shared dimension"))?;
                    if !sd.ok {
                        return pg_try(|eb| {
                            sift_fail_corrupt(c"sift: a dictionary code is past its dictionary".as_ptr().cast_mut(), eb)
                        });
                    }
                    staged |= 1u32 << (i as u32);
                    if sd.valid[cell as usize] != 0 {
                        write_key_val(&mut *(self.ctx.keyvec[i]), n, &sd.vals[cell as usize])?;
                    }
                }
            }
            let mut emask = self.need_elem_mask;
            while emask != 0 {
                let c = emask.trailing_zeros() as usize;
                emask &= emask - 1;
                let d = self.ctx.pb.cdim[c];
                if ((grp.dim_null_mask >> (d as u32)) & 1) != 0 {
                    continue;
                }
                sift_agg_preagg_dict_str_vec(
                    &self.ctx.ev[c],
                    Some(&self.ctx.pb.dict[d as usize]),
                    grp.keys[d as usize],
                    n,
                )?;
                set_valid_bit(&mut self.ctx.ev[c], n);
            }
            if !self.ctx.ext.is_null() {
                let use_cached_period = self.period_cache.active();
                two_preagg_put_ext_keys(
                    self.ctx,
                    self.memo.get_mut(),
                    &self.o,
                    grp,
                    sp_slot,
                    n,
                    staged,
                    use_cached_period,
                )?;
                if use_cached_period {
                    self.period_cache.write_row(self.ctx, n)?;
                }
                return Ok(());
            }
            let plan = &*self.ctx.plan;
            for i in 0..nkeys {
                if ((staged >> (i as u32)) & 1) != 0 {
                    continue;
                }
                if (i as i32) == plan.month_key_idx {
                    let dst = &raw mut self.ctx.kv_buf[i];
                    two_preagg_put_month_key(self.ctx, grp, dst.as_mut(), n)?;
                    continue;
                }
                let c = plan.key_ecol[i];
                if c < 0 {
                    continue;
                }
                let d = self.ctx.pb.cdim[c as usize];
                if self.ctx.kv_buf[i].ty() != TWO_SVEC_I32 || ((grp.dim_null_mask >> (d as u32)) & 1) != 0 {
                    continue;
                }
                ptr::write_unaligned(
                    self.ctx.kv_buf[i].data_mut_ptr().cast::<i32>().add(n as usize),
                    grp.keys[d as usize] as i32,
                );
                set_valid_bit(&mut self.ctx.kv_buf[i], n);
            }
            if self.ctx.has_period_row {
                if self.period_cache.active() {
                    self.period_cache.write_row(self.ctx, n)?;
                } else {
                    if let Some(dim) = self.ctx.range_table() {
                        let (row, lane) = (self.ctx.period_row, n as usize);
                        let ctx = &mut *self.ctx;
                        set_period(dim, row, &ctx.rpay[..nkeys], &mut ctx.rvec, lane..lane + 1)?;
                    }
                }
            }
            Ok(())
        }
    }
    #[inline]
    pub(super) unsafe fn slot_for(&self, sp_idx: u32) -> Option<ptr::NonNull<sift_abi::HostSlot>> {
        if sp_idx != u32::MAX {
            unsafe {
                let row = *self.ctx.sp.probe_rows.add((self.sp_offset + sp_idx) as usize);
                ptr::NonNull::new(sift_two_hash_slot_at(&mut *self.ctx.sp.hash.cast::<CTwoHash>(), row).cast())
            }
        } else {
            ptr::NonNull::new(self.sp_slot)
        }
    }
}
impl TwoFoldHost for RsTwoFoldHost<'_> {
    fn batch_reset(&mut self) -> Result<(), SiftError> {
        unsafe { self.batch_reset_impl() }
    }
    fn emit_cells(&mut self, n: u32) -> Result<(), SiftError> {
        unsafe {
            let mut bs = FromZeros::new_zeroed();
            self.prep_batch_sel(n, &mut bs)?;
            if bs.n_active == 0 {
                return Ok(());
            }
            if self.fused_dist_aggs.is_empty() {
                pg_try(|eb| {
                    sift_rs_cells_update(
                        &mut *self.ctx.outer_group.cast(),
                        &bs,
                        0,
                        false,
                        self.ctx.keyvec.as_ptr(),
                        ptr::null(),
                        self.ctx.acc,
                        0,
                        ptr::null(),
                        eb,
                    )
                })?;
            } else {
                for fg in &mut self.fused_dist {
                    set_batch_rows(&mut fg.vec, n)?;
                }
                for fg in &mut self.fused_dist {
                    set_argvec(self.ctx, &fg.aggs, Some(ptr::NonNull::from(&mut fg.vec)));
                }
                let result = pg_try(|eb| {
                    sift_rs_cells_update_with_dist(SiftRsCellsUpdateWithDistArgs {
                        g: &mut *self.ctx.outer_group.cast(),
                        bs_in: &bs,
                        keyvec: self.ctx.keyvec.as_ptr(),
                        acc: self.ctx.acc,
                        dist_aggs_ptr: self.fused_dist_aggs.as_ptr(),
                        ndist_aggs: self.fused_dist_aggs.len() as i32,
                        dist_argvec: self.ctx.argvec,
                        err: eb,
                    })
                });
                set_argvec(self.ctx, &self.fused_dist_aggs, None);
                result?;
            }
        }
        Ok(())
    }
    fn emit_dist_batch(&mut self, aggs: &[i32], n: u32) -> Result<(), SiftError> {
        unsafe {
            let mut bs = FromZeros::new_zeroed();
            self.prep_batch_sel(n, &mut bs)?;
            set_batch_rows(&mut self.ctx.dv, n)?;
            let dv_ptr = &raw mut self.ctx.dv;
            set_argvec(self.ctx, aggs, ptr::NonNull::new(dv_ptr));
            let result = if bs.n_active > 0 {
                pg_try(|eb| {
                    sift_rs_cells_dist_update(
                        &mut *self.ctx.outer_group.cast(),
                        aggs.as_ptr(),
                        aggs.len() as i32,
                        &bs,
                        0,
                        false,
                        self.ctx.keyvec.as_ptr(),
                        self.ctx.argvec,
                        ptr::null_mut(),
                        0,
                        eb,
                    )
                })
            } else {
                Ok(())
            };
            set_argvec(self.ctx, aggs, None);
            result?;
        }
        Ok(())
    }
    fn clear_period_row(&mut self) {
        self.ctx.has_period_row = false;
    }
    fn copy_reduced_group(&mut self, g: u32, n: u32) -> Result<(), SiftError> {
        unsafe {
            let outer = &*self.ctx.outer_spec;
            let (nkeys, naggs) = (outer.keys.len(), outer.calls.len());
            let worker = self.reduced.ok_or_else(|| SiftError::invariant("missing reduced groups"))?;
            let kv = worker.valids[g as usize];
            for i in 0..nkeys {
                if ((kv >> i) & 1) != 0 {
                    let key = worker.raw_keys[g as usize * nkeys + i].as_ptr().cast::<CTwoKeyValue>().read_unaligned();
                    write_key_val(&mut *self.ctx.keyvec[i], n, &key)?;
                }
            }
            let start = g as usize * naggs;
            let src = &worker.raw_accs[start..start + naggs];
            if naggs != 0 {
                copy_opt(
                    src.as_ptr().cast::<u8>(),
                    self.ctx.acc.add(n as usize * naggs).cast::<u8>(),
                    size_of_val(src),
                );
            }
        }
        Ok(())
    }
    fn match_cell(&mut self, c: u32) -> Option<u32> {
        self.rows = ptr::null();
        unsafe {
            let f = &*self.f;
            let nc = f.gran.ncells as usize;
            if !opt_slice(f.pass, nc).get(c as usize).copied().unwrap_or(false) {
                return None;
            }
            let grp_p = PreaggCells::new(&f.gran, &*self.cd).get(c).header;
            let mut cmatch = 1u32;
            if !f.month_count.is_null() {
                cmatch = opt_slice(f.month_count, nc).get(c as usize).copied().unwrap_or(0);
                self.rows = f.month_rows.add((c as usize) * (f.month_stride as usize));
            } else if f.use_month_cells {
                let (dim, pays) = (self.ctx.range_table(), &self.ctx.rpay[..(&*self.ctx.outer_spec).keys.len()]);
                cmatch = two_preagg_month_matches(dim, pays, &f.bind, &*grp_p, self.ctx.match_rows.slots())?;
                self.rows = self.ctx.match_rows.first(cmatch).as_ptr();
            } else if self.ctx.range_dim >= 0 && f.nmatch > 0 {
                cmatch = f.nmatch;
                self.rows = f.matches;
            }
            if !f.lookup.is_null() {
                if let Some(&lk) = opt_slice(f.lookup, nc).get(c as usize) {
                    self.first = lk;
                }
            } else if !two_preagg_lookup_rows(self.ctx, &f.bind, &self.o, &*grp_p, &mut self.first) {
                return None;
            }
            lookup_init_mult_cached(self.memo.get_mut(), self.ctx, &self.first);
            if !self.fused_dist.is_empty() {
                let cdr = &*self.cd;
                for fg in &mut self.fused_dist {
                    fg.prep_cell(self.ctx, PreaggCells::new(&f.gran, cdr).get(c));
                }
            }
            Some(cmatch)
        }
    }
    fn spine_probe_cached(&mut self, c: u32) -> Result<Option<u32>, SiftError> {
        unsafe {
            let grp = PreaggCells::new(&(&*self.f).gran, &*self.cd).get(c).header();
            Ok(two_preagg_probe_spine_cached(self.ctx, &self.o, grp)?.map(|(offset, n)| {
                self.sp_offset = offset;
                n
            }))
        }
    }
    fn spine_probe_begin(&mut self, c: u32) -> Result<(), SiftError> {
        unsafe {
            let grp = PreaggCells::new(&(&*self.f).gran, &*self.cd).get(c).header();
            two_preagg_probe_spine(self.ctx, &self.o, grp)
        }
    }
    fn spine_probe_next(&mut self) -> Result<bool, SiftError> {
        self.sp_slot = unsafe { two_hash_next(&mut *self.ctx.sp.hash.cast::<CTwoHash>())? };
        Ok(!self.sp_slot.is_null())
    }
    fn set_period_idx(&mut self, p: u32) {
        if let Some(&r) = unsafe { opt_slice(self.rows, (p as usize) + 1) }.get(p as usize) {
            self.ctx.has_period_row = true;
            self.ctx.period_row = r;
        }
    }
    fn lookup_next(&mut self) -> bool {
        lookup_next_cached(self.memo.get_mut(), self.ctx, &self.first)
    }
    fn has_spine(&self) -> bool {
        self.has_spine
    }
    fn spine_depends_expand(&self) -> bool {
        self.spine_depends_expand
    }
    fn push_cell_row(&mut self, c: u32, spine_idx: u32, n: u32) -> Result<(), SiftError> {
        unsafe {
            let f = &*self.f;
            let nc = f.gran.ncells as usize;
            let grp_p = PreaggCells::new(&f.gran, &*self.cd).get(c).header;
            let slot = self.slot_for(spine_idx);
            let put = self.cell_dims(&*grp_p, c, slot, n);
            put?;
            let naggs = (&*self.ctx.outer_spec).calls.len();
            let dst = self.ctx.acc.add((n as usize) * naggs);
            let ok = if f.acc.is_null() {
                if self.cur_acc_cell != c {
                    let zm = opt_slice(f.null_sub_zero_mask, nc).get(c as usize).copied().unwrap_or(0);
                    let overrides = opt_slice(f.null_sub_overrides, f.null_sub_noverrides as usize);
                    self.cur_acc_ok = two_preagg_cell_accs_with_descs(
                        self.ctx,
                        &self.ctx.pb,
                        &self.ctx.comp_ix,
                        PreaggCells::new(&f.gran, &*self.cd).get(c),
                        c,
                        zm,
                        overrides,
                        self.exact_float,
                        false,
                        &self.agg_descs[..self.naggs],
                        &mut self.cur_acc[..self.naggs],
                    );
                    self.cur_acc_cell = c;
                }
                if self.cur_acc_ok {
                    copy_opt(self.cur_acc.as_ptr(), dst, naggs);
                    true
                } else {
                    false
                }
            } else if opt_slice(f.acc_ok, nc).get(c as usize).copied().unwrap_or(false) {
                copy_opt(f.acc.add((c as usize) * naggs), dst, naggs);
                true
            } else {
                false
            };
            if !ok {
                return pg_try(|eb| float_overflow_error(eb));
            }
            if self.ctx.lookup_mult > 1 {
                two_preagg_scale_accs(self.ctx, sift_pg_base::guard::opt_slice_mut(dst, naggs), self.ctx.lookup_mult)?;
            }
            for fg in &mut self.fused_dist {
                fg.push_row(n)?;
            }
        }
        Ok(())
    }
    fn push_dist_chunk(&mut self, c: u32, spine_idx: u32, n: u32, val_off: u32, take: u32) -> Result<(), SiftError> {
        unsafe {
            let f = &*self.f;
            let grp_p = PreaggCells::new(&f.gran, &*self.cd).get(c).header;
            let slot = self.slot_for(spine_idx);
            let put = self.cell_dims(&*grp_p, c, slot, n);
            put?;
            let vals = self.cur_vals.add(val_off as usize);
            if take > 1 {
                let nkeys = (&*self.ctx.outer_spec).keys.len();
                for k in 0..nkeys {
                    let v = &mut *self.ctx.keyvec[k];
                    if !opt_slice(v.valid_mut_ptr(), (n as usize >> 6) + 1)
                        .last()
                        .is_some_and(|w| w & (1 << (n & 63)) != 0)
                    {
                        continue;
                    }
                    let spread = SvecMut::from_raw(v.ty(), v.data_mut_ptr(), (n + take) as usize)
                        .and_then(|mut dst| dst.fill_from(n as usize, (n + 1) as usize..(n + take) as usize));
                    spread?;
                    let vwords =
                        sift_pg_base::guard::opt_slice_mut(v.valid_mut_ptr(), ((n + take) as usize).div_ceil(64));
                    crate::map_helpers::set_bits_range(vwords, (n + 1) as usize..(n + take) as usize);
                }
            }
            let val_sl = opt_slice(vals, take as usize);
            let put = put_dict_vals(&self.ctx.dv, self.cur_dict.as_ref(), val_sl, n as usize);
            put?;
        }
        Ok(())
    }
    fn dist_set_vtype(&mut self, vtype: u32) -> Result<(), SiftError> {
        // SAFETY: `self.ctx.dv` holds a pre-allocated buffer; only its type tag is updated.
        let next = unsafe {
            sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
                r#type: vtype,
                ..self.ctx.dv.parts()
            })
        };
        self.ctx.dv = next?;
        Ok(())
    }
    fn dist_zone_const(&mut self, agg_j: usize) -> Option<i64> {
        unsafe {
            let offer = &self.o;
            let z = &*self.ctx.pb.dist_zones[agg_j]?.as_ptr().add(offer.g() as usize);
            let nrows = offer.granule_rows();
            (z.nnull != nrows).then_some(z.min_bits as i64)
        }
    }
    fn dist_prepare_list(&mut self, agg_j: usize) -> Result<u32, SiftError> {
        let cap = two_preagg_dist_cap(&self.ctx.pb, agg_j);
        unsafe {
            if (&*self.f).sets.is_null() {
                let cx = sift_f2pg_two_chunk_cx(self.ctx.acc.cast());
                self.ctx.dvals.grow(McxtRef::from_raw(cx), &mut self.ctx.dvals_cap, cap)?;
            }
        }
        Ok(cap)
    }
    fn dist_prep_scalar_cell(&mut self, c: u32, agg: &BoundAgg, has_bin: bool, zval: i64) -> bool {
        unsafe {
            let cdr = &*self.cd;
            let cell = PreaggCells::new(&(&*self.f).gran, cdr).get(c);
            let grp = cell.header();
            let dim = agg.dist.dim().map(|d| d as usize);
            if dim.is_some_and(|d| ((grp.dim_null_mask >> d) & 1) != 0) {
                return false;
            }
            if has_bin {
                let bins = &cell.aggregate_bins(self.ctx.pb.is_list);
                if two_bin_count_sum(
                    bins,
                    agg.bin_mask,
                    two_preagg_cell_fcnt(&self.ctx.pb, PreaggCells::new(&(&*self.f).gran, cdr).get(c)),
                ) == 0
                {
                    return false;
                }
            }
            self.scalar_val = dim.map_or(zval, |d| grp.keys[d]);
            self.cur_vals = &raw const self.scalar_val;
            self.cur_dict = match dim {
                Some(d) if agg.is_text() => &raw const self.ctx.pb.dict[d],
                _ => ptr::null(),
            };
            true
        }
    }
    fn dist_prep_list_cell(&mut self, c: u32, d: i32, bin: i32, is_str: bool, cap: u32) -> Result<u32, SiftError> {
        unsafe {
            let cdr = &*self.cd;
            let f = &*self.f;
            let dref = PreaggCells::new(&f.gran, cdr).get(c).dist_for_dim(d, bin);
            if (dref.mode & TWO_PDIST_MODE_MASK) == TWO_PDIST_EMPTY {
                return Ok(0);
            }
            let slot = f.set_slot[d as usize][bin as usize];
            let n = if let Some(sd) = f.shared_dist.get(slot as usize).and_then(Option::as_ref) {
                let set = &sd.sets[c as usize];
                self.cur_vals = sd.values.as_ptr().add(set.offset as usize);
                if set.count == u32::MAX {
                    pg_try(|eb| {
                        sift_fail_corrupt(
                            c"sift: a list of distinct values is longer than its bytes".as_ptr().cast_mut(),
                            eb,
                        )
                    })?;
                    return Ok(0);
                }
                set.count
            } else if !f.sets.is_null() {
                let nsets = f.nsets.max(0) as usize;
                let Some(set) =
                    opt_slice(f.sets, (f.gran.ncells as usize) * nsets).get((c as usize) * nsets + (slot as usize))
                else {
                    return Ok(0);
                };
                self.cur_vals = f.values.add(set.offset as usize);
                if set.count == u32::MAX {
                    pg_try(|eb| {
                        sift_fail_corrupt(
                            c"sift: a list of distinct values is longer than its bytes".as_ptr().cast_mut(),
                            eb,
                        )
                    })?;
                    return Ok(0);
                }
                set.count
            } else {
                let mut read: *mut u8 = ptr::null_mut();
                let bytes = if dref.len != 0 {
                    if !f.dist_bytes.is_null() {
                        f.dist_bytes.add((u64::from(dref.off) - f.dist_off) as usize)
                    } else {
                        read = distinct_values(&f.gran, dref)?;
                        read as *const u8
                    }
                } else {
                    ptr::null()
                };
                let cnt = sift_preagg_dist_values(ptr::from_ref(dref).cast(), bytes, self.ctx.dvals.0, cap);
                if !read.is_null() {
                    sift_f2pg_two_pfree(read);
                }
                self.cur_vals = self.ctx.dvals.0;
                cnt
            };
            if n > cap {
                pg_try(|eb| {
                    sift_fail_corrupt(
                        c"sift: a set of distinct values names more codes than its dictionary holds"
                            .as_ptr()
                            .cast_mut(),
                        eb,
                    )
                })?;
                return Ok(0);
            }
            self.cur_dict = if is_str { &raw const self.ctx.pb.ddict[d as usize] } else { ptr::null() };
            Ok(n)
        }
    }
}
pub(crate) fn two_preagg_emit_reduced(
    ctx: &mut CTwoPreaggCtx,
    worker: &sift_f2_agg::two_preagg::worker_pool::TwoParWorkerState,
) -> Result<(), SiftError> {
    let mut host = RsTwoFoldHost {
        ctx,
        o: GranuleOffer::default(),
        cd: ptr::null(),
        f: ptr::null(),
        reduced: Some(worker),
        rows: ptr::null(),
        first: [0; TWO_STAR_MAX_DIMS],
        sp_offset: 0,
        sp_slot: ptr::null_mut(),
        scalar_val: 0,
        cur_vals: ptr::null(),
        cur_dict: ptr::null(),
        has_spine: false,
        spine_depends_expand: false,
        exact_float: sift_f2pg_two_exact_float(),
        naggs: 0,
        agg_descs: [EMPTY_AGG_DESC; TWO_MAX_AGGS],
        cur_acc_cell: u32::MAX,
        cur_acc_ok: false,
        cur_acc: [Acc::default(); TWO_MAX_AGGS],
        fused_dist: Vec::new(),
        fused_dist_aggs: Vec::new(),
        memo: TwoJexprMemoGuard::empty(),
        need_elem_mask: 0,
        shared_dim_mask: 0,
        period_cache: PeriodRowCache::empty(),
    };
    run_emit_reduced(&mut host, worker.ngroups as u32)
}
impl<'a> RsTwoFoldHost<'a> {
    fn new_for_gran(
        ctx: &'a mut CTwoPreaggCtx,
        o: &GranuleOffer<'a>,
        cd: &'a CSiftPreaggCubeDesc,
        f: Option<&'a TwoFoldGran>,
        fuse_scalar_dist: bool,
    ) -> Result<Self, SiftError> {
        let has_spine = !ctx.sp.hash.is_null();
        let spine_depends_expand = ctx.sp.spine_depends_expand;
        let exact_float = sift_f2pg_two_exact_float();
        let naggs = unsafe { (&*ctx.outer_spec).calls.count().clamp(0, TWO_MAX_AGGS as i32) as usize };
        let mut agg_descs = [EMPTY_AGG_DESC; TWO_MAX_AGGS];
        for (j, slot) in agg_descs.iter_mut().enumerate().take(naggs) {
            *slot = unsafe { two_agg_desc_at(ctx, Some(&ctx.pb), j) };
        }
        let mut memo = TwoJexprMemoGuard::take(ctx);
        let (fused_dist, fused_dist_aggs) = if fuse_scalar_dist {
            let m = memo.get_mut();
            let mut pool = core::mem::take(&mut m.fused_dist_pool);
            let mut aggs = core::mem::take(&mut m.fused_dist_aggs);
            let groups = unsafe { build_fused_dist_groups(ctx, o, &mut pool, &mut aggs) }?;
            m.fused_dist_pool = pool;
            (groups, aggs)
        } else {
            (Vec::new(), Vec::new())
        };
        let period_cache = unsafe { PeriodRowCache::new(ctx) };
        let (need_elem_mask, shared_dim_mask) = unsafe {
            let nkeys = (&*ctx.outer_spec).keys.len();
            let nel = (&*ctx.u).nel.max(0) as usize;
            let mut sd_mask = 0u32;
            let staged = if let Some(fr) = f {
                if !fr.keys.is_null() {
                    fr.key_mask
                } else {
                    for i in 0..nkeys.min(32) {
                        if fr.shared_dim[i].is_some() {
                            sd_mask |= 1u32 << (i as u32);
                        }
                    }
                    sd_mask
                }
            } else {
                0
            };
            let mut em = 0u64;
            for c in 0..nel.min(64) {
                if ctx.pb.cdim[c] < 0 {
                    continue;
                }
                let evp = &raw const ctx.ev[c];
                let need = staged == 0
                    || (0..nkeys).any(|i| ctx.keyvec[i].cast_const() == evp && ((staged >> (i as u32)) & 1) == 0);
                if need {
                    em |= 1u64 << (c as u32);
                }
            }
            (em, sd_mask)
        };
        Ok(Self {
            ctx,
            o: *o,
            cd: ptr::from_ref(cd),
            f: f.map_or(ptr::null(), ptr::from_ref),
            reduced: None,
            rows: ptr::null(),
            first: [0; TWO_STAR_MAX_DIMS],
            sp_offset: 0,
            sp_slot: ptr::null_mut(),
            scalar_val: 0,
            cur_vals: ptr::null(),
            cur_dict: ptr::null(),
            has_spine,
            spine_depends_expand,
            exact_float,
            naggs,
            agg_descs,
            cur_acc_cell: u32::MAX,
            cur_acc_ok: false,
            cur_acc: [Acc::default(); TWO_MAX_AGGS],
            fused_dist,
            fused_dist_aggs,
            memo,
            need_elem_mask,
            shared_dim_mask,
            period_cache,
        })
    }
}
impl Drop for RsTwoFoldHost<'_> {
    fn drop(&mut self) {
        if let Some(m) = self.memo.as_mut() {
            if !self.fused_dist.is_empty() {
                m.fused_dist_pool.extend(self.fused_dist.drain(..));
            }
            if self.fused_dist_aggs.capacity() > 0 {
                self.fused_dist_aggs.clear();
                m.fused_dist_aggs = core::mem::take(&mut self.fused_dist_aggs);
            }
        }
    }
}
pub(crate) unsafe fn two_preagg_fold_cells(
    ctx: &mut CTwoPreaggCtx,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    f: &TwoFoldGran,
) -> Result<(), SiftError> {
    let has_period = ctx.use_month_cells || ctx.range_dim >= 0;
    let sel_s = unsafe {
        let fr = &*f;
        opt_slice(fr.sel, fr.nsel as usize)
    };
    let mut host = RsTwoFoldHost::new_for_gran(ctx, o, cd, Some(f), true)?;
    if !super::pre_reduce::try_pre_reduce_fold_cells(&mut host, sel_s, has_period)? {
        run_fold_cells(&mut host, sel_s, has_period)?;
    }
    Ok(())
}
pub(crate) unsafe fn two_preagg_fold_dist(
    ctx: &mut CTwoPreaggCtx,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    f: &TwoFoldGran,
    skip_scalar_dist: bool,
) -> Result<(), SiftError> {
    unsafe {
        let cdr = &*cd;
        let nb = if cdr.bin_meas != 0 { 6 } else { 1 };
        let plan = &*ctx.plan;
        let na = plan.naggs.clamp(0, TWO_MAX_AGGS as i32) as usize;
        let mut aggs = ctx.pb.aggs;
        let aggs = &mut aggs[..na];
        if skip_scalar_dist {
            aggs.iter_mut().filter(|agg| agg.dist.is_scalar()).for_each(|agg| agg.dist = DistSource::None);
        }
        if aggs.iter().all(|agg| agg.dist == DistSource::None) {
            return Ok(());
        }
        let mut has_bins = [false; TWO_MAX_AGGS];
        for (has_bin, am) in has_bins.iter_mut().zip(&plan.agg[..na]) {
            *has_bin = am.has_bin;
        }
        let has_period = ctx.use_month_cells || ctx.range_dim >= 0;
        let fr = &*f;
        let sel_s = opt_slice(fr.sel, fr.nsel as usize);
        let mut host = RsTwoFoldHost::new_for_gran(ctx, o, cdr, Some(fr), false)?;
        run_fold_dist(&mut host, sel_s, nb, cdr.bin_meas, has_period, aggs, &has_bins[..na])
    }
}
pub(crate) use super::try_gran_exec::*;
