//! Format 2 Manifest partlist read, ColDelta anchor, ScopeDir, TierDir, check,
//! generation/part-ID counters, and streaming SourceCursor runtime.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::partlist_stream::{peek_partlist_head_with, read_partlist_with};
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftColMetaPageData, SiftManifestScopeRef, SiftPartDesc,
    SiftPartitionEntry, SiftTierPartRef,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{BlockNo, SiftError};

use super::CSiftPartTailView;
use super::manifest_aux::{
    sift_rs_scopedir_from, sift_rs_scopedir_read, sift_rs_tierdir_blocks, sift_rs_tierdir_find,
    sift_rs_tierdir_find_batch, sift_rs_tierdir_read,
};
use super::manifest_core::sift_rs_manifest_check;
use super::manifest_ops::sift_rs_mf_partlist_anchor;
use super::manifest_owners_batch_ffi::{CRsSourceState, sift_rs_mf_source_next};
#[cfg(feature = "testing")]
use super::mf_io::sift_test_manifest_partlist_reads;
use super::mf_io::{
    CSiftSourceCursor, CSiftSourcePage, SIFT_PART_ID_ANY, SIFT_PARTENTRY_HAS_COL_DELTA,
    SIFT_PARTLIST_MAGIC, SIFT_PT_PARTLIST, SIFT_WALK_EAGER, free_opt, is_tail_backed, palloc_copy,
    read_image_inner, rel_name_str, sift_mf_pg_gate_try, sift_mf_pg_lease_take_gen_try,
    sift_mf_pg_log_scope_guarded, sift_mf_pg_phase_visit, sift_mf_pg_store_open_meta_try,
    sift_owner_stats,
};
use super::mf_rt_read::sift_struct_read_active;
use super::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, PgBuf, PgXlog, pg_call_res, rel_nblocks,
    sift_f2_pg_note_block0_x, sift_f2_pg_rel_locator,
};
use crate::f2d_storage_ffi::build_tier_anchor_ffi::{
    sift_mf_anchor_evict, sift_mf_anchor_get, sift_mf_anchor_put,
};
use crate::guard::host_try;
use crate::r3_f2_fm_ffi::{r3_alloc, sift_r3_current_mcxt, sift_r3_mcxt_mem_allocated};

const SIFT_B0_COUNTER: c_int = 0;

