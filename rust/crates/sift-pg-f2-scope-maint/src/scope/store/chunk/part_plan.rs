pub(crate) use crate::f2::consts::L2_ROOT_SIZE;
use crate::scope::store::CSiftScopeSection;
pub(crate) use crate::scope::store::dj_rt::sift_f2b_hook_preserve_check;
pub use sift_f2_scope_store::chunk_part_plan::{
    CScopeStreamSeg, CSiftScopeSecEntry, KeyBin, PlanItem, ScopeKeyLayoutMeta, SecPlan, SlotTarget,
    ceil_div_u64, emit_byte_split, emit_footer_split, footer_rec_size, le_i64, le_u32, le_u64,
};
use sift_host::SiftError;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeKeyLayout {
    pub obj: *const CSiftScopeSection,
    pub nkeys: u32,
    pub pad0: u32,
    pub l2_roots_base: u64,
    pub l1_descs_base: u64,
    pub l1_hi_base: u64,
    pub l1_nnodes: u32,
    pub l1_off64: bool,
    pub pad1: [u8; 3],
}

impl CScopeKeyLayout {
    #[inline]
    fn meta(&self) -> ScopeKeyLayoutMeta {
        ScopeKeyLayoutMeta {
            nkeys: self.nkeys,
            l2_roots_base: self.l2_roots_base,
            l1_descs_base: self.l1_descs_base,
            l1_hi_base: self.l1_hi_base,
            l1_nnodes: self.l1_nnodes,
            l1_off64: self.l1_off64,
        }
    }
}

pub(crate) fn raw_read(
    obj: *const CSiftScopeSection,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    unsafe {
        if dst.is_empty() {
            return Ok(());
        }
        let sec = &*obj;
        if !sec.p.is_null() {
            sift_pg_base::guard::copy_opt(sec.p.add(off as usize), dst.as_mut_ptr(), dst.len());
            return Ok(());
        }
        crate::scope::store::section_read_bytes(obj, off, dst)
    }
}

pub(crate) fn read_footer_meta_inner(
    obj: *const CSiftScopeSection,
    e: CSiftScopeSecEntry,
    rec_size: u32,
) -> Result<Option<(u32, u64, u64, bool)>, SiftError> {
    sift_f2_scope_store::chunk_part_plan::read_footer_meta_with(e, rec_size, |off, dst| {
        raw_read(obj, off, dst)
    })
}

pub(crate) fn emit_key_bin(
    kl: &CScopeKeyLayout,
    sp: &SecPlan,
    bin: &KeyBin,
    segs: &mut [CScopeStreamSeg],
    nsegs: u16,
) -> Result<u16, SiftError> {
    sift_f2_scope_store::chunk_part_plan::emit_key_bin_with(
        &kl.meta(),
        sp,
        bin,
        segs,
        nsegs,
        |off, dst| raw_read(kl.obj, off, dst),
    )
}

pub(crate) fn plan_stream_items(
    kl: &CScopeKeyLayout,
    sp: &mut [SecPlan],
    eff_max: u64,
    stable: bool,
    split_footers: bool,
    all_bins: &mut Vec<KeyBin>,
    items: &mut Vec<PlanItem>,
) -> Result<Option<u32>, SiftError> {
    sift_f2_scope_store::chunk_part_plan::plan_stream_items_with(
        &kl.meta(),
        sp,
        eff_max,
        stable,
        split_footers,
        all_bins,
        items,
        |off, dst| raw_read(kl.obj, off, dst),
    )
}
