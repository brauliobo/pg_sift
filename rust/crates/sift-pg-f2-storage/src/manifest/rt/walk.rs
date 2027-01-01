use crate::c::CAbiHost;
use crate::f2::manifest::edit::Lock;
use crate::f2::manifest::page::Page;
use crate::f2::manifest::rel_handle;
use crate::f2::storage::l0::ops::shard_dir::walk::SlabWalk;
use crate::f2::storage::l0::rows::slab_wide_extents;
use crate::manifest::core_io::{sift_rs_block_walk_dedup, sift_rs_block_walk_lost_pool, sift_rs_block_walk_mark_pool};
use crate::manifest::core_walk_meta::{
    sift_rs_bw_read_tail, sift_rs_bw_walk_allocator, sift_rs_bw_walk_chain, sift_rs_bw_walk_journal,
    sift_rs_bw_walk_partdir, sift_rs_bw_walk_partlist,
};
use crate::manifest::fsm::rt::read_root;
use crate::manifest::mf::io::{
    SIFT_COMPAT_PACK_OWNERS, SIFT_SCOPEDIR_MAGIC, ScratchMcxtGuard, disk_tail_blk, free_opt, is_tail_backed,
};
use crate::manifest::mf::rt_owners::walk_owners_inner;
use crate::manifest::mf::rt_parts::{read_parts_vec, read_scopes_inner, tier_blocks_inner};
use crate::manifest::mf::rt_read::StructReadGuard;
use crate::manifest::mf::rt_tail::part_tail_read_inner;
use crate::manifest::pg_io::{pg_check_interrupts, rel_nblocks, sift_f2_pg_buf_page};
use crate::manifest::{CSiftExtent, CSiftPartTailView};
use core::ffi::{CStr, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_REMOTE;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_fsm::pages::FsmRootPage;
use sift_f2_fsm::slab::SlabDirectory;
use sift_f2_fsm::wire::{SIFT_FSM_POOL_SPAN, SiftFsmSlab};
use sift_f2_l0::l0_wire::L0SlabPageHeader;
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftColMetaPageData, SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_wire::page::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET, SiftPageType};
use sift_host::SiftError;
use sift_pg_base::read_page::ReadPage;
const SIFT_BLK_META: u32 = 0;
const SIFT_BLK_DIR: u32 = 1;
const SIFT_BLK_LIST: u32 = 2;
const SIFT_BLK_PART_TAIL: u32 = 3;
const SIFT_BLK_PART: u32 = 4;
const SIFT_BLK_PACKED: u32 = 5;
const SIFT_BLK_DV: u32 = 6;
const SIFT_BLK_SLAB: u32 = 7;
const SIFT_BLK_PEND: u32 = 8;
const SIFT_BLK_DELTA: u32 = 9;
const SIFT_BLK_SCOPE_DIR: u32 = 10;
use crate::f2::manifest::common::SIFT_BLK_SCOPE;
const SIFT_BLK_JRNL: u32 = 14;
const SIFT_BLK_WIDE: u32 = 15;
const SIFT_BLK_TIER: u32 = 16;
const SIFT_BLK_FSM_LIST: u32 = 17;
use crate::f2::consts::SIFT_BLK_SLAB_FREE;
const SIFT_BLK_FREE: u32 = 19;
const SIFT_BLK_POOL: u32 = 20;
use crate::f2::consts::SIFT_BLK_STRUCT_PENDING;
use crate::f2::consts::{SIFT_L0_SLAB_SHARD_DIR, SIFT_PEND_DEL_MAGIC};
use crate::f2::manifest::common::{SIFT_FSM_BLKNO, SIFT_L0_SLAB_MAGIC};
const SIFT_PEND_DEL_SHARD_DIR: u16 = 1 << 1;
use crate::abi::consts::SIFT_COL_DELTA_MAX_PAGES;
use crate::f2::consts::SIFT_SCOPEREF_HELD;
pub struct CSiftF2BlockWalk<'a> {
    rel: &'a HostRel,
    pub meta: SiftColMetaPageData,
    emit: &'a mut dyn FnMut(u32, u64, u32, u32),
    pub strict: bool,
    pub walk_free: bool,
    pub emit_pool: bool,
    pub keep_slabs: bool,
    pub why: Option<&'static CStr>,
    pub root: Page,
    pub slabs: Vec<SiftFsmSlab>,
    pool_lo: u32,
    pool_mask: u32,
    pool_seen: u32,
}
impl core::fmt::Debug for CSiftF2BlockWalk<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CSiftF2BlockWalk").field("strict", &self.strict).field("walk_free", &self.walk_free).finish()
    }
}
impl<'a> CSiftF2BlockWalk<'a> {
    pub(crate) fn new(
        rel: &'a HostRel,
        meta: SiftColMetaPageData,
        emit: &'a mut dyn FnMut(u32, u64, u32, u32),
    ) -> Self {
        Self {
            rel,
            meta,
            emit,
            strict: false,
            walk_free: false,
            emit_pool: false,
            keep_slabs: false,
            why: None,
            root: Page::zeroed(),
            slabs: Vec::new(),
            pool_lo: 0,
            pool_mask: 0,
            pool_seen: 0,
        }
    }
    fn rel(&self) -> &'a HostRel {
        self.rel
    }
}
use crate::manifest::core_f2_wrap_f2r::{
    sift_f2r_pg_am_is_derived, sift_f2r_pg_vacuum_delay_try, sift_f2r_pg_walk_delta_try, sift_f2r_pg_walk_derived_try,
    sift_f2r_pg_walk_dv_try, sift_f2r_pg_walk_open_part_try, sift_f2r_pg_walk_part_wide_try,
};
struct WalkRun<'a, 'w> {
    w: &'a mut CSiftF2BlockWalk<'w>,
    open_cx: *mut HostMemCtx,
    packed: Vec<u32>,
}
fn emit_one(w: &mut CSiftF2BlockWalk<'_>, kind: u32, generation: u64, start: u32, nblocks: u32) {
    if nblocks == 0 {
        return;
    }
    if w.pool_mask != 0 {
        unsafe { sift_rs_block_walk_mark_pool(w.pool_lo, SIFT_FSM_POOL_SPAN, start, nblocks, &mut w.pool_seen) };
    }
    (w.emit)(kind, generation, start, nblocks);
}
pub(crate) unsafe fn bw_emit_blk_inner(ctx: *mut c_void, kind: u32, generation: u64, start: u32, nblocks: u32) {
    emit_one(unsafe { &mut *ctx.cast::<CSiftF2BlockWalk<'_>>() }, kind, generation, start, nblocks);
}
unsafe extern "C" fn on_owner_cb(arg: *mut c_void, blk: u32) {
    unsafe { bw_emit_blk_inner(arg, SIFT_BLK_DIR, 0, blk, 1) };
}
unsafe fn on_derived_emit_cb(ctx: *mut c_void, kind: u32, gen_v: u64, start: u32, n: u32) {
    emit_one(unsafe { &mut *ctx.cast::<WalkRun<'_, '_>>() }.w, kind, gen_v, start, n);
}
unsafe fn on_derived_packed_cb(ctx: *mut c_void, blk: u32) {
    unsafe { &mut *ctx.cast::<WalkRun<'_, '_>>() }.packed.push(blk);
}
fn emit_extents(w: &mut CSiftF2BlockWalk<'_>, kind: u32, gen_v: u64, ext: &[CSiftExtent]) {
    for &e in ext {
        emit_one(w, kind, gen_v, e.start, e.nblocks);
    }
}
fn fail_walk(w: &mut CSiftF2BlockWalk<'_>, why: Option<&'static CStr>) -> Result<bool, SiftError> {
    if w.strict {
        let msg = why.map_or_else(|| "corrupted block walk".to_owned(), |s| s.to_string_lossy().into_owned());
        return Err(SiftError::corrupt_index(msg));
    }
    w.why = why;
    Ok(false)
}
fn walk_chain(
    w: &mut CSiftF2BlockWalk<'_>,
    kind: u32,
    head: u32,
    ptype: u16,
    magic: u32,
    verify_sum: bool,
    link_off: u32,
    flags_off: i32,
    unsupported: u16,
) -> Result<bool, SiftError> {
    let nb = rel_nblocks(w.rel())?;
    let rel = w.rel();
    let w_ptr = core::ptr::from_mut(w).cast();
    let (ok, why) = unsafe {
        let (ok, raw) = sift_rs_bw_walk_chain(
            rel,
            w_ptr,
            kind,
            head,
            nb,
            ptype,
            magic,
            verify_sum,
            link_off,
            flags_off,
            unsupported,
        )?;
        (ok, (!raw.is_null()).then(|| CStr::from_ptr(raw)))
    };
    if ok { Ok(true) } else { fail_walk(w, why) }
}
fn walk_open_part(
    run: &mut WalkRun<'_, '_>,
    kind: u32,
    d: Option<&SiftPartDesc>,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) -> Result<(), SiftError> {
    unsafe {
        let (is_packed, packed_blk, ext, n) = sift_f2r_pg_walk_open_part_try(
            run.w.rel(),
            run.open_cx,
            kind,
            d.map_or(ptr::null(), core::ptr::from_ref),
            header_blk,
            part_gen,
            part_id,
        )?;
        if is_packed {
            free_opt(ext);
            run.packed.push(packed_blk);
            return Ok(());
        }
        emit_extents(run.w, kind, part_gen, sift_pg_base::guard::opt_slice(ext, n.max(0) as usize));
        free_opt(ext);
        Ok(())
    }
}
fn walk_delta(w: &mut CSiftF2BlockWalk<'_>, a: &SiftColDeltaAnchor, part_id: u32) -> Result<bool, SiftError> {
    if a.delta_head_blkno == INVALID_BLOCK_NUMBER {
        return Ok(true);
    }
    unsafe {
        let (mut ext, mut n, mut bad) = (ptr::null_mut(), 0i32, false);
        sift_f2r_pg_walk_delta_try(w.rel(), a, part_id, &mut ext, &mut n, &mut bad)?;
        if bad {
            free_opt(ext);
            if w.strict {
                return Err(SiftError::corrupt_index(format!(
                    "The column delta chain of partition {part_id} is not what its anchor says."
                )));
            }
            return fail_walk(w, Some(c"a column delta chain is not what its anchor says"));
        }
        emit_extents(w, SIFT_BLK_DELTA, 0, sift_pg_base::guard::opt_slice(ext, n.max(0) as usize));
        free_opt(ext);
    }
    Ok(true)
}
fn walk_part(run: &mut WalkRun<'_, '_>, d: &SiftPartDesc, part_id: u32) -> Result<bool, SiftError> {
    unsafe {
        if d.col_delta_blk != INVALID_BLOCK_NUMBER {
            if d.col_delta_nblocks == 0 || d.col_delta_nblocks > SIFT_COL_DELTA_MAX_PAGES {
                return fail_walk(run.w, Some(c"a part has an invalid column delta page count"));
            }
            let mut a = SiftColDeltaAnchor::none();
            a.delta_head_blkno = d.col_delta_blk;
            a.npages = d.col_delta_nblocks as u16;
            if !walk_delta(run.w, &a, part_id)? {
                return Ok(false);
            }
        }
        if d.dv_blk != INVALID_BLOCK_NUMBER {
            let (mut ext, mut n) = (ptr::null_mut(), 0i32);
            sift_f2r_pg_walk_dv_try(run.w.rel(), d, &mut ext, &mut n)?;
            emit_extents(run.w, SIFT_BLK_DV, d.part_gen, sift_pg_base::guard::opt_slice(ext, n.max(0) as usize));
            free_opt(ext);
        }
        if (d.ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
            let (mut wext, mut wn) = (ptr::null_mut(), 0i32);
            sift_f2r_pg_walk_part_wide_try(run.w.rel(), run.open_cx, d, part_id, &mut wext, &mut wn)?;
            emit_extents(run.w, SIFT_BLK_WIDE, 0, sift_pg_base::guard::opt_slice(wext, wn.max(0) as usize));
            free_opt(wext);
            walk_open_part(run, SIFT_BLK_PART, Some(d), INVALID_BLOCK_NUMBER, d.part_gen, part_id)?;
        }
        Ok(true)
    }
}
fn walk_slab(w: &mut CSiftF2BlockWalk<'_>, e: &SiftPartitionEntry, l0_head: u32) -> Result<bool, SiftError> {
    if l0_head == INVALID_BLOCK_NUMBER {
        return Ok(true);
    }
    if l0_head >= rel_nblocks(w.rel())? {
        return fail_walk(w, Some(c"a page reference lies past the end of the file"));
    }
    let Some(is_dir) = slab_head_kind(w.rel(), l0_head)? else {
        return fail_walk(w, Some(c"a page is not what its reference says"));
    };
    if is_dir {
        let blks: Vec<u32> =
            SlabWalk::new(w.rel(), e.part_id as u32, l0_head).map(|p| Ok(p?.blk)).collect::<Result<_, SiftError>>()?;
        for blk in blks {
            emit_one(w, SIFT_BLK_SLAB, 0, blk, 1);
        }
    } else if !walk_chain(
        w,
        SIFT_BLK_SLAB,
        l0_head,
        SiftPageType::L0Slab as u16,
        SIFT_L0_SLAB_MAGIC,
        false,
        12,
        4,
        SIFT_L0_SLAB_SHARD_DIR,
    )? {
        return Ok(false);
    }
    for &extent in &unsafe { slab_wide_extents(w.rel(), e.part_id, l0_head) }? {
        emit_one(w, SIFT_BLK_WIDE, 0, extent.start, extent.nblocks);
    }
    Ok(true)
}

/// Whether the slab page at `blk` is a directory; `None` when it is no page of a slab.
fn slab_head_kind(rel: &HostRel, blk: u32) -> Result<Option<bool>, SiftError> {
    let page = ReadPage::read(rel, blk)?;
    let page = &*page;
    let half = |at: usize| u16::from_ne_bytes([page[at], page[at + 1]]);
    let (lower, upper, special) = (half(12), half(14), half(16));
    let header = L0SlabPageHeader::of(page);
    let sound = (24..=upper).contains(&lower)
        && upper <= special
        && usize::from(special) == SIFT_PAGE_SPECIAL_OFFSET
        && half(SIFT_PAGE_SPECIAL_OFFSET) == SiftPageType::L0Slab as u16
        && header.magic == SIFT_L0_SLAB_MAGIC;
    Ok(sound.then(|| header.is_dir()))
}
fn walk_partition(run: &mut WalkRun<'_, '_>, e: &SiftPartitionEntry) -> Result<bool, SiftError> {
    unsafe {
        let rel = run.w.rel();
        let nb = rel_nblocks(rel)?;
        let w_ptr = (run.w as *mut CSiftF2BlockWalk<'_>).cast();
        let (ok, why) = sift_rs_bw_walk_partlist(rel, w_ptr, SIFT_BLK_LIST, e.manifest_blk, e.part_id, e.nparts, nb)?;
        if !ok {
            return fail_walk(run.w, (!why.is_null()).then(|| CStr::from_ptr(why)));
        }
        let parts = read_parts_vec(rel, e, None, None, None, None)?.unwrap_or_default();
        for p in &parts {
            pg_check_interrupts()?;
            if !walk_part(run, p, e.part_id as u32)? {
                return Ok(false);
            }
        }
        let mut tv = CSiftPartTailView::none(false);
        if is_tail_backed(e) && disk_tail_blk(e) != INVALID_BLOCK_NUMBER {
            let tblk = disk_tail_blk(e);
            let (tv_opt, twhy) = sift_rs_bw_read_tail(rel, tblk, e.part_id as u32, nb)?;
            let Some(decoded_tv) = tv_opt else {
                return fail_walk(run.w, (!twhy.is_null()).then(|| CStr::from_ptr(twhy)));
            };
            tv = decoded_tv;
            emit_one(run.w, SIFT_BLK_PART_TAIL, 0, tblk, 1);
        } else {
            part_tail_read_inner(rel, e, &mut tv)?;
        }
        if !walk_delta(run.w, &tv.col_delta, e.part_id as u32)? {
            return Ok(false);
        }
        if !walk_slab(run.w, e, tv.l0_head)? {
            return Ok(false);
        }
        walk_chain(
            run.w,
            SIFT_BLK_PEND,
            tv.pd_head,
            SiftPageType::PendDel as u16,
            SIFT_PEND_DEL_MAGIC,
            false,
            12,
            4,
            SIFT_PEND_DEL_SHARD_DIR,
        )
    }
}
fn walk_allocator(w: &mut CSiftF2BlockWalk<'_>) -> Result<(), SiftError> {
    let root_page = read_root(w.rel(), Lock::Share)?.page().clone();
    w.root = root_page;
    let nb = rel_nblocks(w.rel())?;
    if w.keep_slabs {
        let root = FsmRootPage::decode(&w.root)?;
        let dir = SlabDirectory::load(&CAbiHost, rel_handle(w.rel()), &root, nb as usize)?;
        w.slabs = (0..dir.total_slabs()).map(|k| *dir.slab_at(&root, k)).collect();
    }
    let out = sift_rs_bw_walk_allocator(w.rel(), &w.root, nb, w.walk_free)?;
    // Set pool window before emitting allocator blocks so mark_pool tracks them in pool_seen.
    w.pool_lo = out.pool_lo;
    w.pool_mask = out.pool_mask;
    for (start, nb) in out.struct_extents {
        emit_one(w, SIFT_BLK_STRUCT_PENDING, 0, start, nb);
    }
    for blk in out.list_pages {
        emit_one(w, SIFT_BLK_FSM_LIST, 0, blk, 1);
    }
    for (start, nb) in out.free_extents {
        emit_one(w, SIFT_BLK_FREE, 0, start, nb);
    }
    for (start, nb) in out.slab_free_runs {
        emit_one(w, SIFT_BLK_SLAB_FREE, 0, start, nb);
    }
    Ok(())
}
fn walk_owners(run: &mut WalkRun<'_, '_>) -> Result<bool, SiftError> {
    unsafe {
        let rel = run.w.rel();
        let guard = StructReadGuard::lock(rel)?;
        let page = sift_f2_pg_buf_page(guard.as_ref().meta);
        run.w.meta = (*page.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>()).clone();
        walk_allocator(run.w)?;
        let (tier, ntier) = tier_blocks_inner(rel, &run.w.meta)?;
        if (run.w.meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 {
            walk_owners_inner(rel, Some(on_owner_cb), (run.w as *mut CSiftF2BlockWalk<'_>).cast())?;
        }
        if !tier.is_null() {
            for &blk in sift_pg_base::guard::opt_slice(tier, ntier.max(0) as usize) {
                emit_one(run.w, SIFT_BLK_TIER, 0, blk, 1);
            }
            free_opt(tier);
        }
        let nb = rel_nblocks(rel)?;
        let (root_blk, root_lvl) = (run.w.meta.partdir_root_blk, run.w.meta.partdir_level);
        let w_ptr = (run.w as *mut CSiftF2BlockWalk<'_>).cast();
        let (entries, dir_ok, why) = sift_rs_bw_walk_partdir(rel, w_ptr, SIFT_BLK_DIR, root_blk, root_lvl, nb)?;
        let mut ok = if dir_ok { true } else { fail_walk(run.w, (!why.is_null()).then(|| CStr::from_ptr(why)))? };
        for ent in &entries {
            if !ok {
                break;
            }
            ok = walk_partition(run, ent)?;
        }
        if ok {
            if sift_f2r_pg_am_is_derived(run.w.meta.common.am_kind) {
                let run_ptr = (run as *mut WalkRun<'_, '_>).cast();
                sift_f2r_pg_walk_derived_try(
                    rel,
                    &run.w.meta,
                    run.open_cx,
                    run_ptr,
                    on_derived_emit_cb,
                    on_derived_packed_cb,
                )?;
            } else {
                let (mut refs, mut nrefs) = (ptr::null_mut(), 0i32);
                read_scopes_inner(rel, &run.w.meta, &mut refs, &mut nrefs)?;
                let sblk = run.w.meta.scope_dir_blk;
                if sblk != INVALID_BLOCK_NUMBER
                    && !walk_chain(
                        run.w,
                        SIFT_BLK_SCOPE_DIR,
                        sblk,
                        SiftPageType::ScopeDir as u16,
                        SIFT_SCOPEDIR_MAGIC,
                        true,
                        12,
                        -1,
                        0,
                    )?
                {
                    free_opt(refs);
                    return Ok(false);
                }
                if !refs.is_null() {
                    for i in 0..nrefs as usize {
                        let r: SiftManifestScopeRef = *refs.add(i);
                        if (r.flags & SIFT_SCOPEREF_HELD) != 0 && r.header_blk != INVALID_BLOCK_NUMBER {
                            walk_open_part(run, SIFT_BLK_SCOPE, None, r.header_blk, r.meta_gen, 0)?;
                        }
                    }
                    free_opt(refs);
                }
                let nb2 = rel_nblocks(rel)?;
                let w_ptr2 = (run.w as *mut CSiftF2BlockWalk<'_>).cast();
                let (jok, jwhy) = sift_rs_bw_walk_journal(rel, w_ptr2, SIFT_BLK_JRNL, run.w.meta.jrnl_blk, nb2)?;
                ok = if jok { true } else { fail_walk(run.w, (!jwhy.is_null()).then(|| CStr::from_ptr(jwhy)))? };
            }
        }
        Ok(ok)
    }
}
pub(crate) fn walk_blocks_inner(walk: &mut CSiftF2BlockWalk<'_>) -> Result<bool, SiftError> {
    unsafe {
        let open_guard = ScratchMcxtGuard::aside(c"sift f2 block walk part")?;
        walk.why = None;
        walk.pool_seen = 0;
        walk.slabs.clear();
        emit_one(walk, SIFT_BLK_META, 0, 0, SIFT_FSM_BLKNO + 1);
        sift_f2r_pg_vacuum_delay_try()?;
        let mut run = WalkRun { w: walk, open_cx: open_guard.cx, packed: Vec::new() };
        let ok = walk_owners(&mut run)?;
        if ok {
            if !run.packed.is_empty() {
                let n = sift_rs_block_walk_dedup(run.packed.as_mut_ptr(), run.packed.len());
                for &blk in &run.packed[..n] {
                    emit_one(run.w, SIFT_BLK_PACKED, 0, blk, 1);
                }
            }
            if run.w.emit_pool && run.w.pool_mask != 0 {
                let mut blks = [0u32; SIFT_FSM_POOL_SPAN as usize];
                let mut n = 0u32;
                sift_rs_block_walk_lost_pool(
                    run.w.pool_lo,
                    run.w.pool_mask,
                    run.w.pool_seen,
                    SIFT_FSM_POOL_SPAN,
                    run.w.meta.high_water,
                    blks.as_mut_ptr(),
                    blks.len() as u32,
                    &mut n,
                )?;
                for &blk in &blks[..n as usize] {
                    (run.w.emit)(SIFT_BLK_POOL, 0, blk, 1);
                }
            }
        }
        if !ok {
            run.w.slabs.clear();
        }
        Ok(ok)
    }
}
