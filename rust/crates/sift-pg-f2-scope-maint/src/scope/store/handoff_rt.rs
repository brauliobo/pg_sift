use super::ctree_flip::{sift_rs_f2b_handoff_gen_stays, sift_rs_f2b_mpost_extract_v3};
use super::hooks_exec::{sift_rs_f2b_handoff_patch_l1_node, sift_rs_f2b_handoff_remap_l0_slices};
use super::pairs_probe::CSiftScopePartMapEntry;
use super::pg_leaf::{sift_f2b_hook_bytes_read, sift_pg_invariant_fail, sift_pg_stringinfo_init};
use super::{
    CSiftScopeSection, SIFT_L1_REL_OFF, SIFT_L2_HAS_TOPK, SIFT_SCOPE_META_MAGIC,
    SIFT_SCOPE_SECTIONS_CAP, SIFT_SEC_FOOTER_OFF64, SIFT_SMETA_TOPK_WIDE,
};
use crate::c::sift_host_free;
use crate::f2::consts::{
    SEC_SCOPE_ABSORBED, SEC_SCOPE_HDR, SEC_SCOPE_MEMBER_POSTINGS, SEC_SCOPE_PART_DIR,
    SEC_SCOPE_PART_OWNER, SIFT_MPOST_MAGIC, SIFT_MPOST_VER, SIFT_SCOPE_TOPK_CAP,
    SIFT_SMETA_L1_OFF64, SIFT_TOPK_COMPACT_GRANS,
};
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
use crate::f2::scope::common::{
    SEC_SCOPE_ENT_ROUTE, SEC_SCOPE_L0_SLICE, SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_TOPK,
    SIFT_ENT_ROUTE_HAS_PARTS, SIFT_SCOPE_L1_CAP,
};
/// Exact C ABI mirror of `SiftScopeHandoffPlan` (4584 bytes).
pub(crate) use crate::f2::scope::store::handoff_exec_rt::CScopeHandoffPlan;
use crate::scope::store::chunk::cow::sift_f2b_hook_scope_write;
use crate::scope::store::dims::lin_rt::sift_pg_mpost_build_layout;
use crate::scope::store::lineage::remap::CSiftScopeGenSwap;
use crate::scope::store::lineage::rewrite::{
    sift_rs_f2b_handoff_rewrite_ent_route, sift_rs_f2b_handoff_rewrite_mpost,
};
use crate::scope::store::types::{
    CGenMap, CScopePartMapEntry, CScopeWrite, sift_pg_gen_map_init, sift_pg_gen_map_put,
};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::{ptr, slice};
use sift_abi::SiftStatus;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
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
    out: *mut crate::cube::abi::SiftScopeWriteC,
) -> Result<(), sift_host::SiftError> {
    let cur_len = unsafe { (*out.cast::<CScopeWrite>()).len };
    let pad = (8 - (cur_len & 7)) & 7;
    if pad == 0 {
        return Ok(());
    }
    let zero = 0u64;
    unsafe { sift_f2b_hook_scope_write(out, (&raw const zero).cast(), pad) }
}
pub(crate) unsafe fn sift_f2b_hook_handoff_plan_swaps(
    p_ptr: *const CScopeHandoffPlan,
    sw: &mut *const CSiftScopeGenSwap,
    n: &mut u32,
    mg: &mut u64,
) {
    let p = unsafe { &*p_ptr };
    *sw = p.gen_swaps;
    *n = p.ngen_swaps;
    *mg = p.new_max_gen;
}
pub(crate) use super::pg_leaf::sift_pg_invariant_fail as sift_f2b_hook_ent_route_invariant;
pub(crate) unsafe fn sift_f2b_hook_ent_route_rewrite_hdr(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_sec: *const CSiftScopeSection,
    nmg: u64,
    bl: &mut u64,
    hp: &mut bool,
    hs: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *hs = 0;
        *bl = 0;
        *hp = false;
        if (*old_sec).len < size_of::<SiftEntRouteHeaderC>() as u64 {
            return Ok(());
        }
        let mut h = SiftEntRouteHeaderC::default();
        sift_f2b_hook_bytes_read(
            old_sec,
            0,
            size_of::<SiftEntRouteHeaderC>() as u64,
            (&raw mut h).cast(),
        )?;
        *bl = sift_ent_route_base_len(&h);
        *hp = (h.flags & SIFT_ENT_ROUTE_HAS_PARTS) != 0;
        *hs = size_of::<SiftEntRouteHeaderC>() as u64;
        h.max_part_gen = h.max_part_gen.max(nmg);
        sift_f2b_hook_scope_write(
            out,
            (&raw const h).cast(),
            size_of::<SiftEntRouteHeaderC>() as u64,
        )
    }
}
unsafe fn copy_stream_bytes(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    src: *const CSiftScopeSection,
    mut off: u64,
    mut len: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut buf = vec![0u8; 32768];
        while len > 0 {
            let tk = len.min(buf.len() as u64);
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_f2b_hook_bytes_read(src, off, tk, buf.as_mut_ptr().cast()),
                )
            });
            crate::try_status!(unsafe {
                crate::status_of(err, sift_f2b_hook_scope_write(out, buf.as_ptr().cast(), tk))
            });
            off += tk;
            len -= tk;
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_handoff_rewrite_mpost_run(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_ptr: *const SiftScopeMetaC,
    plan_ptr: *const CScopeHandoffPlan,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let old = &*old_ptr.cast::<SiftScopeMetaC>();
        let plan = &*plan_ptr.cast::<CScopeHandoffPlan>();
        let mp_sec = (&raw const old.member_postings).cast::<CSiftScopeSection>();
        if old.member_postings.len < size_of::<CMemberPostHdr>() as u64 || plan.any_remapped {
            return crate::status_of(
                err,
                copy_stream_bytes(out, mp_sec, 0, old.member_postings.len),
            );
        }
        let mut h = CMemberPostHdr::default();
        crate::try_status!(crate::status_of(
            err,
            sift_f2b_hook_bytes_read(
                mp_sec,
                0,
                size_of::<CMemberPostHdr>() as u64,
                (&raw mut h).cast()
            )
        ));
        if h.magic != SIFT_MPOST_MAGIC
            || h.version != SIFT_MPOST_VER
            || h.nparts == 0
            || h.parts_off != size_of::<CMemberPostHdr>() as u64
            || h.blocks_off > old.member_postings.len
        {
            return crate::status_of(
                err,
                copy_stream_bytes(out, mp_sec, 0, old.member_postings.len),
            );
        }
        let mut np_vec = Vec::new();
        let mut pids_vec = Vec::new();
        let (np_ptr, pids_ptr) = if plan.is_v3 {
            let n = (plan.new_nparts as usize).max(1);
            np_vec.resize(n, CScopePartMapEntry::default());
            pids_vec.resize(n, 0u64);
            {
                let _ = sift_rs_f2b_mpost_extract_v3(
                    opt_slice(
                        plan.v3_part_dir.data.cast(),
                        (plan.v3_part_dir.len as u32) as usize,
                    ),
                    plan.new_nparts,
                    opt_slice_mut(np_vec.as_mut_ptr().cast(), plan.new_nparts as usize),
                    opt_slice_mut(pids_vec.as_mut_ptr(), plan.new_nparts as usize),
                );
            }
            (np_vec.as_ptr().cast(), pids_vec.as_ptr())
        } else {
            (
                plan.new_parts.cast::<u8>().cast_const(),
                plan.owners.cast_const(),
            )
        };
        let mut pdirs = vec![CMemberPostPart::default(); h.nparts as usize];
        let pdirs_bytes = (pdirs.len() * size_of::<CMemberPostPart>()) as u64;
        crate::try_status!(crate::status_of(
            err,
            sift_f2b_hook_bytes_read(mp_sec, h.parts_off, pdirs_bytes, pdirs.as_mut_ptr().cast())
        ));
        for pd in &mut pdirs {
            let (mut gh, mut bg, mut ng) = (0u64, 0u32, 0u32);
            crate::try_status!(crate::status_of(
                err,
                sift_pg_mpost_build_layout(
                    pd.part_id,
                    np_ptr.cast(),
                    pids_ptr,
                    plan.new_nparts,
                    &mut gh,
                    &mut bg,
                    &mut ng
                )
            ));
            if ng == pd.ngranules {
                pd.part_gen_hash = gh;
                pd.base_granule = bg;
            }
        }
        crate::try_status!(crate::status_of(
            err,
            sift_f2b_hook_scope_write(
                out,
                (&raw const h).cast(),
                size_of::<CMemberPostHdr>() as u64
            )
        ));
        crate::try_status!(crate::status_of(
            err,
            sift_f2b_hook_scope_write(out, pdirs.as_ptr().cast(), pdirs_bytes)
        ));
        if old.member_postings.len > h.blocks_off {
            return crate::status_of(
                err,
                copy_stream_bytes(
                    out,
                    mp_sec,
                    h.blocks_off,
                    old.member_postings.len - h.blocks_off,
                ),
            );
        }
        SiftStatus::Ok
    })
}
unsafe fn gen_stays_cb(arg: *mut c_void, gen_id: u64) -> bool {
    let p = unsafe { &*arg.cast::<CScopeHandoffPlan>() };
    unsafe { sift_rs_f2b_handoff_gen_stays(opt_slice(p.gen_swaps, p.ngen_swaps as usize), gen_id) }
}
pub(crate) unsafe fn sift_f2b_hook_handoff_build_object_run(
    old_ptr: *const SiftScopeMetaC,
    plan_ptr: *const CScopeHandoffPlan,
    summary_ptr: *const CSiftPartDesc,
    sw: *mut crate::cube::abi::SiftScopeWriteC,
    nh_out: *mut SiftScopeMetaHeaderC,
    nr_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let old = &*old_ptr.cast::<SiftScopeMetaC>();
        let plan = &*plan_ptr.cast::<CScopeHandoffPlan>();
        let mut whole: CSiftScopeSection = ptr::read((&raw const old.l0).cast());
        whole.p = if whole.p.is_null() {
            ptr::null()
        } else {
            whole.p.sub(whole.off as usize)
        };
        whole.off = 0;
        whole.len = old.len;
        let mut tr = CScopeTrailer::default();
        crate::try_status!(crate::status_of(
            err,
            sift_f2b_hook_bytes_read(
                &whole,
                whole.len - size_of::<CScopeTrailer>() as u64,
                size_of::<CScopeTrailer>() as u64,
                (&raw mut tr).cast()
            )
        ));
        let mut idir = [CScopeSecEntry::default(); SIFT_SCOPE_SECTIONS_CAP];
        let mut odir = [CScopeSecEntry::default(); SIFT_SCOPE_SECTIONS_CAP];
        crate::try_status!(crate::status_of(
            err,
            sift_f2b_hook_bytes_read(
                &whole,
                tr.dir_off,
                u64::from(tr.nsec) * (size_of::<CScopeSecEntry>() as u64),
                idir.as_mut_ptr().cast()
            )
        ));
        let mut nh = old.hdr;
        nh.nparts = plan.new_nparts;
        nh.total_granules = plan.new_total_g;
        nh.max_part_gen = plan.new_max_gen;
        if !summary_ptr.is_null() {
            let sm = &*summary_ptr.cast::<CSiftPartDesc>();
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
            roots.resize(old.hdr.nkeys as usize, core::mem::zeroed());
            crate::try_status!(crate::status_of(
                err,
                sift_f2b_hook_bytes_read(
                    (&raw const old.l2).cast(),
                    old.roots_off,
                    (roots.len() * size_of::<SiftScopeL2RootC>()) as u64,
                    roots.as_mut_ptr().cast()
                )
            ));
        }
        let mut onsec = 0usize;
        for se in idir.iter().take(tr.nsec as usize) {
            crate::try_status!(crate::status_of(err, sift_f2b_hook_scope_write_pad(sw)));
            let s = (*sw.cast::<CScopeWrite>()).len;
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
                    let r1 = crate::status_of(
                        err,
                        sift_f2b_hook_scope_write(
                            sw,
                            (&raw const nh).cast(),
                            size_of::<SiftScopeMetaHeaderC>() as u64,
                        ),
                    );
                    if r1 == SiftStatus::Ok && !plan.is_v3 && plan.new_nparts > 0 {
                        crate::status_of(
                            err,
                            sift_f2b_hook_scope_write(
                                sw,
                                plan.new_parts.cast(),
                                u64::from(plan.new_nparts)
                                    * (size_of::<CScopePartMapEntry>() as u64),
                            ),
                        )
                    } else {
                        r1
                    }
                }
                SEC_SCOPE_PART_DIR if plan.is_v3 => crate::status_of(
                    err,
                    sift_f2b_hook_scope_write(
                        sw,
                        plan.v3_part_dir.data.cast(),
                        plan.v3_part_dir.len as u64,
                    ),
                ),
                SEC_SCOPE_PART_OWNER => crate::status_of(
                    err,
                    sift_f2b_hook_scope_write(
                        sw,
                        plan.owners.cast(),
                        u64::from(plan.new_nparts) * 8,
                    ),
                ),
                SEC_SCOPE_ENT_ROUTE => crate::guard::run_ffi(err, || {
                    sift_rs_f2b_handoff_rewrite_ent_route(
                        sw,
                        (&raw const old.ent_route).cast(),
                        plan_ptr.cast(),
                    )
                }),
                SEC_SCOPE_MEMBER_POSTINGS => crate::status_of(
                    err,
                    sift_rs_f2b_handoff_rewrite_mpost(sw, old_ptr, plan_ptr),
                ),
                SEC_SCOPE_ABSORBED => {
                    let mut a = SiftScopeAbsorbedC::default();
                    let mut r1 = crate::status_of(
                        err,
                        sift_rs_f2a_scope_absorbed_read((&raw const old.absorbed), &mut a),
                    );
                    if r1 == SiftStatus::Ok {
                        r1 = crate::status_of(
                            err,
                            sift_rs_f2a_scope_absorbed_keep(
                                &mut a,
                                gen_stays_cb,
                                plan_ptr.cast_mut().cast(),
                            ),
                        );
                    }
                    if r1 == SiftStatus::Ok && (a.nentries > 0 || a.seen != 0) {
                        crate::status_of(err, sift_rs_f2a_scope_absorbed_write(sw, &a))
                    } else {
                        r1
                    }
                }
                SEC_SCOPE_L0_SLICE if nr => {
                    let l0_sec = (&raw const old.l0).cast::<CSiftScopeSection>();
                    let nb = u64::from(old.hdr.nl0_slices) * 32;
                    let to = old.slices_off + nb;
                    let mut r1 = if old.slices_off > 0 {
                        crate::status_of(err, copy_stream_bytes(sw, l0_sec, 0, old.slices_off))
                    } else {
                        SiftStatus::Ok
                    };
                    if r1 == SiftStatus::Ok && old.hdr.nl0_slices > 0 {
                        let mut sb = vec![0u8; nb as usize];
                        r1 = crate::status_of(
                            err,
                            sift_f2b_hook_bytes_read(
                                l0_sec,
                                old.slices_off,
                                nb,
                                sb.as_mut_ptr().cast(),
                            ),
                        );
                        if r1 == SiftStatus::Ok {
                            sift_rs_f2b_handoff_remap_l0_slices(
                                opt_slice_mut(sb.as_mut_ptr(), (old.hdr.nl0_slices as usize) * 32),
                                opt_slice(plan.remap, (old.hdr.total_granules as u32) as usize),
                            );
                            r1 = crate::status_of(
                                err,
                                sift_f2b_hook_scope_write(sw, sb.as_ptr().cast(), nb),
                            );
                        }
                    }
                    if r1 == SiftStatus::Ok && to < old.l0.len {
                        crate::status_of(err, copy_stream_bytes(sw, l0_sec, to, old.l0.len - to))
                    } else {
                        r1
                    }
                }
                SEC_SCOPE_L1 if nr => {
                    crate::status_of(err, rewrite_l1_section(old, plan, sw, s, &mut l1_64))
                }
                SEC_SCOPE_TOPK if nr => crate::status_of(
                    err,
                    rewrite_topk_section(old, plan, sw, &mut roots, wn, &mut odir[onsec].flags),
                ),
                SEC_SCOPE_L2 if nr => {
                    let l2_sec = (&raw const old.l2).cast::<CSiftScopeSection>();
                    let rbytes = u64::from(old.hdr.nkeys) * (size_of::<SiftScopeL2RootC>() as u64);
                    let to = old.roots_off + rbytes;
                    let mut r1 = if old.roots_off > 0 {
                        crate::status_of(err, copy_stream_bytes(sw, l2_sec, 0, old.roots_off))
                    } else {
                        SiftStatus::Ok
                    };
                    if r1 == SiftStatus::Ok && !roots.is_empty() {
                        r1 = crate::status_of(
                            err,
                            sift_f2b_hook_scope_write(sw, roots.as_ptr().cast(), rbytes),
                        );
                    }
                    if r1 == SiftStatus::Ok && to < old.l2.len {
                        crate::status_of(err, copy_stream_bytes(sw, l2_sec, to, old.l2.len - to))
                    } else {
                        r1
                    }
                }
                _ => crate::status_of(err, copy_stream_bytes(sw, &whole, se.off, se.len)),
            };
            sift_pg_base::try_status!(rs);
            odir[onsec].len = (*sw.cast::<CScopeWrite>()).len - s;
            onsec += 1;
        }
        crate::try_status!(crate::status_of(err, sift_f2b_hook_scope_write_pad(sw)));
        let otr = CScopeTrailer {
            magic: SIFT_SCOPE_META_MAGIC,
            nsec: onsec as u32,
            dir_off: (*sw.cast::<CScopeWrite>()).len,
        };
        crate::try_status!(crate::status_of(
            err,
            sift_f2b_hook_scope_write(
                sw,
                odir.as_ptr().cast(),
                (onsec * size_of::<CScopeSecEntry>()) as u64
            )
        ));
        crate::try_status!(crate::status_of(
            err,
            sift_f2b_hook_scope_write(
                sw,
                (&raw const otr).cast(),
                size_of::<CScopeTrailer>() as u64
            )
        ));
        if !nh_out.is_null() {
            ptr::write(nh_out.cast::<SiftScopeMetaHeaderC>(), nh);
        }
        sift_pg_base::guard::write_opt(nr_out, nr);
        SiftStatus::Ok
    })
}
unsafe fn rewrite_l1_section(
    old: &SiftScopeMetaC,
    plan: &CScopeHandoffPlan,
    sw: *mut crate::cube::abi::SiftScopeWriteC,
    sec_start: u64,
    l1_64: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let nn = old.hdr.nl1_nodes as usize;
        let mut ds: Vec<SiftScopeL1NodeC> = Vec::with_capacity(nn);
        let mut hi: Vec<u32> = vec![0u32; nn];
        *l1_64 = false;
        let mut blk: StringInfoDataC = core::mem::zeroed();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_stringinfo_init((&raw mut blk).cast())
        ));
        let l1_sec = (&raw const old.l1).cast::<CSiftScopeSection>();
        let mut refs = [core::mem::zeroed::<SiftScopeGranRefC>(); SIFT_SCOPE_L1_CAP];
        let mut status = SiftStatus::Ok;
        for k in 0..nn {
            let mut nd = SiftScopeL1NodeC::default();
            status = crate::status_of(
                err,
                sift_f2a_scope_node_at(core::ptr::from_ref(old), k as u32, &mut nd),
            );
            if status != SiftStatus::Ok {
                break;
            }
            let mut slo = 0u64;
            status = crate::status_of(err, sift_rs_f2a_scope_l1_base(old, &nd, &mut slo));
            if status != SiftStatus::Ok {
                break;
            }
            let ob = if (nd.flags & SIFT_L1_REL_OFF) != 0 {
                0
            } else {
                nd.ref_off
            };
            let slen = (sift_block_end(&nd) - u64::from(ob)) as u32;
            let orl = nd.ref_len;
            let mut nref = 0u32;
            status = crate::status_of(
                err,
                sift_rs_f2a_scope_node_refs(old, &nd, refs.as_mut_ptr(), &mut nref),
            );
            if status != SiftStatus::Ok {
                break;
            }
            for rf in refs.iter_mut().take(nd.nrefs as usize) {
                rf.global_granule_idx = *plan.remap.add(rf.global_granule_idx as usize);
            }
            blk.len = 0;
            status = crate::status_of(
                err,
                sift_rs_f2a_put_refs(&mut blk, refs.as_ptr(), u32::from(nd.nrefs)),
            );
            if status != SiftStatus::Ok {
                break;
            }
            let cur_len = blk.len as usize;
            let tail_n = slen.saturating_sub(orl) as usize;
            let mut merged = Vec::with_capacity(cur_len + tail_n);
            if cur_len > 0 {
                merged.extend_from_slice(slice::from_raw_parts(blk.data.cast::<u8>(), cur_len));
            }
            if tail_n > 0 {
                merged.resize(cur_len + tail_n, 0);
                status = crate::status_of(
                    err,
                    sift_f2b_hook_bytes_read(
                        l1_sec,
                        slo + u64::from(orl),
                        tail_n as u64,
                        merged.as_mut_ptr().add(cur_len).cast(),
                    ),
                );
                if status != SiftStatus::Ok {
                    break;
                }
            }
            status = crate::status_of(err, sift_f2b_hook_scope_write_pad(sw));
            if status != SiftStatus::Ok {
                break;
            }
            let sw_off = (*sw.cast::<CScopeWrite>()).len - sec_start;
            let mut is64 = false;
            status = crate::guard::run_ffi(err, || {
                sift_rs_f2b_handoff_patch_l1_node(
                    &mut nd,
                    &mut merged,
                    slen,
                    orl,
                    sw_off,
                    &mut hi[k],
                    &mut is64,
                )
            });
            if status != SiftStatus::Ok {
                break;
            }
            status = crate::status_of(
                err,
                sift_f2b_hook_scope_write(sw, merged.as_ptr().cast(), merged.len() as u64),
            );
            if status != SiftStatus::Ok {
                break;
            }
            *l1_64 |= is64;
            ds.push(nd);
        }
        if !blk.data.is_null() {
            sift_host_free(blk.data);
        }
        sift_pg_base::try_status!(status);
        let pl = (*sw.cast::<CScopeWrite>()).len - sec_start;
        crate::try_status!(crate::status_of(err, sift_f2b_hook_scope_write_pad(sw)));
        if !ds.is_empty() {
            crate::try_status!(crate::status_of(
                err,
                sift_f2b_hook_scope_write(
                    sw,
                    ds.as_ptr().cast(),
                    (ds.len() * size_of::<SiftScopeL1NodeC>()) as u64
                )
            ));
        }
        if *l1_64 && !hi.is_empty() {
            crate::try_status!(crate::status_of(
                err,
                sift_f2b_hook_scope_write(sw, hi.as_ptr().cast(), (hi.len() * 4) as u64)
            ));
        }
        let f = [nn as u32, if *l1_64 { SIFT_SEC_FOOTER_OFF64 } else { 0 }];
        crate::try_status!(crate::status_of(
            err,
            sift_f2b_hook_scope_write(sw, f.as_ptr().cast(), 8)
        ));
        crate::status_of(
            err,
            sift_f2b_hook_scope_write(sw, (&raw const pl).cast(), 8),
        )
    })
}
unsafe fn rewrite_topk_section(
    old: &SiftScopeMetaC,
    plan: &CScopeHandoffPlan,
    sw: *mut crate::cube::abi::SiftScopeWriteC,
    roots: &mut [SiftScopeL2RootC],
    wn: bool,
    flags_out: &mut u16,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let nk = old.hdr.nkeys as usize;
        let nrg = sift_hdr_rings(&old.hdr);
        let mut recs: Vec<SiftKeyRecC> = vec![core::mem::zeroed(); nk.max(1)];
        let mut rb: StringInfoDataC = core::mem::zeroed();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_stringinfo_init((&raw mut rb).cast())
        ));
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
                let mut e = [core::mem::zeroed::<SiftScopeNewestC>(); SIFT_SCOPE_TOPK_CAP];
                let mut ne = 0u32;
                status = crate::status_of(
                    err,
                    sift_rs_f2a_scope_topk_get_ring(
                        core::ptr::from_ref(old),
                        &roots[k],
                        r,
                        e.as_mut_ptr(),
                        &mut ne,
                    ),
                );
                if status != SiftStatus::Ok {
                    break;
                }
                for item in e.iter_mut().take(ne as usize) {
                    item.gidx = *plan.remap.add(item.gidx as usize);
                }
                let mut h = SiftTopKHeapC::default();
                h.n = ne;
                h.e = e.as_mut_ptr();
                let mut written = 0u32;
                status = crate::status_of(
                    err,
                    sift_rs_f2a_topk_write(&h, wn, (&raw mut rb).cast(), &mut written),
                );
                if status != SiftStatus::Ok {
                    break;
                }
            }
            if status != SiftStatus::Ok {
                break;
            }
            let mut copy = Vec::new();
            if rb.len > 0 {
                copy.extend_from_slice(slice::from_raw_parts(
                    rb.data.cast::<u8>(),
                    rb.len as usize,
                ));
                recs[k].topk = copy.as_mut_ptr().cast();
            }
            owned_bufs.push(copy);
        }
        if !rb.data.is_null() {
            sift_host_free(rb.data);
        }
        sift_pg_base::try_status!(status);
        let mut sec_flags = 0u32;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scope_topk_write(sw, recs.as_mut_ptr(), nk as u32, nrg, wn, &mut sec_flags)
        ));
        *flags_out = sec_flags as u16;
        for k in 0..nk {
            roots[k].topk_off = recs[k].root.topk_off;
            roots[k].reserved0 = recs[k].root.reserved0;
        }
        drop(owned_bufs);
        SiftStatus::Ok
    })
}
/* ---- 2. build_fused_par helper hooks (from bottom of f2_scope_pg_dims_h.c) ---- */
pub(crate) unsafe fn sift_f2b_hook_gen_map_init_put(
    gm: *mut CGenMap,
    pts_ptr: *const CSiftScopePartMapEntry,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        crate::try_status!(unsafe { crate::status_of(err, sift_pg_gen_map_init(gm, n.max(1))) });
        let pts = pts_ptr.cast::<CScopePartMapEntry>();
        for i in 0..n {
            let g = unsafe { (*pts.add(i as usize)).part_gen };
            if g != 0 {
                unsafe { sift_pg_gen_map_put(gm, g, i) };
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) fn sift_f2b_hook_meta_nparts_part_at(m: &SiftScopeMetaC, np: &mut u32) {
    *np = m.hdr.nparts;
}
pub(crate) unsafe fn sift_f2b_hook_meta_part_at(
    m: *const crate::cube::abi::SiftScopeMetaC,
    j: u32,
    e: *mut CSiftScopePartMapEntry,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2a_scope_part_at(m, j, e.cast::<SiftScopePartMapEntryC>()) }
}
pub(crate) unsafe fn sift_f2b_hook_fuse_part_missing_inv(
    _pg: u64,
    _ng: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_invariant_fail(c"scope fused build: part missing from manifest".as_ptr()) }
}
