use crate::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaChain};
use crate::cd::dir_cov_pg::CSiftColDeltaPrune;
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{
    SIFT_CDDIR_CHAIN_MASK, SIFT_CDDIR_MAGIC, SIFT_CDDIR_VER, SIFT_CDLA_INDEXED_DIR,
    SIFT_CDPG_CHAIN_MASK,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAGIC;
use sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_VERSION;
const SIFT_CDPG_KNOWN: u16 = 0x003F;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHeadMaskInfo {
    pub has_tv_mask: bool,
    pub tv_mask: u32,
    pub has_tv_entries: bool,
    pub is_dir: bool,
    pub sum_ok: bool,
    pub used: u32,
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub anchor_npages: u32,
    pub chain_mask: u32,
}
use crate::leaf::cd_exec::cdi_fresh_entry_try as sift_r3_cdi_fresh_entry_try;
use crate::leaf::cd_exec::cdi_head_mask_read_try as sift_r3_cdi_head_mask_read_try;
use crate::leaf::cd_exec::cdi_load_map_pruned_try as sift_r3_cdi_load_map_pruned_try;
use crate::leaf::cd_exec::cdi_load_pruned_try as sift_r3_cdi_load_pruned_try;
use crate::leaf::cd_exec::cdi_part_att_bloom_try as sift_r3_cdi_part_att_bloom_try;
use crate::leaf::cd_exec::cdi_plan_try as sift_r3_cdi_plan_try;
use crate::leaf::cd_exec::cdi_read_captured_try as sift_r3_cdi_read_captured_try;
use crate::leaf::cd_exec::cdi_stage_plan_try as sift_r3_cdi_stage_plan_try;
const _: () = {
    let _ = (
        SIFT_CDLA_INDEXED_DIR,
        core::mem::size_of::<CSiftColDeltaBatch>(),
        core::mem::size_of::<CSiftColDeltaAnchor>(),
        ptr::null::<c_char>(),
    );
};
pub unsafe fn sift_rs_col_delta_head_mask(
    d: *mut c_void,
    tv: *const c_void,
    mask_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut info = CHeadMaskInfo::default();
    unsafe { sift_r3_cdi_head_mask_read_try(d.cast(), tv.cast(), &mut info) }?;
    let mask = if info.has_tv_mask {
        info.tv_mask
    } else if info.has_tv_entries || !info.sum_ok {
        u32::MAX
    } else if info.is_dir {
        if info.used >= 48
            && info.magic == SIFT_CDDIR_MAGIC
            && info.version == SIFT_CDDIR_VER
            && info.count >= info.anchor_npages
            && info.flags == SIFT_CDDIR_CHAIN_MASK
        {
            info.chain_mask
        } else {
            u32::MAX
        }
    } else if info.used >= 64
        && info.magic == SIFT_COL_DELTA_MAGIC
        && info.version == SIFT_COL_DELTA_VERSION
        && info.count == info.anchor_npages
        && (info.flags & SIFT_CDPG_CHAIN_MASK) != 0
        && (info.flags & !SIFT_CDPG_KNOWN) == 0
    {
        info.chain_mask
    } else {
        u32::MAX
    };
    unsafe { *mask_out = mask };
    Ok(())
}
pub unsafe fn sift_rs_col_delta_read_captured_chain(
    rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    tv: *const c_void,
    smv: u64,
    prune: *const CSiftColDeltaPrune,
    chain: *mut CSiftColDeltaChain,
    loaded_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_cdi_read_captured_try(
            rel.cast(),
            entry.cast(),
            tv.cast(),
            smv,
            prune,
            chain,
            loaded_out,
        )
    }?;
    Ok(())
}
pub unsafe fn sift_rs_col_delta_load_chain(
    rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    smv: u64,
    chain: *mut CSiftColDeltaChain,
    loaded_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_cdi_load_pruned_try(
            rel.cast(),
            entry.cast(),
            smv,
            ptr::null(),
            chain,
            loaded_out,
        )
    }?;
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsColDeltaLoadMapPrunedArgs {
    pub rel: *mut sift_abi::HostRel,
    pub entry: *const c_void,
    pub tv: *const c_void,
    pub prune: *const CSiftColDeltaPrune,
    pub ngranules: u32,
    pub vis: *mut c_void,
    pub smv: u64,
    pub settled: *mut bool,
    pub map_out: *mut *mut c_void,
}
pub unsafe fn sift_rs_col_delta_load_map_pruned(
    SiftRsColDeltaLoadMapPrunedArgs {
        rel,
        entry,
        tv,
        prune,
        ngranules,
        vis,
        smv,
        settled,
        map_out,
    }: SiftRsColDeltaLoadMapPrunedArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_cdi_load_map_pruned_try(crate::leaf::cd_exec::CdiLoadMapPrunedTryArgs {
            r: rel.cast(),
            e: entry.cast(),
            tv: tv.cast(),
            p: prune,
            ng: ngranules,
            v: vis,
            smv,
            set: settled,
            mo: map_out,
        })
    }?;
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsColDeltaPartAttBloomArgs {
    pub rel: *mut sift_abi::HostRel,
    pub entry: *const c_void,
    pub tv: *const c_void,
    pub part: *const sift_abi::handles::SiftPart,
    pub vis: *mut c_void,
    pub ver: u64,
    pub inputs: u64,
    pub bloom_out: *mut u64,
}
pub unsafe fn sift_rs_col_delta_part_att_bloom(
    SiftRsColDeltaPartAttBloomArgs {
        rel,
        entry,
        tv,
        part,
        vis,
        ver,
        inputs,
        bloom_out,
    }: SiftRsColDeltaPartAttBloomArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_cdi_part_att_bloom_try(crate::leaf::cd_exec::CdiPartAttBloomTryArgs {
            r: rel.cast(),
            e: entry.cast(),
            tv: tv.cast(),
            part_p: part.cast(),
            v: vis.cast(),
            ver,
            inp: inputs,
            bo: bloom_out,
        })
    }?;
    Ok(())
}
pub unsafe fn sift_rs_col_delta_plan(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    loc: *const c_void,
    old: *mut c_void,
    new: *mut c_void,
    plan: *mut sift_abi::handles::Plan,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_cdi_plan_try(rel, store, loc.cast(), old.cast(), new, plan.cast()) }?;
    Ok(())
}
pub unsafe fn sift_rs_col_delta_stage_plan(
    rel: *mut sift_abi::HostRel,
    plan: *const sift_abi::handles::Plan,
    cid: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_cdi_stage_plan_try(rel, plan.cast(), cid) }?;
    Ok(())
}
pub unsafe fn sift_rs_col_delta_fresh_entry(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    out_entry: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_cdi_fresh_entry_try(rel, part_id, key_lo, out_entry) }?;
    Ok(())
}
