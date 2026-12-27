//! Format 2 Manifest read, route, walk, and partition-lock runtime
//! (split from `mf_rt_aux.rs` to stay well under 1000 LOC).

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::INVALID_BUFFER;
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::partlist_stream::{
    collect_range_with, find_key_at_with, pack_due_with, read_leaf_from_with,
};
use sift_f2_manifest::tree_tail::PartDirTreeState;
use sift_f2_manifest::tree_tail::match_partdir_range;
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftManifestScopeRef, SiftPartitionEntry};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{BlockNo, SiftError};

use crate::manifest::CSiftPartTailView;
use crate::manifest::core::sift_manifest_contains;
use crate::manifest::core::sift_manifest_overlaps;
use crate::manifest::mf::io::CSiftManifestRead;
use crate::manifest::mf::io::CSiftManifestRoute;
use crate::manifest::mf::io::CSiftManifestWalk;
use crate::manifest::mf::io::CSiftStructRead;
use crate::manifest::mf::io::MfTree;
use crate::manifest::mf::io::SIFT_PARTDIR_MAGIC;
use crate::manifest::mf::io::SIFT_PT_PARTDIR;
use crate::manifest::mf::io::ZERO_BOUND;
use crate::manifest::mf::io::entry_pack_count;
use crate::manifest::mf::io::free_opt;
use crate::manifest::mf::io::palloc_copy;
use crate::manifest::mf::io::read_image_inner;
use crate::manifest::mf::io::sift_mf_pg_bump_meta_locks;
use crate::manifest::mf::io::sift_mf_pg_col_meta_copy_inline_try;
use crate::manifest::mf::io::sift_mf_pg_col_meta_read_inline_try;
use crate::manifest::mf::io::sift_mf_pg_col_meta_recheck_ver_try;
use crate::manifest::mf::io::sift_mf_pg_holdoff;
use crate::manifest::mf::io::sift_mf_pg_match_cb_try;
use crate::manifest::mf::io::sift_mf_pg_part_lock_release;
use crate::manifest::mf::io::sift_mf_pg_part_lock_try;
use crate::manifest::mf::io::sift_mf_pg_phase_visit;
use crate::manifest::mf::io::sift_mf_pg_plan_match_cb_try;
use crate::manifest::mf::io::sift_mf_pg_split_lock_try;
use crate::manifest::mf::io::sift_mf_pg_split_unlock;
use crate::manifest::mf::io::sift_mf_pg_struct_epoch_enter;
use crate::manifest::mf::io::sift_mf_pg_struct_epoch_leave;
use crate::manifest::mf::io::sift_mf_pg_visit_part_cb_try;
use crate::manifest::mf::io::sift_mf_pg_xlog_catch_release_buf;
use crate::manifest::mf::io::sift_route_stats;
#[cfg(feature = "testing")]
use crate::manifest::mf::io::sift_test_manifest_dir_visits;
#[cfg(feature = "testing")]
use crate::manifest::mf::io::sift_test_manifest_full_reads;
use crate::manifest::mf::rt_parts::read_scopes_inner;
use crate::manifest::mf::rt_tail::part_tail_read_captured_inner;
use crate::manifest::ops::sift_rs_mf_leaf_search;
use crate::manifest::ops::sift_rs_mf_validate_dir_page;
use crate::manifest::pg_io::BUFFER_LOCK_SHARE;
use crate::manifest::pg_io::PgBuf;
use crate::manifest::pg_io::pg_call_res;
use crate::manifest::pg_io::pg_check_interrupts;
use crate::manifest::pg_io::sift_f2_pg_buf_page;
use crate::manifest::pg_io::sift_f2_pg_col_meta_read_try;
thread_local! {
    static CURRENT_READ: Cell<*mut CSiftStructRead> = const { Cell::new(ptr::null_mut()) };
}

/* ---- StructRead guard stack ---- */

#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_struct_read_active() -> bool {
    !CURRENT_READ.with(Cell::get).is_null()
}

