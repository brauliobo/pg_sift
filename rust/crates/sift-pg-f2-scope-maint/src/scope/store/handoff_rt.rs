use super::ctree_flip::{sift_rs_f2b_handoff_gen_stays, sift_rs_f2b_mpost_extract_v3};
use super::hooks_exec::{sift_rs_f2b_handoff_patch_l1_node, sift_rs_f2b_handoff_remap_l0_slices};
use super::pairs_probe::CSiftScopePartMapEntry;
use super::pg_leaf::sift_pg_invariant_fail;
use super::{
    SIFT_L1_REL_OFF, SIFT_L2_HAS_TOPK, SIFT_SCOPE_META_MAGIC, SIFT_SCOPE_SECTIONS_CAP, SIFT_SEC_FOOTER_OFF64,
    SIFT_SMETA_TOPK_WIDE,
};
use crate::cube::abi::Section;
use crate::cube::abi::{SiftMemberPostHdrC, SiftMemberPostPartC, SiftScopeSecEntryC, SiftScopeTrailerC};
use crate::cube::object::node_at;
use crate::cube::out::ScopeOut;
use crate::f2::consts::{
    SEC_SCOPE_ABSORBED, SEC_SCOPE_HDR, SEC_SCOPE_MEMBER_POSTINGS, SEC_SCOPE_PART_DIR, SEC_SCOPE_PART_OWNER,
    SIFT_MPOST_MAGIC, SIFT_MPOST_VER, SIFT_SCOPE_TOPK_CAP, SIFT_SMETA_L1_OFF64, SIFT_TOPK_COMPACT_GRANS,
};
use crate::f2::cube::abi::{
    SiftEntRouteHeaderC, SiftKeyRecC, SiftScopeAbsorbedC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC,
    SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopeNewestC, SiftTopKHeapC,
};
use crate::f2::cube::absorbed::{
    sift_rs_f2a_scope_absorbed_keep, sift_rs_f2a_scope_absorbed_read, sift_rs_f2a_scope_absorbed_write,
};
use crate::f2::cube::emit::{sift_block_end, sift_rs_f2a_put_refs};
use crate::f2::cube::heap::sift_rs_f2a_topk_write;
use crate::f2::cube::object::{sift_rs_f2a_scope_l1_base, sift_rs_f2a_scope_node_refs};
use crate::f2::cube::ring_io::sift_rs_f2a_scope_topk_write;
use crate::f2::cube::route::sift_ent_route_base_len;
use crate::f2::cube::topk::{sift_hdr_rings, sift_rs_f2a_scope_topk_get_ring};
use crate::f2::scope::common::{
    SEC_SCOPE_ENT_ROUTE, SEC_SCOPE_L0_SLICE, SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_TOPK, SIFT_ENT_ROUTE_HAS_PARTS,
    SIFT_SCOPE_L1_CAP,
};
/// Exact C ABI mirror of `SiftScopeHandoffPlan` (4584 bytes).
pub(crate) use crate::f2::scope::store::handoff_exec_rt::CScopeHandoffPlan;
use crate::scope::store::dims::lin_rt::sift_pg_mpost_build_layout;
use crate::scope::store::lineage::remap::CSiftScopeGenSwap;
use crate::scope::store::lineage::rewrite::{sift_rs_f2b_handoff_rewrite_ent_route, sift_rs_f2b_handoff_rewrite_mpost};
use crate::scope::store::types::{CGenMap, CScopePartMapEntry, sift_pg_gen_map_init, sift_pg_gen_map_put};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_f2_cube::section::outside;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
const _: () = {
    assert!(size_of::<CScopeHandoffPlan>() == 4584);
    assert!(offset_of!(CScopeHandoffPlan, v3_part_dir) == 72);
    assert!(offset_of!(CScopeHandoffPlan, new_parts) == 96);
    assert!(offset_of!(CScopeHandoffPlan, gen_swaps) == 120);
    assert!(offset_of!(CScopeHandoffPlan, ngen_swaps) == 128);
    assert!(size_of::<SiftMemberPostHdrC>() == 40);
    assert!(size_of::<SiftMemberPostPartC>() == 56);
    assert!(size_of::<SiftScopeTrailerC>() == 16);
    assert!(size_of::<SiftScopeSecEntryC>() == 24);
};
/* ---- 1. lineage_handoff_rewrite hooks ---- */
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
pub(crate) fn sift_f2b_hook_ent_route_rewrite_hdr(
    out: &mut dyn ScopeOut,
    old_sec: Section<'_>,
    nmg: u64,
    bl: &mut u64,
    hp: &mut bool,
    hs: &mut u64,
) -> Result<(), sift_host::SiftError> {
    *hs = 0;
    *bl = 0;
    *hp = false;
    if old_sec.len() < size_of::<SiftEntRouteHeaderC>() as u64 {
        return Ok(());
    }
    let mut h: SiftEntRouteHeaderC = old_sec.read(0)?;
    *bl = sift_ent_route_base_len(&h);
    *hp = (h.flags & SIFT_ENT_ROUTE_HAS_PARTS) != 0;
    *hs = size_of::<SiftEntRouteHeaderC>() as u64;
    h.max_part_gen = h.max_part_gen.max(nmg);
    out.put(&h)
}
pub(super) unsafe fn copy_stream_bytes(
    out: &mut dyn ScopeOut,
    src: Section<'_>,
    mut off: u64,
    mut len: u64,
) -> Result<(), sift_host::SiftError> {
    let mut buf = vec![0u8; 32768];
    while len > 0 {
        let tk = len.min(buf.len() as u64);
        src.read_into(off, &mut buf[..tk as usize])?;
        out.append(&buf[..tk as usize])?;
        off += tk;
        len -= tk;
    }
    Ok(())
}
pub(crate) unsafe fn sift_f2b_hook_handoff_rewrite_mpost_run(
    out: &mut dyn ScopeOut,
    old_ptr: *const SiftScopeMetaC,
    plan_ptr: *const CScopeHandoffPlan,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let old = &*old_ptr.cast::<SiftScopeMetaC>();
        let plan = &*plan_ptr.cast::<CScopeHandoffPlan>();
        let mp_sec = old.member_postings.get();
        if old.member_postings.len() < size_of::<SiftMemberPostHdrC>() as u64 || plan.any_remapped {
            return copy_stream_bytes(out, mp_sec, 0, old.member_postings.len());
        }
        let h: SiftMemberPostHdrC = mp_sec.read(0)?;
        if h.magic != SIFT_MPOST_MAGIC
            || h.version != SIFT_MPOST_VER
            || h.nparts == 0
            || h.parts_off != size_of::<SiftMemberPostHdrC>() as u64
            || h.blocks_off > old.member_postings.len()
        {
            return copy_stream_bytes(out, mp_sec, 0, old.member_postings.len());
        }
        let mut np_vec = Vec::new();
        let mut pids_vec = Vec::new();
        let (np_ptr, pids_ptr) = if plan.is_v3 {
            let n = (plan.new_nparts as usize).max(1);
            np_vec.resize(n, CScopePartMapEntry::default());
            pids_vec.resize(n, 0u64);
            {
                let _ = sift_rs_f2b_mpost_extract_v3(
                    opt_slice(plan.v3_part_dir.data.cast(), (plan.v3_part_dir.len as u32) as usize),
                    plan.new_nparts,
                    opt_slice_mut(np_vec.as_mut_ptr().cast(), plan.new_nparts as usize),
                    opt_slice_mut(pids_vec.as_mut_ptr(), plan.new_nparts as usize),
                );
            }
            (np_vec.as_ptr().cast(), pids_vec.as_ptr())
        } else {
            (plan.new_parts.cast::<u8>().cast_const(), plan.owners.cast_const())
        };
        let mut pdirs = vec![SiftMemberPostPartC::default(); h.nparts as usize];
        mp_sec.read_slice(h.parts_off, &mut pdirs)?;
        for pd in &mut pdirs {
            let (mut gh, mut bg) = (0u64, 0u32);
            let ng =
                sift_pg_mpost_build_layout(pd.part_id, np_ptr.cast(), pids_ptr, plan.new_nparts, &mut gh, &mut bg)?;
            if ng == pd.ngranules {
                pd.part_gen_hash = gh;
                pd.base_granule = bg;
            }
        }
        out.put(&h)?;
        out.put_all(&pdirs)?;
        if old.member_postings.len() > h.blocks_off {
            return copy_stream_bytes(out, mp_sec, h.blocks_off, old.member_postings.len() - h.blocks_off);
        }
        Ok(())
    }
}
unsafe fn gen_stays_cb(arg: *mut c_void, gen_id: u64) -> bool {
    let p = unsafe { &*arg.cast::<CScopeHandoffPlan>() };
    unsafe { sift_rs_f2b_handoff_gen_stays(opt_slice(p.gen_swaps, p.ngen_swaps as usize), gen_id) }
}
pub(crate) unsafe fn sift_f2b_hook_handoff_build_object_run(
    old_ptr: *const SiftScopeMetaC,
    plan_ptr: *const CScopeHandoffPlan,
    summary_ptr: *const CSiftPartDesc,
    sw: &mut dyn ScopeOut,
    nh_out: *mut SiftScopeMetaHeaderC,
    nr_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let old = &*old_ptr.cast::<SiftScopeMetaC>();
        let plan = &*plan_ptr.cast::<CScopeHandoffPlan>();
        let whole = old.l0.get().whole(old.len);
        let tr: SiftScopeTrailerC = whole.read(whole.len() - size_of::<SiftScopeTrailerC>() as u64)?;
        let mut idir = [SiftScopeSecEntryC::default(); SIFT_SCOPE_SECTIONS_CAP];
        let mut odir = [SiftScopeSecEntryC::default(); SIFT_SCOPE_SECTIONS_CAP];
        whole.read_slice(tr.dir_off, idir.get_mut(..tr.nsec as usize).ok_or_else(outside)?)?;
        let mut nh = old.hdr;
        nh.nparts = plan.new_nparts;
        nh.total_granules = plan.new_total_g;
        nh.max_part_gen = plan.new_max_gen;
        if !summary_ptr.is_null() {
            let sm = &*summary_ptr.cast::<CSiftPartDesc>();
            nh.meta_epoch = if old.hdr.meta_epoch != 0 { old.hdr.meta_epoch } else { sm.part_gen };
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
            roots.resize(old.hdr.nkeys as usize, sift_pg_base::zero::FromZeros::new_zeroed());
            old.l2.get().read_slice(old.roots_off, &mut roots)?;
        }
        let mut onsec = 0usize;
        for se in idir.iter().take(tr.nsec as usize) {
            sw.pad()?;
            let s = sw.len();
            odir[onsec] = SiftScopeSecEntryC { tag: se.tag, flags: se.flags, pad: 0, off: s, len: 0 };
            let rs = match se.tag {
                SEC_SCOPE_HDR => {
                    if l1_64 {
                        nh.flags |= SIFT_SMETA_L1_OFF64;
                    } else {
                        nh.flags &= !SIFT_SMETA_L1_OFF64;
                    }
                    let r1 = sw.put(&nh);
                    if r1.is_ok() && !plan.is_v3 && plan.new_nparts > 0 {
                        sw.append(opt_slice(
                            plan.new_parts.cast(),
                            plan.new_nparts as usize * size_of::<CScopePartMapEntry>(),
                        ))
                    } else {
                        r1
                    }
                }
                SEC_SCOPE_PART_DIR if plan.is_v3 => {
                    sw.append(opt_slice(plan.v3_part_dir.data.cast(), plan.v3_part_dir.len as usize))
                }
                SEC_SCOPE_PART_OWNER => sw.put_all(opt_slice(plan.owners, plan.new_nparts as usize)),
                SEC_SCOPE_ENT_ROUTE => sift_rs_f2b_handoff_rewrite_ent_route(sw, old.ent_route.get(), plan_ptr.cast()),
                SEC_SCOPE_MEMBER_POSTINGS => sift_rs_f2b_handoff_rewrite_mpost(sw, old_ptr, plan_ptr),
                SEC_SCOPE_ABSORBED => {
                    let mut a = SiftScopeAbsorbedC::default();
                    let mut r1 = sift_rs_f2a_scope_absorbed_read((*(&raw const old.absorbed)).get(), &mut a);
                    if r1.is_ok() {
                        r1 = sift_rs_f2a_scope_absorbed_keep(&mut a, gen_stays_cb, plan_ptr as *mut _);
                    }
                    if r1.is_ok() && (a.nentries > 0 || a.seen != 0) {
                        sift_rs_f2a_scope_absorbed_write(sw, &a)
                    } else {
                        r1
                    }
                }
                SEC_SCOPE_L0_SLICE if nr => {
                    let l0_sec = old.l0.get();
                    let nb = u64::from(old.hdr.nl0_slices) * 32;
                    let to = old.slices_off + nb;
                    let mut r1 =
                        if old.slices_off > 0 { copy_stream_bytes(sw, l0_sec, 0, old.slices_off) } else { Ok(()) };
                    if r1.is_ok() && old.hdr.nl0_slices > 0 {
                        let mut sb = vec![0u8; nb as usize];
                        r1 = l0_sec.read_into(old.slices_off, &mut sb);
                        if r1.is_ok() {
                            sift_rs_f2b_handoff_remap_l0_slices(
                                opt_slice_mut(sb.as_mut_ptr(), (old.hdr.nl0_slices as usize) * 32),
                                opt_slice(plan.remap, (old.hdr.total_granules as u32) as usize),
                            );
                            r1 = sw.append(&sb);
                        }
                    }
                    if r1.is_ok() && to < old.l0.len() {
                        copy_stream_bytes(sw, l0_sec, to, old.l0.len() - to)
                    } else {
                        r1
                    }
                }
                SEC_SCOPE_L1 if nr => rewrite_l1_section(old, plan, sw, s, &mut l1_64),
                SEC_SCOPE_TOPK if nr => rewrite_topk_section(old, plan, sw, &mut roots, wn, &mut odir[onsec].flags),
                SEC_SCOPE_L2 if nr => {
                    let l2_sec = old.l2.get();
                    let rbytes = u64::from(old.hdr.nkeys) * (size_of::<SiftScopeL2RootC>() as u64);
                    let to = old.roots_off + rbytes;
                    let mut r1 =
                        if old.roots_off > 0 { copy_stream_bytes(sw, l2_sec, 0, old.roots_off) } else { Ok(()) };
                    if r1.is_ok() && !roots.is_empty() {
                        r1 = sw.put_all(&roots);
                    }
                    if r1.is_ok() && to < old.l2.len() {
                        copy_stream_bytes(sw, l2_sec, to, old.l2.len() - to)
                    } else {
                        r1
                    }
                }
                _ => copy_stream_bytes(sw, whole, se.off, se.len),
            };
            rs?;
            odir[onsec].len = sw.len() - s;
            onsec += 1;
        }
        sw.pad()?;
        let otr = SiftScopeTrailerC { magic: SIFT_SCOPE_META_MAGIC, nsec: onsec as u32, dir_off: sw.len() };
        sw.put_all(&odir[..onsec])?;
        sw.put(&otr)?;
        if !nh_out.is_null() {
            ptr::write_unaligned(nh_out.cast::<SiftScopeMetaHeaderC>(), nh);
        }
        sift_pg_base::guard::write_opt(nr_out, nr);
        Ok(())
    }
}
unsafe fn rewrite_l1_section(
    old: &SiftScopeMetaC,
    plan: &CScopeHandoffPlan,
    sw: &mut dyn ScopeOut,
    sec_start: u64,
    l1_64: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nn = old.hdr.nl1_nodes as usize;
        let mut ds: Vec<SiftScopeL1NodeC> = Vec::with_capacity(nn);
        let mut hi: Vec<u32> = vec![0u32; nn];
        *l1_64 = false;
        let l1_sec = old.l1.get();
        let mut refs = [<SiftScopeGranRefC as sift_pg_base::zero::FromZeros>::new_zeroed(); SIFT_SCOPE_L1_CAP];
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        for k in 0..nn {
            let stored = node_at(old, k as u32).and_then(|nd| Ok((nd, sift_rs_f2a_scope_l1_base(old, &nd)?)));
            let (mut nd, slo) = match stored {
                Ok(stored) => stored,
                Err(e) => {
                    status = Err(e);
                    break;
                }
            };
            let ob = if (nd.flags & SIFT_L1_REL_OFF) != 0 { 0 } else { nd.ref_off };
            let slen = (sift_block_end(&nd) - u64::from(ob)) as u32;
            let orl = nd.ref_len;
            let mut nref = 0u32;
            status = sift_rs_f2a_scope_node_refs(old, &nd, refs.as_mut_ptr(), &mut nref);
            if status.is_err() {
                break;
            }
            for rf in refs.iter_mut().take(nd.nrefs as usize) {
                rf.global_granule_idx = *plan.remap.add(rf.global_granule_idx as usize);
            }
            let mut merged = Vec::new();
            status = sift_rs_f2a_put_refs(&mut merged, refs.as_ptr(), u32::from(nd.nrefs));
            if status.is_err() {
                break;
            }
            let cur_len = merged.len();
            let tail_n = slen.saturating_sub(orl) as usize;
            if tail_n > 0 {
                merged.resize(cur_len + tail_n, 0);
                status = l1_sec.read_into(slo + u64::from(orl), &mut merged[cur_len..]);
                if status.is_err() {
                    break;
                }
            }
            status = sw.pad();
            if status.is_err() {
                break;
            }
            let sw_off = sw.len() - sec_start;
            let mut is64 = false;
            status = sift_rs_f2b_handoff_patch_l1_node(&mut nd, &mut merged, slen, orl, sw_off, &mut hi[k], &mut is64);
            if status.is_err() {
                break;
            }
            status = sw.append(&merged);
            if status.is_err() {
                break;
            }
            *l1_64 |= is64;
            ds.push(nd);
        }
        status?;
        let pl = sw.len() - sec_start;
        sw.pad()?;
        sw.put_all(&ds)?;
        if *l1_64 {
            sw.put_all(&hi)?;
        }
        let f = [nn as u32, if *l1_64 { SIFT_SEC_FOOTER_OFF64 } else { 0 }];
        sw.put(&f)?;
        sw.put(&pl)
    }
}
unsafe fn rewrite_topk_section(
    old: &SiftScopeMetaC,
    plan: &CScopeHandoffPlan,
    sw: &mut dyn ScopeOut,
    roots: &mut [SiftScopeL2RootC],
    wn: bool,
    flags_out: &mut u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nk = old.hdr.nkeys as usize;
        let nrg = sift_hdr_rings(&old.hdr);
        let mut recs: Vec<SiftKeyRecC> = (0..nk.max(1)).map(|_| sift_pg_base::zero::FromZeros::new_zeroed()).collect();
        let mut owned_bufs: Vec<Vec<u8>> = Vec::with_capacity(nk);
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        for k in 0..nk {
            recs[k].root = roots[k];
            recs[k].topk_wide = wn;
            if (roots[k].flags & SIFT_L2_HAS_TOPK) == 0 {
                owned_bufs.push(Vec::new());
                continue;
            }
            let mut copy = Vec::new();
            for r in 0..nrg {
                let mut e = [<SiftScopeNewestC as sift_pg_base::zero::FromZeros>::new_zeroed(); SIFT_SCOPE_TOPK_CAP];
                let mut ne = 0u32;
                status =
                    sift_rs_f2a_scope_topk_get_ring(&*core::ptr::from_ref(old), &roots[k], r, e.as_mut_ptr(), &mut ne);
                if status.is_err() {
                    break;
                }
                for item in e.iter_mut().take(ne as usize) {
                    item.gidx = *plan.remap.add(item.gidx as usize);
                }
                let h = SiftTopKHeapC { n: ne, e: e.as_mut_ptr(), ..Default::default() };
                let mut written = 0u32;
                status = sift_rs_f2a_topk_write(&h, wn, &mut copy, &mut written);
                if status.is_err() {
                    break;
                }
            }
            if status.is_err() {
                break;
            }
            if !copy.is_empty() {
                recs[k].topk = copy.as_mut_ptr().cast();
            }
            owned_bufs.push(copy);
        }
        status?;
        let sec_flags = sift_rs_f2a_scope_topk_write(sw, recs.as_mut_ptr(), nk as u32, nrg, wn)?;
        *flags_out = sec_flags as u16;
        for k in 0..nk {
            roots[k].topk_off = recs[k].root.topk_off;
            roots[k].reserved0 = recs[k].root.reserved0;
        }
        drop(owned_bufs);
        Ok(())
    }
}
/* ---- 2. build_fused_par helper hooks (from bottom of f2_scope_pg_dims_h.c) ---- */
pub(crate) unsafe fn sift_f2b_hook_gen_map_init_put(
    gm: *mut CGenMap,
    pts_ptr: *const CSiftScopePartMapEntry,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_gen_map_init(gm, n.max(1)) }?;
    let pts = pts_ptr.cast::<CScopePartMapEntry>();
    for i in 0..n {
        let g = unsafe { (*pts.add(i as usize)).part_gen };
        if g != 0 {
            unsafe { sift_pg_gen_map_put(gm, g, i) };
        }
    }
    Ok(())
}
pub(crate) unsafe fn sift_f2b_hook_fuse_part_missing_inv(_pg: u64, _ng: u32) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_invariant_fail(c"scope fused build: part missing from manifest".as_ptr()) }
}
