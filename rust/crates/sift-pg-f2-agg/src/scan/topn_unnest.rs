use core::ffi::c_void;
use sift_f2_agg::unnest::dict_pair::{
    ComputeDictMapNeedsArgs, DictPairFinishBatchArgs, DictPairLookupBatchArgs, DictPairSlot,
    SVEC_BOOL, SVEC_I32, UDM_PAIR_HT_CAP, compute_dict_map_needs, compute_dict_use_budget,
    dict_pair_finish_batch, dict_pair_lookup_batch, gather_1key_dim_matches, gather_u32_indexed,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub use sift_pg_f2_scope::shared::CUnDictPairSlot;
fn pair_ht_from_c(ht_c: &[CUnDictPairSlot]) -> Vec<DictPairSlot> {
    ht_c.iter()
        .map(|e| DictPairSlot {
            attr_val: e.attr_val,
            dict_code: e.dict_code,
            dim_row: e.dim_row,
            multi: e.multi,
            used: e.used,
        })
        .collect()
}
fn pair_ht_to_c(ht_c: &mut [CUnDictPairSlot], ht_rs: &[DictPairSlot]) {
    for (dst, src) in ht_c.iter_mut().zip(ht_rs.iter()) {
        dst.attr_val = src.attr_val;
        dst.dict_code = src.dict_code;
        dst.dim_row = src.dim_row;
        dst.multi = src.multi;
        dst.used = src.used;
    }
}
unsafe fn unpack_attr_i64(attr_type: u32, attr_data: *const c_void, alen: usize) -> Vec<i64> {
    unsafe {
        if attr_data.is_null() || alen == 0 {
            return vec![0i64; alen];
        }
        match attr_type {
            SVEC_I32 => opt_slice(attr_data.cast::<i32>(), alen)
                .iter()
                .map(|&v| i64::from(v))
                .collect(),
            SVEC_BOOL => opt_slice(attr_data.cast::<u8>(), alen)
                .iter()
                .map(|&v| i64::from(v))
                .collect(),
            _ => opt_slice(attr_data.cast::<i64>(), alen).to_vec(),
        }
    }
}
#[derive(Debug)]
pub struct SiftF2rsUnnestDictPairLookupArgs {
    pub pidx: *const u32,
    pub codes_out: *const u32,
    pub m: u32,
    pub dict_n: u32,
    pub has_kexpr: bool,
    pub kexpr_valid: *const u64,
    pub attr_type: u32,
    pub attr_all_valid: bool,
    pub attr_valid: *const u64,
    pub attr_data: *const c_void,
    pub attr_len: u32,
    pub pair_ht: *mut CUnDictPairSlot,
    pub pair_used: *mut u32,
    pub match_out: *mut u32,
    pub uniq_attr: *mut i64,
    pub uniq_code: *mut u32,
    pub uniq_slot: *mut u32,
    pub miss_row: *mut u16,
    pub miss_uid: *mut u16,
    pub nuniq_out: *mut u32,
    pub nmiss_out: *mut u32,
}
pub unsafe fn sift_f2rs_unnest_dict_pair_lookup(
    SiftF2rsUnnestDictPairLookupArgs {
        pidx,
        codes_out,
        m,
        dict_n,
        has_kexpr,
        kexpr_valid,
        attr_type,
        attr_all_valid,
        attr_valid,
        attr_data,
        attr_len,
        pair_ht,
        pair_used,
        match_out,
        uniq_attr,
        uniq_code,
        uniq_slot,
        miss_row,
        miss_uid,
        nuniq_out,
        nmiss_out,
    }: SiftF2rsUnnestDictPairLookupArgs,
) -> bool {
    unsafe {
        let mut has_multi = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            if pair_ht.is_null() || pair_used.is_null() {
                return Ok(());
            }
            let (mu, alen) = (m as usize, attr_len as usize);
            let kwords = (dict_n as usize + 1).div_ceil(64) + 1;
            let (p_sl, c_sl, kv_sl, av_sl, ht_c, m_out, ua, uc, us, mr, mu_sl) = (
                opt_slice(pidx, mu),
                opt_slice(codes_out, mu),
                opt_slice(kexpr_valid, if has_kexpr { kwords } else { 0 }),
                opt_slice(
                    attr_valid,
                    if attr_all_valid { 0 } else { alen.div_ceil(64) },
                ),
                opt_slice_mut(pair_ht, UDM_PAIR_HT_CAP),
                opt_slice_mut(match_out, mu),
                opt_slice_mut(uniq_attr, mu),
                opt_slice_mut(uniq_code, mu),
                opt_slice_mut(uniq_slot, mu),
                opt_slice_mut(miss_row, mu),
                opt_slice_mut(miss_uid, mu),
            );
            let attr_vals = unpack_attr_i64(attr_type, attr_data, alen);
            let mut ht_rs = pair_ht_from_c(ht_c);
            let mut pu = *pair_used;
            let res = dict_pair_lookup_batch(DictPairLookupBatchArgs {
                pidx: p_sl,
                codes_out: c_sl,
                m: mu,
                dict_n,
                has_kexpr,
                kexpr_valid: kv_sl,
                attr_all_valid,
                attr_valid: av_sl,
                attr_vals: &attr_vals,
                pair_ht: &mut ht_rs,
                pair_used: &mut pu,
                match_out: m_out,
                uniq_attr: ua,
                uniq_code: uc,
                uniq_slot: us,
                miss_row: mr,
                miss_uid: mu_sl,
            });
            pair_ht_to_c(ht_c, &ht_rs);
            *pair_used = pu;
            sift_pg_base::guard::write_opt(nuniq_out, res.nuniq);
            sift_pg_base::guard::write_opt(nmiss_out, res.nmiss);
            has_multi = res.has_multi;
            Ok(())
        })();
        has_multi
    }
}
#[derive(Debug)]
pub struct SiftF2rsUnnestDictPairFinishArgs {
    pub mmatch: *const u32,
    pub nuniq: u32,
    pub unique_keys: bool,
    pub dim_next: *const u32,
    pub dim_nrows: u32,
    pub uniq_slot: *const u32,
    pub miss_row: *const u16,
    pub miss_uid: *const u16,
    pub nmiss: u32,
    pub pair_ht: *mut CUnDictPairSlot,
    pub match_out: *mut u32,
    pub m: u32,
}
pub unsafe fn sift_f2rs_unnest_dict_pair_finish(
    SiftF2rsUnnestDictPairFinishArgs {
        mmatch,
        nuniq,
        unique_keys,
        dim_next,
        dim_nrows,
        uniq_slot,
        miss_row,
        miss_uid,
        nmiss,
        pair_ht,
        match_out,
        m,
    }: SiftF2rsUnnestDictPairFinishArgs,
) -> bool {
    let (nu, nm, mu) = (nuniq as usize, nmiss as usize, m as usize);
    let (mm, dn, us, mr, muid, ht_c, mout) = unsafe {
        (
            opt_slice(mmatch, nu),
            opt_slice(dim_next, if unique_keys { 0 } else { dim_nrows as usize }),
            opt_slice(uniq_slot, nu),
            opt_slice(miss_row, nm),
            opt_slice(miss_uid, nm),
            opt_slice_mut(pair_ht, UDM_PAIR_HT_CAP),
            opt_slice_mut(match_out, mu),
        )
    };
    let mut ht_rs = pair_ht_from_c(ht_c);
    let has_multi = dict_pair_finish_batch(DictPairFinishBatchArgs {
        mmatch: mm,
        unique_keys,
        dim_next: dn,
        uniq_slot: us,
        miss_row: mr,
        miss_uid: muid,
        pair_ht: &mut ht_rs,
        match_out: mout,
    });
    pair_ht_to_c(ht_c, &ht_rs);
    has_multi
}
pub unsafe fn sift_f2rs_unnest_gather_u32(
    src: *const u32,
    src_len: u32,
    pidx: *const u32,
    m: u32,
    dst: *mut u32,
) {
    unsafe {
        gather_u32_indexed(
            opt_slice(src, src_len as usize),
            opt_slice(pidx, m as usize),
            opt_slice_mut(dst, m as usize),
        );
    }
}
pub unsafe fn sift_f2rs_unnest_gather_1key(
    dim_row: *const u32,
    dim_multi: *const u8,
    dict_cap: u32,
    codes_out: *const u32,
    m: u32,
    match_out: *mut u32,
) -> bool {
    let (dc, mu) = (dict_cap as usize, m as usize);
    unsafe {
        gather_1key_dim_matches(
            opt_slice(dim_row, dc),
            opt_slice(dim_multi, dc),
            opt_slice(codes_out, mu),
            opt_slice_mut(match_out, mu),
        )
    }
}
#[derive(Debug)]
pub struct SiftF2rsUnnestDictMapNeedsArgs {
    pub ncols: i32,
    pub eused0: bool,
    pub force_all_fact: bool,
    pub has_rslot_elem_use: bool,
    pub nan_refused: *const bool,
    pub direct_slots: *const i32,
    pub ndirect: i32,
    pub non_dict_dim_fslots: *const i32,
    pub nfslots: i32,
    pub on_dim_rslots: *const i32,
    pub non_rslots: i32,
    pub all_rslots: *const i32,
    pub nall_rslots: i32,
    pub fact_need_out: *mut bool,
}
pub unsafe fn sift_f2rs_unnest_dict_map_needs(
    SiftF2rsUnnestDictMapNeedsArgs {
        ncols,
        eused0,
        force_all_fact,
        has_rslot_elem_use,
        nan_refused,
        direct_slots,
        ndirect,
        non_dict_dim_fslots,
        nfslots,
        on_dim_rslots,
        non_rslots,
        all_rslots,
        nall_rslots,
        fact_need_out,
    }: SiftF2rsUnnestDictMapNeedsArgs,
) -> bool {
    let nc = ncols.max(0) as usize;
    unsafe {
        compute_dict_map_needs(ComputeDictMapNeedsArgs {
            ncols: nc,
            eused0,
            force_all_fact,
            has_rslot_elem_use,
            nan_refused: opt_slice(nan_refused, nc),
            direct_slots: opt_slice(direct_slots, ndirect.max(0) as usize),
            non_dict_dim_fslots: opt_slice(non_dict_dim_fslots, nfslots.max(0) as usize),
            on_dim_rslots: opt_slice(on_dim_rslots, non_rslots.max(0) as usize),
            all_rslots: opt_slice(all_rslots, nall_rslots.max(0) as usize),
            fact_need: opt_slice_mut(fact_need_out, nc),
        })
    }
}
#[derive(Debug)]
pub struct SiftF2rsUnnestDictUseBudgetArgs {
    pub dict_n: u32,
    pub strview_sz: u64,
    pub vec_pad: u64,
    pub pair_slot_sz: u64,
    pub drv_widths: *const u64,
    pub ndrv: i32,
    pub dim_kexpr_widths: *const u64,
    pub dim_1key_flags: *const bool,
    pub ndims: i32,
}
pub unsafe fn sift_f2rs_unnest_dict_use_budget(
    SiftF2rsUnnestDictUseBudgetArgs {
        dict_n,
        strview_sz,
        vec_pad,
        pair_slot_sz,
        drv_widths,
        ndrv,
        dim_kexpr_widths,
        dim_1key_flags,
        ndims,
    }: SiftF2rsUnnestDictUseBudgetArgs,
) -> u64 {
    let nd = ndims.max(0) as usize;
    unsafe {
        compute_dict_use_budget(
            dict_n,
            strview_sz,
            vec_pad,
            pair_slot_sz,
            opt_slice(drv_widths, ndrv.max(0) as usize),
            opt_slice(dim_kexpr_widths, nd),
            opt_slice(dim_1key_flags, nd),
        )
    }
}
