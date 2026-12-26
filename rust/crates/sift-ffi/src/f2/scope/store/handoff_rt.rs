//! Pure-Rust lineage handoff object rewrite and fused part-map hooks
//! (replaces part 2 of `src/host_pg/f2_scope_pg_dims_h.c`).

use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_free;
use crate::f2::cube::abi::{
    SiftEntRouteHeaderC, SiftKeyRecC, SiftScopeAbsorbedC, SiftScopeGranRefC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopeNewestC,
    SiftScopePartMapEntryC, SiftTopKHeapC, StringInfoDataC, sift_f2a_scope_node_at,
    sift_f2a_scope_part_at,
};
use crate::f2::cube::absorbed::{
    sift_rs_f2a_scope_absorbed_keep, sift_rs_f2a_scope_absorbed_read,
    sift_rs_f2a_scope_absorbed_write,
};
use crate::f2::cube::emit::{sift_block_end, sift_rs_f2a_put_refs};
use crate::f2::cube::heap::sift_rs_f2a_topk_write;
use crate::f2::cube::object::{sift_rs_f2a_scope_l1_base, sift_rs_f2a_scope_node_refs};
use crate::f2::cube::ring_io::sift_rs_f2a_scope_topk_write;
use crate::f2::cube::route::sift_ent_route_base_len;
use crate::f2::cube::topk::{sift_hdr_rings, sift_rs_f2a_scope_topk_get_ring};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;

use super::chunk_cow::sift_f2b_hook_scope_write;
use super::ctree_flip::{sift_rs_f2b_handoff_gen_stays, sift_rs_f2b_mpost_extract_v3};
use super::dims_lin_rt::sift_pg_mpost_build_layout;
use super::hooks_exec::{sift_rs_f2b_handoff_patch_l1_node, sift_rs_f2b_handoff_remap_l0_slices};
use super::lineage_remap::CSiftScopeGenSwap;
use super::lineage_rewrite::{
    sift_rs_f2b_handoff_rewrite_ent_route, sift_rs_f2b_handoff_rewrite_mpost,
};
use super::pairs_probe::CSiftScopePartMapEntry;
use super::pg_leaf::{sift_f2b_hook_bytes_read, sift_pg_invariant_fail, sift_pg_stringinfo_init};
use super::store_structs::{
    CGenMap, CScopePartMapEntry, CScopeWrite, sift_pg_gen_map_init, sift_pg_gen_map_put,
};
use super::{
    CSiftScopeSection, SIFT_L1_REL_OFF, SIFT_L2_HAS_TOPK, SIFT_SCOPE_META_MAGIC,
    SIFT_SCOPE_SECTIONS_CAP, SIFT_SEC_FOOTER_OFF64, SIFT_SMETA_TOPK_WIDE,
};

const SEC_SCOPE_HDR: u16 = 1025;
use crate::f2::scope::common::SEC_SCOPE_ENT_ROUTE;
use crate::f2::scope::common::SEC_SCOPE_L0_SLICE;
use crate::f2::scope::common::SEC_SCOPE_L1;
use crate::f2::scope::common::SEC_SCOPE_L2;
use crate::f2::scope::common::SEC_SCOPE_TOPK;
const SEC_SCOPE_PART_OWNER: u16 = 0x041A;
const SEC_SCOPE_MEMBER_POSTINGS: u16 = 0x0420;
const SEC_SCOPE_PART_DIR: u16 = 0x041C;
const SEC_SCOPE_ABSORBED: u16 = 0x0423;
use crate::f2::scope::common::SIFT_ENT_ROUTE_HAS_PARTS;
const SIFT_MPOST_MAGIC: u32 = 0x534D_5031;
const SIFT_MPOST_VER: u16 = 1;
const SIFT_SMETA_L1_OFF64: u32 = 1 << 18;
const SIFT_TOPK_COMPACT_GRANS: u64 = 1 << 19;
use crate::f2::scope::common::SIFT_SCOPE_L1_CAP;
const SIFT_SCOPE_TOPK_CAP: usize = 64;

