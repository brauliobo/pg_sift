use crate::f2::storage::abi::{INVALID_BLOCK_NUMBER, SiftPartDesc};
pub use sift_f2_derived::proj::proj_link_of;
use sift_f2_derived::proj::{
    ProjColumn, ProjHostVis, ProjKey, ProjLink, ProjOverlay, ProjServe, ProjServeIn, ProjSpec, ProjVisIn, ProjWhy,
    SIFT_PROJ_MAX_COLS, proj_spec_uses, proj_vis_class,
};
use sift_f2_derived::record::PartDesc;
pub use sift_f2_wire::derived_core_abi_types::{SiftPendDelHead, SiftProjPartServe, SiftProjVisIn};
use sift_f2_wire::tags::{SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED};
pub use sift_pg_base::abi::agg_types::{
    CSiftProjColumn as SiftProjColumn, CSiftProjColumns as SiftProjColumns, CSiftProjKey as SiftProjKey,
    CSiftProjSpec as SiftProjSpec,
};
/// C-ABI mirror of `SiftProjServeIn` in `src/col/f2/proj/proj.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjServeIn {
    pub base: *const SiftPartDesc,
    pub link: *const ProjLink,
    pub vis: u32,
    pub part_has_pend: bool,
    pub col_delta_bloom: u64,
    pub proj_att_bloom: u64,
    pub proj_key_bloom: u64,
}
const _: () = assert!(core::mem::size_of::<SiftProjServeIn>() == 48);
#[inline]
fn c_part_to_derived(d: &SiftPartDesc) -> PartDesc {
    PartDesc {
        part_gen: d.part_gen,
        level: d.level,
        ext_flags: d.ext_flags,
        flags: d.flags,
        header_blk: d.header_blk,
        dv_blk: d.dv_blk,
        dv_nblocks: d.dv_nblocks,
        dv_gen: d.dv_gen,
        min_xid: d.min_xid,
        max_xid: d.max_xid,
        dv_max_xid: d.dv_max_xid,
        nrows: d.nrows,
        ndead: d.ndead,
        nbytes: d.nbytes,
        tid_min: d.tid_min,
        tid_max: d.tid_max,
        col_delta_blk: d.col_delta_blk,
        col_delta_nblocks: d.col_delta_nblocks,
        col_delta_gen: d.col_delta_gen,
        ngranules: d.ngranules,
        section_flags: d.section_flags,
        ..PartDesc::default()
    }
}
#[inline]
const fn vis_to_u32(v: ProjHostVis) -> u32 {
    match v {
        ProjHostVis::Unsettled => 0,
        ProjHostVis::Clean => 1,
        ProjHostVis::SettledDv => 2,
        ProjHostVis::LiveDv => 3,
        ProjHostVis::SortInsSettled => 4,
    }
}
#[inline]
const fn u32_to_vis(v: u32) -> ProjHostVis {
    match v {
        1 => ProjHostVis::Clean,
        2 => ProjHostVis::SettledDv,
        3 => ProjHostVis::LiveDv,
        4 => ProjHostVis::SortInsSettled,
        _ => ProjHostVis::Unsettled,
    }
}
#[inline]
const fn serve_to_u8(s: ProjServe) -> u8 {
    match s {
        ProjServe::Base => 0,
        ProjServe::Exact => 1,
        ProjServe::Overlay => 2,
    }
}
#[inline]
const fn why_to_u8(w: ProjWhy) -> u8 {
    match w {
        ProjWhy::Served => 0,
        ProjWhy::NoLink => 1,
        ProjWhy::NotSettled => 2,
        ProjWhy::DvChanged => 3,
        ProjWhy::ColDelta => 4,
        ProjWhy::WhereExc => 5,
    }
}
pub fn sift_proj_links(links: &[ProjLink], src_gen: u64) -> &[ProjLink] {
    let tail = &links[links.partition_point(|link| link.src_gen < src_gen)..];
    &tail[..tail.partition_point(|link| link.src_gen == src_gen)]
}
pub fn sift_proj_dv_unchanged(b: &SiftPartDesc, link: Option<&ProjLink>) -> bool {
    let Some(l) = link else {
        return false;
    };
    let dv_gen = if b.dv_blk == INVALID_BLOCK_NUMBER { 0 } else { b.dv_gen };
    let open_to_tail = b.dv_blk != INVALID_BLOCK_NUMBER && (u32::from(b.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0;
    l.src_dv_gen == dv_gen && u64::from(l.src_ndead) == b.ndead && !open_to_tail
}
pub unsafe extern "C" fn sift_proj_vis_class(in_ptr: *const SiftProjVisIn) -> u32 {
    let Some(i) = (unsafe { in_ptr.as_ref() }) else {
        return 0;
    };
    vis_to_u32(proj_vis_class(&ProjVisIn {
        inserts_settled: i.inserts_settled,
        has_dv: i.has_dv,
        dv_settled: i.dv_settled,
        heap_host: i.heap_host,
        sort_kind: i.sort_kind,
        has_envelope: i.has_envelope,
        dirty_vm: i.dirty_vm,
    }))
}
pub unsafe extern "C" fn sift_proj_serve_part(in_ptr: *const SiftProjServeIn) -> SiftProjPartServe {
    unsafe {
        let Some(i) = in_ptr.as_ref() else {
            return SiftProjPartServe { serve: 0, why: 1, proj_gen: 0 };
        };
        let Some(base_ref) = i.base.as_ref() else {
            return SiftProjPartServe { serve: 0, why: 1, proj_gen: 0 };
        };
        let base_r = c_part_to_derived(base_ref);
        let link_opt = i.link.as_ref();
        let _ = SIFT_PART_FLAG_ALL_VISIBLE;
        let res = ProjOverlay::serve_part(&ProjServeIn {
            base: &base_r,
            link: link_opt,
            vis: u32_to_vis(i.vis),
            part_has_pend: i.part_has_pend,
            col_delta_bloom: i.col_delta_bloom,
            proj_att_bloom: i.proj_att_bloom,
            proj_key_bloom: i.proj_key_bloom,
        });
        SiftProjPartServe { serve: serve_to_u8(res.serve), why: why_to_u8(res.why), proj_gen: res.proj_gen }
    }
}
pub unsafe fn sift_proj_spec_uses(sr: &SiftProjSpec, cr: &SiftProjColumns) -> Vec<bool> {
    let ncols = cr.n.max(0) as usize;
    let r_cols: Vec<ProjColumn> = if cr.col.is_null() {
        vec![ProjColumn::default(); ncols]
    } else {
        unsafe { sift_pg_base::guard::opt_slice(cr.col, ncols) }
            .iter()
            .map(|c| ProjColumn {
                name: String::new(),
                kind: c.kind as u8,
                scale: c.scale,
                numeric: c.numeric,
                boolean: c.boolean,
                usable: c.usable,
            })
            .collect()
    };
    let nkeys = (sr.nkeys.max(0) as usize).min(SIFT_PROJ_MAX_COLS);
    let ninc = (sr.ninclude.max(0) as usize).min(SIFT_PROJ_MAX_COLS);
    let r_spec = ProjSpec {
        keys: sr.key[..nkeys]
            .iter()
            .map(|k| ProjKey { leaf: k.leaf, desc: k.desc, nulls_first: k.nulls_first, notnull: k.notnull })
            .collect(),
        all_columns: sr.all_columns,
        include: sr.include[..ninc].to_vec(),
    };
    proj_spec_uses(&r_spec, &r_cols)
}
pub fn sift_proj_part_meets_pend(b: &SiftPartDesc, px: Option<&SiftPendDelHead>) -> bool {
    let Some(p) = px else {
        return false;
    };
    !(b.tid_max != 0 && (b.tid_max < p.tid_min || b.tid_min > p.tid_max))
}
