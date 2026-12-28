use crate::f2::manifest::{sift_r3_current_mcxt, sift_r3_mcxt_mem_allocated, try_alloc};
use crate::f2::storage::tier::build_anchor::{
    sift_mf_anchor_evict, sift_mf_anchor_get, sift_mf_anchor_put,
};
use crate::manifest::CSiftPartTailView;
use crate::manifest::aux::{
    SiftRsTierdirFindBatchArgs, sift_rs_scopedir_read, sift_rs_tierdir_blocks,
    sift_rs_tierdir_find, sift_rs_tierdir_find_batch, sift_rs_tierdir_read,
};
use crate::manifest::core::sift_rs_manifest_check;
#[cfg(feature = "testing")]
use crate::manifest::mf::io::sift_test_manifest_partlist_reads;
use crate::manifest::mf::io::{
    CSiftSourceCursor, CSiftSourcePage, SIFT_PART_ID_ANY, SIFT_PARTENTRY_HAS_COL_DELTA,
    SIFT_PARTLIST_MAGIC, SIFT_PT_PARTLIST, SIFT_WALK_EAGER, free_opt, is_tail_backed, palloc_copy,
    read_image_inner, rel_name_str, sift_mf_pg_gate_try, sift_mf_pg_lease_take_gen_try,
    sift_mf_pg_log_scope_guarded, sift_mf_pg_phase_visit, sift_mf_pg_store_open_meta_try,
    sift_owner_stats,
};
use crate::manifest::mf::rt_read::sift_struct_read_active;
use crate::manifest::ops::sift_rs_mf_partlist_anchor;
use crate::manifest::owners_batch::{
    CRsSourceState, SiftRsMfSourceNextArgs, sift_rs_mf_source_next,
};
use crate::manifest::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, PgBuf, PgXlog, pg_call_res, rel_nblocks,
    sift_f2_pg_note_block0_x, sift_f2_pg_rel_locator,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::partlist_stream::{peek_partlist_head_with, read_partlist_with};
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftColMetaPageData, SiftManifestScopeRef, SiftPartDesc,
    SiftPartitionEntry, SiftTierPartRef,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{BlockNo, SiftError};