pub fn struct_read_push_inner(
    rel: *mut sift_abi::HostRel,
    read: &mut CSiftStructRead,
    hold_meta: bool,
) -> Result<(), SiftError> {
    let prev = CURRENT_READ.with(Cell::get);
    let mut meta_buf = unsafe { sift_struct_read_meta(rel) };
    let holdoff = sift_mf_pg_holdoff();
    if meta_buf == INVALID_BUFFER && (hold_meta || !unsafe { sift_mf_pg_struct_epoch_enter(rel) }) {
        let b = PgBuf::lock_meta(rel, BUFFER_LOCK_SHARE)?;
        meta_buf = b.into_raw();
        sift_mf_pg_bump_meta_locks();
    }
    *read = CSiftStructRead {
        rel,
        meta: meta_buf,
        holdoff,
        outer: prev,
    };
    CURRENT_READ.with(|c| c.set(read as *mut CSiftStructRead));
    Ok(())
}

pub fn struct_read_end_inner(read: &CSiftStructRead) {
    let outer = read.outer;
    CURRENT_READ.with(|c| c.set(outer));
    if read.meta == INVALID_BUFFER {
        unsafe { sift_mf_pg_struct_epoch_leave(read.rel) };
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_read_begin(
    rel: *mut sift_abi::HostRel,
    read: *mut CSiftStructRead,
) {
    pg_call_res(rel, || {
        struct_read_push_inner(rel, unsafe { &mut *read }, false)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_struct_read_lock(
    rel: *mut sift_abi::HostRel,
    read: *mut CSiftStructRead,
) {
    pg_call_res(rel, || {
        struct_read_push_inner(rel, unsafe { &mut *read }, true)
    });
}

#[unsafe(no_mangle)]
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
                sift_pg_base::host_result!(sift_f2_pg_col_meta_read_try(read.rel, &mut meta))
            }?,
            Some((inl_out, ninl_out)) => unsafe {
                sift_mf_pg_col_meta_read_inline_try(read.rel, &mut meta, inl_out, ninl_out)
            }?,
        }
        return Ok(meta);
    }
    if let Some((inl_out, ninl_out)) = inl {
        unsafe { sift_mf_pg_col_meta_copy_inline_try(read.meta, inl_out, ninl_out) }?;
    }
    let page = unsafe { sift_f2_pg_buf_page(read.meta) };
    meta = unsafe {
        (*page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>())
        .clone()
    };
    Ok(meta)
}

pub(crate) fn recheck_version_inner(r: &CSiftStructRead) -> Result<u64, SiftError> {
    if r.meta == INVALID_BUFFER {
        let mut ver = 0u64;
        unsafe { sift_mf_pg_col_meta_recheck_ver_try(r.rel, &mut ver) }?;
        Ok(ver)
    } else {
        let page = unsafe { sift_f2_pg_buf_page(r.meta) };
        Ok(unsafe {
            (*page
                .add(SIFT_PAGE_DATA_OFFSET)
                .cast::<SiftColMetaPageData>())
            .manifest_version
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_recheck_version(read: *const CSiftStructRead) -> u64 {
    let r = unsafe { &*read };
    pg_call_res(r.rel, || recheck_version_inner(r))
}

pub fn read_dir_buf(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    level: u16,
) -> Result<[u8; BLCKSZ], SiftError> {
    sift_mf_pg_phase_visit(2);
    let mut img = [0u8; BLCKSZ];
    read_image_inner(
        rel,
        blk,
        SIFT_PT_PARTDIR,
        SIFT_PARTDIR_MAGIC,
        0,
        0,
        &mut img,
    )?;
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_manifest_dir_visits += 1
    };
    unsafe { sift_rs_mf_validate_dir_page(img.as_ptr(), blk, level) }?;
    Ok(img)
}

pub(crate) fn read_tree_paths_inner(
    rel: *mut sift_abi::HostRel,
    keys: &[BoundBytes],
) -> Result<MfTree, SiftError> {
    let guard = StructReadGuard::begin(rel)?;
    let meta = mf_read_meta_inner(guard.as_ref(), None)?;
    let state = PartDirTreeState::load(
        meta.partdir_root_blk,
        meta.partdir_level as u16,
        keys,
        |blk, lvl| read_dir_buf(rel, blk, lvl),
    )?;
    Ok(MfTree { meta, state })
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_rs_test_f2_middle_leaf(rel: *mut sift_abi::HostRel) -> u32 {
    pg_call_res(rel, || {
        let t = read_tree_paths_inner(rel, &[])?;
        Ok(t.state.leaves[t.state.leaves.len() / 2].child_blk)
    })
}

/* ---- Directory range, lookup, route, lock, walk ---- */

pub fn find_key_at_inner(
    rel: *mut sift_abi::HostRel,
    meta: &SiftColMetaPageData,
    key: Option<&BoundBytes>,
) -> Result<(SiftPartitionEntry, i32), SiftError> {
    let mut reader =
        |blk: BlockNo, pt: SiftPageType, magic: u32, g: u64, pid: u32, buf: &mut [u8; BLCKSZ]| {
            read_image_inner(rel, blk.as_u32(), pt as u16, magic, g, pid, buf)
        };
    let (entry, pages) = find_key_at_with(
        BlockNo::new(meta.partdir_root_blk),
        meta.partdir_level as u16,
        key,
        &mut reader,
    )?;
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_manifest_dir_visits += pages as u64
    };
    Ok((entry, pages as i32))
}

pub fn collect_range_inner(
    rel: *mut sift_abi::HostRel,
    root_blk: u32,
    root_level: u16,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack_only: bool,
) -> Result<(Vec<SiftPartitionEntry>, i32), SiftError> {
    let mut reader =
        |blk: BlockNo, pt: SiftPageType, magic: u32, g: u64, pid: u32, buf: &mut [u8; BLCKSZ]| {
            read_image_inner(rel, blk.as_u32(), pt as u16, magic, g, pid, buf)
        };
    let (entries, pages) = collect_range_with(
        BlockNo::new(root_blk),
        root_level,
        lo,
        hi,
        pack_only,
        &mut reader,
    )?;
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_manifest_dir_visits += pages as u64
    };
    Ok((entries, pages as i32))
}

pub(crate) fn read_range_inner(
    read: &CSiftStructRead,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack: bool,
) -> Result<(CSiftManifestRead, SiftColMetaPageData), SiftError> {
    let mut inl = ptr::null_mut();
    let mut ninl = 0i32;
    let meta = mf_read_meta_inner(read, Some((&mut inl, &mut ninl)))?;
    let mut out = CSiftManifestRead {
        version: meta.manifest_version,
        ..CSiftManifestRead::default()
    };
    if !inl.is_null() {
        let slice = unsafe { core::slice::from_raw_parts(inl, ninl as usize) };
        let lo_p = lo.map_or(ptr::null(), |b| b.as_ptr());
        let hi_p = hi.map_or(ptr::null(), |b| b.as_ptr());
        let mut kept = Vec::with_capacity(slice.len());
        for e in slice {
            if (!pack || entry_pack_count(e) > 0)
                && unsafe {
                    sift_manifest_overlaps(e.key_lo.as_ptr(), e.key_hi.as_ptr(), lo_p, hi_p)
                }
            {
                kept.push(*e);
            }
        }
        unsafe { free_opt(inl) };
        out.entries = unsafe { palloc_copy(&kept, true)?.cast() };
        out.n = kept.len() as c_int;
    } else {
        let (ents, pages) = collect_range_inner(
            read.rel,
            meta.partdir_root_blk,
            meta.partdir_level as u16,
            lo,
            hi,
            pack,
        )?;
        out.entries = unsafe { palloc_copy(&ents, true)?.cast() };
        out.n = ents.len() as c_int;
        out.pages = pages;
    }
    Ok((out, meta))
}

pub(crate) fn read_range_guarded(
    rel: *mut sift_abi::HostRel,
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
        let mut sc = ptr::null_mut();
        let mut nsc = 0i32;
        read_scopes_inner(rel, &meta, &mut sc, &mut nsc)?;
        unsafe {
            *scopes = sc;
            sift_pg_base::guard::write_opt(nscopes, nsc);
        }
    }
    Ok(out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_manifest_read_range_impl(
    rel: *mut sift_abi::HostRel,
    lo: *const u8,
    hi: *const u8,
) -> CSiftManifestRead {
    pg_call_res(rel, || {
        read_range_guarded(
            rel,
            lo,
            hi,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    })
}

pub(crate) fn manifest_pack_due_inner(rel: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    let guard = StructReadGuard::begin(rel)?;
    let meta = mf_read_meta_inner(guard.as_ref(), None)?;
    let mut reader =
        |blk: BlockNo, pt: SiftPageType, magic: u32, g: u64, pid: u32, buf: &mut [u8; BLCKSZ]| {
            read_image_inner(rel, blk.as_u32(), pt as u16, magic, g, pid, buf)
        };
    let (due, visited) = pack_due_with(
        meta.common.compat_flags,
        BlockNo::new(meta.partdir_root_blk),
        meta.partdir_level as u16,
        &mut reader,
    )?;
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_manifest_dir_visits += visited as u64
    };
    let _ = visited;
    Ok(due)
}

pub(crate) unsafe fn sift_manifest_pack_due(rel: *mut sift_abi::HostRel) -> bool {
    pg_call_res(rel, || manifest_pack_due_inner(rel))
}

pub(crate) fn read_leaf_from_inner(
    rel: *mut sift_abi::HostRel,
    lo: *const u8,
) -> Result<CSiftManifestRead, SiftError> {
    let guard = StructReadGuard::begin(rel)?;
    let meta = mf_read_meta_inner(guard.as_ref(), None)?;
    let lo_b = unsafe { &*lo.cast::<BoundBytes>() };
    let mut reader =
        |blk: BlockNo, pt: SiftPageType, magic: u32, g: u64, pid: u32, buf: &mut [u8; BLCKSZ]| {
            read_image_inner(rel, blk.as_u32(), pt as u16, magic, g, pid, buf)
        };
    let (entries, pages, path_hi) = read_leaf_from_with(
        BlockNo::new(meta.partdir_root_blk),
        meta.partdir_level as u16,
        lo_b,
        &mut reader,
    )?;
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_manifest_dir_visits += pages as u64
    };
    Ok(CSiftManifestRead {
        entries: unsafe { palloc_copy(&entries, false)?.cast() },
        n: entries.len() as c_int,
        pages: pages as c_int,
        version: meta.manifest_version,
        path_hi: path_hi.as_u32(),
        _pad0: 0,
    })
}

pub(crate) unsafe fn sift_manifest_read_leaf_from(
    rel: *mut sift_abi::HostRel,
    lo: *const u8,
) -> CSiftManifestRead {
    pg_call_res(rel, || read_leaf_from_inner(rel, lo))
}

pub fn find_key_ver_inner(
    rel: *mut sift_abi::HostRel,
    key: Option<&BoundBytes>,
    record_route_stats: bool,
) -> Result<(u64, SiftPartitionEntry), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let _guard = StructReadGuard::begin(rel)?;
        let (meta, mut out) = {
            let pin = StructReadGuard::lock(rel)?;
            let page = sift_f2_pg_buf_page(pin.as_ref().meta);
            let meta = (*page
                .add(SIFT_PAGE_DATA_OFFSET)
                .cast::<SiftColMetaPageData>())
            .clone();
            let mut ent = SiftPartitionEntry::default();
            if meta.inline_len != 0 {
                let mut inl = ptr::null_mut();
                let mut ninl = 0i32;
                sift_mf_pg_col_meta_copy_inline_try(pin.as_ref().meta, &mut inl, &mut ninl)?;
                let idx = match key {
                    None => 0usize,
                    Some(k) => sift_rs_mf_leaf_search(inl, ninl, k.as_ptr()) as usize,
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

pub(crate) unsafe fn sift_manifest_find_key_ver(
    rel: *mut sift_abi::HostRel,
    key: *const u8,
    out: *mut SiftPartitionEntry,
) -> u64 {
    pg_call_res(rel, || {
        let (ver, ent) =
            find_key_ver_inner(rel, unsafe { key.cast::<BoundBytes>().as_ref() }, false)?;
        unsafe { *out = ent };
        Ok(ver)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_find_key(
    rel: *mut sift_abi::HostRel,
    key: *const u8,
    out: *mut SiftPartitionEntry,
) {
    let _ = unsafe { sift_manifest_find_key_ver(rel, key, out) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_route(
    rel: *mut sift_abi::HostRel,
    route: *mut CSiftManifestRoute,
    key: *const u8,
) -> *const SiftPartitionEntry {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pg_call_res(rel, || {
            let r = &mut *route;
            if r.entry.part_id != 0 {
                if sift_manifest_contains(r.entry.key_lo.as_ptr(), r.entry.key_hi.as_ptr(), key) {
                    return Ok(&raw const r.entry);
                }
                sift_route_stats.misses += 1;
            }
            let (ver, ent) = find_key_ver_inner(rel, key.cast::<BoundBytes>().as_ref(), true)?;
            r.entry = ent;
            r.version = ver;
            Ok(&raw const r.entry)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_route_check(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    lo: *const u8,
    hi: *const u8,
    out: *mut SiftPartitionEntry,
) -> bool {
    pg_call_res(rel, || {
        let lo_b = unsafe { &*lo.cast::<BoundBytes>() };
        let (_, ent) = find_key_ver_inner(rel, Some(lo_b), true)?;
        unsafe {
            *out = ent;
            sift_route_stats.checks += 1;
        }
        let hi_ok = match unsafe { hi.cast::<BoundBytes>().as_ref() } {
            None => ent.key_hi == ZERO_BOUND,
            Some(h) => ent.key_hi == *h,
        };
        if ent.part_id == part_id && ent.key_lo == *lo_b && hi_ok {
            Ok(true)
        } else {
            unsafe { sift_route_stats.moved += 1 };
            Ok(false)
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_find_entry_ver(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    out: *mut SiftPartitionEntry,
    ver_out: *mut u64,
) -> bool {
    let ver = unsafe { sift_manifest_find_key_ver(rel, key_lo, out) };
    // SAFETY: caller guarantees `ver_out` is writable when non-null.
    unsafe {
        sift_pg_base::guard::write_opt(ver_out, ver);
        (*out).part_id == part_id
    }
}

pub(crate) unsafe extern "C" fn sift_manifest_find_entry(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    out: *mut SiftPartitionEntry,
) -> bool {
    unsafe { sift_manifest_find_entry_ver(rel, part_id, key_lo, out, ptr::null_mut()) }
}

pub fn entry_current_inner(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    version: u64,
    ver_out: *mut u64,
) -> Result<bool, SiftError> {
    if version != 0 {
        let m =
            sift_pg_base::guard::host_out(SiftColMetaPageData::default(), |output, eb| unsafe {
                sift_f2_pg_col_meta_read_try(rel, output, eb)
            })?;
        if m.manifest_version == version {
            // SAFETY: caller guarantees `ver_out` is writable when non-null.
            unsafe { sift_pg_base::guard::write_opt(ver_out, version) };
            return Ok(true);
        }
    }
    let Some(e) = (unsafe { entry.as_ref() }) else {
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
    // SAFETY: caller guarantees `ver_out` is writable when non-null.
    unsafe { sift_pg_base::guard::write_opt(ver_out, cur) };
    Ok(true)
}

pub fn lock_part_inner(
    rel: *mut sift_abi::HostRel,
    part_id: &mut u64,
    key: &BoundBytes,
) -> Result<SiftPartitionEntry, SiftError> {
    struct MfReadPartLockGuard {
        rel: *mut sift_abi::HostRel,
        part_id: u64,
        held: bool,
        pinned: bool,
    }
    impl Drop for MfReadPartLockGuard {
        fn drop(&mut self) {
            if self.held {
                unsafe { sift_mf_pg_part_lock_release(self.rel, self.part_id, true) };
            }
            if self.pinned {
                unsafe { sift_mf_pg_split_unlock(self.rel, false) };
            }
        }
    }
    let mut g = MfReadPartLockGuard {
        rel,
        part_id: *part_id,
        held: false,
        pinned: false,
    };
    unsafe { sift_mf_pg_part_lock_try(rel, g.part_id, true) }?;
    g.held = true;
    let (_, mut ent) = find_key_ver_inner(rel, Some(key), false)?;
    if ent.part_id != g.part_id {
        unsafe { sift_mf_pg_part_lock_release(rel, g.part_id, true) };
        g.held = false;
        unsafe { sift_mf_pg_split_lock_try(rel, false) }?;
        g.pinned = true;
        let (_, e2) = find_key_ver_inner(rel, Some(key), false)?;
        g.part_id = e2.part_id;
        *part_id = e2.part_id;
        unsafe { sift_mf_pg_part_lock_try(rel, g.part_id, true) }?;
        g.held = true;
        let (_, e3) = find_key_ver_inner(rel, Some(key), false)?;
        ent = e3;
        unsafe { sift_mf_pg_split_unlock(rel, false) };
        g.pinned = false;
    }
    g.held = false;
    Ok(ent)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_lock_part(
    rel: *mut sift_abi::HostRel,
    part_id: *mut u64,
    key_lo: *mut *const u8,
    entry: *mut SiftPartitionEntry,
) {
    pg_call_res(rel, || {
        let key = unsafe { *(*key_lo).cast::<BoundBytes>() };
        let ent = lock_part_inner(rel, unsafe { &mut *part_id }, &key)?;
        unsafe {
            *entry = ent;
            *key_lo = (*entry).key_lo.as_ptr();
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_lock_pair(
    rel: *mut sift_abi::HostRel,
    a: u64,
    b: u64,
    acquire: bool,
) {
    pg_call_res(rel, || {
        let lo = a.min(b);
        let hi = a.max(b);
        let ids: &[u64] = if lo == hi { &[lo] } else { &[lo, hi] };
        if acquire {
            for &id in ids {
                unsafe { sift_mf_pg_part_lock_try(rel, id, true) }?;
            }
        } else {
            for &id in ids.iter().rev() {
                unsafe { sift_mf_pg_part_lock_release(rel, id, true) };
            }
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_walk_open(
    read: *const CSiftStructRead,
) -> CSiftManifestWalk {
    let r = unsafe { &*read };
    pg_call_res(r.rel, || {
        let mut inl = ptr::null_mut();
        let mut ninl = 0i32;
        let meta = mf_read_meta_inner(r, Some((&mut inl, &mut ninl)))?;
        Ok(CSiftManifestWalk {
            rel: r.rel,
            inl,
            ninl,
            root: meta.partdir_root_blk,
            level: meta.partdir_level as c_int,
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
            &mut |blk, lvl| read_dir_buf(walk.rel, blk, lvl),
            &mut |ent| on_entry(ent),
        )?;
        return Ok(found);
    }
    let slice = unsafe { core::slice::from_raw_parts(walk.inl, walk.ninl as usize) };
    for ent in slice {
        if on_entry(ent)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) unsafe fn sift_manifest_walk_matching_partitions(
    walk: *const CSiftManifestWalk,
    match_cb: *const c_void,
    visit_cb: *const c_void,
    arg: *mut sift_abi::HostF2Scan,
) -> bool {
    let w = unsafe { &*walk };
    pg_call_res(w.rel, || {
        walk_entries_inner(w, |ent| {
            pg_check_interrupts()?;
            if !match_cb.is_null() {
                let mut ok = false;
                unsafe { sift_mf_pg_plan_match_cb_try(ent, match_cb, arg, &mut ok) }?;
                if !ok {
                    return Ok(false);
                }
            }
            let mut tv = CSiftPartTailView::none(false);
            part_tail_read_captured_inner(w.rel, ent, w.version, &mut tv)?;
            let mut stop = false;
            unsafe {
                sift_mf_pg_visit_part_cb_try(w.rel, ent, &tv, w.version, visit_cb, arg, &mut stop)
            }?;
            Ok(stop)
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_walk_partitions(
    walk: *const CSiftManifestWalk,
    visit_cb: *const c_void,
    arg: *mut sift_abi::HostF2Scan,
) -> bool {
    unsafe { sift_manifest_walk_matching_partitions(walk, ptr::null(), visit_cb, arg) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_walk_close(walk: *mut CSiftManifestWalk) {
    if !walk.is_null() {
        unsafe {
            free_opt((*walk).inl);
            (*walk).inl = ptr::null_mut();
        }
    }
}

pub(crate) fn open_walk_from_read(
    rel: *mut sift_abi::HostRel,
    read: &CSiftStructRead,
) -> Result<CSiftManifestWalk, SiftError> {
    let mut inl = ptr::null_mut();
    let mut ninl = 0i32;
    let meta = mf_read_meta_inner(read, Some((&mut inl, &mut ninl)))?;
    Ok(CSiftManifestWalk {
        rel,
        inl,
        ninl,
        root: meta.partdir_root_blk,
        level: meta.partdir_level as c_int,
        _pad: 0,
        version: meta.manifest_version,
        npartitions: meta.npartitions,
        _pad2: 0,
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_any_partition(
    rel: *mut sift_abi::HostRel,
    match_cb: *const c_void,
    arg: *mut c_void,
) -> bool {
    pg_call_res(rel, || {
        let guard = StructReadGuard::begin(rel)?;
        let walk = open_walk_from_read(rel, guard.as_ref())?;
        let res = walk_entries_inner(&walk, |ent| {
            let mut matched = false;
            unsafe { sift_mf_pg_match_cb_try(rel, ent, match_cb, arg, &mut matched) }?;
            Ok(matched)
        });
        unsafe { free_opt(walk.inl) };
        res
    })
}
