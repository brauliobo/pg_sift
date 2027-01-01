use crate::c::CAbiHost;
use crate::f2::manifest::edit::{Lock, PgBuf, edit_index_meta};
use crate::f2::manifest::{sift_r3_mcxt_mem_allocated, try_alloc};
use crate::f2::storage::tier::build_anchor::{sift_mf_anchor_evict, sift_mf_anchor_get, sift_mf_anchor_put};
use crate::manifest::CSiftPartTailView;
use crate::manifest::aux::host_alloc_copy;
use crate::manifest::core::sift_rs_manifest_check;
#[cfg(feature = "testing")]
use crate::manifest::mf::io::sift_test_manifest_partlist_reads;
use crate::manifest::mf::io::{
    CSiftSourceCursor, CSiftSourcePage, SIFT_PART_ID_ANY, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTLIST_MAGIC,
    SIFT_PT_PARTLIST, SIFT_WALK_EAGER, free_opt, is_tail_backed, palloc_copy, read_image_inner, rel_name_str,
    sift_mf_pg_gate_try, sift_mf_pg_lease_take_gen_try, sift_mf_pg_log_scope_guarded, sift_mf_pg_phase_visit,
    sift_mf_pg_store_open_meta_try, sift_owner_stats,
};
use crate::manifest::mf::rt_read::sift_struct_read_active;
use crate::manifest::mf::state::RelListPages;
use crate::manifest::pg_io::{pg_call_res, rel_nblocks, sift_f2_pg_note_block0_x};
use crate::manifest::rel_handle;
use core::ffi::c_int;
use core::ops::ControlFlow;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::batch::SourceCursorState;
use sift_f2_manifest::partlist::decode_partlist_anchor_from_page;
use sift_f2_manifest::partlist_stream::{PartListPages, PartVisitFn, peek_partlist_head_with, visit_partlist_with};
use sift_f2_manifest::scopedir::read_scope_dir;
use sift_f2_manifest::tierdir::{find_tier, find_tier_batch, read_tier_dir};
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftColMetaPageData, SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry, SiftTierPartRef,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::xact;
use sift_pg_base::pg::{McxtOps as _, McxtRef};
const SIFT_B0_COUNTER: c_int = 0;
pub(crate) fn visit_list(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    page_budget: Option<usize>,
    visit: PartVisitFn<'_>,
) -> Result<PartListPages, SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        if entry.manifest_blk != INVALID_BLOCK_NUMBER {
            sift_test_manifest_partlist_reads += 1;
        }
        let nb = rel_nblocks(rel)?;
        let res = visit_partlist_with(entry, nb, page_budget, &mut RelListPages(rel), visit)?;
        sift_owner_stats.list_pages += res.pages_read as u64;
        sift_owner_stats.descriptors += res.descriptors_read;
        Ok(res)
    }
}
/// Visits the parts of a partition one page of the list at a time.
pub fn visit_parts(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    visit: PartVisitFn<'_>,
) -> Result<(), SiftError> {
    visit_list(rel, entry, None, visit).map(drop)
}
pub fn read_parts_vec(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    left: Option<&mut i32>,
    out_blocks: Option<&mut Vec<u32>>,
    out_pages: Option<&mut i32>,
    out_anchor: Option<&mut SiftColDeltaAnchor>,
) -> Result<Option<Vec<SiftPartDesc>>, SiftError> {
    let budget = left.as_ref().map(|l| (**l).max(0) as usize);
    let mut parts = Vec::with_capacity((entry.nparts as usize).min(4096));
    let res = visit_list(rel, entry, budget, &mut |part| {
        parts.push(*part);
        Ok(ControlFlow::Continue(()))
    })?;
    if let Some(p) = out_pages {
        *p += res.pages_read as i32;
    }
    if let Some(a) = out_anchor {
        *a = res.anchor;
    }
    if let Some(l) = left {
        *l = if res.exhausted { 0 } else { (*l).saturating_sub(res.pages_read as i32) };
    }
    if let Some(blks) = out_blocks {
        for b in res.blocks {
            blks.push(b.as_u32());
        }
    }
    Ok((!res.exhausted).then_some(parts))
}
pub unsafe extern "C" fn sift_rs_manifest_read_parts_impl(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    nparts: *mut c_int,
) -> *mut SiftPartDesc {
    unsafe {
        pg_call_res(rel.as_ref(), || {
            let ent = &*entry;
            let Some(parts) = read_parts_vec(&*rel, ent, None, None, None, None)? else {
                return Ok(ptr::null_mut());
            };
            let p = palloc_copy(&parts, true)?;
            *nparts = parts.len() as i32;
            Ok(p)
        })
    }
}
pub(crate) fn read_parts_bounded_inner(
    rel: &sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    nparts: &mut c_int,
    left: *mut c_int,
    highest: *mut u32,
) -> Result<*mut SiftPartDesc, SiftError> {
    unsafe {
        let (ent, mut blks) = (&*entry, Vec::new());
        let left_opt = left.as_mut();
        let blks_opt = if highest.is_null() { None } else { Some(&mut blks) };
        let res = read_parts_vec(rel, ent, left_opt, blks_opt, None, None)?;
        if !highest.is_null() {
            *highest = blks.into_iter().max().unwrap_or(0);
        }
        let Some(parts) = res else {
            return Ok(ptr::null_mut());
        };
        let p = palloc_copy(&parts, true)?;
        *nparts = parts.len() as i32;
        Ok(p)
    }
}
pub(crate) fn sift_manifest_anchor_forget() {
    while sift_mf_anchor_evict() {}
}
pub fn read_col_delta_inner(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
) -> Result<SiftColDeltaAnchor, SiftError> {
    if is_tail_backed(entry) {
        let mut tv = CSiftPartTailView::none(true);
        crate::manifest::mf::rt_tail::part_tail_read_inner(rel, entry, &mut tv)?;
        return Ok(tv.col_delta);
    }
    if (entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
        return Ok(SiftColDeltaAnchor::none());
    }
    let at = rel.locator();
    let loc = &raw const at;
    let mut a = SiftColDeltaAnchor::none();
    if unsafe { sift_mf_anchor_get(loc, core::ptr::from_ref(entry).cast(), (&raw mut a).cast()) } {
        return Ok(a);
    }
    sift_mf_pg_phase_visit(2);
    let mut img = [0u8; BLCKSZ];
    let (blk, mgen, pid) = (entry.manifest_blk, entry.manifest_gen, entry.part_id as u32);
    read_image_inner(rel, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, mgen, pid, &mut img)?;
    let nparts = u16::from_ne_bytes([img[SIFT_PAGE_DATA_OFFSET + 4], img[SIFT_PAGE_DATA_OFFSET + 5]]);
    unsafe {
        sift_owner_stats.list_pages += 1;
        sift_owner_stats.descriptors += u64::from(nparts);
    }
    let a = decode_partlist_anchor_from_page(&img)?;
    unsafe {
        sift_mf_anchor_put(
            loc,
            core::ptr::from_ref(entry).cast(),
            (&raw const a).cast::<crate::f2::storage::tier::build_anchor::CColDeltaAnchor>().read(),
        )?;
    }
    Ok(a)
}
pub fn sift_manifest_read_col_delta(rel: &sift_abi::HostRel, entry: &SiftPartitionEntry) -> SiftColDeltaAnchor {
    pg_call_res(Some(rel), || read_col_delta_inner(rel, entry))
}
pub fn peek_head_inner(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
) -> Result<(u16, SiftColDeltaAnchor, i32), SiftError> {
    let (depth, anchor, pages, descs) = peek_partlist_head_with(entry, &mut RelListPages(rel))?;
    unsafe {
        sift_owner_stats.list_pages += pages as u64;
        sift_owner_stats.descriptors += descs;
    }
    Ok((depth, anchor, pages as i32))
}
/* ---- ScopeDir, TierDir, Check ---- */
pub fn read_scopes_inner(
    rel: &sift_abi::HostRel,
    meta: &SiftColMetaPageData,
) -> Result<Vec<SiftManifestScopeRef>, SiftError> {
    if meta.scope_dir_blk != INVALID_BLOCK_NUMBER {
        sift_mf_pg_log_scope_guarded(sift_struct_read_active());
    }
    Ok(read_scope_dir(&CAbiHost, rel_handle(rel), meta)?.refs)
}
pub unsafe extern "C" fn sift_manifest_read_scopes(
    rel: *mut sift_abi::HostRel,
    meta: *const SiftColMetaPageData,
    nscopes: *mut c_int,
) -> *mut SiftManifestScopeRef {
    unsafe {
        pg_call_res(rel.as_ref(), || {
            let refs = read_scopes_inner(&*rel, &*meta)?;
            *nscopes = refs.len() as c_int;
            host_alloc_copy(&refs)
        })
    }
}
pub unsafe fn sift_manifest_read_tier(
    rel: &sift_abi::HostRel,
    meta: &SiftColMetaPageData,
    ntier: &mut c_int,
) -> *mut SiftTierPartRef {
    pg_call_res(Some(rel), || {
        let dir = read_tier_dir(&CAbiHost, rel_handle(rel), meta)?;
        *ntier = dir.refs.len() as c_int;
        host_alloc_copy(&dir.refs)
    })
}
pub fn sift_manifest_find_tier(
    rel: &sift_abi::HostRel,
    meta: &SiftColMetaPageData,
    part_gen: u64,
    out: Option<&mut core::mem::MaybeUninit<SiftTierPartRef>>,
    pages_read: Option<&mut core::mem::MaybeUninit<c_int>>,
) -> bool {
    pg_call_res(Some(rel), || {
        let (result, pages) = find_tier(&CAbiHost, rel_handle(rel), meta, part_gen)?;
        if let Some(p) = pages_read {
            p.write(pages as c_int);
        }
        if let (Some(tref), Some(dst)) = (result, out) {
            dst.write(tref);
        }
        Ok(result.is_some())
    })
}
pub fn sift_manifest_find_tier_batch(
    rel: &sift_abi::HostRel,
    meta: &SiftColMetaPageData,
    gens: &[u64],
    out: &mut [core::mem::MaybeUninit<SiftTierPartRef>],
    found: &mut [core::mem::MaybeUninit<bool>],
) -> c_int {
    if gens.is_empty() {
        return 0;
    }
    pg_call_res(Some(rel), || {
        let (results, _) = find_tier_batch(&CAbiHost, rel_handle(rel), meta, gens)?;
        let mut hits = 0;
        for (i, result) in results.into_iter().enumerate() {
            if let Some(flag) = found.get_mut(i) {
                flag.write(result.is_some());
            }
            if let Some(tref) = result {
                hits += 1;
                if let Some(dst) = out.get_mut(i) {
                    dst.write(tref);
                }
            }
        }
        Ok(hits)
    })
}
pub unsafe extern "C" fn sift_manifest_check(rel: *mut sift_abi::HostRel) -> u64 {
    unsafe {
        pg_call_res(rel.as_ref(), || {
            sift_mf_pg_phase_visit(12);
            sift_mf_pg_gate_try(2)?;
            if rel_nblocks(&*rel)? > 0 {
                let copy = PgBuf::read(&*rel, 0, Lock::Share)?.page().clone();
                sift_mf_pg_store_open_meta_try(&*rel, &copy)?;
            }
            let report = sift_rs_manifest_check(&*rel)?;
            if report.owner_root_visited {
                sift_mf_pg_phase_visit(13);
            }
            for _ in 0..report.owner_nodes_visited {
                sift_mf_pg_phase_visit(14);
            }
            for _ in 0..report.owner_slots_visited {
                sift_mf_pg_phase_visit(15);
            }
            Ok(report.total_parts)
        })
    }
}
/* ---- Counters (`sift_manifest_new_gen` / `new_part_id(s)`) ---- */
pub fn bump_counter_inner(rel: &sift_abi::HostRel, part_id: bool, n: u64) -> Result<u64, SiftError> {
    let buf = PgBuf::lock_meta(rel, Lock::Exclusive)?;
    let before = buf.page().index_meta();
    let first = if part_id { before.next_part_id } else { before.next_gen };
    let limit = u64::from(SIFT_PART_ID_ANY);
    if part_id && (first >= limit || n > limit - first) {
        return Err(SiftError::limit(
            format!("sift relation \"{}\": partition IDs exhausted", rel_name_str(rel)),
            "Rebuild the relation to allocate new partition IDs.",
        ));
    }
    edit_index_meta(rel, buf, |m| {
        sift_f2_pg_note_block0_x(SIFT_B0_COUNTER);
        *if part_id { &mut m.next_part_id } else { &mut m.next_gen } = first + n;
    })?;
    Ok(first)
}
pub(crate) unsafe extern "C" fn gen_chunk_cb(arg: *mut core::ffi::c_void, want: u64, got: *mut u64) -> u64 {
    unsafe { *got = want };
    pg_call_res(unsafe { arg.cast::<sift_abi::HostRel>().as_ref() }, || {
        bump_counter_inner(unsafe { &*arg.cast::<sift_abi::HostRel>() }, false, want)
    })
}
pub fn new_gen_inner(rel: &sift_abi::HostRel, n: u32) -> Result<u64, SiftError> {
    unsafe { sift_mf_pg_lease_take_gen_try(rel, n) }
}
pub unsafe extern "C" fn sift_rs_manifest_new_gen_impl(rel: *mut sift_abi::HostRel, n: u32) -> u64 {
    pg_call_res(unsafe { rel.as_ref() }, || new_gen_inner(unsafe { &*rel }, n))
}
/* ---- Streaming SourceCursor (`source.h`) ---- */
pub fn sift_source_begin(c: &mut CSiftSourceCursor, e: &SiftPartitionEntry) {
    *c = sift_pg_base::zero::FromZeros::new_zeroed();
    c.next = e.manifest_blk;
    c.generation = e.manifest_gen;
    c.chain.what = c"the list of a partition".as_ptr();
    c.chain.bound = SIFT_WALK_EAGER;
    #[cfg(feature = "testing")]
    if e.manifest_blk != INVALID_BLOCK_NUMBER {
        unsafe {
            sift_test_manifest_partlist_reads += 1;
        }
    }
}
pub unsafe fn sift_source_close(c: &mut CSiftSourceCursor) {
    unsafe { free_opt(core::mem::replace(&mut c.image, ptr::null_mut())) };
}
pub(crate) fn source_next_inner(
    rel: &sift_abi::HostRel,
    ent: &SiftPartitionEntry,
    c: &mut CSiftSourceCursor,
    p: &mut CSiftSourcePage,
) -> Result<bool, SiftError> {
    unsafe {
        sift_mf_pg_phase_visit(18);
        let had_image = !c.image.is_null();
        if !had_image {
            c.image = try_alloc(McxtRef::from_raw(xact::current_context()), BLCKSZ, false, false)?;
        }
        let depth = c.depth.max(0) as usize;
        let mut cursor = SourceCursorState {
            next: c.next,
            generation: c.generation,
            ordinal: c.ordinal,
            steps: c.chain.steps,
            reads: c.reads,
            checkpoint: c.checkpoint,
            image: if had_image {
                let mut b = Box::new([0u8; BLCKSZ]);
                b.copy_from_slice(sift_pg_base::guard::opt_slice(c.image, BLCKSZ));
                Some(b)
            } else {
                None
            },
            offset: c.offset,
            depth,
            add: c.add.max(0) as usize,
            deltas: c.deltas[..depth.min(c.deltas.len())].to_vec(),
        };
        let res = cursor.next_window(
            ent,
            u64::from(rel_nblocks(rel)?),
            |blk, page_gen| {
                let mut pg = [0u8; BLCKSZ];
                read_image_inner(
                    rel,
                    blk,
                    SIFT_PT_PARTLIST,
                    SIFT_PARTLIST_MAGIC,
                    page_gen,
                    ent.part_id as u32,
                    &mut pg,
                )?;
                let nparts = u16::from_ne_bytes([pg[SIFT_PAGE_DATA_OFFSET + 4], pg[SIFT_PAGE_DATA_OFFSET + 5]]);
                sift_owner_stats.list_pages += 1;
                sift_owner_stats.descriptors += u64::from(nparts);
                Ok(pg)
            },
            crate::manifest::check_c_interrupts,
            || sift_mf_pg_phase_visit(16),
            || sift_mf_pg_phase_visit(17),
        )?;
        c.next = cursor.next;
        c.generation = cursor.generation;
        c.ordinal = cursor.ordinal;
        c.chain.steps = cursor.steps;
        c.reads = cursor.reads;
        c.checkpoint = cursor.checkpoint;
        c.offset = cursor.offset;
        c.depth = cursor.depth as i32;
        c.add = cursor.add as i32;
        for (i, d) in cursor.deltas.iter().enumerate() {
            if i < c.deltas.len() {
                c.deltas[i] = *d;
            }
        }
        if let Some(img) = cursor.image.as_deref() {
            sift_pg_base::guard::write_slice(c.image, img);
        }
        c.peak = c.peak.max(sift_r3_mcxt_mem_allocated(McxtRef::from_raw(xact::current_context()), false));
        if cursor.image.is_none() {
            sift_source_close(c);
        }
        let Some((first, parts)) = res else {
            p.n = 0;
            return Ok(false);
        };
        p.first = first;
        p.n = parts.len() as u32;
        p.parts[..parts.len()].copy_from_slice(&parts);
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_source_next(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    cursor: *mut CSiftSourceCursor,
    page: *mut CSiftSourcePage,
) -> bool {
    pg_call_res(unsafe { rel.as_ref() }, || unsafe { source_next_inner(&*rel, &*entry, &mut *cursor, &mut *page) })
}
pub(crate) unsafe fn part_tail_commit_heads_inner(
    rel: &sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    edit: &crate::manifest::mf::io::CSiftManifestEdit,
) -> Result<(), SiftError> {
    unsafe {
        let (ent, view, e) = (&*entry, &*tv, edit);
        let other = e.ndrop != 0
            || e.nadd != 0
            || e.nupdate != 0
            || e.relist
            || e.nrelease != 0
            || e.nstruct_release != 0
            || !e.update_scopes.is_null()
            || e.relist_scopes
            || e.nset_tier != 0
            || e.ndrop_tier != 0;
        let l0 = if e.set_l0_slab { e.new_l0_slab_blk } else { view.l0_head };
        let pd = if e.set_pend_del { e.new_pend_del_blk } else { view.pd_head };
        let cd = if e.set_col_delta { e.new_col_delta } else { view.col_delta };
        let mut meta = SiftColMetaPageData::default();
        if crate::manifest::mf::io::is_tail_backed(ent) && view.tail_blk != INVALID_BLOCK_NUMBER && !other {
            { host_result!(crate::manifest::pg_io::sift_f2_pg_col_meta_read_try(rel, &mut meta)) }?;
        }
        if sift_f2_manifest::tree_tail::can_commit_heads_in_place(
            crate::manifest::mf::io::is_tail_backed(ent),
            view.tail_blk,
            view.tail_ver,
            ent.flags,
            meta.common.format_minor,
            meta.common.compat_flags,
            e.set_l0_bounds,
            other,
            l0,
            pd,
            e.set_col_delta,
            &cd,
        ) {
            crate::manifest::mf::rt_tail::update_in_place_inner(
                rel,
                ent.part_id,
                view.tail_blk,
                e.set_l0_slab,
                e.new_l0_slab_blk,
                e.new_l0_pages,
                e.new_l0_rows,
                e.set_pend_del,
                e.new_pend_del_blk,
                e.new_pend_del_pages,
                e.new_pend_del_recs,
                e.set_col_delta,
                e.set_col_delta.then_some(e.new_col_delta),
                e.set_l0_bounds,
                Some(e.new_l0_bounds),
            )?;
            if !e.committed.is_null() {
                ptr::write_volatile(e.committed, true);
            }
            crate::manifest::mf::io::sift_mf_pg_test_postwal_fault()?;
            return Ok(());
        }
        let _ = crate::manifest::mf::rt_write::manifest_commit_inner(rel, e)?;
        Ok(())
    }
}
pub unsafe fn sift_part_tail_commit_heads(
    rel: &sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    edit: *const crate::manifest::mf::io::CSiftManifestEdit,
) {
    pg_call_res(Some(rel), || unsafe { part_tail_commit_heads_inner(rel, entry, tv, &*edit) });
}
