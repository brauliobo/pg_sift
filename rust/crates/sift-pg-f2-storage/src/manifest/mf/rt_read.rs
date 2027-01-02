use crate::f2::manifest::edit::{Lock, PgBuf};
use crate::manifest::CSiftPartTailView;
use crate::manifest::core::sift_manifest_overlaps;
#[cfg(feature = "testing")]
use crate::manifest::mf::io::sift_test_manifest_dir_visits;
#[cfg(feature = "testing")]
use crate::manifest::mf::io::sift_test_manifest_full_reads;
use crate::manifest::mf::io::{
    CSiftManifestRead, CSiftManifestRoute, CSiftManifestWalk, CSiftStructRead, MfTree, SIFT_PARTDIR_MAGIC,
    SIFT_PT_PARTDIR, ZERO_BOUND, entry_pack_count, free_opt, palloc_copy, read_image_inner, sift_mf_pg_bump_meta_locks,
    sift_mf_pg_col_meta_recheck_ver_try, sift_mf_pg_holdoff, sift_mf_pg_phase_visit, sift_mf_pg_struct_epoch_enter,
    sift_mf_pg_struct_epoch_leave, sift_mf_pg_xlog_catch_release_buf, sift_route_stats, split_lock,
};
use crate::manifest::mf::rt_parts::read_scopes_inner;
use crate::manifest::mf::rt_tail::part_tail_read_captured_inner;
use crate::manifest::mf::state::RelListPages;
use crate::manifest::pg_io::{pg_call_res, pg_check_interrupts, sift_f2_pg_buf_page, sift_f2_pg_col_meta_read_try};
use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::INVALID_BUFFER;
use sift_f2_manifest::bounds::{BoundBytes, bound_contains};
use sift_f2_manifest::partdir::{leaf_search, validate_partdir_page_buf};
use sift_f2_manifest::partlist_stream::{
    EntryVisitor, find_key_at_with, pack_due_with, read_leaf_from_with, visit_range_with,
};
use sift_f2_manifest::tree_tail::{PartDirTreeState, match_partdir_range};
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftManifestScopeRef, SiftPartitionEntry};
use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, SiftError};
use sift_pg_base::pg::{HeldHeavyLock, LockMode, PartLock};
sift_pg_base::pg_backend_local! {
    static CURRENT_READ: Cell<*mut CSiftStructRead> = const { Cell::new(ptr::null_mut()) };
}
/* ---- StructRead guard stack ---- */
pub extern "C" fn sift_struct_read_meta(rel: *mut sift_abi::HostRel) -> i32 {
    let mut cur = CURRENT_READ.with(Cell::get);
    while !cur.is_null() {
        let r = unsafe { &*cur };
        if r.rel == rel && r.meta != INVALID_BUFFER {
            return r.meta;
        }
        cur = r.outer;
    }
    INVALID_BUFFER
}
pub fn sift_struct_read_active() -> bool {
    !CURRENT_READ.with(Cell::get).is_null()
}
pub fn struct_read_push_inner(
    rel: &sift_abi::HostRel,
    read: &mut CSiftStructRead,
    hold_meta: bool,
) -> Result<(), SiftError> {
    let prev = CURRENT_READ.with(Cell::get);
    let mut meta_buf = sift_struct_read_meta(rel.as_ptr());
    let holdoff = sift_mf_pg_holdoff();
    if meta_buf == INVALID_BUFFER && (hold_meta || !sift_mf_pg_struct_epoch_enter(rel)) {
        let b = PgBuf::lock_meta(rel, Lock::Share)?;
        meta_buf = b.into_raw();
        sift_mf_pg_bump_meta_locks();
    }
    *read = CSiftStructRead { rel: rel.as_ptr(), meta: meta_buf, holdoff, outer: prev };
    CURRENT_READ.with(|c| c.set(read as *mut CSiftStructRead));
    Ok(())
}
pub fn struct_read_end_inner(read: &CSiftStructRead) {
    let outer = read.outer;
    CURRENT_READ.with(|c| c.set(outer));
    unsafe {
        if read.meta == INVALID_BUFFER {
            sift_mf_pg_struct_epoch_leave(&*read.rel);
        } else {
            let mut o = outer;
            while !o.is_null() {
                if (*o).meta == read.meta {
                    return;
                }
                o = (*o).outer;
            }
            sift_mf_pg_xlog_catch_release_buf(read.holdoff, read.meta);
        }
    }
}
pub use sift_pg_table::types::StructReadGuard;
pub unsafe extern "C" fn sift_struct_read_begin(rel: *mut sift_abi::HostRel, read: *mut CSiftStructRead) {
    unsafe { pg_call_res(rel.as_ref(), || struct_read_push_inner(&*rel, &mut *read, false)) };
}
pub fn sift_struct_read_lock(rel: &sift_abi::HostRel, read: &mut CSiftStructRead) {
    pg_call_res(Some(rel), || struct_read_push_inner(rel, read, true));
}
pub unsafe extern "C" fn sift_struct_read_end(read: *mut CSiftStructRead) {
    if !read.is_null() {
        struct_read_end_inner(unsafe { &*read });
    }
}
/* ---- Meta & Dir page reads ---- */
pub fn mf_read_meta_inner(read: &CSiftStructRead) -> Result<SiftColMetaPageData, SiftError> {
    unsafe {
        if read.meta == INVALID_BUFFER {
            return sift_f2_pg_col_meta_read_try(sift_pg_base::pg::held(read.rel));
        }
        Ok(sift_f2_pg_buf_page(read.meta).index_meta().clone())
    }
}
pub(crate) fn read_inline(
    read: &CSiftStructRead,
) -> Result<(SiftColMetaPageData, Option<sift_pg_base::pg::PgSlice<'_, SiftPartitionEntry>>), SiftError> {
    use crate::storage::root::rel::{meta_api::copy_inline_inner, meta_ops::read_meta_inline_inner};
    unsafe {
        let cx = sift_pg_base::pg::context(sift_pg_base::pg::mcxt_current());
        let (meta, entries) = if read.meta == INVALID_BUFFER {
            read_meta_inline_inner(&*read.rel, cx)?
        } else {
            let page = sift_f2_pg_buf_page(read.meta);
            (page.index_meta().clone(), copy_inline_inner(page, cx)?)
        };
        let entries = entries.and_then(|v| {
            let count = v.len();
            sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(v.into_raw().cast(), count))
        });
        Ok((meta, entries))
    }
}
pub(crate) fn recheck_version_inner(r: &CSiftStructRead) -> Result<u64, SiftError> {
    unsafe {
        if r.meta == INVALID_BUFFER {
            let mut ver = 0u64;
            sift_mf_pg_col_meta_recheck_ver_try(&*r.rel, &mut ver)?;
            Ok(ver)
        } else {
            Ok(sift_f2_pg_buf_page(r.meta).index_meta().manifest_version)
        }
    }
}
pub fn sift_mf_recheck_version(r: &CSiftStructRead) -> u64 {
    pg_call_res(unsafe { r.rel.as_ref() }, || recheck_version_inner(r))
}
pub fn read_dir_buf(rel: &sift_abi::HostRel, blk: u32, level: u16) -> Result<[u8; BLCKSZ], SiftError> {
    sift_mf_pg_phase_visit(2);
    let mut img = [0u8; BLCKSZ];
    read_image_inner(rel, blk, SIFT_PT_PARTDIR, SIFT_PARTDIR_MAGIC, 0, 0, &mut img)?;
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_manifest_dir_visits += 1;
    }
    validate_partdir_page_buf(&img, sift_host::BlockNo::new(blk), level)?;
    Ok(img)
}
pub(crate) fn read_tree_paths_inner(rel: &sift_abi::HostRel, keys: &[BoundBytes]) -> Result<MfTree, SiftError> {
    let guard = StructReadGuard::begin(rel)?;
    let meta = mf_read_meta_inner(guard.as_ref())?;
    let state = PartDirTreeState::load(meta.partdir_root_blk, meta.partdir_level as u16, keys, |blk, lvl| {
        read_dir_buf(rel, blk, lvl)
    })?;
    Ok(MfTree { meta, state })
}
#[cfg(feature = "testing")]
pub(crate) fn sift_rs_test_f2_middle_leaf(rel: &sift_abi::HostRel) -> u32 {
    pg_call_res(Some(rel), || {
        let t = read_tree_paths_inner(rel, &[])?;
        Ok(t.state.leaves[t.state.leaves.len() / 2].child_blk)
    })
}
/* ---- Directory range, lookup, route, lock, walk ---- */
pub fn find_key_at_inner(
    rel: &sift_abi::HostRel,
    meta: &SiftColMetaPageData,
    key: Option<&BoundBytes>,
) -> Result<(SiftPartitionEntry, i32), SiftError> {
    let (entry, pages) =
        find_key_at_with(BlockNo::new(meta.partdir_root_blk), meta.partdir_level as u16, key, &mut RelListPages(rel))?;
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_manifest_dir_visits += pages as u64
    };
    Ok((entry, pages as i32))
}
/// Hands the entries of the partition directory to `visit`, in key order. Returns how many pages it read.
pub fn visit_range_inner(
    rel: &sift_abi::HostRel,
    root_blk: u32,
    root_level: u16,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack_only: bool,
    visit: EntryVisitor<'_>,
) -> Result<i32, SiftError> {
    let pages = visit_range_with(BlockNo::new(root_blk), root_level, lo, hi, pack_only, &mut RelListPages(rel), visit)?;
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_manifest_dir_visits += pages as u64
    };
    Ok(pages as i32)
}
pub fn collect_range_inner(
    rel: &sift_abi::HostRel,
    root_blk: u32,
    root_level: u16,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack_only: bool,
) -> Result<(Vec<SiftPartitionEntry>, i32), SiftError> {
    let mut entries = Vec::new();
    let pages = visit_range_inner(rel, root_blk, root_level, lo, hi, pack_only, &mut |entry| {
        entries.push(*entry);
        Ok(())
    })?;
    Ok((entries, pages))
}
pub(crate) fn read_range_inner(
    read: &CSiftStructRead,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack: bool,
) -> Result<(CSiftManifestRead, SiftColMetaPageData), SiftError> {
    let (meta, entries) = read_inline(read)?;
    let mut out = CSiftManifestRead { version: meta.manifest_version, ..CSiftManifestRead::default() };
    unsafe {
        if let Some(slice) = entries.as_deref() {
            let lo_p = lo.map_or(ptr::null(), |b| b.as_ptr());
            let hi_p = hi.map_or(ptr::null(), |b| b.as_ptr());
            let mut kept = Vec::with_capacity(slice.len());
            for e in slice {
                if (!pack || entry_pack_count(e) > 0)
                    && sift_manifest_overlaps(e.key_lo.as_ptr(), e.key_hi.as_ptr(), lo_p, hi_p)
                {
                    kept.push(*e);
                }
            }
            out.entries = palloc_copy(&*sift_pg_base::pg::mcxt_current(), &kept, true)?.into_raw().cast();
            out.n = kept.len() as i32;
        } else {
            let (ents, pages) =
                collect_range_inner(&*read.rel, meta.partdir_root_blk, meta.partdir_level as u16, lo, hi, pack)?;
            out.entries = palloc_copy(&*sift_pg_base::pg::mcxt_current(), &ents, true)?.into_raw().cast();
            out.n = ents.len() as i32;
            out.pages = pages;
        }
    }
    Ok((out, meta))
}
pub(crate) fn read_range_guarded(
    rel: &sift_abi::HostRel,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack: bool,
    want_scopes: bool,
) -> Result<(CSiftManifestRead, SiftColMetaPageData, Vec<SiftManifestScopeRef>), SiftError> {
    #[cfg(feature = "testing")]
    if lo.is_none() && hi.is_none() && !pack {
        unsafe { sift_test_manifest_full_reads += 1 };
    }
    let guard = StructReadGuard::begin(rel)?;
    let (out, meta) = read_range_inner(guard.as_ref(), lo, hi, pack)?;
    let refs = if want_scopes { read_scopes_inner(rel, &meta)? } else { Vec::new() };
    Ok((out, meta, refs))
}
pub unsafe extern "C" fn sift_rs_manifest_read_range_impl(
    rel: *mut sift_abi::HostRel,
    lo: *const u8,
    hi: *const u8,
) -> CSiftManifestRead {
    unsafe {
        pg_call_res(rel.as_ref(), || {
            read_range_guarded(&*rel, lo.cast::<BoundBytes>().as_ref(), hi.cast::<BoundBytes>().as_ref(), false, false)
                .map(|r| r.0)
        })
    }
}
pub(crate) fn manifest_pack_due_inner(rel: &sift_abi::HostRel) -> Result<bool, SiftError> {
    let guard = StructReadGuard::begin(rel)?;
    let meta = mf_read_meta_inner(guard.as_ref())?;
    let (due, visited) = pack_due_with(
        meta.common.compat_flags,
        BlockNo::new(meta.partdir_root_blk),
        meta.partdir_level as u16,
        &mut RelListPages(rel),
    )?;
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_manifest_dir_visits += visited as u64
    };
    let _ = visited;
    Ok(due)
}
pub fn sift_manifest_pack_due(rel: &sift_abi::HostRel) -> bool {
    pg_call_res(Some(rel), || manifest_pack_due_inner(rel))
}
pub(crate) fn read_leaf_from_inner(rel: &sift_abi::HostRel, lo_b: &BoundBytes) -> Result<CSiftManifestRead, SiftError> {
    let guard = StructReadGuard::begin(rel)?;
    let meta = mf_read_meta_inner(guard.as_ref())?;
    let (entries, pages, path_hi) = read_leaf_from_with(
        BlockNo::new(meta.partdir_root_blk),
        meta.partdir_level as u16,
        lo_b,
        &mut RelListPages(rel),
    )?;
    let entries_ptr = unsafe {
        #[cfg(feature = "testing")]
        {
            sift_test_manifest_dir_visits += pages as u64;
        }
        palloc_copy(&*sift_pg_base::pg::mcxt_current(), &entries, false)?.into_raw().cast()
    };
    Ok(CSiftManifestRead {
        entries: entries_ptr,
        n: entries.len() as i32,
        pages: pages as i32,
        version: meta.manifest_version,
        path_hi: path_hi.as_u32(),
        _pad0: 0,
    })
}
pub(crate) fn sift_manifest_read_leaf_from(rel: &sift_abi::HostRel, lo: &BoundBytes) -> CSiftManifestRead {
    pg_call_res(Some(rel), || read_leaf_from_inner(rel, lo))
}
pub fn find_key_ver_inner(
    rel: &sift_abi::HostRel,
    key: Option<&BoundBytes>,
    record_route_stats: bool,
) -> Result<(u64, SiftPartitionEntry), SiftError> {
    unsafe {
        let _guard = StructReadGuard::begin(rel)?;
        let (meta, mut out) = {
            let pin = StructReadGuard::lock(rel)?;
            let page = sift_f2_pg_buf_page(pin.as_ref().meta);
            let meta = page.index_meta().clone();
            let mut ent = SiftPartitionEntry::default();
            if meta.inline_len != 0 {
                let (_, entries) = read_inline(pin.as_ref())?;
                let entries = entries.ok_or_else(|| SiftError::corrupt_index("missing inline manifest"))?;
                ent = entries[key.map_or(0, |k| leaf_search(&entries, k))];
            }
            (meta, ent)
        };
        let mut pages = 0i32;
        if meta.inline_len == 0 {
            let (e, p) = find_key_at_inner(rel, &meta, key)?;
            out = e;
            pages = p;
        }
        if record_route_stats {
            sift_route_stats.entries += 1;
            sift_route_stats.descents += 1;
            sift_route_stats.pages += pages as u64;
        }
        Ok((meta.manifest_version, out))
    }
}
pub fn sift_manifest_find_key(rel: &sift_abi::HostRel, key: Option<&BoundBytes>) -> (u64, SiftPartitionEntry) {
    pg_call_res(Some(rel), || find_key_ver_inner(rel, key, false))
}
/// The partition of `key`, which is often the one that `route` has from the key before.
pub(crate) fn route_inner<'r>(
    rel: &sift_abi::HostRel,
    route: &'r mut CSiftManifestRoute,
    key: &BoundBytes,
) -> Result<&'r SiftPartitionEntry, SiftError> {
    let has_entry = route.entry.part_id != 0;
    if !has_entry || !bound_contains(&route.entry.key_lo, &route.entry.key_hi, key) {
        if has_entry {
            // SAFETY: only the backend thread counts.
            unsafe { sift_route_stats.misses += 1 };
        }
        (route.version, route.entry) = find_key_ver_inner(rel, Some(key), true)?;
    }
    Ok(&route.entry)
}
/// The partition of the key `lo` now, and whether it is still `part_id` with the range `lo` to `hi`.
pub(crate) fn route_check_inner(
    rel: &sift_abi::HostRel,
    part_id: u64,
    lo: &BoundBytes,
    hi: Option<&BoundBytes>,
) -> Result<(SiftPartitionEntry, bool), SiftError> {
    let (_, entry) = find_key_ver_inner(rel, Some(lo), true)?;
    let same = entry.part_id == part_id && entry.key_lo == *lo && entry.key_hi == *hi.unwrap_or(&ZERO_BOUND);
    // SAFETY: only the backend thread counts.
    unsafe {
        sift_route_stats.checks += 1;
        sift_route_stats.moved += u64::from(!same);
    }
    Ok((entry, same))
}
pub unsafe extern "C" fn sift_manifest_find_entry_ver(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    out: *mut SiftPartitionEntry,
    ver_out: *mut u64,
) -> bool {
    unsafe {
        let (ver, entry) = sift_manifest_find_key(&*rel, key_lo.cast::<BoundBytes>().as_ref());
        out.write(entry);
        sift_pg_base::guard::write_opt(ver_out, ver);
        (*out).part_id == part_id
    }
}
pub fn sift_manifest_find_entry(
    rel: &sift_abi::HostRel,
    part_id: u64,
    key: Option<&BoundBytes>,
    out: &mut crate::storage::abi::structs::CSiftPartitionEntry,
) -> bool {
    let (_, entry) = sift_manifest_find_key(rel, key);
    *out = crate::storage::abi::structs::CSiftPartitionEntry {
        part_id: entry.part_id,
        key_lo: entry.key_lo,
        key_hi: entry.key_hi,
        manifest_blk: entry.manifest_blk,
        nparts: entry.nparts,
        manifest_gen: entry.manifest_gen,
        l0_slab_blk: entry.l0_slab_blk,
        pend_del_blk: entry.pend_del_blk,
        flags: entry.flags,
        l1_count_low: entry.l1_count_low,
        l0_count: entry.l0_count,
        total_rows: entry.total_rows,
        total_dead: entry.total_dead,
        total_bytes: entry.total_bytes,
        min_xid: entry.min_xid,
        max_xid: entry.max_xid,
        time_min: entry.time_min,
        time_max: entry.time_max,
    };
    entry.part_id == part_id
}
pub fn entry_current_inner(
    rel: &sift_abi::HostRel,
    entry: Option<&SiftPartitionEntry>,
    version: u64,
    ver_out: Option<&mut u64>,
) -> Result<bool, SiftError> {
    if version != 0 {
        let m = sift_f2_pg_col_meta_read_try(rel)?;
        if m.manifest_version == version {
            if let Some(out) = ver_out {
                *out = version;
            }
            return Ok(true);
        }
    }
    let Some(e) = entry else {
        return Ok(false);
    };
    let (cur, now) = find_key_ver_inner(rel, Some(&e.key_lo), false)?;
    let same = e.part_id == now.part_id
        && e.manifest_gen == now.manifest_gen
        && e.manifest_blk == now.manifest_blk
        && e.l0_slab_blk == now.l0_slab_blk
        && e.pend_del_blk == now.pend_del_blk
        && e.flags == now.flags;
    if !same {
        return Ok(false);
    }
    if let Some(out) = ver_out {
        *out = cur;
    }
    Ok(true)
}
pub fn lock_part_inner(
    rel: &sift_abi::HostRel,
    part_id: &mut u64,
    key: &BoundBytes,
) -> Result<(SiftPartitionEntry, HeldHeavyLock), SiftError> {
    let mut lock = PartLock::Change.of(rel, *part_id).hold(LockMode::EXCLUSIVE)?;
    let (_, mut ent) = find_key_ver_inner(rel, Some(key), false)?;
    if ent.part_id != *part_id {
        drop(lock);
        let _split = split_lock(rel).hold(LockMode::SHARE)?;
        *part_id = find_key_ver_inner(rel, Some(key), false)?.1.part_id;
        lock = PartLock::Change.of(rel, *part_id).hold(LockMode::EXCLUSIVE)?;
        ent = find_key_ver_inner(rel, Some(key), false)?.1;
    }
    Ok((ent, lock))
}
pub extern "C" fn sift_manifest_lock_pair(rel: &sift_abi::HostRel, a: u64, b: u64, acquire: bool) {
    pg_call_res(Some(rel), || {
        let lo = a.min(b);
        let hi = a.max(b);
        let ids: &[u64] = if lo == hi { &[lo] } else { &[lo, hi] };
        if acquire {
            for &id in ids {
                PartLock::Change.of(rel, id).acquire(LockMode::EXCLUSIVE)?;
            }
        } else {
            for &id in ids.iter().rev() {
                PartLock::Change.of(rel, id).release(LockMode::EXCLUSIVE);
            }
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_manifest_walk_open(read: *const CSiftStructRead) -> CSiftManifestWalk {
    let (r, rel) = unsafe { (&*read, &*(*read).rel) };
    pg_call_res(Some(rel), || open_walk_from_read(rel, r))
}
pub(crate) fn walk_entries_inner(
    walk: &CSiftManifestWalk,
    mut on_entry: impl FnMut(&SiftPartitionEntry) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    unsafe {
        if walk.inl.is_null() {
            let (found, _) = match_partdir_range(
                walk.root,
                walk.level as u16,
                None,
                None,
                false,
                &mut |blk, lvl| read_dir_buf(&*walk.rel, blk, lvl),
                &mut |ent| on_entry(ent),
            )?;
            return Ok(found);
        }
        let slice = sift_pg_base::guard::opt_slice(walk.inl, walk.ninl.max(0) as usize);
        for ent in slice {
            if on_entry(ent)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_walk_partitions(
    walk: *const CSiftManifestWalk,
    visit_cb: sift_pg_table::types::ManifestPartVisit,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let w = &*walk;
        let rel = &*w.rel;
        pg_call_res(Some(rel), || {
            walk_entries_inner(w, |ent| {
                pg_check_interrupts()?;
                let mut tv = CSiftPartTailView::none(false);
                part_tail_read_captured_inner(rel, ent, w.version, &mut tv)?;
                sift_pg_base::pg::pg_try_call(|| {
                    visit_cb(w.rel, ptr::from_ref(ent).cast(), ptr::from_ref(&tv).cast(), w.version, arg)
                })
            })
        })
    }
}
pub unsafe extern "C" fn sift_manifest_walk_close(walk: *mut CSiftManifestWalk) {
    if !walk.is_null() {
        unsafe {
            free_opt((*walk).inl);
            (*walk).inl = ptr::null_mut();
        }
    }
}
pub(crate) fn open_walk_from_read(
    rel: &sift_abi::HostRel,
    read: &CSiftStructRead,
) -> Result<CSiftManifestWalk, SiftError> {
    let (meta, entries) = read_inline(read)?;
    let (inl, ninl) = match entries {
        Some(entries) => {
            let n = entries.len() as i32;
            (entries.into_raw().cast(), n)
        }
        None => (ptr::null_mut(), 0),
    };
    Ok(CSiftManifestWalk {
        rel: rel.as_ptr(),
        inl,
        ninl,
        root: meta.partdir_root_blk,
        level: meta.partdir_level as i32,
        _pad: 0,
        version: meta.manifest_version,
        npartitions: meta.npartitions,
        _pad2: 0,
    })
}
pub unsafe extern "C" fn sift_manifest_any_partition(
    rel: *mut sift_abi::HostRel,
    match_cb: *const c_void,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let rel_ref = &*rel;
        pg_call_res(Some(rel_ref), || {
            let guard = StructReadGuard::begin(rel_ref)?;
            let walk = open_walk_from_read(rel_ref, guard.as_ref())?;
            type MatchFn = unsafe extern "C" fn(*mut sift_abi::HostRel, *const SiftPartitionEntry, *mut c_void) -> bool;
            let matches: MatchFn = *(&raw const match_cb).cast();
            let res = walk_entries_inner(&walk, |ent| sift_pg_base::pg::pg_try_call(|| matches(rel, ent, arg)));
            free_opt(walk.inl);
            res
        })
    }
}