/// Exact C ABI mirror of `SiftScopeHandoffPlan` (4584 bytes).
#[repr(C)]
pub(crate) struct CScopeHandoffPlan {
    pub is_v3: bool,
    pub any_remapped: bool,
    pub _pad0: [u8; 2],
    pub new_nparts: u32,
    pub new_total_g: u64,
    pub new_max_gen: u64,
    pub _pad1: [u8; 48],
    pub v3_part_dir: StringInfoDataC,
    pub new_parts: *mut CScopePartMapEntry,
    pub owners: *mut u64,
    pub remap: *mut u32,
    pub gen_swaps: *const CSiftScopeGenSwap,
    pub ngen_swaps: u32,
    pub _pad2: [u8; 4452],
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CMemberPostHdr {
    magic: u32,
    version: u16,
    _pad0: u16,
    nparts: u32,
    _pad1: u32,
    parts_off: u64,
    blocks_off: u64,
    _tail: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CMemberPostPart {
    part_id: u64,
    part_gen_hash: u64,
    _pad0: [u8; 16],
    base_granule: u32,
    ngranules: u32,
    _tail: [u8; 16],
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CScopeTrailer {
    magic: u32,
    nsec: u32,
    dir_off: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CScopeSecEntry {
    tag: u16,
    flags: u16,
    _pad: u32,
    off: u64,
    len: u64,
}

const _: () = {
    assert!(size_of::<CScopeHandoffPlan>() == 4584);
    assert!(offset_of!(CScopeHandoffPlan, v3_part_dir) == 72);
    assert!(offset_of!(CScopeHandoffPlan, new_parts) == 96);
    assert!(offset_of!(CScopeHandoffPlan, gen_swaps) == 120);
    assert!(offset_of!(CScopeHandoffPlan, ngen_swaps) == 128);
    assert!(size_of::<CMemberPostHdr>() == 40);
    assert!(size_of::<CMemberPostPart>() == 56);
    assert!(size_of::<CScopeTrailer>() == 16);
    assert!(size_of::<CScopeSecEntry>() == 24);
};

/* ---- 1. lineage_handoff_rewrite hooks ---- */

pub(crate) unsafe fn sift_f2b_hook_scope_write_pad(
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cur_len = unsafe { (*out.cast::<CScopeWrite>()).len };
    let pad = (8 - (cur_len & 7)) & 7;
    if pad == 0 {
        return SiftStatus::Ok;
    }
    let zero = 0u64;
    unsafe { sift_f2b_hook_scope_write(out, (&raw const zero).cast(), pad, err) }
}

pub(crate) unsafe fn sift_f2b_hook_handoff_plan_swaps(
    p_ptr: *const c_void,
    sw: *mut *const CSiftScopeGenSwap,
    n: *mut u32,
    mg: *mut u64,
) {
    let p = unsafe { &*p_ptr.cast::<CScopeHandoffPlan>() };
    unsafe {
        *sw = p.gen_swaps;
        *n = p.ngen_swaps;
        *mg = p.new_max_gen;
    }
}

pub(crate) unsafe fn sift_f2b_hook_ent_route_invariant(
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_invariant_fail(msg, err) }
}

pub(crate) unsafe fn sift_f2b_hook_ent_route_rewrite_hdr(
    out: *mut c_void,
    old_sec: *const CSiftScopeSection,
    nmg: u64,
    bl: *mut u64,
    hp: *mut bool,
    hs: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *hs = 0;
        *bl = 0;
        *hp = false;
    }
    if unsafe { (*old_sec).len } < size_of::<SiftEntRouteHeaderC>() as u64 {
        return SiftStatus::Ok;
    }
    let mut h: SiftEntRouteHeaderC = unsafe { core::mem::zeroed() };
    let rs = unsafe {
        sift_f2b_hook_bytes_read(
            old_sec,
            0,
            size_of::<SiftEntRouteHeaderC>() as u64,
            (&raw mut h).cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe {
        *bl = sift_ent_route_base_len(&h);
        *hp = (h.flags & SIFT_ENT_ROUTE_HAS_PARTS) != 0;
        *hs = size_of::<SiftEntRouteHeaderC>() as u64;
    }
    h.max_part_gen = h.max_part_gen.max(nmg);
    unsafe {
        sift_f2b_hook_scope_write(
            out,
            (&raw const h).cast(),
            size_of::<SiftEntRouteHeaderC>() as u64,
            err,
        )
    }
}

unsafe fn copy_stream_bytes(
    out: *mut c_void,
    src: *const CSiftScopeSection,
    mut off: u64,
    mut len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = vec![0u8; 32768];
    while len > 0 {
        let tk = len.min(buf.len() as u64);
        let rs = unsafe { sift_f2b_hook_bytes_read(src, off, tk, buf.as_mut_ptr().cast(), err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let rs = unsafe { sift_f2b_hook_scope_write(out, buf.as_ptr().cast(), tk, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        off += tk;
        len -= tk;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_handoff_rewrite_mpost_run(
    out: *mut c_void,
    old_ptr: *const c_void,
    plan_ptr: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let plan = unsafe { &*plan_ptr.cast::<CScopeHandoffPlan>() };
    let mp_sec = (&raw const old.member_postings).cast::<CSiftScopeSection>();
    if old.member_postings.len < size_of::<CMemberPostHdr>() as u64 || plan.any_remapped {
        return unsafe { copy_stream_bytes(out, mp_sec, 0, old.member_postings.len, err) };
    }
    let mut h = CMemberPostHdr::default();
    let rs = unsafe {
        sift_f2b_hook_bytes_read(
            mp_sec,
            0,
            size_of::<CMemberPostHdr>() as u64,
            (&raw mut h).cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if h.magic != SIFT_MPOST_MAGIC
        || h.version != SIFT_MPOST_VER
        || h.nparts == 0
        || h.parts_off != size_of::<CMemberPostHdr>() as u64
        || h.blocks_off > old.member_postings.len
    {
        return unsafe { copy_stream_bytes(out, mp_sec, 0, old.member_postings.len, err) };
    }
    let mut np_vec = Vec::new();
    let mut pids_vec = Vec::new();
    let (np_ptr, pids_ptr) = if plan.is_v3 {
        let n = (plan.new_nparts as usize).max(1);
        np_vec.resize(n, CScopePartMapEntry::default());
        pids_vec.resize(n, 0u64);
        unsafe {
            let _ = sift_rs_f2b_mpost_extract_v3(
                plan.v3_part_dir.data.cast(),
                plan.v3_part_dir.len as u32,
                plan.new_nparts,
                np_vec.as_mut_ptr().cast(),
                pids_vec.as_mut_ptr(),
            );
        }
        (np_vec.as_ptr().cast::<c_void>(), pids_vec.as_ptr())
    } else {
        (
            plan.new_parts.cast::<c_void>().cast_const(),
            plan.owners.cast_const(),
        )
    };
    let mut pdirs = vec![CMemberPostPart::default(); h.nparts as usize];
    let pdirs_bytes = (pdirs.len() * size_of::<CMemberPostPart>()) as u64;
    let rs = unsafe {
        sift_f2b_hook_bytes_read(
            mp_sec,
            h.parts_off,
            pdirs_bytes,
            pdirs.as_mut_ptr().cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    for pd in &mut pdirs {
        let (mut gh, mut bg, mut ng) = (0u64, 0u32, 0u32);
        let rs = unsafe {
            sift_pg_mpost_build_layout(
                pd.part_id,
                np_ptr,
                pids_ptr,
                plan.new_nparts,
                &mut gh,
                &mut bg,
                &mut ng,
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        if ng == pd.ngranules {
            pd.part_gen_hash = gh;
            pd.base_granule = bg;
        }
    }
    let rs = unsafe {
        sift_f2b_hook_scope_write(
            out,
            (&raw const h).cast(),
            size_of::<CMemberPostHdr>() as u64,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let rs = unsafe { sift_f2b_hook_scope_write(out, pdirs.as_ptr().cast(), pdirs_bytes, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if old.member_postings.len > h.blocks_off {
        return unsafe {
            copy_stream_bytes(
                out,
                mp_sec,
                h.blocks_off,
                old.member_postings.len - h.blocks_off,
                err,
            )
        };
    }
    SiftStatus::Ok
}

unsafe extern "C" fn gen_stays_cb(arg: *mut c_void, gen_id: u64) -> bool {
    let p = unsafe { &*arg.cast::<CScopeHandoffPlan>() };
    unsafe { sift_rs_f2b_handoff_gen_stays(p.gen_swaps.cast(), p.ngen_swaps, gen_id) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_handoff_build_object_run(
    old_ptr: *const c_void,
    plan_ptr: *const c_void,
    summary_ptr: *const c_void,
    sw: *mut c_void,
    nh_out: *mut c_void,
    nr_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let plan = unsafe { &*plan_ptr.cast::<CScopeHandoffPlan>() };
    let mut whole: CSiftScopeSection = unsafe { ptr::read((&raw const old.l0).cast()) };
    whole.p = if whole.p.is_null() {
        ptr::null()
    } else {
        unsafe { whole.p.sub(whole.off as usize) }
    };
    whole.off = 0;
    whole.len = old.len;
    let mut tr = CScopeTrailer::default();
    let rs = unsafe {
        sift_f2b_hook_bytes_read(
            &whole,
            whole.len - size_of::<CScopeTrailer>() as u64,
            size_of::<CScopeTrailer>() as u64,
            (&raw mut tr).cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut idir = [CScopeSecEntry::default(); SIFT_SCOPE_SECTIONS_CAP];
    let mut odir = [CScopeSecEntry::default(); SIFT_SCOPE_SECTIONS_CAP];
    let rs = unsafe {
        sift_f2b_hook_bytes_read(
            &whole,
            tr.dir_off,
            u64::from(tr.nsec) * (size_of::<CScopeSecEntry>() as u64),
            idir.as_mut_ptr().cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut nh = old.hdr;
    nh.nparts = plan.new_nparts;
    nh.total_granules = plan.new_total_g;
    nh.max_part_gen = plan.new_max_gen;
    if !summary_ptr.is_null() {
        let sm = unsafe { &*summary_ptr.cast::<CSiftPartDesc>() };
        nh.meta_epoch = if old.hdr.meta_epoch != 0 {
            old.hdr.meta_epoch
        } else {
            sm.part_gen
        };
    }
    let wo = (old.hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0;
    let wn = plan.new_total_g > SIFT_TOPK_COMPACT_GRANS;
    let nr = plan.any_remapped || wo != wn;
    if wn {
        nh.flags |= SIFT_SMETA_TOPK_WIDE;
    } else {
        nh.flags &= !SIFT_SMETA_TOPK_WIDE;
    }
    let mut l1_64 = (old.hdr.flags & SIFT_SMETA_L1_OFF64) != 0;
    let mut roots: Vec<SiftScopeL2RootC> = Vec::new();
    if nr && old.hdr.nkeys > 0 {
        roots.resize(old.hdr.nkeys as usize, unsafe { core::mem::zeroed() });
        let rs = unsafe {
            sift_f2b_hook_bytes_read(
                (&raw const old.l2).cast(),
                old.roots_off,
                (roots.len() * size_of::<SiftScopeL2RootC>()) as u64,
                roots.as_mut_ptr().cast(),
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    let mut onsec = 0usize;
    for se in idir.iter().take(tr.nsec as usize) {
        let rs = unsafe { sift_f2b_hook_scope_write_pad(sw, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let s = unsafe { (*sw.cast::<CScopeWrite>()).len };
        odir[onsec] = CScopeSecEntry {
            tag: se.tag,
            flags: se.flags,
            _pad: 0,
            off: s,
            len: 0,
        };
        let rs = match se.tag {
            SEC_SCOPE_HDR => {
                if l1_64 {
                    nh.flags |= SIFT_SMETA_L1_OFF64;
                } else {
                    nh.flags &= !SIFT_SMETA_L1_OFF64;
                }
                let r1 = unsafe {
                    sift_f2b_hook_scope_write(
                        sw,
                        (&raw const nh).cast(),
                        size_of::<SiftScopeMetaHeaderC>() as u64,
                        err,
                    )
                };
                if r1 == SiftStatus::Ok && !plan.is_v3 && plan.new_nparts > 0 {
                    unsafe {
                        sift_f2b_hook_scope_write(
                            sw,
                            plan.new_parts.cast(),
                            u64::from(plan.new_nparts) * (size_of::<CScopePartMapEntry>() as u64),
                            err,
                        )
                    }
                } else {
                    r1
                }
            }
            SEC_SCOPE_PART_DIR if plan.is_v3 => unsafe {
                sift_f2b_hook_scope_write(
                    sw,
                    plan.v3_part_dir.data.cast(),
                    plan.v3_part_dir.len as u64,
                    err,
                )
            },
            SEC_SCOPE_PART_OWNER => unsafe {
                sift_f2b_hook_scope_write(
                    sw,
                    plan.owners.cast(),
                    u64::from(plan.new_nparts) * 8,
                    err,
                )
            },
            SEC_SCOPE_ENT_ROUTE => unsafe {
                sift_rs_f2b_handoff_rewrite_ent_route(
                    sw,
                    (&raw const old.ent_route).cast(),
                    plan_ptr,
                    err,
                )
            },
            SEC_SCOPE_MEMBER_POSTINGS => unsafe {
                sift_rs_f2b_handoff_rewrite_mpost(sw, old_ptr, plan_ptr, err)
            },
            SEC_SCOPE_ABSORBED => {
                let mut a: SiftScopeAbsorbedC = unsafe { core::mem::zeroed() };
                let mut r1 = unsafe {
                    sift_rs_f2a_scope_absorbed_read((&raw const old.absorbed).cast(), &mut a, err)
                };
                if r1 == SiftStatus::Ok {
                    r1 = unsafe {
                        sift_rs_f2a_scope_absorbed_keep(
                            &mut a,
                            gen_stays_cb,
                            plan_ptr.cast_mut(),
                            err,
                        )
                    };
                }
                if r1 == SiftStatus::Ok && (a.nentries > 0 || a.seen != 0) {
                    unsafe { sift_rs_f2a_scope_absorbed_write(sw, &a, err) }
                } else {
                    r1
                }
            }
            SEC_SCOPE_L0_SLICE if nr => {
                let l0_sec = (&raw const old.l0).cast::<CSiftScopeSection>();
                let nb = u64::from(old.hdr.nl0_slices) * 32;
                let to = old.slices_off + nb;
                let mut r1 = if old.slices_off > 0 {
                    unsafe { copy_stream_bytes(sw, l0_sec, 0, old.slices_off, err) }
                } else {
                    SiftStatus::Ok
                };
                if r1 == SiftStatus::Ok && old.hdr.nl0_slices > 0 {
                    let mut sb = vec![0u8; nb as usize];
                    r1 = unsafe {
                        sift_f2b_hook_bytes_read(
                            l0_sec,
                            old.slices_off,
                            nb,
                            sb.as_mut_ptr().cast(),
                            err,
                        )
                    };
                    if r1 == SiftStatus::Ok {
                        unsafe {
                            sift_rs_f2b_handoff_remap_l0_slices(
                                sb.as_mut_ptr(),
                                old.hdr.nl0_slices,
                                plan.remap,
                                old.hdr.total_granules as u32,
                            );
                        }
                        r1 = unsafe { sift_f2b_hook_scope_write(sw, sb.as_ptr().cast(), nb, err) };
                    }
                }
                if r1 == SiftStatus::Ok && to < old.l0.len {
                    unsafe { copy_stream_bytes(sw, l0_sec, to, old.l0.len - to, err) }
                } else {
                    r1
                }
            }
            SEC_SCOPE_L1 if nr => unsafe { rewrite_l1_section(old, plan, sw, s, &mut l1_64, err) },
            SEC_SCOPE_TOPK if nr => unsafe {
                rewrite_topk_section(old, plan, sw, &mut roots, wn, &mut odir[onsec].flags, err)
            },
            SEC_SCOPE_L2 if nr => {
                let l2_sec = (&raw const old.l2).cast::<CSiftScopeSection>();
                let rbytes = u64::from(old.hdr.nkeys) * (size_of::<SiftScopeL2RootC>() as u64);
                let to = old.roots_off + rbytes;
                let mut r1 = if old.roots_off > 0 {
                    unsafe { copy_stream_bytes(sw, l2_sec, 0, old.roots_off, err) }
                } else {
                    SiftStatus::Ok
                };
                if r1 == SiftStatus::Ok && !roots.is_empty() {
                    r1 = unsafe {
                        sift_f2b_hook_scope_write(sw, roots.as_ptr().cast(), rbytes, err)
                    };
                }
                if r1 == SiftStatus::Ok && to < old.l2.len {
                    unsafe { copy_stream_bytes(sw, l2_sec, to, old.l2.len - to, err) }
                } else {
                    r1
                }
            }
            _ => unsafe { copy_stream_bytes(sw, &whole, se.off, se.len, err) },
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        odir[onsec].len = unsafe { (*sw.cast::<CScopeWrite>()).len } - s;
        onsec += 1;
    }
    let rs = unsafe { sift_f2b_hook_scope_write_pad(sw, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let otr = CScopeTrailer {
        magic: SIFT_SCOPE_META_MAGIC,
        nsec: onsec as u32,
        dir_off: unsafe { (*sw.cast::<CScopeWrite>()).len },
    };
    let rs = unsafe {
        sift_f2b_hook_scope_write(
            sw,
            odir.as_ptr().cast(),
            (onsec * size_of::<CScopeSecEntry>()) as u64,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let rs = unsafe {
        sift_f2b_hook_scope_write(
            sw,
            (&raw const otr).cast(),
            size_of::<CScopeTrailer>() as u64,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if !nh_out.is_null() {
        unsafe { ptr::write(nh_out.cast::<SiftScopeMetaHeaderC>(), nh) };
    }
    if !nr_out.is_null() {
        unsafe { *nr_out = nr };
    }
    SiftStatus::Ok
}

unsafe fn rewrite_l1_section(
    old: &SiftScopeMetaC,
    plan: &CScopeHandoffPlan,
    sw: *mut c_void,
    sec_start: u64,
    l1_64: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nn = old.hdr.nl1_nodes as usize;
    let mut ds: Vec<SiftScopeL1NodeC> = Vec::with_capacity(nn);
    let mut hi: Vec<u32> = vec![0u32; nn];
    *l1_64 = false;
    let mut blk: StringInfoDataC = unsafe { core::mem::zeroed() };
    let rs = unsafe { sift_pg_stringinfo_init((&raw mut blk).cast(), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let l1_sec = (&raw const old.l1).cast::<CSiftScopeSection>();
    let mut refs = [unsafe { core::mem::zeroed::<SiftScopeGranRefC>() }; SIFT_SCOPE_L1_CAP];
    let mut status = SiftStatus::Ok;
    for k in 0..nn {
        let mut nd: SiftScopeL1NodeC = unsafe { core::mem::zeroed() };
        status = unsafe {
            sift_f2a_scope_node_at(
                (old as *const SiftScopeMetaC).cast(),
                k as u32,
                &mut nd,
                err,
            )
        };
        if status != SiftStatus::Ok {
            break;
        }
        let mut slo = 0u64;
        status = unsafe { sift_rs_f2a_scope_l1_base(old, &nd, &mut slo, err) };
        if status != SiftStatus::Ok {
            break;
        }
        let ob = if (nd.flags & SIFT_L1_REL_OFF) != 0 {
            0
        } else {
            nd.ref_off
        };
        let slen = (unsafe { sift_block_end(&nd) } - u64::from(ob)) as u32;
        let orl = nd.ref_len;
        let mut nref = 0u32;
        status =
            unsafe { sift_rs_f2a_scope_node_refs(old, &nd, refs.as_mut_ptr(), &mut nref, err) };
        if status != SiftStatus::Ok {
            break;
        }
        for rf in refs.iter_mut().take(nd.nrefs as usize) {
            rf.global_granule_idx = unsafe { *plan.remap.add(rf.global_granule_idx as usize) };
        }
        blk.len = 0;
        status = unsafe { sift_rs_f2a_put_refs(&mut blk, refs.as_ptr(), u32::from(nd.nrefs), err) };
        if status != SiftStatus::Ok {
            break;
        }
        let cur_len = blk.len as usize;
        let tail_n = slen.saturating_sub(orl) as usize;
        let mut merged = Vec::with_capacity(cur_len + tail_n);
        if cur_len > 0 {
            merged.extend_from_slice(unsafe {
                slice::from_raw_parts(blk.data.cast::<u8>(), cur_len)
            });
        }
        if tail_n > 0 {
            merged.resize(cur_len + tail_n, 0);
            status = unsafe {
                sift_f2b_hook_bytes_read(
                    l1_sec,
                    slo + u64::from(orl),
                    tail_n as u64,
                    merged.as_mut_ptr().add(cur_len).cast(),
                    err,
                )
            };
            if status != SiftStatus::Ok {
                break;
            }
        }
        status = unsafe { sift_f2b_hook_scope_write_pad(sw, err) };
        if status != SiftStatus::Ok {
            break;
        }
        let sw_off = unsafe { (*sw.cast::<CScopeWrite>()).len } - sec_start;
        let mut is64 = false;
        status = unsafe {
            sift_rs_f2b_handoff_patch_l1_node(
                (&raw mut nd).cast(),
                merged.as_mut_ptr(),
                merged.len() as u32,
                slen,
                orl,
                sw_off,
                &mut hi[k],
                &mut is64,
                err,
            )
        };
        if status != SiftStatus::Ok {
            break;
        }
        status = unsafe {
            sift_f2b_hook_scope_write(sw, merged.as_ptr().cast(), merged.len() as u64, err)
        };
        if status != SiftStatus::Ok {
            break;
        }
        *l1_64 |= is64;
        ds.push(nd);
    }
    if !blk.data.is_null() {
        unsafe { sift_host_free(blk.data.cast()) };
    }
    if status != SiftStatus::Ok {
        return status;
    }
    let pl = unsafe { (*sw.cast::<CScopeWrite>()).len } - sec_start;
    let rs = unsafe { sift_f2b_hook_scope_write_pad(sw, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if !ds.is_empty() {
        let rs = unsafe {
            sift_f2b_hook_scope_write(
                sw,
                ds.as_ptr().cast(),
                (ds.len() * size_of::<SiftScopeL1NodeC>()) as u64,
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    if *l1_64 && !hi.is_empty() {
        let rs = unsafe {
            sift_f2b_hook_scope_write(sw, hi.as_ptr().cast(), (hi.len() * 4) as u64, err)
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    let f = [nn as u32, if *l1_64 { SIFT_SEC_FOOTER_OFF64 } else { 0 }];
    let rs = unsafe { sift_f2b_hook_scope_write(sw, f.as_ptr().cast(), 8, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe { sift_f2b_hook_scope_write(sw, (&raw const pl).cast(), 8, err) }
}

unsafe fn rewrite_topk_section(
    old: &SiftScopeMetaC,
    plan: &CScopeHandoffPlan,
    sw: *mut c_void,
    roots: &mut [SiftScopeL2RootC],
    wn: bool,
    flags_out: &mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nk = old.hdr.nkeys as usize;
    let nrg = unsafe { sift_hdr_rings(&old.hdr) };
    let mut recs: Vec<SiftKeyRecC> = vec![unsafe { core::mem::zeroed() }; nk.max(1)];
    let mut rb: StringInfoDataC = unsafe { core::mem::zeroed() };
    let rs = unsafe { sift_pg_stringinfo_init((&raw mut rb).cast(), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut owned_bufs: Vec<Vec<u8>> = Vec::with_capacity(nk);
    let mut status = SiftStatus::Ok;
    for k in 0..nk {
        recs[k].root = roots[k];
        recs[k].topk_wide = wn;
        if (roots[k].flags & SIFT_L2_HAS_TOPK) == 0 {
            owned_bufs.push(Vec::new());
            continue;
        }
        rb.len = 0;
        for r in 0..nrg {
            let mut e = [unsafe { core::mem::zeroed::<SiftScopeNewestC>() }; SIFT_SCOPE_TOPK_CAP];
            let mut ne = 0u32;
            status = unsafe {
                sift_rs_f2a_scope_topk_get_ring(
                    (old as *const SiftScopeMetaC).cast(),
                    &roots[k],
                    r,
                    e.as_mut_ptr(),
                    &mut ne,
                    err,
                )
            };
            if status != SiftStatus::Ok {
                break;
            }
            for item in e.iter_mut().take(ne as usize) {
                item.gidx = unsafe { *plan.remap.add(item.gidx as usize) };
            }
            let mut h: SiftTopKHeapC = unsafe { core::mem::zeroed() };
            h.n = ne;
            h.e = e.as_mut_ptr();
            let mut written = 0u32;
            status =
                unsafe { sift_rs_f2a_topk_write(&h, wn, (&raw mut rb).cast(), &mut written, err) };
            if status != SiftStatus::Ok {
                break;
            }
        }
        if status != SiftStatus::Ok {
            break;
        }
        let mut copy = Vec::new();
        if rb.len > 0 {
            copy.extend_from_slice(unsafe {
                slice::from_raw_parts(rb.data.cast::<u8>(), rb.len as usize)
            });
            recs[k].topk = copy.as_mut_ptr().cast();
        }
        owned_bufs.push(copy);
    }
    if !rb.data.is_null() {
        unsafe { sift_host_free(rb.data.cast()) };
    }
    if status != SiftStatus::Ok {
        return status;
    }
    let mut sec_flags = 0u32;
    let rs = unsafe {
        sift_rs_f2a_scope_topk_write(
            sw,
            recs.as_mut_ptr(),
            nk as u32,
            nrg,
            wn,
            &mut sec_flags,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    *flags_out = sec_flags as u16;
    for k in 0..nk {
        roots[k].topk_off = recs[k].root.topk_off;
        roots[k].reserved0 = recs[k].root.reserved0;
    }
    drop(owned_bufs);
    SiftStatus::Ok
}

/* ---- 2. build_fused_par helper hooks (from bottom of f2_scope_pg_dims_h.c) ---- */

pub(crate) unsafe fn sift_f2b_hook_gen_map_init_put(
    gm: *mut c_void,
    pts_ptr: *const CSiftScopePartMapEntry,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rs = unsafe { sift_pg_gen_map_init(gm.cast::<CGenMap>(), n.max(1), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let pts = pts_ptr.cast::<CScopePartMapEntry>();
    for i in 0..n {
        let g = unsafe { (*pts.add(i as usize)).part_gen };
        if g != 0 {
            unsafe { sift_pg_gen_map_put(gm.cast::<CGenMap>(), g, i) };
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_meta_nparts_part_at(m: *const c_void, np: *mut u32) {
    unsafe { *np = (*m.cast::<SiftScopeMetaC>()).hdr.nparts };
}

pub(crate) unsafe fn sift_f2b_hook_meta_part_at(
    m: *const c_void,
    j: u32,
    e: *mut CSiftScopePartMapEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2a_scope_part_at(m, j, e.cast::<SiftScopePartMapEntryC>(), err) }
}

pub(crate) unsafe fn sift_f2b_hook_fuse_part_missing_inv(
    _pg: u64,
    _ng: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_invariant_fail(
            c"scope fused build: part missing from manifest".as_ptr(),
            err,
        )
    }
}
