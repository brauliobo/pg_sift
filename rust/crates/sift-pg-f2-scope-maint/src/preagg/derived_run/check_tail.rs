use crate::f2::preagg::common::host_alloc_array;
use crate::host::UncommittedGuard;
use crate::preagg::api::abi::CPart;
use crate::preagg::derived_maint_api::tail::take_tail_room;
use crate::preagg::derived_run::*;
use core::ffi::c_void;
use sift_f2_derived::dir_codec::TailRoom;
use sift_pg_base::guard::opt_slice;
/* ---- 3. Tail & check helpers ---- */
pub(crate) unsafe fn sift_host_derived_part_blocks(
    index: Option<&sift_abi::HostRel>,
    desc: &SiftPartDesc,
    n_out: &mut c_int,
) -> *mut CSiftExtent {
    unsafe {
        let p = sift_part_open_desc(
            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
            desc,
            sift_derived_part_id(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr())),
        );
        crate::host::sift_part_blocks(p, n_out).cast()
    }
}
pub(crate) unsafe fn sift_host_derived_part_extents_cost(index: &sift_abi::HostRel, desc: &SiftPartDesc) -> u64 {
    unsafe {
        let p = &*(sift_part_open_desc(index.as_ptr(), desc, sift_derived_part_id(index.as_ptr())).cast::<CPart>());
        1 + (p.nextlist_pages() as u64) + u64::from(p.hdr().total_extents)
    }
}
pub(crate) unsafe fn sift_host_derived_part_tail_info(part: *const CPart, out: &mut CPartTailInfo) {
    unsafe {
        let p = &*part;
        let tail = CDerivedTailPart { stream: p.extents_ptr().cast(), nstream: p.hdr().total_extents, _pad: [0; 4] };
        *out = CPartTailInfo {
            part_gen: p.hdr().part_gen,
            header_blk: p.header_blk,
            total_extents: p.hdr().total_extents,
            extents_off: p.hdr().extents_off,
            inline_meta_len: p.hdr().inline_meta_len,
            stream_hi: sift_tail_stream_hi(opt_slice(tail.stream, tail.nstream as usize)),
            nextlist_pages: p.nextlist_pages(),
            extlist_pages: p.extlist_pages_ptr(),
            extents: p.extents_ptr().cast(),
            is_packed: p.is_packed,
            is_remote: !p.remote.is_null(),
            _pad: [0; 6],
        };
    }
}
#[inline]
pub(crate) fn sift_host_derived_tail_blocks_from(extents: &[CSiftExtent], cut: u32) -> u64 {
    sift_tail_blocks_from(extents, cut)
}
#[inline]
pub(crate) unsafe fn sift_host_derived_open_part_rec(
    index: Option<&sift_abi::HostRel>,
    rec: &SiftDerivedRecord,
) -> *const sift_pg_col::host::types::CSiftPart {
    unsafe {
        sift_part_open_desc(
            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
            &rec.part,
            sift_derived_part_id(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr())),
        )
    }
}
pub(crate) unsafe fn sift_host_derived_reclaimable_blocks(
    index: *mut sift_abi::HostRel,
    hw: u32,
    top: u32,
    reusable_out: &mut u64,
    has_pending_out: &mut bool,
) -> u64 {
    unsafe {
        let space: CF2Free = pod_cast(crate::host::sift_f2_inspect_free(&*index));
        *reusable_out = space.reusable_blocks;
        *has_pending_out = space.quarantine_blocks != 0 || space.struct_pending_blocks != 0;
        crate::host::sift_f2_reclaimable_blocks(&*index, hw, top)
    }
}
pub(crate) unsafe fn sift_host_derived_tail_coarse(
    index: *mut sift_abi::HostRel,
    use_blocks_as_hw: bool,
    blocks: u32,
    meta_out: *mut CColMetaPageData,
    hw_out: &mut u32,
    nblocks_out: &mut u32,
    coarse_out: &mut CTailCoarse,
) {
    unsafe {
        let mut meta = <CColMetaPageData as sift_pg_base::zero::FromZeros>::new_zeroed();
        let nblocks = if use_blocks_as_hw {
            blocks
        } else {
            sift_host_derived_rel_nblocks(index.cast::<sift_abi::HostRel>().as_ref())
        };
        let hw = if !use_blocks_as_hw {
            meta = sift_col_meta_read(index);
            meta.high_water
        } else {
            blocks
        };
        sift_pg_base::guard::write_opt(meta_out, meta);
        *hw_out = hw;
        *nblocks_out = nblocks;
        *coarse_out = pod_cast(crate::host::sift_fsm_tail_coarse(&*index, hw, nblocks));
    }
}
pub(crate) unsafe fn sift_host_derived_relocate_batch_exec(
    index: *mut sift_abi::HostRel,
    previous: &SiftDerivedLedger,
    next: &mut SiftDerivedLedger,
    parts: *const *const sift_pg_col::host::types::CSiftPart,
    nparts: c_int,
    cut: u32,
    to: *const CSiftExtent,
    nto: c_int,
    guard: &mut UncommittedGuard,
) {
    unsafe {
        let np = nparts.max(0) as usize;
        let moves = if np > 0 { host_alloc_array::<CPartMove>(np, true) } else { ptr::null_mut() };
        let mut room = TailRoom::new(opt_slice(to, nto.max(0) as usize));
        let parts_s = sift_pg_base::guard::opt_slice(parts, np);
        let moves_s = sift_pg_base::guard::opt_slice_mut(moves, np);
        for i in 0..np {
            let p = parts_s[i].cast::<CPart>();
            let pwant =
                sift_tail_blocks_from(opt_slice((*p).extents_ptr().cast(), (*p).hdr().total_extents as usize), cut);
            let (pto, pnto) = take_tail_room(&mut room, pwant);
            let mv: CPartMove = pod_cast(crate::host::sift_part_move_tail_guarded(
                &*index,
                &*p.cast(),
                cut,
                opt_slice(pto.cast(), pnto.max(0) as usize),
                Some(&mut *(&raw mut *guard).cast()),
            ));
            moves_s[i] = mv;
            for rec in next.records.as_mut_slice() {
                if rec.link.derived_gen == (*p).hdr().part_gen {
                    rec.part.header_blk = mv.header_blk;
                }
            }
        }
        crate::preagg::derived_ledger_api::dir::sift_derived_ledger_write_below(
            index.cast::<sift_abi::HostRel>().as_ref(),
            next,
            Some(previous),
            guard,
            cut,
        );
        sift_host_derived_crash_tail_move_post_p2();
        let hz = ReadNextFullTransactionId();
        for mv in opt_slice(moves, np) {
            crate::host::sift_fsm_release(&*index, mv.freed.cast(), mv.nfreed, hz);
        }
    }
}
pub(crate) unsafe fn sift_host_derived_reclaim_pacer_defer(
    index: Option<&sift_abi::HostRel>,
    claim: *const c_void,
) -> bool {
    unsafe {
        #[repr(C)]
        struct ClaimTier {
            _head: [u8; 20],
            tier: c_int,
        }
        const _: () = assert!(core::mem::offset_of!(ClaimTier, tier) == 20);
        let tier = (*claim.cast::<ClaimTier>()).tier;
        if sift_worker_paced() && crate::host::sift_pacer_defer(tier as _, sift_host_derived_rel_oid(index)) {
            crate::host::sift_maint_skip(SKIP_OLTP_PRESSURE as _);
            return true;
        }
        false
    }
}
pub(crate) unsafe fn sift_host_derived_tail_shrink(
    index: *mut sift_abi::HostRel,
    aggressive: bool,
    standby_skipped_out: &mut bool,
    lock_skipped_out: &mut bool,
) -> u64 {
    unsafe {
        let s: CTailShrinkResult = pod_cast(crate::host::sift_fsm_tail_shrink(&*index, aggressive));
        *standby_skipped_out = s.standby_skipped;
        *lock_skipped_out = s.lock_skipped;
        s.blocks_truncated
    }
}
pub(crate) unsafe fn sift_host_derived_check_read_meta(
    index: &sift_abi::HostRel,
    guarded_out: &mut bool,
    meta_buf: *mut CColMetaPageData,
    totals_out: &mut CCheckMetaTotals,
) {
    unsafe {
        *guarded_out = sift_horizon_read_guard(index.as_ptr());
        let m = sift_col_meta_read(index.as_ptr());
        *meta_buf = m;
        *totals_out = CCheckMetaTotals {
            total_rows: m.total_rows,
            total_bytes: m.total_bytes,
            ro_compat_flags: m.ro_compat_flags,
            manifest_version: m.manifest_version,
        };
    }
}
pub(crate) unsafe fn sift_host_derived_check_close_base(
    heap: *mut sift_abi::HostRel,
    base_buf: *mut CDerivedBase,
    base_guarded: bool,
) {
    unsafe {
        let b = &*base_buf;
        sift_horizon_read_unguard(b.rel, base_guarded);
        sift_derived_base_close(base_buf.cast(), heap);
    }
}
pub(crate) unsafe fn sift_host_derived_check_part_open(
    index: Option<&sift_abi::HostRel>,
    desc: &SiftPartDesc,
    ng_out: &mut u32,
    nrows_out: &mut u64,
    has_dv_out: &mut bool,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe {
        let p = sift_part_open_desc(
            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
            desc,
            sift_derived_part_id(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr())),
        )
        .cast::<CPart>();
        *ng_out = (*p).hdr().ngranules;
        *nrows_out = (*p).hdr().nrows;
        *has_dv_out = !sift_part_section(p.cast(), sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16).is_null();
        p.cast()
    }
}
pub(crate) unsafe fn sift_host_derived_check_route_sec(
    index: &sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    data_out: &mut *const c_void,
    len_out: &mut u64,
) {
    unsafe {
        let rsec = sift_part_section(part, sift_f2_wire::tags::SiftSectionTag::SecLookupRoute as u16);
        if rsec.is_null() {
            sift_host_derived_corrupt(
                index.as_ptr(),
                c"A lookup routing directory part has no routing section.".as_ptr(),
            );
        }
        *data_out = sift_part_view_section(index.as_ptr(), part, rsec);
        *len_out = sift_part_section_length(index.as_ptr(), part, rsec);
    }
}
pub(crate) unsafe fn sift_host_derived_check_preagg_part(
    index: &sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
) {
    unsafe {
        let mut pa = sift_preagg_part_open(index.as_ptr(), part);
        let lookup = sift_derived_list_open(index.as_ptr(), part);
        if !lookup.is_null() {
            pa = (*lookup).preagg.cast();
        }
        if pa.is_null() {
            sift_host_derived_corrupt(
                index.as_ptr(),
                c"A derived preaggregate part has no aggregate section.".as_ptr(),
            );
        }
        for c in 0..(c_int::from((*pa).hdr.ncubes)) {
            for g in 0..(*pa).hdr.ngranules {
                let mut gran = CPreaggGran::default();
                sift_preagg_gran_read(index.as_ptr(), pa, c, g, &mut gran);
                sift_pg_base::guard::free_opt(gran.cells);
            }
        }
        if !lookup.is_null() {
            sift_derived_list_close(lookup);
        }
        crate::host::sift_part_dicts_verify(&*index.as_ptr(), &*part);
    }
}
pub(crate) unsafe fn sift_host_derived_check_proj_part(
    index: &sift_abi::HostRel,
    proj_layout: *const c_void,
    desc: &SiftPartDesc,
) {
    unsafe {
        let mut e: CPartEntry = sift_pg_base::zero::FromZeros::new_zeroed();
        e.part_id = u64::from(sift_derived_part_id(index.as_ptr()));
        let (mut granules, mut part_rows) = (0u64, 0u64);
        crate::host::sift_f2_check_part(
            &*index.as_ptr(),
            &*proj_layout.cast(),
            &*(&raw const e).cast(),
            &*(&raw const *desc).cast(),
            &mut granules,
            &mut part_rows,
        );
    }
}
pub(crate) unsafe fn sift_host_derived_check_scope_cow_part(
    index: &sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
) {
    unsafe {
        if sift_part_section(part, sift_f2_wire::tags::SiftSectionTag::SecScopeCowChunk as u16).is_null()
            && sift_part_section(part, sift_f2_wire::tags::SiftSectionTag::SecScopeCowEm as u16).is_null()
            && sift_part_section(part, sift_f2_wire::tags::SiftSectionTag::SecScopeCowMm as u16).is_null()
        {
            sift_host_derived_corrupt(index.as_ptr(), c"A derived scope part has no scope summary or chunk.".as_ptr());
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_check_part_blocks(part: *mut sift_pg_col::host::types::CSiftPart) {
    let mut n = 0;
    unsafe {
        let _ = crate::host::sift_part_blocks(part, &mut n);
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_check_packed_dv(
    index: &sift_abi::HostRel,
    rec: *const SiftDerivedRecord,
    part: *mut sift_pg_col::host::types::CSiftPart,
    ngranules: u32,
    nrows: u64,
    dir: *const c_void,
) {
    unsafe {
        let _ = sift_preagg_packed_dv(index.as_ptr(), rec, part, ngranules, nrows, dir.cast());
    }
}
unsafe extern "C" fn collect_base_part_cb(base: *mut c_void, entry: *const CPartEntry, arg: *mut c_void) -> bool {
    unsafe {
        let c = &*arg.cast::<CollectBaseCtx>();
        let mut np = 0;
        let parts = sift_manifest_read_parts(base.cast(), entry, &mut np);
        for pd in opt_slice(parts, np.max(0) as usize) {
            let found_s = sift_pg_base::guard::opt_slice_mut(c.found, c.ngens as usize);
            let gens_s = sift_pg_base::guard::opt_slice(c.gens, c.ngens as usize);
            let descs_s = sift_pg_base::guard::opt_slice_mut(c.descs, c.ngens as usize);
            let pids_s = sift_pg_base::guard::opt_slice_mut(c.pids, c.ngens as usize);
            for i in 0..(c.ngens as usize) {
                if !found_s[i] && gens_s[i] == pd.part_gen {
                    found_s[i] = true;
                    descs_s[i] = *pd;
                    pids_s[i] = (*entry).part_id as u32;
                    break;
                }
            }
        }
        sift_pg_base::guard::free_opt(parts);
        false
    }
}
pub(crate) unsafe fn sift_host_derived_check_collect_base_parts(
    base_rel: Option<&sift_abi::HostRel>,
    gens: *const u64,
    ngens: c_int,
    found: *mut bool,
    descs: *mut SiftPartDesc,
    pids: *mut u32,
) {
    unsafe {
        let mut ctx = CollectBaseCtx { gens, ngens, found, descs, pids };
        let _ = crate::host::sift_manifest_any_partition(
            base_rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
            (collect_base_part_cb as *const u8).cast(),
            (&raw mut ctx).cast(),
        );
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_check_base_manifest_ver(base_rel: Option<&sift_abi::HostRel>) -> u64 {
    unsafe { sift_col_meta_read(base_rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr())).manifest_version }
}
pub(crate) unsafe fn sift_host_derived_check_open_base_dir(
    base_rel: &sift_abi::HostRel,
    desc: *const SiftPartDesc,
    part_id: u32,
    ng_out: &mut u32,
    dir_out: &mut *const c_void,
) {
    unsafe {
        let bpart = sift_part_open_desc(base_rel.as_ptr(), desc, part_id).cast::<CPart>();
        *ng_out = (*bpart).hdr().ngranules;
        *dir_out = sift_part_granule_dir(base_rel.as_ptr(), bpart.cast()).cast();
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_dir_offset(dir: *const CSiftGranuleDesc, off: u32) -> *const c_void {
    unsafe { dir.add(off as usize).cast() }
}
