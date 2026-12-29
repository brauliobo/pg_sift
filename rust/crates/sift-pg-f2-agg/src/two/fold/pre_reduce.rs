use super::par::{two_preagg_cell_accs_with_descs, two_preagg_scale_accs};
use super::try_gran::RsTwoFoldHost;
use crate::common::err_failed;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::source::totals::CAggAcc;
use crate::two::core::abi::{
    CTwoPartBind, CTwoPreaggCtx, TWO_AGGA_SUM_F64_ROW, TWO_DIST_SRC_DIM, TWO_KEY_ATTR,
    TWO_KEY_CONST, TWO_KEY_DERIVE, TWO_KEY_DIM, TWO_KEY_ELEM, TWO_KEY_JEXPR, TWO_KEY_MONTH,
    TWO_KEY_RDIM_PAY, TWO_KEY_SHIFTED_MONTH, TWO_KEY_SPINE, TWO_MAX_AGGS, TWO_MAX_COLS,
    TWO_PDIM_DATE_DAY, TWO_STAR_MAX_DIMS, cell_day, pag_group,
};
use crate::two::core::jexpr_memo::{lookup_init_mult_cached, lookup_next_cached};
use crate::two::core::pg::{
    sift_f2pg_two_acc_combine, sift_f2pg_two_agg_par_meta, sift_f2pg_two_err_op,
};
use crate::two::shared::cache::two_preagg_month_matches;
use core::ptr;
use sift_f2_agg::two_preagg::fold_engine::TwoFoldHost;
use sift_pg_agg_plan::plan::star::probe::sift_star_probe_i64;
use sift_pg_base::abi::consts::{FSUM_COUNT_MASK, FSUM_FLAG_MASK};

const MIN_PRE_REDUCE_CELLS: usize = 32;
const VEC_LEN: u32 = sift_vec::VEC_LEN as u32;
const MAX_KEY_WORDS: usize = 1 + SIFT_PREAGG_MAX_DIMS + TWO_STAR_MAX_DIMS + 1;

#[inline(always)]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline(always)]
fn hash_words(words: &[u64]) -> u64 {
    let mut h = 0x517c_c1b7_2722_0a95u64 ^ (words.len() as u64);
    for &w in words {
        h = h.rotate_left(5).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ w;
    }
    mix64(h)
}

struct PreReduceLookupCache {
    has_last: u32,
    last_valid: [bool; TWO_STAR_MAX_DIMS],
    last_key: [i64; TWO_STAR_MAX_DIMS],
    last_head: [u32; TWO_STAR_MAX_DIMS],
}

impl PreReduceLookupCache {
    fn new() -> Self {
        Self {
            has_last: 0,
            last_valid: [false; TWO_STAR_MAX_DIMS],
            last_key: [0; TWO_STAR_MAX_DIMS],
            last_head: [0; TWO_STAR_MAX_DIMS],
        }
    }

    unsafe fn probe_rows(
        &mut self,
        ctx: &CTwoPreaggCtx,
        pb: &CTwoPartBind,
        o: &CSiftF2GranOffer,
        cd: &CSiftPreaggCubeDesc,
        grp: &CSiftPreaggGroupHdr,
        ldims: u32,
        first: &mut [u32; TWO_STAR_MAX_DIMS],
    ) -> bool {
        let mut m = ldims;
        unsafe {
            while m != 0 {
                let d = m.trailing_zeros() as usize;
                m &= m - 1;
                if ctx.sp.lookup_leaf[d] < 0 {
                    first[d] = 1;
                    continue;
                }
                let bind = &pb.lookup[d];
                let k = bind.dim;
                let head = if k >= 0 {
                    let ku = k as usize;
                    let valid = ((grp.dim_null_mask >> (ku as u32)) & 1) == 0;
                    let key = if valid {
                        if cd.dim_kind[ku] == TWO_PDIM_DATE_DAY {
                            i64::from(cell_day(cd, grp, ku))
                        } else {
                            grp.keys[ku]
                        }
                    } else {
                        0
                    };
                    if ((self.has_last >> (d as u32)) & 1) != 0
                        && self.last_valid[d] == valid
                        && self.last_key[d] == key
                    {
                        self.last_head[d]
                    } else {
                        let h = sift_star_probe_i64((*(*ctx.u).pipe).dim[d], key, valid);
                        self.has_last |= 1u32 << (d as u32);
                        self.last_valid[d] = valid;
                        self.last_key[d] = key;
                        self.last_head[d] = h;
                        h
                    }
                } else if ((self.has_last >> (d as u32)) & 1) != 0 {
                    self.last_head[d]
                } else {
                    let z = &*bind.zones.add(o.g as usize);
                    let nrows = crate::abi_readers::gd_nrows(o.gd.cast());
                    let valid = z.nnull != nrows;
                    let key = if valid { z.lo_bits as i64 } else { 0 };
                    let h = sift_star_probe_i64((*(*ctx.u).pipe).dim[d], key, valid);
                    self.has_last |= 1u32 << (d as u32);
                    self.last_head[d] = h;
                    h
                };
                if head == 0 {
                    return false;
                }
                first[d] = head;
            }
        }
        true
    }
}