pub fn read_parts_vec(
    rel: *mut c_void,
    entry: &SiftPartitionEntry,
    left: Option<&mut i32>,
    out_blocks: Option<&mut Vec<u32>>,
    out_pages: Option<&mut i32>,
    out_anchor: Option<&mut SiftColDeltaAnchor>,
) -> Result<Option<Vec<SiftPartDesc>>, SiftError> {
    #[cfg(feature = "testing")]
    if entry.manifest_blk != INVALID_BLOCK_NUMBER {
        unsafe { sift_test_manifest_partlist_reads += 1 };
    }
    let nb = rel_nblocks(rel)?;
    let budget = left.as_ref().map(|l| (**l).max(0) as usize);
    let mut reader =
        |blk: BlockNo, pt: SiftPageType, magic: u32, g: u64, pid: u32, buf: &mut [u8; BLCKSZ]| {
            read_image_inner(rel, blk.as_u32(), pt as u16, magic, g, pid, buf)
        };
    let res = read_partlist_with(entry, nb, budget, &mut reader)?;
    unsafe {
        sift_owner_stats.list_pages += res.pages_read as u64;
        sift_owner_stats.descriptors += res.descriptors_read;
    }
    if let Some(p) = out_pages {
        *p += res.pages_read as i32;
    }
    if let Some(a) = out_anchor {
        *a = res.anchor;
    }
    if let Some(l) = left {
        *l = if res.exhausted {
            0
        } else {
            (*l).saturating_sub(res.pages_read as i32)
        };
    }
    if let Some(blks) = out_blocks {
        for b in res.blocks {
            blks.push(b.as_u32());
        }
    }
    if res.exhausted {
        Ok(None)
    } else {
        Ok(Some(res.parts))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_manifest_read_parts_impl(
    rel: *mut c_void,
    entry: *const SiftPartitionEntry,
    nparts: *mut c_int,
) -> *mut SiftPartDesc {
    pg_call_res(rel, || {
        let ent = unsafe { &*entry };
        let Some(parts) = read_parts_vec(rel, ent, None, None, None, None)? else {
            return Ok(ptr::null_mut());
        };
        let p = unsafe { palloc_copy(&parts, true)? };
        unsafe { *nparts = parts.len() as c_int };
        Ok(p)
    })
}

pub(crate) fn read_parts_bounded_inner(
    rel: *mut c_void,
    entry: *const SiftPartitionEntry,
    nparts: *mut c_int,
    left: *mut c_int,
    highest: *mut u32,
) -> Result<*mut SiftPartDesc, SiftError> {
    let ent = unsafe { &*entry };
    let mut blks = Vec::new();
    let left_opt = unsafe { left.as_mut() };
    let blks_opt = if highest.is_null() {
        None
    } else {
        Some(&mut blks)
    };
    let res = read_parts_vec(rel, ent, left_opt, blks_opt, None, None)?;
    if !highest.is_null() {
        unsafe { *highest = blks.into_iter().max().unwrap_or(0) };
    }
    let Some(parts) = res else {
        return Ok(ptr::null_mut());
    };
    let p = unsafe { palloc_copy(&parts, true)? };
    unsafe { *nparts = parts.len() as c_int };
    Ok(p)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_read_parts_bounded(
    rel: *mut c_void,
    entry: *const SiftPartitionEntry,
    nparts: *mut c_int,
    left: *mut c_int,
    highest: *mut u32,
) -> *mut SiftPartDesc {
    pg_call_res(rel, || {
        read_parts_bounded_inner(rel, entry, nparts, left, highest)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_manifest_anchor_forget() {
    while sift_mf_anchor_evict() {}
}

pub fn read_col_delta_inner(
    rel: *mut c_void,
    entry: &SiftPartitionEntry,
) -> Result<SiftColDeltaAnchor, SiftError> {
    if is_tail_backed(entry) {
        let mut tv = CSiftPartTailView::none(true);
        super::mf_rt_tail::part_tail_read_inner(rel, entry, &mut tv)?;
        return Ok(tv.col_delta);
    }
    if (entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
        return Ok(SiftColDeltaAnchor::none());
    }
    let loc = unsafe { sift_f2_pg_rel_locator(rel).cast() };
    let mut a = SiftColDeltaAnchor::none();
    if unsafe {
        sift_mf_anchor_get(
            loc,
            (entry as *const SiftPartitionEntry).cast(),
            (&raw mut a).cast(),
        )
    } {
        return Ok(a);
    }
    unsafe { sift_mf_pg_phase_visit(2) };
    let mut img = [0u8; BLCKSZ];
    let (blk, mgen, pid) = (entry.manifest_blk, entry.manifest_gen, entry.part_id as u32);
    read_image_inner(
        rel,
        blk,
        SIFT_PT_PARTLIST,
        SIFT_PARTLIST_MAGIC,
        mgen,
        pid,
        &mut img,
    )?;
    let nparts = u16::from_ne_bytes([
        img[SIFT_PAGE_DATA_OFFSET + 4],
        img[SIFT_PAGE_DATA_OFFSET + 5],
    ]);
    unsafe {
        sift_owner_stats.list_pages += 1;
        sift_owner_stats.descriptors += u64::from(nparts);
    }
    host_try(|eb| unsafe { sift_rs_mf_partlist_anchor(img.as_ptr(), &mut a, eb) })?;
    unsafe {
        sift_mf_anchor_put(
            loc,
            (entry as *const SiftPartitionEntry).cast(),
            (&raw const a)
                .cast::<crate::f2d_storage_ffi::build_tier_anchor_ffi::CColDeltaAnchor>()
                .read(),
        );
    }
    Ok(a)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_read_col_delta(
    rel: *mut c_void,
    entry: *const SiftPartitionEntry,
) -> SiftColDeltaAnchor {
    pg_call_res(rel, || read_col_delta_inner(rel, unsafe { &*entry }))
}

pub fn peek_head_inner(
    rel: *mut c_void,
    entry: &SiftPartitionEntry,
) -> Result<(u16, SiftColDeltaAnchor, i32), SiftError> {
    let mut reader =
        |blk: BlockNo, pt: SiftPageType, magic: u32, g: u64, pid: u32, buf: &mut [u8; BLCKSZ]| {
            read_image_inner(rel, blk.as_u32(), pt as u16, magic, g, pid, buf)
        };
    let (depth, anchor, pages, descs) = peek_partlist_head_with(entry, &mut reader)?;
    unsafe {
        sift_owner_stats.list_pages += pages as u64;
        sift_owner_stats.descriptors += descs;
    }
    Ok((depth, anchor, pages as i32))
}

/* ---- ScopeDir, TierDir, Check ---- */

pub fn read_scopes_inner(
    rel: *mut c_void,
    meta: &SiftColMetaPageData,
    out_refs: &mut *mut SiftManifestScopeRef,
    out_nscopes: &mut c_int,
) -> Result<(), SiftError> {
    *out_refs = ptr::null_mut();
    *out_nscopes = 0;
    if meta.scope_dir_blk != INVALID_BLOCK_NUMBER {
        unsafe { sift_mf_pg_log_scope_guarded(sift_struct_read_active()) };
    }
    host_try(|eb| unsafe {
        sift_rs_scopedir_read(
            rel.cast::<HostRel>(),
            meta,
            out_refs,
            out_nscopes,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            eb,
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_read_scopes(
    rel: *mut c_void,
    meta: *const SiftColMetaPageData,
    nscopes: *mut c_int,
) -> *mut SiftManifestScopeRef {
    pg_call_res(rel, || {
        let mut refs = ptr::null_mut();
        let mut n = 0i32;
        read_scopes_inner(rel, unsafe { &*meta }, &mut refs, &mut n)?;
        unsafe { *nscopes = n };
        Ok(refs)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_scopedir_from(rel: *mut c_void, lo: u32) -> bool {
    pg_call_res(rel, || {
        let mut high = false;
        host_try(|eb| unsafe { sift_rs_scopedir_from(rel.cast::<HostRel>(), lo, &mut high, eb) })?;
        Ok(high)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_read_tier(
    rel: *mut c_void,
    meta: *const SiftColMetaPageData,
    ntier: *mut c_int,
) -> *mut SiftTierPartRef {
    pg_call_res(rel, || {
        let mut refs = ptr::null_mut();
        let mut n = 0i32;
        host_try(|eb| unsafe {
            sift_rs_tierdir_read(rel.cast::<HostRel>(), meta, &mut refs, &mut n, eb)
        })?;
        unsafe { *ntier = n };
        Ok(refs)
    })
}

pub(crate) fn tier_blocks_inner(
    rel: *mut c_void,
    meta: &SiftColMetaPageData,
) -> Result<(*mut u32, c_int), SiftError> {
    let mut blks = ptr::null_mut();
    let mut n = 0i32;
    host_try(|eb| unsafe {
        sift_rs_tierdir_blocks(rel.cast::<HostRel>(), meta, &mut blks, &mut n, eb)
    })?;
    Ok((blks, n))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_tier_blocks(
    rel: *mut c_void,
    meta: *const SiftColMetaPageData,
    nblocks: *mut c_int,
) -> *mut u32 {
    pg_call_res(rel, || {
        let (blks, n) = tier_blocks_inner(rel, unsafe { &*meta })?;
        unsafe { *nblocks = n };
        Ok(blks)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_find_tier(
    rel: *mut c_void,
    meta: *const SiftColMetaPageData,
    part_gen: u64,
    out: *mut SiftTierPartRef,
    pages_read: *mut c_int,
) -> bool {
    pg_call_res(rel, || {
        let mut found = false;
        if !pages_read.is_null() {
            unsafe { *pages_read = 0 };
        }
        host_try(|eb| unsafe {
            sift_rs_tierdir_find(
                rel.cast::<HostRel>(),
                meta,
                part_gen,
                out,
                &mut found,
                pages_read,
                eb,
            )
        })?;
        Ok(found)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_find_tier_batch(
    rel: *mut c_void,
    meta: *const SiftColMetaPageData,
    part_gens: *const u64,
    n: c_int,
    out: *mut SiftTierPartRef,
    found: *mut bool,
    pages_read: *mut c_int,
) -> c_int {
    if !pages_read.is_null() {
        unsafe { *pages_read = 0 };
    }
    if n <= 0 {
        return 0;
    }
    pg_call_res(rel, || {
        let mut hits = 0i32;
        host_try(|eb| unsafe {
            sift_rs_tierdir_find_batch(
                rel.cast::<HostRel>(),
                meta,
                part_gens,
                n,
                out,
                found,
                pages_read,
                &mut hits,
                eb,
            )
        })?;
        Ok(hits)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_check(rel: *mut c_void) -> u64 {
    pg_call_res(rel, || {
        unsafe { sift_mf_pg_phase_visit(12) };
        host_try(|eb| unsafe { sift_mf_pg_gate_try(2, eb) })?;
        if rel_nblocks(rel)? > 0 {
            let mut copy = [0u8; BLCKSZ];
            {
                let b = PgBuf::read(rel, 0, BUFFER_LOCK_SHARE)?;
                unsafe { ptr::copy_nonoverlapping(b.page, copy.as_mut_ptr(), BLCKSZ) };
            }
            host_try(|eb| unsafe { sift_mf_pg_store_open_meta_try(rel, copy.as_ptr(), eb) })?;
        }
        let mut nparts = 0u64;
        let mut visits = [0u64; 3];
        host_try(|eb| unsafe {
            sift_rs_manifest_check(rel.cast::<HostRel>(), &mut nparts, visits.as_mut_ptr(), eb)
        })?;
        unsafe {
            if visits[0] > 0 {
                sift_mf_pg_phase_visit(13);
            }
            for _ in 0..visits[1] {
                sift_mf_pg_phase_visit(14);
            }
            for _ in 0..visits[2] {
                sift_mf_pg_phase_visit(15);
            }
        }
        Ok(nparts)
    })
}

/* ---- Counters (`sift_manifest_new_gen` / `new_part_id(s)`) ---- */

pub fn bump_counter_inner(rel: *mut c_void, part_id: bool, n: u64) -> Result<u64, SiftError> {
    let buf = PgBuf::lock_meta(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let before = unsafe {
        &*buf
            .page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>()
    };
    let first = if part_id {
        before.next_part_id
    } else {
        before.next_gen
    };
    if part_id && (first >= SIFT_PART_ID_ANY || n > SIFT_PART_ID_ANY - first) {
        return Err(SiftError::limit(
            format!(
                "sift relation \"{}\": partition IDs exhausted",
                rel_name_str(rel)
            ),
            "Rebuild the relation to allocate new partition IDs.",
        ));
    }
    let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
    let p0 = x.register_owned(buf, 0)?;
    unsafe {
        let m = &mut *p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
        sift_f2_pg_note_block0_x(SIFT_B0_COUNTER);
        if part_id {
            m.next_part_id = first + n;
        } else {
            m.next_gen = first + n;
        }
        let sz = m.common.struct_size as usize;
        meta_seal_buf(&mut *p0.cast::<[u8; BLCKSZ]>(), sz);
    }
    x.finish()?;
    Ok(first)
}

unsafe extern "C" fn gen_chunk_cb(arg: *mut c_void, want: u64, got: *mut u64) -> u64 {
    unsafe { *got = want };
    pg_call_res(arg, || bump_counter_inner(arg, false, want))
}

pub fn new_gen_inner(rel: *mut c_void, n: u32) -> Result<u64, SiftError> {
    let mut out = 0u64;
    host_try(|eb| unsafe { sift_mf_pg_lease_take_gen_try(rel, n, gen_chunk_cb, &mut out, eb) })?;
    Ok(out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_manifest_new_gen_impl(rel: *mut c_void, n: u32) -> u64 {
    pg_call_res(rel, || new_gen_inner(rel, n))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_new_part_ids(rel: *mut c_void, n: c_int) -> u64 {
    pg_call_res(rel, || bump_counter_inner(rel, true, n as u64))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_new_part_id(rel: *mut c_void) -> u64 {
    unsafe { sift_manifest_new_part_ids(rel, 1) }
}

/* ---- Streaming SourceCursor (`source.h`) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_source_begin(
    cursor: *mut CSiftSourceCursor,
    entry: *const SiftPartitionEntry,
) {
    let e = unsafe { &*entry };
    unsafe {
        ptr::write_bytes(cursor, 0, 1);
        let c = &mut *cursor;
        c.next = e.manifest_blk;
        c.generation = e.manifest_gen;
        c.chain.what = c"the list of a partition".as_ptr();
        c.chain.bound = SIFT_WALK_EAGER;
    }
    #[cfg(feature = "testing")]
    if e.manifest_blk != INVALID_BLOCK_NUMBER {
        unsafe { sift_test_manifest_partlist_reads += 1 };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_source_close(cursor: *mut CSiftSourceCursor) {
    if !cursor.is_null() {
        let c = unsafe { &mut *cursor };
        unsafe { free_opt(c.image) };
        c.image = ptr::null_mut();
    }
}

pub(crate) fn source_next_inner(
    rel: *mut c_void,
    entry: *const SiftPartitionEntry,
    cursor: *mut CSiftSourceCursor,
    page: *mut CSiftSourcePage,
) -> Result<bool, SiftError> {
    unsafe { sift_mf_pg_phase_visit(18) };
    let c = unsafe { &mut *cursor };
    let had_image = !c.image.is_null();
    if !had_image {
        c.image = unsafe { r3_alloc(sift_r3_current_mcxt(), BLCKSZ, false, false)?.cast() };
    }
    let mut st = CRsSourceState {
        next: c.next,
        _pad0: 0,
        generation: c.generation,
        ordinal: c.ordinal,
        _pad1: 0,
        steps: c.chain.steps,
        reads: c.reads,
        checkpoint: c.checkpoint,
        has_image: had_image,
        offset: c.offset,
        depth: c.depth,
        add: c.add,
        _pad2: 0,
        deltas: c.deltas,
    };
    let nb = rel_nblocks(rel)?;
    let mut more = false;
    let p = unsafe { &mut *page };
    host_try(|eb| unsafe {
        sift_rs_mf_source_next(
            rel,
            entry,
            u64::from(nb),
            &mut st,
            c.image,
            &mut p.first,
            &mut p.n,
            p.parts.as_mut_ptr(),
            &mut more,
            eb,
        )
    })?;
    c.next = st.next;
    c.generation = st.generation;
    c.ordinal = st.ordinal;
    c.chain.steps = st.steps;
    c.reads = st.reads;
    c.checkpoint = st.checkpoint;
    c.offset = st.offset;
    c.depth = st.depth;
    c.add = st.add;
    c.deltas = st.deltas;
    let cur_mem = unsafe { sift_r3_mcxt_mem_allocated(sift_r3_current_mcxt(), false) };
    if cur_mem > c.peak {
        c.peak = cur_mem;
    }
    if !st.has_image {
        unsafe { sift_source_close(cursor) };
    }
    Ok(more)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_source_next(
    rel: *mut c_void,
    entry: *const SiftPartitionEntry,
    cursor: *mut CSiftSourceCursor,
    page: *mut CSiftSourcePage,
) -> bool {
    pg_call_res(rel, || source_next_inner(rel, entry, cursor, page))
}

pub(crate) unsafe fn part_tail_commit_heads_inner(
    rel: *mut c_void,
    entry: *const SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    edit: *const super::mf_io::CSiftManifestEdit,
) -> Result<(), SiftError> {
    let ent = unsafe { &*entry };
    let view = unsafe { &*tv };
    let e = unsafe { &*edit };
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
    let l0 = if e.set_l0_slab {
        e.new_l0_slab_blk
    } else {
        view.l0_head
    };
    let pd = if e.set_pend_del {
        e.new_pend_del_blk
    } else {
        view.pd_head
    };
    let cd = if e.set_col_delta {
        e.new_col_delta
    } else {
        view.col_delta
    };
    let mut meta = SiftColMetaPageData::default();
    if super::mf_io::is_tail_backed(ent) && view.tail_blk != INVALID_BLOCK_NUMBER && !other {
        host_try(|eb| unsafe { super::pg_io::sift_f2_pg_col_meta_read_try(rel, &mut meta, eb) })?;
    }
    if sift_f2_manifest::tree_tail_ops::can_commit_heads_in_place(
        super::mf_io::is_tail_backed(ent),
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
        super::mf_rt_tail::update_in_place_inner(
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
            unsafe { ptr::write_volatile(e.committed, true) };
        }
        unsafe { super::mf_io::sift_mf_pg_test_postwal_fault() };
        return Ok(());
    }
    let _ = super::mf_rt_write::manifest_commit_inner(rel, e)?;
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_tail_commit_heads(
    rel: *mut c_void,
    entry: *const SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    edit: *const super::mf_io::CSiftManifestEdit,
) {
    pg_call_res(rel, || unsafe {
        part_tail_commit_heads_inner(rel, entry, tv, edit)
    });
}
