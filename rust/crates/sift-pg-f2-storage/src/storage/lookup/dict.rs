use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::c_int;
use sift_f2_part::lookup::dict::{
    BtreePrefixScore, btree_last_distinct_key, collect_granule_prefetch_fks, lookup_hdr_attrs_mask,
    score_lookup_btree,
};
#[derive(Debug)]
pub struct SiftRsLookupCollectPrefetchFksArgs {
    pub fks: *const i64,
    pub fk_nulls: *const bool,
    pub has_flag: bool,
    pub flag_nulls: *const bool,
    pub flag_tags: *const u8,
    pub selected: *const bool,
    pub nrows: c_int,
    pub out_fks: *mut i64,
    pub out_n: *mut c_int,
}
pub unsafe fn sift_rs_lookup_collect_prefetch_fks(
    SiftRsLookupCollectPrefetchFksArgs {
        fks,
        fk_nulls,
        has_flag,
        flag_nulls,
        flag_tags,
        selected,
        nrows,
        out_fks,
        out_n,
    }: SiftRsLookupCollectPrefetchFksArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nr = usize::try_from(nrows).unwrap_or(0);
        let (fsl, fnl, fl_nl, fl_tg, sel, dst) = (
            opt_slice(fks, nr),
            (!fk_nulls.is_null()).then(|| opt_slice(fk_nulls, nr)),
            (!flag_nulls.is_null()).then(|| opt_slice(flag_nulls, nr)),
            (!flag_tags.is_null()).then(|| opt_slice(flag_tags, nr)),
            (!selected.is_null()).then(|| opt_slice(selected, nr)),
            opt_slice_mut(out_fks, nr),
        );
        let collected = collect_granule_prefetch_fks(fsl, fnl, has_flag, fl_nl, fl_tg, sel);
        let cnt = collected.len().min(dst.len());
        dst[..cnt].copy_from_slice(&collected[..cnt]);
        out_n.write(cnt as i32);
        Ok(())
    }
}
pub unsafe fn sift_rs_lookup_btree_last_key(keys: *const i8, n: c_int) -> c_int {
    let len = usize::try_from(n).unwrap_or(0);
    btree_last_distinct_key(unsafe { opt_slice(keys, len) })
}
pub fn sift_rs_lookup_btree_score(
    mask: u32,
    want: u32,
    is_unique: bool,
    is_partial: bool,
    nconst: c_int,
    nind: c_int,
    out: &mut BtreePrefixScore,
) -> bool {
    let res = score_lookup_btree(mask, want, is_unique, is_partial, nconst, nind);
    *out = res;
    res.ok
}
pub fn sift_rs_lookup_hdr_attrs_mask(
    lk_attr: i16,
    key0: i16,
    key1: i16,
    n_out: u16,
    out0: i16,
    out1: i16,
) -> u64 {
    lookup_hdr_attrs_mask(lk_attr, key0, key1, n_out, out0, out1)
}