struct PreReducePlan {
    used_dim_mask: u16,
    used_dims: [u8; SIFT_PREAGG_MAX_DIMS],
    n_used_dims: usize,
    ldims: u32,
    ldim_list: [u8; TWO_STAR_MAX_DIMS],
    n_ldims: usize,
    per_cell_period: bool,
    nsets: i32,
    key_words: usize,
    agg_op: [u8; TWO_MAX_AGGS],
    agg_nan: [u8; TWO_MAX_AGGS],
    active_aggs: [u8; TWO_MAX_AGGS],
    n_active_aggs: usize,
}

const FSUM_NAN_BIT: u64 = 1u64 << 56;

#[allow(clippy::too_many_arguments)]
fn collect_ext_key_dims(
    ctx: &CTwoPreaggCtx,
    kind: u8,
    dim: i32,
    idx: i32,
    attr_dim: i32,
    jexpr_idx: i32,
    ldims: u32,
    allow_spine: bool,
    used_dim_mask: &mut u16,
) -> bool {
    match kind {
        TWO_KEY_CONST | TWO_KEY_RDIM_PAY => true,
        TWO_KEY_SPINE => allow_spine,
        TWO_KEY_DIM => dim >= 0 && ((ldims >> (dim as u32)) & 1) != 0,
        TWO_KEY_ELEM => {
            let d = ctx.pb.cdim[idx as usize];
            if d >= 0 {
                *used_dim_mask |= 1u16 << (d as u32);
            }
            true
        }
        TWO_KEY_ATTR => {
            if attr_dim >= 0 {
                *used_dim_mask |= 1u16 << (attr_dim as u32);
            }
            true
        }
        TWO_KEY_MONTH | TWO_KEY_SHIFTED_MONTH => {
            if !ctx.has_const_month {
                let d = ctx.pb.eb.month_key_dim;
                if d < 0 {
                    return false;
                }
                *used_dim_mask |= 1u16 << (d as u32);
            }
            true
        }
        TWO_KEY_JEXPR | TWO_KEY_DERIVE => {
            let jidx = jexpr_idx as usize;
            if jidx >= ctx.sp.jexpr.len() {
                return false;
            }
            let je = &ctx.sp.jexpr[jidx];
            let nin = (je.nin.max(0) as usize).min(TWO_MAX_COLS);
            for c in 0..nin {
                let dim = je.in_dim[c];
                if dim < 0 {
                    let a = je.in_idx[c] as usize;
                    let ad = ctx.pb.jattr_dim[a];
                    if ad >= 0 {
                        *used_dim_mask |= 1u16 << (ad as u32);
                    }
                } else if ((ldims >> (dim as u32)) & 1) == 0 {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

unsafe fn build_pre_reduce_plan(
    host: &RsTwoFoldHost<'_>,
    nsel: usize,
    has_period: bool,
) -> Option<PreReducePlan> {
    if nsel < MIN_PRE_REDUCE_CELLS || host.fused_dist.len() > 32 {
        return None;
    }
    unsafe {
        let ctx = &*host.ctx;
        if host.has_spine && ctx.ext.is_null() {
            return None;
        }
        let spec = &*ctx.outer_spec;
        let naggs = host.naggs;
        if naggs == 0 || naggs > TWO_MAX_AGGS {
            return None;
        }
        let mut agg_op = [0u8; TWO_MAX_AGGS];
        let mut agg_nan = [0u8; TWO_MAX_AGGS];
        let mut active_aggs = [0u8; TWO_MAX_AGGS];
        let mut n_active_aggs = 0usize;
        for j in 0..naggs {
            let (mut is_gen, mut ext, mut ovf) = (false, false, false);
            sift_f2pg_two_agg_par_meta(
                &*spec.agg.add(j),
                &mut is_gen,
                &mut ext,
                &mut ovf,
                &mut agg_op[j],
                &mut agg_nan[j],
            );
            if is_gen || ext || agg_op[j] == TWO_AGGA_SUM_F64_ROW || (host.exact_float && ovf) {
                return None;
            }
            if agg_op[j] != 0 && host.agg_descs[j].src != 0 {
                active_aggs[n_active_aggs] = j as u8;
                n_active_aggs += 1;
            }
        }
        let ldims = if ctx.ext.is_null() {
            0
        } else {
            (*ctx.ext).lookup_dims
        };
        let nkeys = spec.nkeys.max(0) as usize;
        let mut used_dim_mask = 0u16;
        for i in 0..nkeys {
            if !ctx.ext.is_null() {
                let kp = (*ctx.ext).keys[i];
                if !collect_ext_key_dims(
                    ctx,
                    kp.kind,
                    kp.dim,
                    kp.idx,
                    ctx.pb.attr_dim[i],
                    ctx.sp.key_jexpr[i],
                    ldims,
                    host.has_spine,
                    &mut used_dim_mask,
                ) {
                    return None;
                }
            } else if (i as i32) == (*ctx.plan).month_key_idx {
                if !ctx.has_const_month {
                    let d = ctx.pb.eb.month_key_dim;
                    if d < 0 {
                        return None;
                    }
                    used_dim_mask |= 1u16 << (d as u32);
                }
            } else if (*ctx.plan).key_ecol[i] >= 0 {
                let d = ctx.pb.cdim[(*ctx.plan).key_ecol[i] as usize];
                if d >= 0 {
                    used_dim_mask |= 1u16 << (d as u32);
                }
            } else if ctx.rpay[i] < 0 {
                return None;
            }
        }
        if host.has_spine {
            let n_sk = (*ctx.ext).n_spine_keys.max(0) as usize;
            for s in 0..n_sk {
                let kp = (*ctx.ext).spine_keys[s];
                if !collect_ext_key_dims(
                    ctx,
                    kp.kind,
                    kp.dim,
                    kp.idx,
                    ctx.pb.spine_attr_dim[s],
                    ctx.sp.spine_jexpr[s],
                    ldims,
                    false,
                    &mut used_dim_mask,
                ) {
                    return None;
                }
            }
        }
        for fg in &host.fused_dist {
            if fg.mode == TWO_DIST_SRC_DIM && fg.d >= 0 {
                used_dim_mask |= 1u16 << (fg.d as u32);
            }
        }
        let cd = &*host.cd;
        let ndims = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        if (used_dim_mask.count_ones() as usize) >= ndims {
            return None;
        }
        let mut used_dims = [0u8; SIFT_PREAGG_MAX_DIMS];
        let mut n_used_dims = 0usize;
        let mut um = used_dim_mask;
        while um != 0 {
            let d = um.trailing_zeros() as u8;
            um &= um - 1;
            used_dims[n_used_dims] = d;
            n_used_dims += 1;
        }
        let mut ldim_list = [0u8; TWO_STAR_MAX_DIMS];
        let mut n_ldims = 0usize;
        let mut lm = ldims;
        while lm != 0 {
            let d = lm.trailing_zeros() as u8;
            lm &= lm - 1;
            ldim_list[n_ldims] = d;
            n_ldims += 1;
        }
        let f = &*host.f;
        let per_cell_period = has_period && (!f.month_count.is_null() || f.use_month_cells);
        let key_words = 1 + n_used_dims + n_ldims + usize::from(per_cell_period);
        Some(PreReducePlan {
            used_dim_mask,
            used_dims,
            n_used_dims,
            ldims,
            ldim_list,
            n_ldims,
            per_cell_period,
            nsets: spec.nsets,
            key_words,
            agg_op,
            agg_nan,
            active_aggs,
            n_active_aggs,
        })
    }
}

struct LocalAggTable {
    key_words: usize,
    naggs: usize,
    slots: Vec<u32>,
    keys: Vec<u64>,
    hashes: Vec<u64>,
    rep_cell: Vec<u32>,
    rep_period: Vec<u32>,
    rep_first: Vec<[u32; TWO_STAR_MAX_DIMS]>,
    rep_fused_valid: Vec<u32>,
    accs: Vec<CAggAcc>,
}

impl LocalAggTable {
    fn new(key_words: usize, naggs: usize, est: usize) -> Self {
        let cap_slots = (est.max(32) * 2).next_power_of_two().min(4096);
        let cap_b = cap_slots / 2;
        Self {
            key_words,
            naggs,
            slots: vec![u32::MAX; cap_slots],
            keys: Vec::with_capacity(cap_b * key_words),
            hashes: Vec::with_capacity(cap_b),
            rep_cell: Vec::with_capacity(cap_b),
            rep_period: Vec::with_capacity(cap_b),
            rep_first: Vec::with_capacity(cap_b),
            rep_fused_valid: Vec::with_capacity(cap_b),
            accs: Vec::with_capacity(cap_b * naggs),
        }
    }

    #[inline]
    fn nbuckets(&self) -> usize {
        self.rep_cell.len()
    }

    fn grow(&mut self) {
        let new_cap = self.slots.len() * 2;
        let mask = new_cap - 1;
        let mut new_slots = vec![u32::MAX; new_cap];
        for (bi, &h) in self.hashes.iter().enumerate() {
            let mut pos = (h as usize) & mask;
            while new_slots[pos] != u32::MAX {
                pos = (pos + 1) & mask;
            }
            new_slots[pos] = bi as u32;
        }
        self.slots = new_slots;
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn upsert(
        &mut self,
        key: &[u64],
        cell: u32,
        period: u32,
        first: &[u32; TWO_STAR_MAX_DIMS],
        fused_valid: u32,
        src_acc: &[CAggAcc],
        active_aggs: &[u8],
        agg_op: &[u8],
        agg_nan: &[u8],
    ) {
        if self.rep_cell.len() * 2 >= self.slots.len() {
            self.grow();
        }
        let h = hash_words(key);
        let mask = self.slots.len() - 1;
        let kw = self.key_words;
        let mut pos = (h as usize) & mask;
        loop {
            let b = self.slots[pos];
            if b == u32::MAX {
                let bi = self.rep_cell.len() as u32;
                self.slots[pos] = bi;
                self.keys.extend_from_slice(key);
                self.hashes.push(h);
                self.rep_cell.push(cell);
                self.rep_period.push(period);
                self.rep_first.push(*first);
                self.rep_fused_valid.push(fused_valid);
                self.accs.extend_from_slice(src_acc);
                return;
            }
            let bu = b as usize;
            if self.hashes[bu] == h && &self.keys[bu * kw..(bu + 1) * kw] == key {
                let dst = &mut self.accs[bu * self.naggs..(bu + 1) * self.naggs];
                unsafe {
                    for &aj in active_aggs {
                        let j = aj as usize;
                        match agg_op[j] {
                            1 => {
                                dst[j].n += src_acc[j].n;
                                dst[j].aux += src_acc[j].aux;
                            }
                            2 => {
                                dst[j].v0 = dst[j].v0.wrapping_add(src_acc[j].v0);
                                dst[j].aux |= src_acc[j].aux;
                            }
                            3 => {
                                let lhs = (((dst[j].v1 as u64 as u128) << 64)
                                    | u128::from(dst[j].v0))
                                    as i128;
                                let rhs = (((src_acc[j].v1 as u64 as u128) << 64)
                                    | u128::from(src_acc[j].v0))
                                    as i128;
                                let sum = lhs.wrapping_add(rhs) as u128;
                                dst[j].v0 = sum as u64;
                                dst[j].v1 = (sum >> 64) as u64 as i64;
                                dst[j].n += src_acc[j].n;
                                dst[j].aux += src_acc[j].aux;
                            }
                            5 => {
                                let dn = dst[j].n as u64;
                                let sn = src_acc[j].n as u64;
                                if ((dn | sn) & FSUM_NAN_BIT) != 0 {
                                    sift_f2pg_two_acc_combine(
                                        5,
                                        agg_nan[j],
                                        &raw mut dst[j],
                                        &raw const src_acc[j],
                                    );
                                } else {
                                    let stop = (((sn >> 48) & 0xff) as i32) - 1;
                                    let mut dtop = (((dn >> 48) & 0xff) as i32) - 1;
                                    if stop >= 0 {
                                        if stop == dtop {
                                            dst[j].v0 = ((dst[j].v0 as i64)
                                                + (src_acc[j].v0 as i64))
                                                as u64;
                                            dst[j].v1 += src_acc[j].v1;
                                            dst[j].aux += src_acc[j].aux;
                                        } else if stop > dtop {
                                            if dtop >= 0 {
                                                let delta = stop - dtop;
                                                let c = [dst[j].v0 as i64, dst[j].v1, dst[j].aux];
                                                dst[j].v0 = (if delta == 0 { c[0] } else { 0 })
                                                    as u64;
                                                dst[j].v1 = if delta <= 1 {
                                                    c[(1 - delta) as usize]
                                                } else {
                                                    0
                                                };
                                                dst[j].aux = if delta <= 2 {
                                                    c[(2 - delta) as usize]
                                                } else {
                                                    0
                                                };
                                            }
                                            dtop = stop;
                                            dst[j].v0 = ((dst[j].v0 as i64)
                                                + (src_acc[j].v0 as i64))
                                                as u64;
                                            dst[j].v1 += src_acc[j].v1;
                                            dst[j].aux += src_acc[j].aux;
                                        } else {
                                            let delta = dtop - stop;
                                            let sc = [
                                                src_acc[j].v0 as i64,
                                                src_acc[j].v1,
                                                src_acc[j].aux,
                                            ];
                                            if delta == 1 {
                                                dst[j].v1 += sc[0];
                                                dst[j].aux += sc[1];
                                            } else if delta == 2 {
                                                dst[j].aux += sc[0];
                                            }
                                        }
                                    }
                                    let cnt = (dn & FSUM_COUNT_MASK) + (sn & FSUM_COUNT_MASK);
                                    let flags = (dn | sn) & FSUM_FLAG_MASK;
                                    dst[j].n = (cnt
                                        | (((dtop + 1) as u64) << 48)
                                        | flags) as i64;
                                }
                            }
                            _ => {
                                sift_f2pg_two_acc_combine(
                                    agg_op[j],
                                    agg_nan[j],
                                    &raw mut dst[j],
                                    &raw const src_acc[j],
                                );
                            }
                        }
                    }
                }
                return;
            }
            pos = (pos + 1) & mask;
        }
    }
}

pub(super) fn try_pre_reduce_fold_cells(
    host: &mut RsTwoFoldHost<'_>,
    sel: &[u32],
    has_period: bool,
) -> bool {
    let Some(plan) = (unsafe { build_pre_reduce_plan(host, sel.len(), has_period) }) else {
        return false;
    };
    unsafe {
        let f = &*host.f;
        let cd = &*host.cd;
        let naggs = host.naggs;
        let has_expand = host.ctx.sp.lookup_expand != 0;
        let est = (sel.len() / 4).clamp(32, 2048);
        let mut tbl = LocalAggTable::new(plan.key_words, naggs, est);
        let mut lcache = PreReduceLookupCache::new();
        let mut key_buf = [0u64; MAX_KEY_WORDS];
        let mut acc_buf = [CAggAcc::default(); TWO_MAX_AGGS];
        let mut first = [0u32; TWO_STAR_MAX_DIMS];
        let overrides = sift_pg_base::guard::opt_slice(
            f.null_sub_overrides,
            f.null_sub_noverrides as usize,
        );
        let mut has_last_rm = false;
        let mut last_rm_key = 0i64;
        let mut last_rm_cmatch = 0u32;
        let mut last_rm_rows = [0u32; 8];
        let rm_dim = f.bind.eb.range_month_dim;

        let mut processed = 0usize;
        for &c in sel {
            if !*f.pass.add(c as usize) {
                continue;
            }
            let grp_p = pag_group(cd, f.gran.cells, c);
            let grp = &*grp_p;
            let (rows_ptr, cmatch) = if !f.month_count.is_null() {
                let cm = *f.month_count.add(c as usize);
                if cm == 0 {
                    continue;
                }
                (
                    f.month_rows.add((c as usize) * (f.month_stride as usize)) as *const u32,
                    cm,
                )
            } else if f.use_month_cells {
                if rm_dim < 0 || ((grp.dim_null_mask >> (rm_dim as u32)) & 1) != 0 {
                    continue;
                }
                let rk = grp.keys[rm_dim as usize];
                if has_last_rm && last_rm_key == rk {
                    if last_rm_cmatch == 0 {
                        continue;
                    }
                    (last_rm_rows.as_ptr(), last_rm_cmatch)
                } else {
                    let mut cm = 0u32;
                    let ok = two_preagg_month_matches(
                        host.ctx,
                        &f.bind,
                        grp_p,
                        host.ctx.match_rows,
                        &mut cm,
                    );
                    if !ok || cm == 0 {
                        has_last_rm = true;
                        last_rm_key = rk;
                        last_rm_cmatch = 0;
                        continue;
                    }
                    if cm <= 8 {
                        has_last_rm = true;
                        last_rm_key = rk;
                        last_rm_cmatch = cm;
                        ptr::copy_nonoverlapping(
                            host.ctx.match_rows,
                            last_rm_rows.as_mut_ptr(),
                            cm as usize,
                        );
                        (last_rm_rows.as_ptr(), cm)
                    } else {
                        has_last_rm = false;
                        (host.ctx.match_rows as *const u32, cm)
                    }
                }
            } else if host.ctx.range_dim >= 0 && f.nmatch > 0 {
                (f.matches as *const u32, 1u32)
            } else {
                (ptr::null(), 1u32)
            };

            if plan.ldims != 0 {
                if !f.lookup.is_null() {
                    first = *f.lookup.add(c as usize);
                } else if !lcache.probe_rows(
                    host.ctx,
                    &f.bind,
                    &*host.o,
                    cd,
                    grp,
                    plan.ldims,
                    &mut first,
                ) {
                    continue;
                }
            }

            let mut fused_valid = 0u32;
            if !host.fused_dist.is_empty() {
                for (fi, fg) in host.fused_dist.iter_mut().enumerate() {
                    fg.prep_cell(host.ctx, cd, grp_p);
                    if fg.cur_valid {
                        fused_valid |= 1u32 << (fi as u32);
                    }
                }
            }

            let acc_slice: &[CAggAcc] = if f.acc.is_null() {
                let zm = if f.null_sub_zero_mask.is_null() {
                    0
                } else {
                    *f.null_sub_zero_mask.add(c as usize)
                };
                if !two_preagg_cell_accs_with_descs(
                    host.ctx,
                    &host.ctx.pb,
                    &host.ctx.comp_ix,
                    host.cd,
                    grp_p,
                    c,
                    zm,
                    overrides,
                    host.exact_float,
                    false,
                    &host.agg_descs[..naggs],
                    acc_buf.as_mut_ptr(),
                ) {
                    sift_f2pg_two_err_op(1, ptr::null(), host.err);
                    return true;
                }
                &acc_buf[..naggs]
            } else if *f.acc_ok.add(c as usize) {
                core::slice::from_raw_parts(f.acc.add((c as usize) * naggs), naggs)
            } else {
                sift_f2pg_two_err_op(1, ptr::null(), host.err);
                return true;
            };

            let nmask = grp.dim_null_mask & plan.used_dim_mask;
            key_buf[0] = u64::from(nmask) | (u64::from(fused_valid) << 16);
            let mut wi = 1usize;
            for idx in 0..plan.n_used_dims {
                let d = plan.used_dims[idx] as usize;
                key_buf[wi] = if ((nmask >> (d as u32)) & 1) != 0 {
                    0
                } else {
                    grp.keys[d] as u64
                };
                wi += 1;
            }
            for idx in 0..plan.n_ldims {
                let d = plan.ldim_list[idx] as usize;
                key_buf[wi] = u64::from(first[d]);
                wi += 1;
            }

            let active_aggs = &plan.active_aggs[..plan.n_active_aggs];
            if plan.per_cell_period {
                for p in 0..(cmatch as usize) {
                    let pr = *rows_ptr.add(p);
                    key_buf[wi] = u64::from(pr);
                    tbl.upsert(
                        &key_buf[..plan.key_words],
                        c,
                        pr,
                        &first,
                        fused_valid,
                        acc_slice,
                        active_aggs,
                        &plan.agg_op[..naggs],
                        &plan.agg_nan[..naggs],
                    );
                }
            } else {
                tbl.upsert(
                    &key_buf[..plan.key_words],
                    c,
                    0,
                    &first,
                    fused_valid,
                    acc_slice,
                    active_aggs,
                    &plan.agg_op[..naggs],
                    &plan.agg_nan[..naggs],
                );
            }

            processed += 1;
            let bail_thresh = if plan.nsets > 1 { 240 } else { 224 };
            if processed == 256 && !has_expand && tbl.nbuckets() > bail_thresh {
                return false;
            }
        }

        let nb = tbl.nbuckets();
        if nb == 0 {
            return true;
        }

        let mut n = 0u32;
        host.batch_reset_impl();
        let const_periods = if !plan.per_cell_period && has_period && host.ctx.range_dim >= 0 {
            f.nmatch
        } else {
            1
        };

        let has_spine = host.has_spine;
        let spine_depends_expand = has_spine && host.spine_depends_expand;

        for b in 0..nb {
            if err_failed(host.err) {
                break;
            }
            let c = tbl.rep_cell[b];
            let grp_p = pag_group(cd, f.gran.cells, c);
            let grp = &*grp_p;
            host.first = tbl.rep_first[b];
            if !host.fused_dist.is_empty() {
                let fvm = tbl.rep_fused_valid[b];
                for (fi, fg) in host.fused_dist.iter_mut().enumerate() {
                    fg.cur_valid = ((fvm >> (fi as u32)) & 1) != 0;
                    if fg.cur_valid {
                        fg.cur_val = if fg.mode == TWO_DIST_SRC_DIM {
                            grp.keys[fg.d as usize]
                        } else {
                            fg.zval
                        };
                    }
                }
            }
            let b_acc = tbl.accs.as_ptr().add(b * naggs);
            if plan.per_cell_period {
                host.ctx.has_period_row = true;
                host.ctx.period_row = tbl.rep_period[b];
            }
            let pre_cached = if has_spine && !spine_depends_expand {
                host.spine_probe_cached(c)
            } else {
                None
            };
            if matches!(pre_cached, Some(0)) {
                continue;
            }

            for p in 0..const_periods {
                if err_failed(host.err) {
                    break;
                }
                if !plan.per_cell_period && has_period && host.ctx.range_dim >= 0 && f.nmatch > 0 {
                    host.ctx.has_period_row = true;
                    host.ctx.period_row = *f.matches.add(p as usize);
                }
                lookup_init_mult_cached(host.memo.get_mut(), host.ctx, &host.first);
                loop {
                    if err_failed(host.err) {
                        break;
                    }
                    if !has_spine {
                        n = emit_reduced_row(host, grp, c, b_acc, naggs, false, u32::MAX, n);
                    } else if let Some(pre_n) = pre_cached {
                        for m in 0..pre_n {
                            n = emit_reduced_row(host, grp, c, b_acc, naggs, true, m, n);
                            if err_failed(host.err) {
                                break;
                            }
                        }
                    } else if let Some(mn) = host.spine_probe_cached(c) {
                        for m in 0..mn {
                            n = emit_reduced_row(host, grp, c, b_acc, naggs, true, m, n);
                            if err_failed(host.err) {
                                break;
                            }
                        }
                    } else {
                        host.spine_probe_begin(c);
                        while !err_failed(host.err) && host.spine_probe_next() {
                            n = emit_reduced_row(host, grp, c, b_acc, naggs, true, u32::MAX, n);
                        }
                    }
                    if err_failed(host.err)
                        || !lookup_next_cached(host.memo.get_mut(), host.ctx, &host.first)
                    {
                        break;
                    }
                }
            }
        }
        if n > 0 && !err_failed(host.err) {
            host.emit_cells(n);
        }
        if has_period {
            host.clear_period_row();
        }
        true
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn emit_reduced_row(
    host: &mut RsTwoFoldHost<'_>,
    grp: &CSiftPreaggGroupHdr,
    c: u32,
    b_acc: *const CAggAcc,
    naggs: usize,
    has_spine: bool,
    sp_idx: u32,
    mut n: u32,
) -> u32 {
    unsafe {
        let sp_slot = if has_spine {
            host.slot_for(sp_idx)
        } else {
            ptr::null_mut()
        };
        host.cell_dims(grp, c, sp_slot, n);
        if err_failed(host.err) {
            return n;
        }
        let dst = host.ctx.acc.add((n as usize) * naggs);
        ptr::copy_nonoverlapping(b_acc, dst, naggs);
        if host.ctx.lookup_mult > 1 {
            two_preagg_scale_accs(host.ctx, dst, host.ctx.lookup_mult, host.err);
            if err_failed(host.err) {
                return n;
            }
        }
        for fg in &mut host.fused_dist {
            fg.push_row(n);
        }
        n += 1;
        if n == VEC_LEN {
            host.emit_cells(n);
            if err_failed(host.err) {
                return 0;
            }
            host.batch_reset_impl();
            n = 0;
        }
        n
    }
}
