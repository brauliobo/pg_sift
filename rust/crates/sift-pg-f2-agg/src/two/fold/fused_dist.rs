use crate::preagg::elem::sift_agg_preagg_dict_str_vec;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::two::core::abi::{
    CTwoPreaggCtx, TWO_MAX_AGGS, TWO_SVEC_I32, TWO_SVEC_I64, TWO_VEC_LEN, TWO_VEC_WORDS, pag_bins, pag_fact_bins,
    two_preagg_cell_fcnt,
};
use core::ptr;
use sift_f2_agg::bound_agg::{BoundAgg, DistSource};
use sift_f2_agg::two_preagg::comp_exec::two_bin_count_sum;
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftVec, CSiftVecParts};
use sift_pg_f2_storage::host::GranuleOffer;

pub(crate) struct FusedDistGroup {
    pub(super) agg: BoundAgg,
    pub(super) has_bin: bool,
    pub(super) zval: i64,
    pub(super) dict: *const CSiftKeyDict,
    pub(super) aggs: Vec<i32>,
    _data: Vec<u64>,
    pub(super) valid: Box<[u64; TWO_VEC_WORDS]>,
    pub(super) vec: CSiftVec,
    pub(super) cur_valid: bool,
    pub(super) cur_val: i64,
}

impl FusedDistGroup {
    fn new(agg: BoundAgg, has_bin: bool, zval: i64, dict: *const CSiftKeyDict, first_agg: i32) -> Self {
        let mut group = Self {
            agg,
            has_bin,
            zval,
            dict,
            aggs: Vec::new(),
            _data: Vec::new(),
            valid: Box::new([0u64; TWO_VEC_WORDS]),
            vec: CSiftVec::empty_typed(agg.vtype),
            cur_valid: false,
            cur_val: 0,
        };
        group.reconfigure(agg, has_bin, zval, dict, first_agg);
        group
    }

    fn reconfigure(&mut self, agg: BoundAgg, has_bin: bool, zval: i64, dict: *const CSiftKeyDict, first_agg: i32) {
        let words = if agg.is_text() { TWO_VEC_LEN * 2 } else { TWO_VEC_LEN };
        if self._data.len() < words {
            self._data.resize(words, 0);
        }
        self.valid.fill(0);
        // SAFETY: `self._data` and `self.valid` are owned by `self` with `len = 0`.
        self.vec = unsafe {
            CSiftVec::from_parts(CSiftVecParts {
                data: self._data.as_mut_ptr().cast(),
                valid: self.valid.as_mut_ptr(),
                r#type: agg.vtype,
                dense: true,
                all_valid: false,
                ..Default::default()
            })
            .unwrap_or_else(|_| CSiftVec::empty_typed(agg.vtype))
        };
        self.agg = agg;
        self.has_bin = has_bin;
        self.zval = zval;
        self.dict = dict;
        self.aggs.clear();
        self.aggs.push(first_agg);
        self.cur_valid = false;
        self.cur_val = 0;
    }

    pub(super) unsafe fn prep_cell(
        &mut self,
        ctx: &CTwoPreaggCtx,
        cdr: &CSiftPreaggCubeDesc,
        grp_p: *const CSiftPreaggGroupHdr,
    ) {
        unsafe {
            let grp = &*grp_p;
            let dim = self.agg.dist.dim().map(|d| d as usize);
            if dim.is_some_and(|d| ((grp.dim_null_mask >> d) & 1) != 0) {
                self.cur_valid = false;
                return;
            }
            if self.has_bin {
                let bins = if ctx.pb.is_list { &*pag_fact_bins(cdr, grp_p) } else { &*pag_bins(cdr, grp_p) };
                if two_bin_count_sum(bins, self.agg.bin_mask, two_preagg_cell_fcnt(cdr, &ctx.pb, grp_p)) == 0 {
                    self.cur_valid = false;
                    return;
                }
            }
            self.cur_valid = true;
            self.cur_val = dim.map_or(self.zval, |d| grp.keys[d]);
        }
    }

    pub(super) unsafe fn push_row(&mut self, n: u32) -> Result<(), SiftError> {
        if !self.cur_valid {
            return Ok(());
        }
        unsafe {
            if self.agg.vtype == TWO_SVEC_I64 {
                core::ptr::write_unaligned(self.vec.data_mut_ptr().cast::<i64>().add(n as usize), self.cur_val);
            } else if self.agg.vtype == TWO_SVEC_I32 {
                core::ptr::write_unaligned(self.vec.data_mut_ptr().cast::<i32>().add(n as usize), self.cur_val as i32);
            } else {
                sift_agg_preagg_dict_str_vec(&raw mut self.vec, self.dict, self.cur_val, n)?;
            }
            self.valid[(n as usize) >> 6] |= 1u64 << (n & 63);
            Ok(())
        }
    }
}

pub(super) unsafe fn build_fused_dist_groups(
    ctx: &CTwoPreaggCtx,
    o: &GranuleOffer<'_>,
    pool: &mut Vec<FusedDistGroup>,
    aggs: &mut Vec<i32>,
) -> Vec<FusedDistGroup> {
    let mut groups: Vec<FusedDistGroup> = Vec::new();
    aggs.clear();
    if !ctx.pb.has_dist || ctx.argvec.is_null() {
        return groups;
    }
    unsafe {
        let na = (*ctx.plan).naggs.clamp(0, TWO_MAX_AGGS as i32) as usize;
        let nrows = o.granule_rows();
        for (j, &agg) in ctx.pb.aggs[..na].iter().enumerate().filter(|(_, agg)| agg.dist.is_scalar()) {
            let zval = if matches!(agg.dist, DistSource::ZoneConst(_)) {
                let z = &*ctx.pb.dist_zones[j].add(o.g() as usize);
                if z.nnull == nrows {
                    continue;
                }
                z.min_bits as i64
            } else {
                0
            };
            let has_bin = (*ctx.plan).agg[j].has_bin;
            aggs.push(j as i32);
            if let Some(fg) = groups.iter_mut().find(|g| {
                g.agg.same_values(&agg)
                    && g.has_bin == has_bin
                    && (!has_bin || g.agg.bin_mask == agg.bin_mask)
                    && g.zval == zval
            }) {
                fg.aggs.push(j as i32);
            } else {
                let dict = match agg.dist {
                    DistSource::Dim(d) if agg.is_text() => &raw const ctx.pb.dict[d as usize],
                    _ => ptr::null(),
                };
                let fg = if let Some(mut reused) = pool.pop() {
                    reused.reconfigure(agg, has_bin, zval, dict, j as i32);
                    reused
                } else {
                    FusedDistGroup::new(agg, has_bin, zval, dict, j as i32)
                };
                groups.push(fg);
            }
        }
    }
    groups
}