use sift_pg_base::host_result;
const SIFT_B0_COUNTER: c_int = 0;
pub fn read_parts_vec(
    rel: *mut sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    left: Option<&mut i32>,
    out_blocks: Option<&mut Vec<u32>>,
    out_pages: Option<&mut i32>,
    out_anchor: Option<&mut SiftColDeltaAnchor>,
) -> Result<Option<Vec<SiftPartDesc>>, SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        if entry.manifest_blk != INVALID_BLOCK_NUMBER {
            sift_test_manifest_partlist_reads += 1;
        }
        let nb = rel_nblocks(rel)?;
        let budget = left.as_ref().map(|l| (**l).max(0) as usize);
        let mut reader = |blk: BlockNo,
                          pt: SiftPageType,
                          magic: u32,
                          g: u64,
                          pid: u32,
                          buf: &mut [u8; BLCKSZ]| {
            read_image_inner(rel, blk.as_u32(), pt as u16, magic, g, pid, buf)
        };
        let res = read_partlist_with(entry, nb, budget, &mut reader)?;
        sift_owner_stats.list_pages += res.pages_read as u64;
        sift_owner_stats.descriptors += res.descriptors_read;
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
}
pub unsafe extern "C" fn sift_rs_manifest_read_parts_impl(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    nparts: *mut c_int,
) -> *mut SiftPartDesc {
    unsafe {
        pg_call_res(rel, || {
            let ent = &*entry;
            let Some(parts) = read_parts_vec(rel, ent, None, None, None, None)? else {
                return Ok(ptr::null_mut());
            };
            let p = palloc_copy(&parts, true)?;
            *nparts = parts.len() as i32;
            Ok(p)
        })
    }
}
pub(crate) fn read_parts_bounded_inner(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    nparts: &mut c_int,
    left: *mut c_int,
    highest: *mut u32,
) -> Result<*mut SiftPartDesc, SiftError> {
    unsafe {
        let (ent, mut blks) = (&*entry, Vec::new());
        let left_opt = left.as_mut();
        let blks_opt = if highest.is_null() {
            None
        } else {
            Some(&mut blks)
        };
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
    rel: *mut sift_abi::HostRel,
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
    let loc = unsafe { sift_f2_pg_rel_locator(rel) };
    let mut a = SiftColDeltaAnchor::none();
    if unsafe { sift_mf_anchor_get(loc, core::ptr::from_ref(entry).cast(), (&raw mut a).cast()) } {
        return Ok(a);
    }
    sift_mf_pg_phase_visit(2);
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
    unsafe { sift_rs_mf_partlist_anchor(img.as_ptr(), &mut a) }?;
    unsafe {
        sift_mf_anchor_put(
            loc,
            core::ptr::from_ref(entry).cast(),
            (&raw const a)
                .cast::<crate::f2::storage::tier::build_anchor::CColDeltaAnchor>()
                .read(),
        );
    }
    Ok(a)
}
pub unsafe extern "C" fn sift_manifest_read_col_delta(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
) -> SiftColDeltaAnchor {
    pg_call_res(rel, || read_col_delta_inner(rel, unsafe { &*entry }))
}
pub fn peek_head_inner(
    rel: *mut sift_abi::HostRel,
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
    rel: *mut sift_abi::HostRel,
    meta: &SiftColMetaPageData,
    out_refs: &mut *mut SiftManifestScopeRef,
    out_nscopes: &mut c_int,
) -> Result<(), SiftError> {
    *out_refs = ptr::null_mut();
    *out_nscopes = 0;
    if meta.scope_dir_blk != INVALID_BLOCK_NUMBER {
        sift_mf_pg_log_scope_guarded(sift_struct_read_active());
    }
    unsafe {
        sift_rs_scopedir_read(
            rel,
            meta,
            out_refs,
            out_nscopes,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    }
}
pub unsafe extern "C" fn sift_manifest_read_scopes(
    rel: *mut sift_abi::HostRel,
    meta: *const SiftColMetaPageData,
    nscopes: *mut c_int,
) -> *mut SiftManifestScopeRef {
    unsafe {
        pg_call_res(rel, || {
            let (mut refs, mut n) = (ptr::null_mut(), 0i32);
            read_scopes_inner(rel, &*meta, &mut refs, &mut n)?;
            *nscopes = n;
            Ok(refs)
        })
    }
}
pub(crate) unsafe fn sift_manifest_read_tier(
    rel: *mut sift_abi::HostRel,
    meta: &SiftColMetaPageData,
    ntier: &mut c_int,
) -> *mut SiftTierPartRef {
    pg_call_res(rel, || {
        let (mut refs, mut n) = (ptr::null_mut(), 0i32);
        unsafe { sift_rs_tierdir_read(rel, meta, &mut refs, &mut n) }?;
        *ntier = n;
        Ok(refs)
    })
}
pub(crate) fn tier_blocks_inner(
    rel: *mut sift_abi::HostRel,
    meta: &SiftColMetaPageData,
) -> Result<(*mut u32, c_int), SiftError> {
    let (mut blks, mut n) = (ptr::null_mut(), 0i32);
    unsafe { sift_rs_tierdir_blocks(rel, meta, &mut blks, &mut n) }?;
    Ok((blks, n))
}
pub(crate) unsafe fn sift_manifest_find_tier(
    rel: *mut sift_abi::HostRel,
    meta: &SiftColMetaPageData,
    part_gen: u64,
    out: *mut SiftTierPartRef,
    pages_read: *mut c_int,
) -> bool {
    unsafe {
        pg_call_res(rel, || {
            let mut found = false;
            sift_pg_base::guard::write_opt(pages_read, 0);
            (sift_rs_tierdir_find(rel, meta, part_gen, out, &mut found, pages_read))?;
            Ok(found)
        })
    }
}
pub(crate) unsafe fn sift_manifest_find_tier_batch(
    rel: *mut sift_abi::HostRel,
    meta: &SiftColMetaPageData,
    part_gens: *const u64,
    n: c_int,
    out: *mut SiftTierPartRef,
    found: *mut bool,
    pages_read: *mut c_int,
) -> c_int {
    unsafe {
        sift_pg_base::guard::write_opt(pages_read, 0);
        if n <= 0 {
            return 0;
        }
        pg_call_res(rel, || {
            let mut hits = 0i32;
            (sift_rs_tierdir_find_batch(SiftRsTierdirFindBatchArgs {
                rel,
                meta,
                part_gens,
                n,
                out_refs: out,
                out_found: found,
                out_pages: pages_read,
                out_hits: &mut hits,
            }))?;
            Ok(hits)
        })
    }
}
pub unsafe extern "C" fn sift_manifest_check(rel: *mut sift_abi::HostRel) -> u64 {
    unsafe {
        pg_call_res(rel, || {
            sift_mf_pg_phase_visit(12);
            sift_mf_pg_gate_try(2)?;
            if rel_nblocks(rel)? > 0 {
                let mut copy = [0u8; BLCKSZ];
                {
                    let b = PgBuf::read(rel, 0, BUFFER_LOCK_SHARE)?;
                    copy.copy_from_slice(b.bytes());
                }
                host_result!(sift_mf_pg_store_open_meta_try(rel, copy.as_ptr()))?;
            }
            let mut nparts = 0u64;
            let mut visits = [0u64; 3];
            (sift_rs_manifest_check(rel, &mut nparts, visits.as_mut_ptr()))?;
            if visits[0] > 0 {
                sift_mf_pg_phase_visit(13);
            }
            for _ in 0..visits[1] {
                sift_mf_pg_phase_visit(14);
            }
            for _ in 0..visits[2] {
                sift_mf_pg_phase_visit(15);
            }
            Ok(nparts)
        })
    }
}
/* ---- Counters (`sift_manifest_new_gen` / `new_part_id(s)`) ---- */
pub fn bump_counter_inner(
    rel: *mut sift_abi::HostRel,
    part_id: bool,
    n: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let buf = PgBuf::lock_meta(rel, BUFFER_LOCK_EXCLUSIVE)?;
        let before = &*buf
            .page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>();
        let first = if part_id {
            before.next_part_id
        } else {
            before.next_gen
        };
        let limit = u64::from(SIFT_PART_ID_ANY);
        if part_id && (first >= limit || n > limit - first) {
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
        {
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
}
unsafe extern "C" fn gen_chunk_cb(arg: *mut core::ffi::c_void, want: u64, got: *mut u64) -> u64 {
    unsafe { *got = want };
    pg_call_res(arg.cast(), || bump_counter_inner(arg.cast(), false, want))
}
pub fn new_gen_inner(rel: *mut sift_abi::HostRel, n: u32) -> Result<u64, SiftError> {
    sift_pg_base::guard::host_out(0u64, |output, eb| unsafe {
        sift_mf_pg_lease_take_gen_try(rel, n, gen_chunk_cb, output, eb)
    })
}
pub unsafe extern "C" fn sift_rs_manifest_new_gen_impl(rel: *mut sift_abi::HostRel, n: u32) -> u64 {
    pg_call_res(rel, || new_gen_inner(rel, n))
}
/* ---- Streaming SourceCursor (`source.h`) ---- */
pub unsafe extern "C" fn sift_source_begin(
    cursor: *mut CSiftSourceCursor,
    entry: *const SiftPartitionEntry,
) {
    unsafe {
        let e = &*entry;
        {
            ptr::write_bytes(cursor, 0, 1);
            let c = &mut *cursor;
            c.next = e.manifest_blk;
            c.generation = e.manifest_gen;
            c.chain.what = c"the list of a partition".as_ptr();
            c.chain.bound = SIFT_WALK_EAGER;
        }
        #[cfg(feature = "testing")]
        if e.manifest_blk != INVALID_BLOCK_NUMBER {
            sift_test_manifest_partlist_reads += 1;
        }
    }
}
pub unsafe extern "C" fn sift_source_close(cursor: *mut CSiftSourceCursor) {
    unsafe {
        if !cursor.is_null() {
            let c = &mut *cursor;
            free_opt(c.image);
            c.image = ptr::null_mut();
        }
    }
}
pub(crate) fn source_next_inner(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    cursor: *mut CSiftSourceCursor,
    page: *mut CSiftSourcePage,
) -> Result<bool, SiftError> {
    unsafe {
        sift_mf_pg_phase_visit(18);
        let c = &mut *cursor;
        let had_image = !c.image.is_null();
        if !had_image {
            c.image = try_alloc(sift_r3_current_mcxt(), BLCKSZ, false, false)?;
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
        let p = &mut *page;
        (sift_rs_mf_source_next(SiftRsMfSourceNextArgs {
            rel,
            entry,
            max_steps: u64::from(nb),
            state: &mut st,
            image_buf: c.image,
            out_first: &mut p.first,
            out_n: &mut p.n,
            out_parts: p.parts.as_mut_ptr(),
            out_more: &mut more,
        }))?;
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
        let cur_mem = sift_r3_mcxt_mem_allocated(sift_r3_current_mcxt(), false);
        if cur_mem > c.peak {
            c.peak = cur_mem;
        }
        if !st.has_image {
            sift_source_close(cursor);
        }
        Ok(more)
    }
}
pub unsafe extern "C" fn sift_source_next(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    cursor: *mut CSiftSourceCursor,
    page: *mut CSiftSourcePage,
) -> bool {
    pg_call_res(rel, || source_next_inner(rel, entry, cursor, page))
}
pub(crate) unsafe fn part_tail_commit_heads_inner(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    edit: &crate::manifest::mf::io::CSiftManifestEdit,
) -> Result<(), SiftError> {
    let (ent, view, e) = unsafe { (&*entry, &*tv, edit) };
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
    if crate::manifest::mf::io::is_tail_backed(ent)
        && view.tail_blk != INVALID_BLOCK_NUMBER
        && !other
    {
        unsafe {
            host_result!(crate::manifest::pg_io::sift_f2_pg_col_meta_read_try(
                rel, &mut meta
            ))
        }?;
    }
    if sift_f2_manifest::tree_tail::can_commit_heads_in_place(
        sift_f2_manifest::tree_tail::CanCommitHeadsInPlaceArgs {
            tail_backed: crate::manifest::mf::io::is_tail_backed(ent),
            tail_blk: view.tail_blk,
            tail_ver: view.tail_ver,
            entry_flags: ent.flags,
            format_minor: meta.common.format_minor,
            compat_flags: meta.common.compat_flags,
            set_l0_bounds: e.set_l0_bounds,
            has_other_edits: other,
            eff_l0: l0,
            eff_pd: pd,
            set_cd: e.set_col_delta,
            eff_cd: &cd,
        },
    ) {
        crate::manifest::mf::rt_tail::update_in_place_inner(
            crate::manifest::mf::rt_tail::UpdateInPlaceInnerArgs {
                rel,
                part_id: ent.part_id,
                tail_blk: view.tail_blk,
                set_l0: e.set_l0_slab,
                l0_head: e.new_l0_slab_blk,
                l0_pages: e.new_l0_pages,
                l0_rows: e.new_l0_rows,
                set_pd: e.set_pend_del,
                pd_head: e.new_pend_del_blk,
                pd_pages: e.new_pend_del_pages,
                pd_recs: e.new_pend_del_recs,
                set_cd: e.set_col_delta,
                cd: e.set_col_delta.then_some(e.new_col_delta),
                set_l0_bounds: e.set_l0_bounds,
                l0_bounds: Some(e.new_l0_bounds),
            },
        )?;
        if !e.committed.is_null() {
            unsafe { ptr::write_volatile(e.committed, true) };
        }
        crate::manifest::mf::io::sift_mf_pg_test_postwal_fault()?;
        return Ok(());
    }
    let _ = crate::manifest::mf::rt_write::manifest_commit_inner(rel, e)?;
    Ok(())
}
pub unsafe fn sift_part_tail_commit_heads(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    edit: *const crate::manifest::mf::io::CSiftManifestEdit,
) {
    pg_call_res(rel, || unsafe {
        part_tail_commit_heads_inner(rel, entry, tv, &*edit)
    });
}
