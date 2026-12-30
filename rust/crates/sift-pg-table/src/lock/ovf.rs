use crate::lock::ovf_hash::{
    COvfHashPage, COvfRoot, CStripeView, IsTransactionState, OVF_AREA, OVF_EMPTIED, OVF_OWNER,
    OVF_SPARE, dsa_addr, dsa_free, ensure_area, find_tagged_slice, in_table_ptr, is_root,
    ovf_hash_delete_key, ovf_hash_find, ovf_hash_insert, ovf_hash_rebuild, push_emptied,
    read_stripe_view, reset_tagged, root_chunk, root_chunk_dp, root_chunk_set,
    sift_r3_ovf_chunks_out_add, sift_r3_ovf_chunks_out_read, sift_r3_ovf_dsa_alloc_chunk,
    sift_r3_ovf_handle_of, sift_r3_ovf_kept_read, sift_r3_ovf_kept_write,
    sift_r3_ovf_point_spare_taken, sift_r3_ovf_stripe_lwlock, sift_r3_ovf_total_n_add, take_spare,
};
pub use crate::lock::ovf_hash::{
    CSiftRowLockChunk, CSiftRowLockCount, SIFT_ROWLOCK_BUCKETS, SIFT_ROWLOCK_CHUNK_ENTRIES,
};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_table_am::lock_ovf::{
    OVF_HPAGE_MASK, OVF_HPAGE_SHIFT, OVF_ROOT_DIR_PAGES, OVF_ROOT_HASH_PAGES, OVF_ROOT_MAGIC,
    root_can_drop_dir, root_chunk_cap, root_max_entries, root_needs_dir_spare,
    root_needs_hash_spare, root_needs_rehash, root_should_shrink_hash, slot_pack,
};
use sift_table_f2::lock::{RowLockEntry, RowLockKey, SIFT_ROWLOCK_COMMITTED_UPD};
pub unsafe fn sift_rowlock_area_map(t: *mut crate::leaf::lock::CSiftRowLockTable) {
    let has_handle = OVF_AREA.get().is_null()
        && unsafe { sift_r3_ovf_handle_of(t) != 0 && IsTransactionState() };
    if has_handle {
        let _ = ensure_area(t, true);
    }
}
pub fn sift_rowlock_area_mapped() -> bool {
    !OVF_AREA.get().is_null()
}
pub unsafe fn sift_rowlock_stripe_acquire(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    mode: c_int,
) {
    unsafe {
        let need_map = {
            sift_r3_ovf_stripe_lwlock(t, si, mode, true);
            let v = read_stripe_view(t, si);
            OVF_AREA.get().is_null() && *v.overflow != 0 && IsTransactionState()
        };
        if need_map {
            sift_r3_ovf_stripe_lwlock(t, si, mode, false);
            let _ = ensure_area(t, false);
            sift_r3_ovf_stripe_lwlock(t, si, mode, true);
        }
    }
}
pub unsafe fn sift_rowlock_find_tagged(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    k: *const RowLockKey,
    tag_out: *mut *mut u8,
) -> *mut RowLockEntry {
    let area = OVF_AREA.get();
    unsafe {
        let v = read_stripe_view(t, si);
        let key = &*k;
        let e = find_tagged_slice(v.tags, u32::from(*v.table_n), v.entries, key, tag_out);
        let ovf = *v.overflow;
        if !e.is_null() || ovf == 0 || area.is_null() {
            return e;
        }
        let p = dsa_addr::<COvfRoot>(area, ovf);
        if !is_root(p) {
            let c = p.cast::<CSiftRowLockChunk>();
            return find_tagged_slice(
                (*c).tags.as_mut_ptr(),
                (*c).n,
                (*c).entries.as_mut_ptr(),
                key,
                tag_out,
            );
        }
        let r = &*p;
        if r.nhash_pages == 0 {
            for cid in 0..r.nchunks {
                let c = root_chunk(area, r, cid);
                let hit = find_tagged_slice(
                    (*c).tags.as_mut_ptr(),
                    (*c).n,
                    (*c).entries.as_mut_ptr(),
                    key,
                    tag_out,
                );
                if !hit.is_null() {
                    return hit;
                }
            }
            return ptr::null_mut();
        }
        ovf_hash_find(area, r, key, None, None, None, tag_out)
    }
}
pub unsafe fn sift_rowlock_find(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    k: *const RowLockKey,
) -> *mut RowLockEntry {
    unsafe { sift_rowlock_find_tagged(t, si, k, ptr::null_mut()) }
}
unsafe fn root_at_cap(area: *mut sift_abi::PgDsaArea, r: &COvfRoot) -> bool {
    let need_chunk = if r.nchunks > 0 {
        unsafe { (*root_chunk(area, r, r.nchunks - 1)).n >= SIFT_ROWLOCK_CHUNK_ENTRIES as u32 }
    } else {
        true
    };
    r.nentries >= root_max_entries() || (need_chunk && r.nchunks >= root_chunk_cap(r.ndir_pages))
}
pub unsafe fn sift_rowlock_has_room(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
) -> bool {
    let area = OVF_AREA.get();
    unsafe {
        let v = read_stripe_view(t, si);
        if usize::from(*v.table_n) < SIFT_ROWLOCK_BUCKETS {
            return true;
        }
        let ovf = *v.overflow;
        if ovf == 0 || area.is_null() {
            return false;
        }
        let p = dsa_addr::<COvfRoot>(area, ovf);
        if !is_root(p) {
            return (*p.cast::<CSiftRowLockChunk>()).n < (SIFT_ROWLOCK_CHUNK_ENTRIES as u32) - 2;
        }
        let r = &*p;
        if r.nchunks == 0 || r.nentries >= root_max_entries() {
            return false;
        }
        let head = root_chunk(area, r, r.nchunks - 1);
        if (*head).n >= SIFT_ROWLOCK_CHUNK_ENTRIES as u32 {
            return false;
        }
        !root_needs_dir_spare(r.nchunks, r.ndir_pages)
            && !root_needs_hash_spare(r.nentries, r.nhash_pages, r.nalloc_hash)
    }
}
pub unsafe fn sift_rowlock_stripe_at_cap(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
) -> bool {
    let area = OVF_AREA.get();
    unsafe {
        let v = read_stripe_view(t, si);
        let (tn, ovf) = (usize::from(*v.table_n), *v.overflow);
        if tn < SIFT_ROWLOCK_BUCKETS || ovf == 0 || area.is_null() {
            return false;
        }
        let p = dsa_addr::<COvfRoot>(area, ovf);
        is_root(p) && root_at_cap(area, &*p)
    }
}
pub unsafe fn sift_rowlock_spare_take(t: *mut crate::leaf::lock::CSiftRowLockTable) -> bool {
    if OVF_SPARE.get() == 0 {
        let a = ensure_area(t, true);
        if !a.is_null() {
            unsafe {
                let dp = sift_r3_ovf_dsa_alloc_chunk(a);
                if dp != 0 {
                    OVF_SPARE.set(dp);
                    sift_r3_ovf_chunks_out_add(t, 1);
                }
            }
        }
    }
    sift_r3_ovf_point_spare_taken();
    OVF_SPARE.get() != 0
}
pub fn sift_rowlock_has_spare() -> bool {
    OVF_SPARE.get() != 0
}
fn give_back(dp: u64) {
    let area = OVF_AREA.get();
    let owner = OVF_OWNER.get();
    unsafe {
        dsa_free(area.cast(), dp);
        sift_r3_ovf_chunks_out_add(owner, -1);
    }
}
pub fn sift_rowlock_free_emptied() {
    let area = OVF_AREA.get();
    while OVF_EMPTIED.get() != 0 {
        let p = OVF_EMPTIED.get();
        let next = unsafe { *dsa_addr::<u64>(area, p) };
        OVF_EMPTIED.set(next);
        give_back(p);
    }
}
pub fn sift_rowlock_chunks_release() {
    sift_rowlock_free_emptied();
    let sp = OVF_SPARE.get();
    if sp != 0 {
        give_back(sp);
        OVF_SPARE.set(0);
    }
}
unsafe fn find_entry_in_chunks(
    area: *mut sift_abi::PgDsaArea,
    r: &COvfRoot,
    e: *const RowLockEntry,
) -> Option<(u32, u32, *mut u8)> {
    let ep = e as usize;
    let span = SIFT_ROWLOCK_CHUNK_ENTRIES * size_of::<RowLockEntry>();
    unsafe {
        for cid in 0..r.nchunks {
            let c = root_chunk(area, r, cid);
            let base = (*c).entries.as_ptr() as usize;
            if ep >= base && ep < base + span {
                let idx = (ep - base) / size_of::<RowLockEntry>();
                return Some((cid, idx as u32, (*c).tags.as_mut_ptr().add(idx)));
            }
        }
    }
    None
}
unsafe fn tag_of(
    v: &CStripeView,
    area: *mut sift_abi::PgDsaArea,
    e: *const RowLockEntry,
) -> *mut u8 {
    unsafe {
        if in_table_ptr(v, e) {
            let idx = e.offset_from(v.entries) as usize;
            return v.tags.add(idx);
        }
        let p = dsa_addr::<COvfRoot>(area, *v.overflow);
        if !is_root(p) {
            let c = p.cast::<CSiftRowLockChunk>();
            let idx = e.offset_from((*c).entries.as_ptr()) as usize;
            return (*c).tags.as_mut_ptr().add(idx);
        }
        let r = &*p;
        let mut tg = ptr::null_mut();
        if r.nhash_pages > 0 {
            let found = ovf_hash_find(area, r, &(*e).key, None, None, None, &mut tg);
            if found == e.cast_mut() {
                return tg;
            }
        }
        find_entry_in_chunks(area, r, e).map_or(ptr::null_mut(), |(_, _, ptr_tg)| ptr_tg)
    }
}
pub unsafe fn sift_rowlock_reset(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    e: *mut RowLockEntry,
    k: *const RowLockKey,
) {
    let area = OVF_AREA.get();
    unsafe {
        let v = read_stripe_view(t, si);
        let key = &*k;
        let ovf = *v.overflow;
        if !in_table_ptr(&v, e) && ovf != 0 && !area.is_null() {
            let p = dsa_addr::<COvfRoot>(area, ovf);
            if is_root(p) {
                let r = &mut *p;
                let mut cid = 0u32;
                let mut idx = 0u32;
                if r.nhash_pages > 0
                    && ovf_hash_delete_key(area, r, &(*e).key, Some(&mut cid), Some(&mut idx))
                {
                    let c = root_chunk(area, r, cid);
                    let tg_ptr = (*c).tags.as_mut_ptr().add(idx as usize);
                    reset_tagged(e, tg_ptr, key);
                    ovf_hash_insert(area, r, key, cid, idx, *tg_ptr);
                    if root_needs_rehash(r.nhash_pages, r.nused, r.ntomb) {
                        ovf_hash_rebuild(area, r, r.nhash_pages);
                    }
                    return;
                }
            }
        }
        let tg = tag_of(&v, area, e);
        reset_tagged(e, tg, key);
    }
}
unsafe fn root_add(
    area: *mut sift_abi::PgDsaArea,
    r: &mut COvfRoot,
    k: &RowLockKey,
) -> *mut RowLockEntry {
    unsafe {
        if root_at_cap(area, r) {
            return ptr::null_mut();
        }
        let mut head = if r.nchunks > 0 {
            root_chunk(area, r, r.nchunks - 1)
        } else {
            ptr::null_mut()
        };
        if head.is_null() || (*head).n >= SIFT_ROWLOCK_CHUNK_ENTRIES as u32 {
            let dp = take_spare();
            head = dsa_addr::<CSiftRowLockChunk>(area, dp);
            (*head).next = 0;
            (*head).n = 0;
            let cid = r.nchunks;
            r.nchunks += 1;
            root_chunk_set(area, r, cid, dp);
        } else if r.nhash_pages == 0 {
            r.hash_pages[0] = take_spare();
            r.nalloc_hash = 1;
            ovf_hash_rebuild(area, r, 1);
        } else if root_needs_dir_spare(r.nchunks, r.ndir_pages)
            && (r.ndir_pages as usize) < OVF_ROOT_DIR_PAGES
        {
            let di = r.ndir_pages as usize;
            r.ndir_pages += 1;
            r.chunk_dirs[di] = take_spare();
        } else if root_needs_hash_spare(r.nentries, r.nhash_pages, r.nalloc_hash)
            && (r.nalloc_hash as usize) < OVF_ROOT_HASH_PAGES
        {
            let hi = r.nalloc_hash as usize;
            r.nalloc_hash += 1;
            r.hash_pages[hi] = take_spare();
            if r.nalloc_hash == 2 * r.nhash_pages {
                ovf_hash_rebuild(area, r, r.nalloc_hash);
            }
        }
        if root_needs_rehash(r.nhash_pages, r.nused, r.ntomb) {
            ovf_hash_rebuild(area, r, r.nhash_pages);
        }
        let cid = r.nchunks - 1;
        let idx = (*head).n;
        (*head).n += 1;
        let e = (*head).entries.as_mut_ptr().add(idx as usize);
        let tg_ptr = (*head).tags.as_mut_ptr().add(idx as usize);
        reset_tagged(e, tg_ptr, k);
        r.nentries += 1;
        if r.nhash_pages > 0 {
            ovf_hash_insert(area, r, k, cid, idx, *tg_ptr);
        }
        e
    }
}
pub unsafe fn sift_rowlock_add(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    k: *const RowLockKey,
) -> *mut RowLockEntry {
    let area = OVF_AREA.get();
    unsafe {
        let v = read_stripe_view(t, si);
        let key = &*k;
        let (tn, ovf0) = (*v.table_n, *v.overflow);
        let e: *mut RowLockEntry = if usize::from(tn) < SIFT_ROWLOCK_BUCKETS {
            *v.table_n = tn + 1;
            let slot = v.entries.add(usize::from(tn));
            reset_tagged(slot, v.tags.add(usize::from(tn)), key);
            slot
        } else if ovf0 == 0 {
            let dp = take_spare();
            let c = dsa_addr::<CSiftRowLockChunk>(area, dp);
            (*c).next = 0;
            (*c).n = 1;
            *v.overflow = dp;
            let slot = (*c).entries.as_mut_ptr();
            reset_tagged(slot, (*c).tags.as_mut_ptr(), key);
            slot
        } else {
            let p = dsa_addr::<COvfRoot>(area, ovf0);
            if !is_root(p) {
                let c = p.cast::<CSiftRowLockChunk>();
                let idx = (*c).n;
                if idx < (SIFT_ROWLOCK_CHUNK_ENTRIES as u32) - 2 {
                    (*c).n = idx + 1;
                } else {
                    let rdp = take_spare();
                    let r = dsa_addr::<COvfRoot>(area, rdp);
                    (*c).n = idx + 1;
                    sift_pg_base::guard::opt_slice_mut(
                        r.cast::<u8>(),
                        offset_of!(COvfRoot, hash_pages),
                    )
                    .fill(0);
                    (*r).magic = OVF_ROOT_MAGIC;
                    (*r).nchunks = 1;
                    (*r).nentries = (*c).n;
                    (*r).chunks[0] = ovf0;
                    *v.overflow = rdp;
                }
                let slot = (*c).entries.as_mut_ptr().add(idx as usize);
                reset_tagged(slot, (*c).tags.as_mut_ptr().add(idx as usize), key);
                slot
            } else {
                root_add(area, &mut *p, key)
            }
        };
        if !e.is_null() {
            sift_r3_ovf_total_n_add(t, si, 1);
        }
        e
    }
}
unsafe fn finish_root_rehash(area: *mut sift_abi::PgDsaArea, r: &mut COvfRoot) {
    unsafe {
        if root_should_shrink_hash(r.nhash_pages, r.nalloc_hash, r.nentries) {
            let mut target = r.nhash_pages / 2;
            while root_should_shrink_hash(target, target, r.nentries) {
                target /= 2;
            }
            for i in target..r.nalloc_hash {
                push_emptied(area, r.hash_pages[i as usize]);
            }
            r.nalloc_hash = target;
            ovf_hash_rebuild(area, r, target);
        } else if root_needs_rehash(r.nhash_pages, r.nused, r.ntomb) {
            ovf_hash_rebuild(area, r, r.nhash_pages);
        }
    }
}
unsafe fn remove_from_root(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    v: &CStripeView,
    area: *mut sift_abi::PgDsaArea,
    r: &mut COvfRoot,
    e: *mut RowLockEntry,
    tag: &mut u8,
    defer_rehash: bool,
) {
    let e_in_tbl = in_table_ptr(v, e);
    let last_cid = r.nchunks - 1;
    unsafe {
        let head = root_chunk(area, r, last_cid);
        let hn = (*head).n;
        if hn == 0 || hn > SIFT_ROWLOCK_CHUNK_ENTRIES as u32 {
            return;
        }
        let last_idx = hn - 1;
        let last = (*head).entries.as_mut_ptr().add(last_idx as usize);
        let mut e_cid = 0u32;
        let mut e_idx = 0u32;
        let mut have_e_loc = false;
        let mut last_pos = 0u32;
        let mut have_last_pos = false;
        if r.nhash_pages > 0 {
            if !e_in_tbl {
                have_e_loc =
                    ovf_hash_delete_key(area, r, &(*e).key, Some(&mut e_cid), Some(&mut e_idx));
                if e != last {
                    have_last_pos = !ovf_hash_find(
                        area,
                        r,
                        &(*last).key,
                        Some(&mut last_pos),
                        None,
                        None,
                        ptr::null_mut(),
                    )
                    .is_null();
                }
            } else if e != last {
                let _ = ovf_hash_delete_key(area, r, &(*last).key, None, None);
            }
        }
        (*head).n -= 1;
        r.nentries -= 1;
        if e != last {
            *e = *last;
            *tag = (*head).tags[last_idx as usize];
            if r.nhash_pages > 0 && !e_in_tbl {
                if !have_e_loc && let Some((cid, idx, _)) = find_entry_in_chunks(area, r, e) {
                    e_cid = cid;
                    e_idx = idx;
                }
                if have_last_pos {
                    let hp = dsa_addr::<COvfHashPage>(
                        area,
                        r.hash_pages[(last_pos >> OVF_HPAGE_SHIFT) as usize],
                    );
                    (*hp).slots[(last_pos & OVF_HPAGE_MASK) as usize] =
                        slot_pack(e_cid, *tag, e_idx);
                } else {
                    ovf_hash_insert(area, r, &(*e).key, e_cid, e_idx, *tag);
                }
            }
        }
        sift_r3_ovf_total_n_add(t, si, -1);
        if (*head).n == 0 {
            let hdp = root_chunk_dp(area, r, last_cid);
            r.nchunks -= 1;
            push_emptied(area, hdp);
            if r.nchunks == 0 {
                let rdp = *v.overflow;
                for i in 0..r.nalloc_hash {
                    push_emptied(area, r.hash_pages[i as usize]);
                }
                for i in 0..r.ndir_pages {
                    push_emptied(area, r.chunk_dirs[i as usize]);
                }
                *v.overflow = 0;
                push_emptied(area, rdp);
                return;
            }
        }
        while root_can_drop_dir(r.nchunks, r.ndir_pages) {
            r.ndir_pages -= 1;
            push_emptied(area, r.chunk_dirs[r.ndir_pages as usize]);
        }
        if defer_rehash {
            let cap = r.nhash_pages << OVF_HPAGE_SHIFT;
            if r.nhash_pages > 0 && r.nused + r.ntomb + 1 >= cap {
                ovf_hash_rebuild(area, r, r.nhash_pages);
            }
        } else {
            finish_root_rehash(area, r);
        }
    }
}
unsafe fn remove_tagged_inner(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    e: *mut RowLockEntry,
    tag: *mut u8,
    defer_rehash: bool,
) {
    let area = OVF_AREA.get();
    unsafe {
        let v = read_stripe_view(t, si);
        let head = if !area.is_null() { *v.overflow } else { 0 };
        let c: *mut CSiftRowLockChunk = if head != 0 {
            let p = dsa_addr::<COvfRoot>(area, head);
            if is_root(p) {
                remove_from_root(t, si, &v, area, &mut *p, e, &mut *(tag), defer_rehash);
                return;
            }
            p.cast::<CSiftRowLockChunk>()
        } else {
            ptr::null_mut()
        };
        let last = if !c.is_null() {
            (*c).n -= 1;
            (*c).entries.as_mut_ptr().add((*c).n as usize)
        } else {
            *v.table_n -= 1;
            v.entries.add(usize::from(*v.table_n))
        };
        if e != last {
            *e = *last;
            *tag = if !c.is_null() {
                (*c).tags[(*c).n as usize]
            } else {
                *v.tags.add(usize::from(*v.table_n))
            };
        }
        sift_r3_ovf_total_n_add(t, si, -1);
        if !c.is_null() && (*c).n == 0 {
            *v.overflow = (*c).next;
            push_emptied(area, head);
        }
    }
}
pub unsafe fn sift_rowlock_remove_tagged(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    e: *mut RowLockEntry,
    tag: *mut u8,
) {
    unsafe { remove_tagged_inner(t, si, e, tag, false) };
}
pub unsafe fn sift_rowlock_remove_tagged_deferred(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    e: *mut RowLockEntry,
    tag: *mut u8,
) {
    unsafe { remove_tagged_inner(t, si, e, tag, true) };
}
pub unsafe fn sift_rowlock_finish_deferred(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
) {
    let area = OVF_AREA.get();
    if area.is_null() {
        return;
    }
    unsafe {
        let v = read_stripe_view(t, si);
        let head = *v.overflow;
        if head != 0 {
            let p = dsa_addr::<COvfRoot>(area, head);
            if is_root(p) {
                finish_root_rehash(area, &mut *p);
            }
        }
    }
}
pub unsafe fn sift_rowlock_keep(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    updater: u64,
) {
    unsafe {
        let v = read_stripe_view(t, si);
        let kept = sift_r3_ovf_kept_read(t, si);
        if *v.overflow != 0 && (kept == 0 || updater < kept) {
            sift_r3_ovf_kept_write(t, si, updater);
        }
    }
}
pub unsafe fn sift_rowlock_kept_at_end(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    touched: bool,
    xmin: u32,
) -> u64 {
    unsafe {
        let kept = sift_r3_ovf_kept_read(t, si);
        if kept != 0 && (touched || sift_abi::xid::xid_precedes_or_equals(xmin, kept as u32)) {
            kept
        } else {
            0
        }
    }
}
#[inline]
fn note_kept(e: &RowLockEntry, oldest: &mut u64) {
    if (e.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0
        && e.nholders == 0
        && e.overflow_mxid == 0
        && (*oldest == 0 || e.updater_fxid < *oldest)
    {
        *oldest = e.updater_fxid;
    }
}
pub unsafe fn sift_rowlock_sweep(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    drop_fn: unsafe extern "C" fn(*mut RowLockEntry, *mut c_void) -> bool,
    arg: *mut c_void,
) {
    let area = OVF_AREA.get();
    let mut oldest = 0u64;
    let mut dropped = false;
    unsafe {
        let v = read_stripe_view(t, si);
        let mut i = 0usize;
        loop {
            if i >= usize::from(*v.table_n) {
                break;
            }
            let e = v.entries.add(i);
            if drop_fn(e, arg) {
                dropped = true;
                sift_rowlock_remove_tagged_deferred(t, si, e, v.tags.add(i));
            } else {
                note_kept(&*e, &mut oldest);
                i += 1;
            }
        }
        if !area.is_null() && *v.overflow != 0 {
            let p = dsa_addr::<COvfRoot>(area, *v.overflow);
            let r_ptr = if is_root(p) { p } else { ptr::null_mut() };
            let mut cid = 0u32;
            loop {
                if *v.overflow == 0 {
                    break;
                }
                let nchunks = if !r_ptr.is_null() {
                    (*r_ptr).nchunks
                } else {
                    1
                };
                if cid >= nchunks {
                    break;
                }
                let c = if !r_ptr.is_null() {
                    root_chunk(area, &*r_ptr, cid)
                } else {
                    p.cast::<CSiftRowLockChunk>()
                };
                let mut j = 0u32;
                loop {
                    if *v.overflow == 0
                        || (!r_ptr.is_null() && cid >= (*r_ptr).nchunks)
                        || j >= (*c).n
                    {
                        break;
                    }
                    let e = (*c).entries.as_mut_ptr().add(j as usize);
                    if drop_fn(e, arg) {
                        dropped = true;
                        sift_rowlock_remove_tagged_deferred(
                            t,
                            si,
                            e,
                            (*c).tags.as_mut_ptr().add(j as usize),
                        );
                    } else {
                        note_kept(&*e, &mut oldest);
                        j += 1;
                    }
                }
                cid += 1;
            }
        }
        if dropped {
            sift_rowlock_finish_deferred(t, si);
        }
        if !area.is_null() || *v.overflow == 0 {
            sift_r3_ovf_kept_write(t, si, if *v.overflow == 0 { 0 } else { oldest });
        }
    }
}
pub unsafe fn sift_rowlock_count(
    t: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
) -> CSiftRowLockCount {
    let area = OVF_AREA.get();
    unsafe {
        let v = read_stripe_view(t, si);
        let mut n = CSiftRowLockCount {
            in_table: u64::from(*v.table_n),
            in_chunks: 0,
            chunks: 0,
        };
        let ovf = *v.overflow;
        if ovf == 0 || area.is_null() {
            return n;
        }
        let p = dsa_addr::<COvfRoot>(area, ovf);
        if is_root(p) {
            let r = &*p;
            n.in_chunks = u64::from(r.nentries);
            n.chunks = u64::from(r.nchunks);
        } else {
            n.in_chunks = u64::from((*p.cast::<CSiftRowLockChunk>()).n);
            n.chunks = 1;
        }
        n
    }
}
pub unsafe extern "C" fn sift_tbl_test_rowlock_stats_run(
    out_table: *mut i64,
    out_chunks: *mut i64,
    out_chunks_out: *mut i64,
) {
    unsafe {
        let layout = crate::lock::esc::sift_lock_shm_attach();
        let mut in_table = 0i64;
        let mut in_chunks = 0i64;
        let mut chunks_out = 0i64;
        if !layout.is_null() {
            let rows = &raw mut (*layout).rows;
            for si in 0..256 {
                sift_rowlock_stripe_acquire(rows, si, 1);
                let c = sift_rowlock_count(rows, si);
                sift_r3_ovf_stripe_lwlock(rows, si, 1, false);
                in_table += c.in_table as i64;
                in_chunks += c.in_chunks as i64;
            }
            chunks_out = i64::from(sift_r3_ovf_chunks_out_read(rows));
        }
        *out_table = in_table;
        *out_chunks = in_chunks;
        *out_chunks_out = chunks_out;
    }
}
struct FlagCount {
    flag: u16,
    n: i64,
}
unsafe extern "C" fn count_flag_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    unsafe {
        let c = &mut *(arg.cast::<FlagCount>());
        if ((*e).flags & c.flag) != 0 {
            c.n += 1;
        }
    }
    false
}
pub extern "C" fn sift_tbl_test_rowlock_flag_count(flag: u16) -> i64 {
    let layout = crate::lock::esc::sift_lock_shm_attach();
    if layout.is_null() {
        return 0;
    }
    let rows = unsafe { &raw mut (*layout).rows };
    let mut fc = FlagCount { flag, n: 0 };
    for si in 0..256 {
        unsafe {
            sift_rowlock_stripe_acquire(rows, si, 0);
            sift_rowlock_sweep(rows, si, count_flag_cb, (&raw mut fc).cast());
            sift_r3_ovf_stripe_lwlock(rows, si, 0, false);
        }
    }
    fc.n
}
