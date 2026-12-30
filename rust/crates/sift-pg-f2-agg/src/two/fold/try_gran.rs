use super::fused_dist::{FusedDistGroup, build_fused_dist_groups};
use super::par::{
    TwoFoldGran, two_agg_desc_at, two_preagg_cell_accs_with_descs, two_preagg_scale_accs,
};
use crate::common::{err_failed, sift_host_pg_mcxt_reset};
use crate::preagg::dist::sift_agg_preagg_dist_dvals_grow;
use crate::preagg::elem::sift_agg_preagg_dict_str_vec;
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, sift_agg_preagg_range_set_period_row,
};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::source::totals::CAggAcc;
use crate::two::core::abi::{
    CTwoKeyValue, CTwoPreaggCtx, TWO_DIST_SRC_DIM, TWO_DIST_SRC_LIST, TWO_DIST_SRC_NONE,
    TWO_MAX_AGGS, TWO_PDIST_EMPTY, TWO_PDIST_MODE_MASK, TWO_SAGG_C_I32, TWO_STAR_MAX_DIMS,
    TWO_SVEC_I32, TWO_SVEC_I64, TWO_SVEC_STRVIEW, TWO_VEC_WORDS, agg_class, pag_bins, pag_dist_ref,
    pag_fact_bins, pag_group, two_preagg_cell_fcnt, vec_cell_size,
};
use crate::two::core::comp::two_preagg_lookup_rows;
use crate::two::core::jexpr_memo::{
    PeriodRowCache, TwoJexprMemoGuard, lookup_init_mult_cached, lookup_next_cached, write_key_val,
};
use crate::two::core::pg::{
    sift_f2pg_two_chunk_cx, sift_f2pg_two_exact_float, sift_f2pg_two_gran_dist_read,
    sift_f2pg_two_pfree, sift_preagg_dist_values,
};
use crate::two::core::spine::{
    two_preagg_probe_spine, two_preagg_probe_spine_cached, two_preagg_put_ext_keys,
    two_preagg_put_month_key,
};
use crate::two::shared::cache::{two_preagg_dist_cap, two_preagg_month_matches};
use core::ffi::c_void;
use core::ptr;
use sift_abi::SiftErrBuf;
#[inline]
unsafe fn fail_corrupt(msg: &core::ffi::CStr, err: *mut SiftErrBuf) {
    let _ = unsafe { sift_fail_corrupt(msg.as_ptr().cast_mut().cast(), err) };
}
use sift_f2_agg::two_preagg::comp_exec::two_bin_count_sum;
use sift_f2_agg::two_preagg::fold_engine::{
    DIST_SRC_ZONE_CONST, TwoFoldHost, run_emit_reduced, run_fold_cells, run_fold_dist,
};
use sift_f2_agg::two_preagg::par_reduce::fill_dense_sel_mask;
use sift_pg_agg_exec::CSiftBatchSel;
use sift_pg_agg_exec::compat::execution_kernels::group_cells::{
    SiftRsCellsUpdateWithDistArgs, sift_rs_cells_dist_update, sift_rs_cells_update,
    sift_rs_cells_update_with_dist,
};
use sift_pg_agg_exec::compat::execution_kernels::two_hash::{
    CTwoHash, sift_rs_two_hash_next, sift_two_hash_slot_at,
};
use sift_pg_agg_exec::gather::sift_gather_width;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::leaf::primitives::{float_overflow_error, sift_fail_corrupt};
pub(super) struct RsTwoFoldHost<'a> {
    pub(super) ctx: &'a mut CTwoPreaggCtx,
    pub(super) o: *const CSiftF2GranOffer,
    pub(super) cd: *const CSiftPreaggCubeDesc,
    pub(super) f: *const TwoFoldGran,
    red_keys: *const CTwoKeyValue,
    red_valid: *const u32,
    red_acc: *const CAggAcc,
    rows: *const u32,
    pub(super) first: [u32; TWO_STAR_MAX_DIMS],
    sp_rows: *const i64,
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
    cur_acc: [CAggAcc; TWO_MAX_AGGS],
    pub(super) fused_dist: Vec<FusedDistGroup>,
    fused_dist_aggs: Vec<i32>,
    pub(super) memo: TwoJexprMemoGuard,
    need_elem_mask: u64,
    shared_dim_mask: u32,
    period_cache: PeriodRowCache,
    pub(super) err: *mut SiftErrBuf,
}
impl RsTwoFoldHost<'_> {
    pub(super) unsafe fn batch_reset_impl(&mut self) {
        unsafe {
            if !self.ctx.sp.batch_cx.is_null() {
                let _ = sift_host_pg_mcxt_reset(self.ctx.sp.batch_cx, self.err);
            }
            for c in 0..((*self.ctx.u).nel.max(0) as usize) {
                sift_pg_base::guard::opt_slice_mut(self.ctx.ev[c].valid, TWO_VEC_WORDS).fill(0);
            }
            let nkeys = (*self.ctx.outer_spec).nkeys.max(0) as usize;
            for i in 0..nkeys {
                if !self.ctx.kv_buf[i].valid.is_null() {
                    sift_pg_base::guard::opt_slice_mut(self.ctx.kv_buf[i].valid, TWO_VEC_WORDS)
                        .fill(0);
                }
            }
            for i in 0..nkeys {
                if self.ctx.rpay[i] >= 0 {
                    self.ctx.rvec[i].all_valid = false;
                    sift_pg_base::guard::opt_slice_mut(self.ctx.rvalid[i], TWO_VEC_WORDS).fill(0);
                }
            }
            for fg in &mut self.fused_dist {
                fg.valid.fill(0);
            }
        }
    }
    unsafe fn prep_batch_sel(&mut self, n: u32, bs: &mut CSiftBatchSel) {
        unsafe {
            for c in 0..((*self.ctx.u).nel.max(0) as usize) {
                self.ctx.ev[c].len = n as u16;
            }
            for i in 0..((*self.ctx.outer_spec).nkeys.max(0) as usize) {
                (*self.ctx.keyvec[i]).len = n as u16;
            }
            *bs = FromZeros::new_zeroed();
            bs.n_raw = n as u16;
            bs.n_active = n as u16;
            bs.all_active = true;
            fill_dense_sel_mask(n, &mut bs.mask);
        }
    }
    pub(super) unsafe fn cell_dims(
        &mut self,
        grp: &CSiftPreaggGroupHdr,
        cell: u32,
        sp_slot: *mut c_void,
        n: u32,
    ) {
        unsafe {
            let f = &*self.f;
            let nkeys = (*self.ctx.outer_spec).nkeys.max(0) as usize;
            let mut staged = if !f.keys.is_null() { f.key_mask } else { 0 };
            if staged != 0 {
                if !*f.key_ok.add(cell as usize) {
                    fail_corrupt(c"sift: a dictionary code is past its dictionary", self.err);
                    return;
                }
                let mut src = f.keys.add((cell as usize) * (f.nkeys as usize));
                let kv = *f.key_valid.add(cell as usize);
                let mut m = staged;
                while m != 0 {
                    let i = m.trailing_zeros() as usize;
                    m &= m - 1;
                    if ((kv >> (i as u32)) & 1) != 0 {
                        write_key_val(self.ctx.keyvec[i], n, &*src);
                    }
                    src = src.add(1);
                }
            } else {
                let mut sm = self.shared_dim_mask;
                while sm != 0 {
                    let i = sm.trailing_zeros() as usize;
                    sm &= sm - 1;
                    let sd = &*f.shared_dim[i];
                    if !sd.ok {
                        fail_corrupt(c"sift: a dictionary code is past its dictionary", self.err);
                        return;
                    }
                    staged |= 1u32 << (i as u32);
                    if sd.valid[cell as usize] != 0 {
                        write_key_val(self.ctx.keyvec[i], n, &sd.vals[cell as usize]);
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
                    &raw mut self.ctx.ev[c],
                    &self.ctx.pb.dict[d as usize],
                    grp.keys[d as usize],
                    n,
                );
                *self.ctx.ev[c].valid.add((n as usize) >> 6) |= 1u64 << (n & 63);
            }
            if !self.ctx.ext.is_null() {
                let use_cached_period = self.period_cache.active();
                if let Err(e) = two_preagg_put_ext_keys(
                    self.ctx,
                    self.memo.get_mut(),
                    &*self.o,
                    grp,
                    sp_slot,
                    n,
                    staged,
                    use_cached_period,
                ) {
                    let _ = crate::common::result_to_status(self.err, Err(e));
                    return;
                }
                if use_cached_period {
                    self.period_cache.write_row(self.ctx, n);
                }
                return;
            }
            for i in 0..nkeys {
                if ((staged >> (i as u32)) & 1) != 0 {
                    continue;
                }
                if (i as i32) == (*self.ctx.plan).month_key_idx {
                    let dst = &raw mut self.ctx.kv_buf[i];
                    two_preagg_put_month_key(self.ctx, grp, dst, n);
                    continue;
                }
                let c = (*self.ctx.plan).key_ecol[i];
                if c < 0 {
                    continue;
                }
                let d = self.ctx.pb.cdim[c as usize];
                if self.ctx.kv_buf[i].r#type != TWO_SVEC_I32
                    || ((grp.dim_null_mask >> (d as u32)) & 1) != 0
                {
                    continue;
                }
                ptr::write_unaligned(
                    self.ctx.kv_buf[i].data.cast::<i32>().add(n as usize),
                    grp.keys[d as usize] as i32,
                );
                *self.ctx.kv_buf[i].valid.add((n as usize) >> 6) |= 1u64 << (n & 63);
            }
            if self.ctx.has_period_row {
                if self.period_cache.active() {
                    self.period_cache.write_row(self.ctx, n);
                } else {
                    sift_agg_preagg_range_set_period_row(
                        (*(*self.ctx.u).pipe).dim[self.ctx.range_dim as usize].cast(),
                        self.ctx.period_row,
                        self.ctx.rpay.as_ptr(),
                        (*self.ctx.outer_spec).nkeys,
                        self.ctx.rvec.as_mut_ptr(),
                        self.ctx.rvalid.as_mut_ptr(),
                        n,
                    );
                }
            }
        }
    }
    #[inline]
    pub(super) unsafe fn slot_for(&self, sp_idx: u32) -> *mut c_void {
        if sp_idx != u32::MAX {
            unsafe {
                (sift_two_hash_slot_at(
                    self.ctx.sp.hash.cast::<CTwoHash>(),
                    *self.sp_rows.add(sp_idx as usize),
                ))
                .cast()
            }
        } else {
            self.sp_slot.cast()
        }
    }
}
impl TwoFoldHost for RsTwoFoldHost<'_> {
    #[inline]
    fn has_err(&self) -> bool {
        err_failed(self.err)
    }
    fn batch_reset(&mut self) {
        unsafe { self.batch_reset_impl() };
    }
    fn emit_cells(&mut self, n: u32) {
        unsafe {
            let mut bs = FromZeros::new_zeroed();
            self.prep_batch_sel(n, &mut bs);
            if bs.n_active == 0 {
                return;
            }
            if self.fused_dist_aggs.is_empty() {
                let _ = sift_rs_cells_update(
                    self.ctx.outer_group.cast(),
                    &bs,
                    0,
                    false,
                    self.ctx.keyvec.as_ptr(),
                    ptr::null(),
                    self.ctx.acc,
                    0,
                    ptr::null(),
                    self.err,
                );
            } else {
                for fg in &mut self.fused_dist {
                    fg.vec.len = n as u16;
                    let vp = &raw mut fg.vec;
                    for &a in &fg.aggs {
                        *self.ctx.argvec.add(a as usize) = vp;
                    }
                }
                let _ = sift_rs_cells_update_with_dist(SiftRsCellsUpdateWithDistArgs {
                    g: self.ctx.outer_group.cast(),
                    bs_in: &bs,
                    keyvec: self.ctx.keyvec.as_ptr(),
                    acc: self.ctx.acc,
                    dist_aggs_ptr: self.fused_dist_aggs.as_ptr(),
                    ndist_aggs: self.fused_dist_aggs.len() as i32,
                    dist_argvec: self.ctx.argvec,
                    err: self.err,
                });
                for &a in &self.fused_dist_aggs {
                    *self.ctx.argvec.add(a as usize) = ptr::null_mut();
                }
            }
        }
    }
    fn emit_dist_batch(&mut self, aggs: &[i32], n: u32) {
        unsafe {
            let mut bs = FromZeros::new_zeroed();
            self.prep_batch_sel(n, &mut bs);
            self.ctx.dv.len = n as u16;
            let dvp = &raw mut self.ctx.dv;
            for &a in aggs {
                *self.ctx.argvec.add(a as usize) = dvp;
            }
            if bs.n_active > 0 {
                let _ = sift_rs_cells_dist_update(
                    self.ctx.outer_group.cast(),
                    aggs.as_ptr(),
                    aggs.len() as i32,
                    &bs,
                    0,
                    false,
                    self.ctx.keyvec.as_ptr(),
                    self.ctx.argvec,
                    ptr::null_mut(),
                    0,
                    self.err,
                );
            }
            for &a in aggs {
                *self.ctx.argvec.add(a as usize) = ptr::null_mut();
            }
        }
    }
    fn clear_period_row(&mut self) {
        self.ctx.has_period_row = false;
    }
    fn copy_reduced_group(&mut self, g: u32, n: u32) {
        unsafe {
            let nkeys = (*self.ctx.outer_spec).nkeys.max(0) as usize;
            let naggs = (*self.ctx.outer_spec).naggs.max(0) as usize;
            let kv = *self.red_valid.add(g as usize);
            for i in 0..nkeys {
                if ((kv >> (i as u32)) & 1) != 0 {
                    let dst = &mut *self.ctx.keyvec[i];
                    let w = vec_cell_size(dst.r#type);
                    sift_pg_base::guard::copy_opt(
                        self.red_keys.add((g as usize) * nkeys + i).cast::<u8>(),
                        dst.data.cast::<u8>().add((n as usize) * w),
                        w,
                    );
                    *dst.valid.add((n as usize) >> 6) |= 1u64 << (n & 63);
                }
            }
            sift_pg_base::guard::copy_opt(
                self.red_acc.add((g as usize) * naggs),
                self.ctx.acc.add((n as usize) * naggs),
                naggs,
            );
        }
    }
    fn match_cell(&mut self, c: u32) -> Option<u32> {
        self.rows = ptr::null();
        unsafe {
            let f = &*self.f;
            if !*f.pass.add(c as usize) {
                return None;
            }
            let grp_p = pag_group(&*self.cd, f.gran.cells, c);
            let mut cmatch = 1u32;
            if !f.month_count.is_null() {
                cmatch = *f.month_count.add(c as usize);
                self.rows = f.month_rows.add((c as usize) * (f.month_stride as usize));
            } else if f.use_month_cells {
                self.rows = self.ctx.match_rows;
                if !two_preagg_month_matches(
                    self.ctx,
                    &f.bind,
                    grp_p,
                    self.ctx.match_rows,
                    &mut cmatch,
                ) {
                    return None;
                }
            } else if self.ctx.range_dim >= 0 && f.nmatch > 0 {
                cmatch = f.nmatch;
                self.rows = f.matches;
            }
            if !f.lookup.is_null() {
                self.first = *f.lookup.add(c as usize);
            } else if !two_preagg_lookup_rows(self.ctx, &f.bind, &*self.o, &*grp_p, &mut self.first)
            {
                return None;
            }
            lookup_init_mult_cached(self.memo.get_mut(), self.ctx, &self.first);
            if !self.fused_dist.is_empty() {
                let cdr = &*self.cd;
                for fg in &mut self.fused_dist {
                    fg.prep_cell(self.ctx, cdr, grp_p);
                }
            }
            Some(cmatch)
        }
    }
    fn spine_probe_cached(&mut self, c: u32) -> Option<u32> {
        if !self.ctx.sp.spine_cache_ok {
            return None;
        }
        let mut n = 0u32;
        unsafe {
            let grp = &*pag_group(&*self.cd, (*self.f).gran.cells, c);
            match two_preagg_probe_spine_cached(self.ctx, &*self.o, grp, &mut self.sp_rows, &mut n)
            {
                Ok(true) => Some(n),
                Ok(false) => None,
                Err(e) => {
                    let _ = crate::common::result_to_status(self.err, Err(e));
                    None
                }
            }
        }
    }
    fn spine_probe_begin(&mut self, c: u32) {
        unsafe {
            let grp = &*pag_group(&*self.cd, (*self.f).gran.cells, c);
            let _ = crate::common::result_to_status(
                self.err,
                two_preagg_probe_spine(self.ctx, &*self.o, grp),
            );
        }
    }
    fn spine_probe_next(&mut self) -> bool {
        self.sp_slot = ptr::null_mut();
        unsafe {
            let _ = sift_rs_two_hash_next(
                self.ctx.sp.hash.cast::<CTwoHash>(),
                &mut self.sp_slot,
                self.err,
            );
        }
        !self.sp_slot.is_null()
    }
    fn set_period_idx(&mut self, p: u32) {
        if !self.rows.is_null() {
            self.ctx.has_period_row = true;
            self.ctx.period_row = unsafe { *self.rows.add(p as usize) };
        }
    }
    fn lookup_next(&mut self) -> bool {
        unsafe { lookup_next_cached(self.memo.get_mut(), self.ctx, &self.first) }
    }
    fn has_spine(&self) -> bool {
        self.has_spine
    }
    fn spine_depends_expand(&self) -> bool {
        self.spine_depends_expand
    }
    fn push_cell_row(&mut self, c: u32, spine_idx: u32, n: u32) {
        unsafe {
            let f = &*self.f;
            let grp_p = pag_group(&*self.cd, f.gran.cells, c);
            let slot = self.slot_for(spine_idx);
            self.cell_dims(&*grp_p, c, slot, n);
            if err_failed(self.err) {
                return;
            }
            let naggs = (*self.ctx.outer_spec).naggs as usize;
            let dst = self.ctx.acc.add((n as usize) * naggs);
            let ok = if f.acc.is_null() {
                if self.cur_acc_cell != c {
                    let zm = if f.null_sub_zero_mask.is_null() {
                        0
                    } else {
                        *f.null_sub_zero_mask.add(c as usize)
                    };
                    let overrides = sift_pg_base::guard::opt_slice(
                        f.null_sub_overrides,
                        f.null_sub_noverrides as usize,
                    );
                    self.cur_acc_ok = two_preagg_cell_accs_with_descs(
                        self.ctx,
                        &self.ctx.pb,
                        &self.ctx.comp_ix,
                        self.cd,
                        grp_p,
                        c,
                        zm,
                        overrides,
                        self.exact_float,
                        false,
                        &self.agg_descs[..self.naggs],
                        self.cur_acc.as_mut_ptr(),
                    );
                    self.cur_acc_cell = c;
                }
                if self.cur_acc_ok {
                    sift_pg_base::guard::copy_opt(self.cur_acc.as_ptr(), dst, naggs);
                    true
                } else {
                    false
                }
            } else if *f.acc_ok.add(c as usize) {
                sift_pg_base::guard::copy_opt(f.acc.add((c as usize) * naggs), dst, naggs);
                true
            } else {
                false
            };
            if !ok {
                let _ = float_overflow_error(self.err);
                return;
            }
            if self.ctx.lookup_mult > 1 {
                two_preagg_scale_accs(self.ctx, dst, self.ctx.lookup_mult, self.err);
            }
            for fg in &mut self.fused_dist {
                fg.push_row(n);
            }
        }
    }
    fn push_dist_chunk(&mut self, c: u32, spine_idx: u32, n: u32, val_off: u32, take: u32) {
        unsafe {
            let f = &*self.f;
            let grp_p = pag_group(&*self.cd, f.gran.cells, c);
            let slot = self.slot_for(spine_idx);
            self.cell_dims(&*grp_p, c, slot, n);
            if err_failed(self.err) {
                return;
            }
            let vals = self.cur_vals.add(val_off as usize);
            if take > 1 {
                let nkeys = (*self.ctx.outer_spec).nkeys.max(0) as usize;
                for k in 0..nkeys {
                    let v = &mut *self.ctx.keyvec[k];
                    let w = sift_gather_width(v.r#type);
                    if ((*v.valid.add((n as usize) >> 6) >> (n & 63)) & 1) == 0 {
                        continue;
                    }
                    let src_b = v.data.cast::<u8>().add((n as usize) * w);
                    for r in (n + 1)..(n + take) {
                        sift_pg_base::guard::copy_opt(
                            src_b,
                            v.data.cast::<u8>().add((r as usize) * w),
                            w,
                        );
                        *v.valid.add((r as usize) >> 6) |= 1u64 << (r & 63);
                    }
                }
            }
            if self.ctx.dv.r#type == TWO_SVEC_I64 {
                sift_pg_base::guard::copy_opt(
                    vals,
                    self.ctx.dv.data.cast::<i64>().add(n as usize),
                    take as usize,
                );
            } else if self.ctx.dv.r#type == TWO_SVEC_I32 {
                let dst = self.ctx.dv.data.cast::<i32>().add(n as usize);
                for v in 0..(take as usize) {
                    *dst.add(v) = *vals.add(v) as i32;
                }
            } else {
                for v in 0..(take as usize) {
                    sift_agg_preagg_dict_str_vec(
                        &raw mut self.ctx.dv,
                        self.cur_dict,
                        *vals.add(v),
                        n + (v as u32),
                    );
                }
            }
        }
    }
    fn dist_set_vtype(&mut self, vtype: u32) {
        self.ctx.dv.r#type = vtype;
    }
    fn dist_zone_const(&mut self, agg_j: usize) -> Option<i64> {
        unsafe {
            let offer = &*self.o;
            let z = &*self.ctx.pb.dist_zones[agg_j].add(offer.g as usize);
            let nrows = crate::abi_readers::gd_nrows(offer.gd.cast());
            if z.nnull == nrows {
                None
            } else {
                Some(z.lo_bits as i64)
            }
        }
    }
    fn dist_prepare_list(&mut self, agg_j: usize) -> u32 {
        let cap = two_preagg_dist_cap(&self.ctx.pb, agg_j);
        unsafe {
            if (*self.f).sets.is_null() {
                let cx = sift_f2pg_two_chunk_cx(self.ctx.acc.cast());
                sift_agg_preagg_dist_dvals_grow(
                    cx,
                    &mut self.ctx.dvals,
                    &mut self.ctx.dvals_cap,
                    cap,
                );
            }
        }
        cap
    }
    fn dist_prep_scalar_cell(
        &mut self,
        c: u32,
        mode: u8,
        d: i32,
        has_bin: bool,
        bin_mask: u8,
        zval: i64,
    ) -> bool {
        unsafe {
            let cdr = &*self.cd;
            let grp_p = pag_group(cdr, (*self.f).gran.cells, c);
            let grp = &*grp_p;
            if mode == TWO_DIST_SRC_DIM && ((grp.dim_null_mask >> (d as u32)) & 1) != 0 {
                return false;
            }
            if has_bin {
                let bins = if self.ctx.pb.is_list {
                    &*pag_fact_bins(cdr, grp_p)
                } else {
                    &*pag_bins(cdr, grp_p)
                };
                if two_bin_count_sum(
                    bins,
                    bin_mask,
                    two_preagg_cell_fcnt(cdr, &self.ctx.pb, grp_p),
                ) == 0
                {
                    return false;
                }
            }
            self.scalar_val = if mode == TWO_DIST_SRC_DIM {
                grp.keys[d as usize]
            } else {
                zval
            };
            self.cur_vals = &raw const self.scalar_val;
            self.cur_dict = ptr::null();
            if mode == TWO_DIST_SRC_DIM {
                let na = (*self.ctx.plan).naggs.max(0) as usize;
                for k in 0..na {
                    if self.ctx.pb.dist_mode[k] == TWO_DIST_SRC_DIM && self.ctx.pb.dist[k] == d {
                        self.cur_dict = if self.ctx.pb.dist_str[k] {
                            &raw const self.ctx.pb.dict[d as usize]
                        } else {
                            ptr::null()
                        };
                        break;
                    }
                }
            }
            true
        }
    }
    fn dist_prep_list_cell(&mut self, c: u32, d: i32, bin: i32, is_str: bool, cap: u32) -> u32 {
        unsafe {
            let cdr = &*self.cd;
            let f = &*self.f;
            let grp_p = pag_group(cdr, f.gran.cells, c);
            let dref = &*pag_dist_ref(cdr, grp_p, d, bin);
            if (dref.mode & TWO_PDIST_MODE_MASK) == TWO_PDIST_EMPTY {
                return 0;
            }
            let slot = f.set_slot[d as usize][bin as usize];
            let n = if slot >= 0 && !f.shared_dist[slot as usize].is_null() {
                let sd = &*f.shared_dist[slot as usize];
                let set = &sd.sets[c as usize];
                self.cur_vals = sd.values.as_ptr().add(set.offset as usize);
                if set.count == u32::MAX {
                    fail_corrupt(
                        c"sift: a list of distinct values is longer than its bytes",
                        self.err,
                    );
                    return 0;
                }
                set.count
            } else if !f.sets.is_null() {
                let set = &*f
                    .sets
                    .add((c as usize) * (f.nsets as usize) + (slot as usize));
                self.cur_vals = f.values.add(set.offset as usize);
                if set.count == u32::MAX {
                    fail_corrupt(
                        c"sift: a list of distinct values is longer than its bytes",
                        self.err,
                    );
                    return 0;
                }
                set.count
            } else {
                let mut read: *mut u8 = ptr::null_mut();
                let bytes = if dref.len != 0 {
                    if !f.dist_bytes.is_null() {
                        f.dist_bytes
                            .add((u64::from(dref.off) - f.dist_off) as usize)
                    } else {
                        read = sift_f2pg_two_gran_dist_read(
                            f.gran.rel.cast(),
                            &f.gran,
                            dref,
                            self.err,
                        );
                        if err_failed(self.err) {
                            return 0;
                        }
                        read as *const u8
                    }
                } else {
                    ptr::null()
                };
                let cnt = sift_preagg_dist_values(dref, bytes, self.ctx.dvals, cap);
                if !read.is_null() {
                    sift_f2pg_two_pfree(read.cast());
                }
                self.cur_vals = self.ctx.dvals;
                cnt
            };
            if n > cap {
                fail_corrupt(
                    c"sift: a set of distinct values names more codes than its dictionary holds",
                    self.err,
                );
                return 0;
            }
            self.cur_dict = if is_str {
                &raw const self.ctx.pb.ddict[d as usize]
            } else {
                ptr::null()
            };
            n
        }
    }
}
pub(crate) unsafe fn two_preagg_emit_reduced(
    ctx: &mut CTwoPreaggCtx,
    keys: *const CTwoKeyValue,
    valid: *const u32,
    acc: *const CAggAcc,
    ngroups: u32,
    err: *mut SiftErrBuf,
) {
    let exact_float = sift_f2pg_two_exact_float();
    let mut host = RsTwoFoldHost {
        ctx,
        o: ptr::null(),
        cd: ptr::null(),
        f: ptr::null(),
        red_keys: keys,
        red_valid: valid,
        red_acc: acc,
        rows: ptr::null(),
        first: [0; TWO_STAR_MAX_DIMS],
        sp_rows: ptr::null(),
        sp_slot: ptr::null_mut(),
        scalar_val: 0,
        cur_vals: ptr::null(),
        cur_dict: ptr::null(),
        has_spine: false,
        spine_depends_expand: false,
        exact_float,
        naggs: 0,
        agg_descs: [sift_f2_agg::two_preagg::fold_engine::TwoAggDesc {
            src: 0,
            outer_kind: 0,
            arg_cls: 0,
            ecol: 0,
            meas: -1,
            fclause: 0,
            bin_mask: 0,
            rewrite_dist_id: false,
        }; TWO_MAX_AGGS],
        cur_acc_cell: u32::MAX,
        cur_acc_ok: false,
        cur_acc: [CAggAcc {
            n: 0,
            v0: 0,
            v1: 0,
            aux: 0,
        }; TWO_MAX_AGGS],
        fused_dist: Vec::new(),
        fused_dist_aggs: Vec::new(),
        memo: TwoJexprMemoGuard::empty(),
        need_elem_mask: 0,
        shared_dim_mask: 0,
        period_cache: PeriodRowCache::empty(),
        err,
    };
    run_emit_reduced(&mut host, ngroups);
}
impl<'a> RsTwoFoldHost<'a> {
    fn new_for_gran(
        ctx: &'a mut CTwoPreaggCtx,
        o: *const CSiftF2GranOffer,
        cd: *const CSiftPreaggCubeDesc,
        f: *const TwoFoldGran,
        fuse_scalar_dist: bool,
        err: *mut SiftErrBuf,
    ) -> Self {
        let has_spine = !ctx.sp.hash.is_null();
        let spine_depends_expand = ctx.sp.spine_depends_expand;
        let exact_float = sift_f2pg_two_exact_float();
        let naggs = unsafe { (*ctx.outer_spec).naggs.clamp(0, TWO_MAX_AGGS as i32) as usize };
        let mut agg_descs = [sift_f2_agg::two_preagg::fold_engine::TwoAggDesc {
            src: 0,
            outer_kind: 0,
            arg_cls: 0,
            ecol: 0,
            meas: -1,
            fclause: 0,
            bin_mask: 0,
            rewrite_dist_id: false,
        }; TWO_MAX_AGGS];
        for (j, slot) in agg_descs.iter_mut().enumerate().take(naggs) {
            *slot = unsafe { two_agg_desc_at(ctx, Some(&ctx.pb), j) };
        }
        let mut memo = TwoJexprMemoGuard::take(ctx);
        let (fused_dist, fused_dist_aggs) = if fuse_scalar_dist {
            let m = memo.get_mut();
            let mut pool = core::mem::take(&mut m.fused_dist_pool);
            let mut aggs = core::mem::take(&mut m.fused_dist_aggs);
            let groups = unsafe { build_fused_dist_groups(ctx, o, &mut pool, &mut aggs) };
            m.fused_dist_pool = pool;
            (groups, aggs)
        } else {
            (Vec::new(), Vec::new())
        };
        let period_cache = unsafe { PeriodRowCache::new(ctx) };
        let (need_elem_mask, shared_dim_mask) = unsafe {
            let nkeys = (*ctx.outer_spec).nkeys.max(0) as usize;
            let nel = (*ctx.u).nel.max(0) as usize;
            let mut sd_mask = 0u32;
            let staged = if !f.is_null() && !(*f).keys.is_null() {
                (*f).key_mask
            } else if !f.is_null() {
                for i in 0..nkeys.min(32) {
                    if !(*f).shared_dim[i].is_null() {
                        sd_mask |= 1u32 << (i as u32);
                    }
                }
                sd_mask
            } else {
                0
            };
            let mut em = 0u64;
            for c in 0..nel.min(64) {
                if ctx.pb.cdim[c] < 0 {
                    continue;
                }
                let mut need = staged == 0;
                if !need {
                    let evp = &raw const ctx.ev[c];
                    for i in 0..nkeys {
                        if ctx.keyvec[i].cast_const() == evp && ((staged >> (i as u32)) & 1) == 0 {
                            need = true;
                            break;
                        }
                    }
                }
                if need {
                    em |= 1u64 << (c as u32);
                }
            }
            (em, sd_mask)
        };
        Self {
            ctx,
            o,
            cd,
            f,
            red_keys: ptr::null(),
            red_valid: ptr::null(),
            red_acc: ptr::null(),
            rows: ptr::null(),
            first: [0; TWO_STAR_MAX_DIMS],
            sp_rows: ptr::null(),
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
            cur_acc: [CAggAcc {
                n: 0,
                v0: 0,
                v1: 0,
                aux: 0,
            }; TWO_MAX_AGGS],
            fused_dist,
            fused_dist_aggs,
            memo,
            need_elem_mask,
            shared_dim_mask,
            period_cache,
            err,
        }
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
    o: &CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    f: *const TwoFoldGran,
    err: *mut SiftErrBuf,
) {
    let has_period = ctx.use_month_cells || ctx.range_dim >= 0;
    let sel_s = unsafe { crate::guard::opt_slice((*f).sel, (*f).nsel as usize) };
    let mut host = RsTwoFoldHost::new_for_gran(ctx, o, cd, f, true, err);
    if !super::pre_reduce::try_pre_reduce_fold_cells(&mut host, sel_s, has_period) {
        run_fold_cells(&mut host, sel_s, has_period);
    }
}
pub(crate) unsafe fn two_preagg_fold_dist(
    ctx: &mut CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    f: *const TwoFoldGran,
    skip_scalar_dist: bool,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let (pb, cdr) = (ctx.pb, &*cd);
        let nb = if cdr.bin_meas != 0 { 6 } else { 1 };
        let na = (*ctx.plan).naggs.clamp(0, TWO_MAX_AGGS as i32) as usize;
        let mut dist_mode = pb.dist_mode;
        let mut any = false;
        for m in dist_mode.iter_mut().take(na) {
            if skip_scalar_dist && (*m == TWO_DIST_SRC_DIM || *m == DIST_SRC_ZONE_CONST) {
                *m = TWO_DIST_SRC_NONE;
            } else if *m == TWO_DIST_SRC_LIST || *m != TWO_DIST_SRC_NONE {
                any = true;
            }
        }
        if !any {
            return;
        }
        let mut vtypes = [0u32; TWO_MAX_AGGS];
        let mut has_bins = [false; TWO_MAX_AGGS];
        for k in 0..na {
            vtypes[k] = if pb.dist_str[k] {
                TWO_SVEC_STRVIEW
            } else if agg_class((*(*ctx.outer_spec).agg.add(k)).arg.typid) == TWO_SAGG_C_I32 {
                TWO_SVEC_I32
            } else {
                TWO_SVEC_I64
            };
            has_bins[k] = (*ctx.plan).agg[k].has_bin;
        }
        let has_period = ctx.use_month_cells || ctx.range_dim >= 0;
        let sel_s = crate::guard::opt_slice((*f).sel, (*f).nsel as usize);
        let mut host = RsTwoFoldHost::new_for_gran(ctx, o, cd, f, false, err);
        run_fold_dist(
            &mut host,
            sel_s,
            nb,
            cdr.bin_meas,
            has_period,
            &dist_mode[..na],
            &pb.dist[..na],
            &pb.dist_str[..na],
            &vtypes[..na],
            &has_bins[..na],
            &pb.bin_mask[..na],
        );
    }
}
pub(crate) use super::try_gran_exec::*;
