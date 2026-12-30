use crate::preagg::elem::sift_agg_preagg_dict_str_vec;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::two::core::abi::{
    CTwoPreaggCtx, TWO_DIST_SRC_DIM, TWO_MAX_AGGS, TWO_SAGG_C_I32, TWO_SVEC_I32, TWO_SVEC_I64,
    TWO_SVEC_STRVIEW, TWO_VEC_LEN, TWO_VEC_WORDS, agg_class, pag_bins, pag_fact_bins,
    two_preagg_cell_fcnt,
};
use core::ptr;
use sift_f2_agg::two_preagg::comp_exec::two_bin_count_sum;
use sift_f2_agg::two_preagg::fold_engine::DIST_SRC_ZONE_CONST;
use sift_pg_agg_exec::CSiftVec;
use sift_host::SiftError;

pub(crate) struct FusedDistGroup {
    pub(super) mode: u8,
    pub(super) d: i32,
    pub(super) is_str: bool,
    pub(super) vtype: u32,
    pub(super) has_bin: bool,
    pub(super) bin_mask: u8,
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
    #[allow(clippy::too_many_arguments)]
    fn new(
        mode: u8,
        d: i32,
        is_str: bool,
        vtype: u32,
        has_bin: bool,
        bin_mask: u8,
        zval: i64,
        dict: *const CSiftKeyDict,
        first_agg: i32,
    ) -> Self {
        let words = if vtype == TWO_SVEC_STRVIEW {
            TWO_VEC_LEN * 2
        } else {
            TWO_VEC_LEN
        };
        let mut data = vec![0u64; words];
        let mut valid = Box::new([0u64; TWO_VEC_WORDS]);
        let mut vec: CSiftVec = sift_pg_base::zero::FromZeros::new_zeroed();
        vec.data = data.as_mut_ptr().cast();
        vec.valid = valid.as_mut_ptr();
        vec.r#type = vtype;
        vec.dense = true;
        vec.all_valid = false;
        Self {
            mode,
            d,
            is_str,
            vtype,
            has_bin,
            bin_mask,
            zval,
            dict,
            aggs: vec![first_agg],
            _data: data,
            valid,
            vec,
            cur_valid: false,
            cur_val: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn reconfigure(
        &mut self,
        mode: u8,
        d: i32,
        is_str: bool,
        vtype: u32,
        has_bin: bool,
        bin_mask: u8,
        zval: i64,
        dict: *const CSiftKeyDict,
        first_agg: i32,
    ) {
        let words = if vtype == TWO_SVEC_STRVIEW {
            TWO_VEC_LEN * 2
        } else {
            TWO_VEC_LEN
        };
        if self._data.len() < words {
            self._data.resize(words, 0);
        }
        self.valid.fill(0);
        self.vec = sift_pg_base::zero::FromZeros::new_zeroed();
        self.vec.data = self._data.as_mut_ptr().cast();
        self.vec.valid = self.valid.as_mut_ptr();
        self.vec.r#type = vtype;
        self.vec.dense = true;
        self.vec.all_valid = false;
        self.mode = mode;
        self.d = d;
        self.is_str = is_str;
        self.vtype = vtype;
        self.has_bin = has_bin;
        self.bin_mask = bin_mask;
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
            if self.mode == TWO_DIST_SRC_DIM && ((grp.dim_null_mask >> (self.d as u32)) & 1) != 0 {
                self.cur_valid = false;
                return;
            }
            if self.has_bin {
                let bins = if ctx.pb.is_list {
                    &*pag_fact_bins(cdr, grp_p)
                } else {
                    &*pag_bins(cdr, grp_p)
                };
                if two_bin_count_sum(
                    bins,
                    self.bin_mask,
                    two_preagg_cell_fcnt(cdr, &ctx.pb, grp_p),
                ) == 0
                {
                    self.cur_valid = false;
                    return;
                }
            }
            self.cur_valid = true;
            self.cur_val = if self.mode == TWO_DIST_SRC_DIM {
                grp.keys[self.d as usize]
            } else {
                self.zval
            };
        }
    }

    pub(super) unsafe fn push_row(&mut self, n: u32) -> Result<(), SiftError> {
        if !self.cur_valid {
            return Ok(());
        }
        unsafe {
            if self.vtype == TWO_SVEC_I64 {
                core::ptr::write_unaligned(
                    self.vec.data.cast::<i64>().add(n as usize),
                    self.cur_val,
                );
            } else if self.vtype == TWO_SVEC_I32 {
                core::ptr::write_unaligned(
                    self.vec.data.cast::<i32>().add(n as usize),
                    self.cur_val as i32,
                );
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
    o: *const CSiftF2GranOffer,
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
        let offer = &*o;
        let nrows = if !offer.gd.is_null() {
            crate::abi_readers::gd_nrows(offer.gd.cast())
        } else {
            0
        };
        for j in 0..na {
            let mode = ctx.pb.dist_mode[j];
            if mode != TWO_DIST_SRC_DIM && mode != DIST_SRC_ZONE_CONST {
                continue;
            }
            let zval = if mode == DIST_SRC_ZONE_CONST {
                let z = &*ctx.pb.dist_zones[j].add(offer.g as usize);
                if z.nnull == nrows {
                    continue;
                }
                z.lo_bits as i64
            } else {
                0
            };
            let d = ctx.pb.dist[j];
            let is_str = ctx.pb.dist_str[j];
            let vtype = if is_str {
                TWO_SVEC_STRVIEW
            } else if agg_class((*(*ctx.outer_spec).agg.add(j)).arg.typid) == TWO_SAGG_C_I32 {
                TWO_SVEC_I32
            } else {
                TWO_SVEC_I64
            };
            let has_bin = (*ctx.plan).agg[j].has_bin;
            let bin_mask = ctx.pb.bin_mask[j];
            aggs.push(j as i32);
            if let Some(fg) = groups.iter_mut().find(|g| {
                g.mode == mode
                    && g.d == d
                    && g.is_str == is_str
                    && g.vtype == vtype
                    && g.has_bin == has_bin
                    && (!has_bin || g.bin_mask == bin_mask)
                    && (mode != DIST_SRC_ZONE_CONST || g.zval == zval)
            }) {
                fg.aggs.push(j as i32);
            } else {
                let dict = if mode == TWO_DIST_SRC_DIM && is_str {
                    &raw const ctx.pb.dict[d as usize]
                } else {
                    ptr::null()
                };
                let fg = if let Some(mut reused) = pool.pop() {
                    reused.reconfigure(
                        mode, d, is_str, vtype, has_bin, bin_mask, zval, dict, j as i32,
                    );
                    reused
                } else {
                    FusedDistGroup::new(
                        mode, d, is_str, vtype, has_bin, bin_mask, zval, dict, j as i32,
                    )
                };
                groups.push(fg);
            }
        }
    }
    groups
}
