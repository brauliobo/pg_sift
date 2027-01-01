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
    sift_mf_pg_col_meta_copy_inline_try, sift_mf_pg_col_meta_read_inline_try, sift_mf_pg_col_meta_recheck_ver_try,
    sift_mf_pg_holdoff, sift_mf_pg_phase_visit, sift_mf_pg_struct_epoch_enter, sift_mf_pg_struct_epoch_leave,
    sift_mf_pg_xlog_catch_release_buf, sift_route_stats, split_lock,
};
use crate::manifest::mf::rt_parts::read_scopes_inner;
use crate::manifest::mf::rt_tail::part_tail_read_captured_inner;
use crate::manifest::mf::state::RelListPages;
use crate::manifest::pg_io::{pg_call_res, pg_check_interrupts, sift_f2_pg_buf_page, sift_f2_pg_col_meta_read_try};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BUFFER;
use sift_f2_manifest::bounds::{BoundBytes, bound_contains};
use sift_f2_manifest::partdir::{leaf_search, validate_partdir_page_buf};
use sift_f2_manifest::partlist_stream::{
    EntryVisitor, find_key_at_with, pack_due_with, read_leaf_from_with, visit_range_with,
};
use sift_f2_manifest::tree_tail::{PartDirTreeState, match_partdir_range};
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftManifestScopeRef, SiftPartitionEntry};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::{BlockNo, SiftError};
use sift_pg_base::pg::{HeldHeavyLock, LockMode, PartLock};
sift_pg_base::pg_backend_local! {
    static CURRENT_READ: Cell<*mut CSiftStructRead> = const { Cell::new(ptr::null_mut()) };
}
/* ---- StructRead guard stack ---- */
pub unsafe extern "C" fn sift_struct_read_meta(rel: *mut sift_abi::HostRel) -> i32 {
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
    let mut meta_buf = unsafe { sift_struct_read_meta(rel.as_ptr()) };
    let holdoff = sift_mf_pg_holdoff();
    if meta_buf == INVALID_BUFFER && (hold_meta || !unsafe { sift_mf_pg_struct_epoch_enter(rel) }) {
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
    if read.meta == INVALID_BUFFER {
        unsafe { sift_mf_pg_struct_epoch_leave(&*read.rel) };
    } else {
        let mut o = outer;
        while !o.is_null() {
            if unsafe { (*o).meta } == read.meta {
                return;
            }
            o = unsafe { (*o).outer };
        }
        sift_mf_pg_xlog_catch_release_buf(read.holdoff, read.meta);
    }
}
pub use sift_pg_table::types::StructReadGuard;
pub unsafe extern "C" fn sift_struct_read_begin(rel: *mut sift_abi::HostRel, read: *mut CSiftStructRead) {
    pg_call_res(unsafe { rel.as_ref() }, || struct_read_push_inner(unsafe { &*rel }, unsafe { &mut *read }, false));
}
pub unsafe fn sift_struct_read_lock(rel: &sift_abi::HostRel, read: *mut CSiftStructRead) {
    pg_call_res(Some(rel), || struct_read_push_inner(rel, unsafe { &mut *read }, true));
}
pub unsafe extern "C" fn sift_struct_read_end(read: *mut CSiftStructRead) {
    if !read.is_null() {
        struct_read_end_inner(unsafe { &*read });
    }
}
/* ---- Meta & Dir page reads ---- */
pub fn mf_read_meta_inner(
    read: &CSiftStructRead,
    inl: Option<(&mut *mut SiftPartitionEntry, &mut c_int)>,
) -> Result<SiftColMetaPageData, SiftError> {
    let mut meta = SiftColMetaPageData::default();
    if read.meta == INVALID_BUFFER {
        match inl {
            None => unsafe {
                sift_pg_base::host_result!(sift_f2_pg_col_meta_read_try(sift_pg_base::pg::held(read.rel), &mut meta))
            }?,
            Some((inl_out, ninl_out)) => {
                unsafe { sift_mf_pg_col_meta_read_inline_try(&*read.rel, &mut meta, inl_out, ninl_out) }?
            }
        }
        return Ok(meta);
    }
    if let Some((inl_out, ninl_out)) = inl {
        unsafe { sift_mf_pg_col_meta_copy_inline_try(read.meta, inl_out, ninl_out) }?;
    }
    let page = unsafe { sift_f2_pg_buf_page(read.meta) };
    meta = unsafe { (*page.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>()).clone() };
    Ok(meta)
}
pub(crate) fn recheck_version_inner(r: &CSiftStructRead) -> Result<u64, SiftError> {
    if r.meta == INVALID_BUFFER {
        let mut ver = 0u64;
        unsafe { sift_mf_pg_col_meta_recheck_ver_try(&*r.rel, &mut ver) }?;
        Ok(ver)
    } else {
        let page = unsafe { sift_f2_pg_buf_page(r.meta) };
        Ok(unsafe { (*page.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>()).manifest_version })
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
    let meta = mf_read_meta_inner(guard.as_ref(), None)?;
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
    let (mut inl, mut ninl) = (ptr::null_mut(), 0i32);
    let meta = mf_read_meta_inner(read, Some((&mut inl, &mut ninl)))?;
    let mut out = CSiftManifestRead { version: meta.manifest_version, ..CSiftManifestRead::default() };
    if !inl.is_null() {
        let slice = unsafe { sift_pg_base::guard::opt_slice(inl, ninl.max(0) as usize) };
        let lo_p = lo.map_or(ptr::null(), |b| b.as_ptr());
        let hi_p = hi.map_or(ptr::null(), |b| b.as_ptr());
        let mut kept = Vec::with_capacity(slice.len());
        for e in slice {
            if (!pack || entry_pack_count(e) > 0)
                && unsafe { sift_manifest_overlaps(e.key_lo.as_ptr(), e.key_hi.as_ptr(), lo_p, hi_p) }
            {
                kept.push(*e);
            }
        }
        unsafe { free_opt(inl) };
        out.entries = unsafe { palloc_copy(&kept, true)?.cast() };
        out.n = kept.len() as i32;
    } else {
        let (ents, pages) =
            collect_range_inner(unsafe { &*read.rel }, meta.partdir_root_blk, meta.partdir_level as u16, lo, hi, pack)?;
        out.entries = unsafe { palloc_copy(&ents, true)?.cast() };
        out.n = ents.len() as i32;
        out.pages = pages;
    }
    Ok((out, meta))
}
pub(crate) fn read_range_guarded(
    rel: &sift_abi::HostRel,
    lo: *const u8,
    hi: *const u8,
    pack: bool,
    page: *mut SiftColMetaPageData,
    scopes: *mut *mut SiftManifestScopeRef,
    nscopes: *mut c_int,
) -> Result<CSiftManifestRead, SiftError> {
    #[cfg(feature = "testing")]
    if lo.is_null() && hi.is_null() && !pack {
        unsafe { sift_test_manifest_full_reads += 1 };
    }
    let guard = StructReadGuard::begin(rel)?;
    let lo_b = unsafe { lo.cast::<BoundBytes>().as_ref() };
    let hi_b = unsafe { hi.cast::<BoundBytes>().as_ref() };
    let (out, meta) = read_range_inner(guard.as_ref(), lo_b, hi_b, pack)?;
    if !page.is_null() {
        unsafe { *page = meta.clone() };
    }
    if !scopes.is_null() {
        let refs = read_scopes_inner(rel, &meta)?;
        unsafe {
            *scopes = crate::manifest::aux::host_alloc_copy(&refs)?;
            sift_pg_base::guard::write_opt(nscopes, refs.len() as c_int);
        }
    }
    Ok(out)
}
pub unsafe extern "C" fn sift_rs_manifest_read_range_impl(
    rel: *mut sift_abi::HostRel,
    lo: *const u8,
    hi: *const u8,
) -> CSiftManifestRead {
    pg_call_res(unsafe { rel.as_ref() }, || {
        read_range_guarded(unsafe { &*rel }, lo, hi, false, ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
    })
}
pub(crate) fn manifest_pack_due_inner(rel: &sift_abi::HostRel) -> Result<bool, SiftError> {
    let guard = StructReadGuard::begin(rel)?;
    let meta = mf_read_meta_inner(guard.as_ref(), None)?;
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
    let meta = mf_read_meta_inner(guard.as_ref(), None)?;
    let (entries, pages, path_hi) = read_leaf_from_with(
        BlockNo::new(meta.partdir_root_blk),
        meta.partdir_level as u16,
        lo_b,
        &mut RelListPages(rel),
    )?;
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_manifest_dir_visits += pages as u64
    };
    Ok(CSiftManifestRead {
        entries: unsafe { palloc_copy(&entries, false)?.cast() },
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
            let meta = (*page.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>()).clone();
            let mut ent = SiftPartitionEntry::default();
            if meta.inline_len != 0 {
                let (mut inl, mut ninl) = (ptr::null_mut(), 0i32);
                sift_mf_pg_col_meta_copy_inline_try(pin.as_ref().meta, &mut inl, &mut ninl)?;
                let idx = match key {
                    None => 0usize,
                    Some(k) => leaf_search(sift_pg_base::guard::opt_slice(inl, ninl.max(0) as usize), k),
                };
                ent = *inl.add(idx);
                free_opt(inl);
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
pub unsafe fn sift_manifest_find_entry(
    rel: &sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    out: *mut SiftPartitionEntry,
) -> bool {
    unsafe { sift_manifest_find_entry_ver(rel.as_ptr(), part_id, key_lo, out, ptr::null_mut()) }
}
pub fn entry_current_inner(
    rel: &sift_abi::HostRel,
    entry: Option<&SiftPartitionEntry>,
    version: u64,
    ver_out: Option<&mut u64>,
) -> Result<bool, SiftError> {
    if version != 0 {
        let m = sift_pg_base::guard::host_out(SiftColMetaPageData::default(), |output, eb| unsafe {
            sift_f2_pg_col_meta_read_try(rel, output, eb)
        })?;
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
pub unsafe extern "C" fn sift_manifest_lock_pair(rel: *mut sift_abi::HostRel, a: u64, b: u64, acquire: bool) {
    pg_call_res(unsafe { rel.as_ref() }, || {
        let lo = a.min(b);
        let hi = a.max(b);
        let ids: &[u64] = if lo == hi { &[lo] } else { &[lo, hi] };
        if acquire {
            for &id in ids {
                unsafe { PartLock::Change.of(&*rel, id).acquire(LockMode::EXCLUSIVE) }?;
            }
        } else {
            for &id in ids.iter().rev() {
                unsafe { PartLock::Change.of(&*rel, id).release(LockMode::EXCLUSIVE) };
            }
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_manifest_walk_open(read: *const CSiftStructRead) -> CSiftManifestWalk {
    let r = unsafe { &*read };
    pg_call_res(unsafe { r.rel.as_ref() }, || {
        let (mut inl, mut ninl) = (ptr::null_mut(), 0i32);
        let meta = mf_read_meta_inner(r, Some((&mut inl, &mut ninl)))?;
        Ok(CSiftManifestWalk {
            rel: r.rel,
            inl,
            ninl,
            root: meta.partdir_root_blk,
            level: meta.partdir_level as i32,
            _pad: 0,
            version: meta.manifest_version,
            npartitions: meta.npartitions,
            _pad2: 0,
        })
    })
}
pub(crate) fn walk_entries_inner(
    walk: &CSiftManifestWalk,
    mut on_entry: impl FnMut(&SiftPartitionEntry) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    if walk.inl.is_null() {
        let (found, _) = match_partdir_range(
            walk.root,
            walk.level as u16,
            None,
            None,
            false,
            &mut |blk, lvl| read_dir_buf(unsafe { &*walk.rel }, blk, lvl),
            &mut |ent| on_entry(ent),
        )?;
        return Ok(found);
    }
    let slice = unsafe { sift_pg_base::guard::opt_slice(walk.inl, walk.ninl.max(0) as usize) };
    for ent in slice {
        if on_entry(ent)? {
            return Ok(true);
        }
    }
    Ok(false)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_walk_partitions(
    walk: *const CSiftManifestWalk,
    visit_cb: sift_pg_table::types::ManifestPartVisit,
    arg: *mut c_void,
) -> bool {
    let w = unsafe { &*walk };
    pg_call_res(unsafe { w.rel.as_ref() }, || {
        walk_entries_inner(w, |ent| {
            pg_check_interrupts()?;
            let mut tv = CSiftPartTailView::none(false);
            part_tail_read_captured_inner(unsafe { &*w.rel }, ent, w.version, &mut tv)?;
            unsafe {
                sift_pg_base::pg::pg_try_call(|| {
                    visit_cb(w.rel, ptr::from_ref(ent).cast(), ptr::from_ref(&tv).cast(), w.version, arg)
                })
            }
        })
    })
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
    let (mut inl, mut ninl) = (ptr::null_mut(), 0i32);
    let meta = mf_read_meta_inner(read, Some((&mut inl, &mut ninl)))?;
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
    pg_call_res(unsafe { rel.as_ref() }, || {
        let guard = StructReadGuard::begin(unsafe { &*rel })?;
        let walk = open_walk_from_read(unsafe { &*rel }, guard.as_ref())?;
        type MatchFn = unsafe extern "C" fn(*mut sift_abi::HostRel, *const SiftPartitionEntry, *mut c_void) -> bool;
        let matches: MatchFn = unsafe { *(&raw const match_cb).cast() };
        let res = walk_entries_inner(&walk, |ent| unsafe { sift_pg_base::pg::pg_try_call(|| matches(rel, ent, arg)) });
        unsafe { free_opt(walk.inl) };
        res
    })
}
