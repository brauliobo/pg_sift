//! Vulkan VRAM slab chunk cache and descriptor-table cache
//! replacing `src/agg/vk/{cache,tab}.c`.

use core::ptr;

use crate::agg::exec::gpu::vk::abi::{
    Buf, Ent, K_DEVICE, MIN_SLABS, SIFT_VK_CACHE_MIN, SIFT_VK_DC_ALL_NULL, SIFT_VK_VRAM_FIXED,
    SLAB_BYTES, SLAB_WORDS, SiftVk, SiftVkJob, SiftVkKey, Slab, TAB_BYTES_MAX, TAB_MAX, UP_CAP,
    VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
    VK_BUFFER_USAGE_TRANSFER_SRC_BIT, VK_ENT_NONE, VkBufferCopy,
};
use crate::agg::exec::gpu::vk::mem::{
    account, account_job_host, buf_free, buf_new, cstr_to_str, heap_budget_free, host_alloc_fits,
    write_cstr,
};
use crate::agg::exec::gpu::vk::pipe::{bind_buffers, slots_alloc, slots_release};
use crate::agg::exec::gpu::vk::run::{copy_buffer, settle_all};

const ENT_PER_SLAB: u64 = 1024;
const ENT_START_SLAB: u64 = 128;
const ARENA_USAGE: u32 = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
    | VK_BUFFER_USAGE_TRANSFER_DST_BIT
    | VK_BUFFER_USAGE_TRANSFER_SRC_BIT;

fn key_hash(k: &SiftVkKey) -> u64 {
    let words = [
        u64::from(k.spc) | (u64::from(k.db) << 32),
        k.rel,
        u64::from(k.part_id) | (u64::from(k.col_id) << 32),
        k.part_gen,
        u64::from(k.granule_id) | (u64::from(k.flags) << 32),
    ];
    let mut h = 0x9E37_79B9_7F4A_7C15u64;
    for w in words {
        h ^= w
            .wrapping_add(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(h << 6)
            .wrapping_add(h >> 2);
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
    }
    h
}

fn cache_slabs(vk: &SiftVk, bytes: u64) -> u32 {
    let limit = u64::from(vk.props.max_storage_buffer_range()).min((4u64 << 30) - SLAB_BYTES);
    let room = if vk.envelope > SIFT_VK_VRAM_FIXED {
        vk.envelope - SIFT_VK_VRAM_FIXED
    } else {
        SIFT_VK_CACHE_MIN
    };
    (bytes.min(limit).min(room) / SLAB_BYTES) as u32
}

pub fn release_cache(vk: &mut SiftVk) {
    let slab_bytes = (vk.slab.len() * core::mem::size_of::<Slab>()) as i64;
    let ent_bytes = (vk.ent.len() * core::mem::size_of::<Ent>()) as i64;
    account(vk, -(slab_bytes + ent_bytes));
    free_tabs(vk);
    let mut arena = core::mem::take(&mut vk.arena);
    buf_free(vk, &mut arena);
    vk.slab.clear();
    vk.ent.clear();
    vk.nslab = 0;
    vk.used = 0;
    vk.cur = -1;
    vk.caps.cache_bytes = 0;
}

pub fn make_cache(vk: &mut SiftVk, bytes: u64) -> bool {
    let budget = (heap_budget_free(vk) / 4) * 3;
    let mut n = cache_slabs(vk, bytes.min(budget));
    let mut arena = Buf::default();
    while n >= MIN_SLABS {
        if buf_new(
            vk,
            &mut arena,
            u64::from(n) * SLAB_BYTES,
            ARENA_USAGE,
            K_DEVICE,
        ) {
            break;
        }
        n /= 2;
    }
    if n < MIN_SLABS {
        let name = cstr_to_str(
            // SAFETY: `device_name` is a 256-byte ASCII name array.
            unsafe {
                core::slice::from_raw_parts(
                    vk.props.device_name().as_ptr().cast::<core::ffi::c_char>(),
                    100,
                )
            },
        )
        .to_owned();
        write_cstr(
            &mut vk.err,
            &format!("\"{name}\" has no room for a cache of {} MiB", bytes >> 20),
        );
        return false;
    }
    vk.arena = arena;
    vk.nslab = n;
    vk.slab = vec![Slab::default(); n as usize];

    let mut nent_max = 4096u32;
    while u64::from(nent_max) < u64::from(n) * ENT_PER_SLAB * 2 {
        nent_max <<= 1;
    }
    let mut nent = 4096u32;
    while u64::from(nent) < u64::from(n) * ENT_START_SLAB * 2 {
        nent <<= 1;
    }
    vk.nent_max = nent_max;
    vk.used = 0;
    vk.ent = vec![Ent::default(); nent as usize];
    let host_bytes = (n as usize * core::mem::size_of::<Slab>()
        + nent as usize * core::mem::size_of::<Ent>()) as i64;
    account(vk, host_bytes);
    vk.cur = -1;
    vk.clock = 1;
    vk.caps.cache_bytes = u64::from(n) * SLAB_BYTES;
    true
}

pub fn cache_find_idx(vk: &SiftVk, k: &SiftVkKey) -> Option<usize> {
    if vk.ent.is_empty() {
        return None;
    }
    let h = key_hash(k) as u32;
    let mask = (vk.ent.len() as u32) - 1;
    let mut i = h & mask;
    loop {
        let e = &vk.ent[i as usize];
        if e.used == 0 {
            return None;
        }
        if e.hash == h && e.key == *k {
            return Some(i as usize);
        }
        i = (i + 1) & mask;
    }
}

pub fn cache_touch(vk: &mut SiftVk, idx: usize) {
    let si = vk.ent[idx].slab as usize;
    vk.clock += 1;
    vk.slab[si].stamp = vk.clock;
    vk.slab[si].pin = vk.batch;
}

fn slab_link(vk: &mut SiftVk, idx: u32) {
    let si = vk.ent[idx as usize].slab as usize;
    let head = vk.slab[si].ent_head;
    vk.ent[idx as usize].slab_prev = VK_ENT_NONE;
    vk.ent[idx as usize].slab_next = head;
    if head != VK_ENT_NONE {
        vk.ent[head as usize].slab_prev = idx;
    }
    vk.slab[si].ent_head = idx;
    vk.slab[si].ent_count += 1;
}

fn slab_unlink(vk: &mut SiftVk, idx: u32) {
    let e = vk.ent[idx as usize];
    let si = e.slab as usize;
    if e.slab_prev != VK_ENT_NONE {
        vk.ent[e.slab_prev as usize].slab_next = e.slab_next;
    } else {
        vk.slab[si].ent_head = e.slab_next;
    }
    if e.slab_next != VK_ENT_NONE {
        vk.ent[e.slab_next as usize].slab_prev = e.slab_prev;
    }
    vk.slab[si].ent_count = vk.slab[si].ent_count.saturating_sub(1);
}

fn slab_moved(vk: &mut SiftVk, to: u32) {
    let e = vk.ent[to as usize];
    if e.slab_prev != VK_ENT_NONE {
        vk.ent[e.slab_prev as usize].slab_next = to;
    } else {
        vk.slab[e.slab as usize].ent_head = to;
    }
    if e.slab_next != VK_ENT_NONE {
        vk.ent[e.slab_next as usize].slab_prev = to;
    }
}

fn cache_delete_slot(vk: &mut SiftVk, mut hole: u32) {
    let mask = (vk.ent.len() as u32) - 1;
    let mut cur = hole;
    slab_unlink(vk, hole);
    vk.used = vk.used.saturating_sub(1);
    loop {
        cur = (cur + 1) & mask;
        let e = vk.ent[cur as usize];
        if e.used == 0 {
            break;
        }
        if (cur.wrapping_sub(e.hash) & mask) >= (cur.wrapping_sub(hole) & mask) {
            vk.ent[hole as usize] = e;
            slab_moved(vk, hole);
            hole = cur;
        }
    }
    vk.ent[hole as usize].used = 0;
}

pub fn cache_remove_key(vk: &mut SiftVk, k: &SiftVkKey) {
    if let Some(idx) = cache_find_idx(vk, k) {
        cache_delete_slot(vk, idx as u32);
    }
}

fn slab_evict(vk: &mut SiftVk, si: usize) {
    while vk.slab[si].ent_head != VK_ENT_NONE {
        let head = vk.slab[si].ent_head;
        cache_delete_slot(vk, head);
    }
    vk.slab[si].used = 0;
    vk.slab[si].slab_gen += 1;
    vk.evict_gen += 1;
}

fn slab_lru(vk: &SiftVk) -> Option<usize> {
    let mut best: Option<usize> = None;
    for i in 0..vk.nslab as usize {
        let s = &vk.slab[i];
        if (s.ent_head != VK_ENT_NONE || s.used > 0)
            && s.pin <= vk.done_batch
            && !s.held
            && best.is_none_or(|b| s.stamp < vk.slab[b].stamp)
        {
            best = Some(i);
        }
    }
    best
}

fn slab_for(vk: &mut SiftVk, words: u32) -> Option<usize> {
    if vk.cur >= 0 {
        let c = vk.cur as usize;
        if vk.slab[c].used + words <= SLAB_WORDS {
            return Some(c);
        }
    }
    let mut fit: Option<usize> = None;
    for i in 0..vk.nslab as usize {
        let s = &vk.slab[i];
        if s.used > 0
            && s.used + words <= SLAB_WORDS
            && fit.is_none_or(|f| s.used > vk.slab[f].used)
        {
            fit = Some(i);
        }
    }
    if fit.is_some() {
        return fit;
    }
    for i in 0..vk.nslab as usize {
        let s = &vk.slab[i];
        if s.used == 0 && s.pin <= vk.done_batch {
            return Some(i);
        }
    }
    if let Some(best) = slab_lru(vk) {
        slab_evict(vk, best);
        return Some(best);
    }
    None
}

fn ent_grow(vk: &mut SiftVk) -> bool {
    let old_n = vk.ent.len();
    let n = old_n * 2;
    let mask = (n as u32) - 1;
    let old = core::mem::replace(&mut vk.ent, vec![Ent::default(); n]);
    for i in 0..vk.nslab as usize {
        vk.slab[i].ent_head = VK_ENT_NONE;
        vk.slab[i].ent_count = 0;
    }
    for e in old {
        if e.used == 0 {
            continue;
        }
        let mut j = e.hash & mask;
        while vk.ent[j as usize].used != 0 {
            j = (j + 1) & mask;
        }
        vk.ent[j as usize] = e;
        slab_link(vk, j);
    }
    account(vk, ((n - old_n) * core::mem::size_of::<Ent>()) as i64);
    true
}

pub fn cache_insert(vk: &mut SiftVk, k: &SiftVkKey, words: u32, woff: &mut u32) -> Option<usize> {
    while u64::from(vk.used) * 4 >= (vk.ent.len() as u64) * 3 {
        if (vk.ent.len() as u32) < vk.nent_max && ent_grow(vk) {
            continue;
        }
        let lru = slab_lru(vk)?;
        slab_evict(vk, lru);
    }
    let si = slab_for(vk, words)?;
    vk.cur = si as i64;
    let h = key_hash(k) as u32;
    let mask = (vk.ent.len() as u32) - 1;
    let mut i = h & mask;
    while vk.ent[i as usize].used != 0 {
        i = (i + 1) & mask;
    }
    *woff = (si as u32) * SLAB_WORDS + vk.slab[si].used;
    vk.slab[si].used += words;
    vk.clock += 1;
    vk.slab[si].stamp = vk.clock;
    vk.slab[si].pin = vk.batch;
    vk.ent[i as usize] = Ent {
        key: *k,
        desc: [0; 8],
        hash: h,
        slab: si as u32,
        slab_prev: VK_ENT_NONE,
        slab_next: VK_ENT_NONE,
        used: 1,
    };
    vk.used += 1;
    slab_link(vk, i);
    Some(i as usize)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn job_resident(vk: &mut SiftVk, job: &SiftVkJob) -> bool {
    for g in 0..job.ngran as usize {
        // SAFETY: `job.gran` holds `job.ngran` entries.
        let gr = unsafe { &*job.gran.add(g) };
        for c in 0..job.ncols as usize {
            let ch = gr.col[c];
            if ch.is_null() {
                continue;
            }
            // SAFETY: non-null chunk pointer.
            let chunk = unsafe { &*ch };
            if !chunk.bytes.is_null() {
                continue;
            }
            let Some(idx) = cache_find_idx(vk, &chunk.key) else {
                job_release(vk);
                return false;
            };
            let si = vk.ent[idx].slab as usize;
            vk.slab[si].held = true;
        }
    }
    true
}

pub fn job_release(vk: &mut SiftVk) {
    for s in &mut vk.slab[..vk.nslab as usize] {
        s.held = false;
    }
}

/// Computes fraction of `keys[..n]` currently resident in VRAM cache (`sift_vk_resident_share`).
///
/// # Safety
/// `vk` and `keys[..n]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_resident_share(
    vk: *mut SiftVk,
    keys: *const SiftVkKey,
    n: u32,
) -> f64 {
    if n == 0 {
        return 0.0;
    }
    let mut res = [0u8; 256];
    let mut hit = 0u32;
    let mut base = 0u32;
    while base < n {
        let take = (n - base).min(res.len() as u32);
        // SAFETY: `keys.add(base)` has `take` elements.
        hit +=
            unsafe { sift_vk_resident_batch(vk, keys.add(base as usize), take, res.as_mut_ptr()) };
        base += take;
    }
    f64::from(hit) / f64::from(n)
}

/// Checks cache residency for `keys[..n]`, writing 0/1 to `resident[..n]` (`sift_vk_resident_batch`).
///
/// # Safety
/// `vk`, `keys[..n]`, and `resident[..n]` must be valid.
pub(crate) unsafe fn sift_vk_resident_batch(
    vk: *mut SiftVk,
    keys: *const SiftVkKey,
    n: u32,
    resident: *mut u8,
) -> u32 {
    // SAFETY: caller guarantees valid `vk`.
    let v = unsafe { &*vk };
    if v.released {
        if n > 0 {
            // SAFETY: caller guarantees `resident[..n]` is writable.
            unsafe { ptr::write_bytes(resident, 0, n as usize) };
        }
        return 0;
    }
    let mut hit = 0u32;
    for i in 0..n as usize {
        // SAFETY: `i < n`.
        let k = unsafe { &*keys.add(i) };
        let present = u8::from(cache_find_idx(v, k).is_some());
        // SAFETY: `i < n`.
        unsafe { *resident.add(i) = present };
        hit += u32::from(present);
    }
    hit
}

fn resize_cache(vk: &mut SiftVk, n: u32) -> bool {
    if n == vk.nslab {
        return true;
    }
    if n < MIN_SLABS || (vk.inflight && !settle_all(vk)) {
        return false;
    }
    let keep = n.min(vk.nslab);
    if n as usize > vk.slab.len() {
        let add = n as usize - vk.slab.len();
        vk.slab.resize(n as usize, Slab::default());
        account(vk, (add * core::mem::size_of::<Slab>()) as i64);
    }
    let mut arena = Buf::default();
    if !buf_new(
        vk,
        &mut arena,
        u64::from(n) * SLAB_BYTES,
        ARENA_USAGE,
        K_DEVICE,
    ) {
        return false;
    }
    let mut copies = Vec::with_capacity(keep as usize);
    for i in 0..keep as usize {
        if vk.slab[i].used > 0 {
            let off = (i as u64) * SLAB_BYTES;
            copies.push(VkBufferCopy {
                src_offset: off,
                dst_offset: off,
                size: u64::from(vk.slab[i].used) * 4,
            });
        }
    }
    let old_arena = vk.arena;
    if !copies.is_empty() && !copy_buffer(vk, &old_arena, &arena, &copies, None) {
        if vk.inflight
            && let Some(wait_idle) = vk.fns.dev_wait_idle
        {
            // SAFETY: waits for device idle before freeing temp arena.
            unsafe { wait_idle(vk.dev) };
        }
        buf_free(vk, &mut arena);
        return false;
    }
    for i in n as usize..vk.nslab as usize {
        slab_evict(vk, i);
    }
    if vk.cur >= i64::from(n) {
        vk.cur = -1;
    }
    vk.nslab = n;
    while u64::from(vk.nent_max) < u64::from(n) * ENT_PER_SLAB * 2 {
        vk.nent_max <<= 1;
    }
    reap_tabs(vk);
    let mut prev = vk.arena;
    vk.arena = arena;
    buf_free(vk, &mut prev);
    bind_buffers(vk)
}

/// Resizes VRAM chunk cache (`sift_vk_set_cache`).
///
/// # Safety
/// `vk` must be a valid non-null pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_set_cache(vk: *mut SiftVk, bytes: u64) -> bool {
    // SAFETY: caller guarantees valid `vk`.
    let v = unsafe { &mut *vk };
    let n = cache_slabs(v, bytes);
    if !v.released && !resize_cache(v, n) {
        return false;
    }
    v.cache_want = bytes;
    v.caps.cache_bytes = u64::from(n) * SLAB_BYTES;
    true
}

/// Shrinks or restores VRAM cache to leave room for `tables` (`sift_vk_fit_cache`).
///
/// # Safety
/// `vk` must be a valid non-null pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_fit_cache(vk: *mut SiftVk, tables: u64) -> bool {
    // SAFETY: caller guarantees valid `vk`.
    let v = unsafe { &mut *vk };
    let ceiling = v.caps.cache_bytes;
    let room = if tables < v.caps.table_bytes {
        v.caps.table_bytes - tables + SIFT_VK_CACHE_MIN
    } else {
        SIFT_VK_CACHE_MIN
    };
    let n = (ceiling.min(room) / SLAB_BYTES) as u32;
    v.envelope == 0 || v.released || resize_cache(v, n)
}

/// Releases idle slot buffers and optionally VRAM chunk cache (`sift_vk_release`).
///
/// # Safety
/// `vk` must be null or a valid `SiftVk` pointer.
pub unsafe extern "C" fn sift_vk_release(vk: *mut SiftVk, cache: bool) -> bool {
    // SAFETY: checked non-null.
    let Some(v) = (unsafe { vk.as_mut() }) else {
        return true;
    };
    if v.inflight && !settle_all(v) {
        return false;
    }
    slots_release(v);
    v.trimmed = true;
    if cache && !v.released {
        v.evict_gen += 1;
        release_cache(v);
        v.released = true;
    }
    true
}

pub fn revive(vk: &mut SiftVk) -> bool {
    if vk.released && !make_cache(vk, vk.cache_want) {
        return false;
    }
    if !slots_alloc(vk) {
        slots_release(vk);
        release_cache(vk);
        vk.released = true;
        return false;
    }
    vk.released = false;
    vk.trimmed = false;
    true
}

// ---- Descriptor table cache (`agg/vk/tab.c`) ----

fn tab_bytes(ngran: u32, ncols: u32) -> u64 {
    u64::from(ngran) * u64::from(ncols) * 32
}

fn tab_valid(vk: &SiftVk, idx: usize) -> bool {
    let t = &vk.tab[idx];
    for (&si, &g) in t.slabs.iter().zip(t.sgen.iter()) {
        if si >= vk.nslab || vk.slab[si as usize].slab_gen != g {
            return false;
        }
    }
    true
}

pub fn tab_find(vk: &mut SiftVk, job: &SiftVkJob) -> Option<usize> {
    if job.tab.rel == 0 {
        return None;
    }
    for i in 0..TAB_MAX {
        if !vk.tab[i].buf.b.is_null()
            && tab_valid(vk, i)
            && vk.tab[i].ngran == job.ngran
            && vk.tab[i].ncols == job.ncols
            && vk.tab[i].key == job.tab
        {
            vk.tab_clock += 1;
            vk.tab[i].used = vk.tab_clock;
            return Some(i);
        }
    }
    None
}

pub fn tab_touch(vk: &mut SiftVk, idx: usize) {
    let n = vk.tab[idx].slabs.len();
    for k in 0..n {
        let si = vk.tab[idx].slabs[k] as usize;
        vk.clock += 1;
        vk.slab[si].stamp = vk.clock;
        vk.slab[si].pin = vk.batch;
    }
}

fn tab_free(vk: &mut SiftVk, idx: usize) {
    let mut b = core::mem::take(&mut vk.tab[idx].buf);
    buf_free(vk, &mut b);
    if !vk.tab[idx].host.is_empty() {
        let tb = tab_bytes(vk.tab[idx].ngran, vk.tab[idx].ncols);
        account_job_host(vk, -(tb as i64));
    }
    vk.tab[idx] = crate::agg::exec::gpu::vk::abi::Tab::default();
}

pub fn reap_tabs(vk: &mut SiftVk) {
    for i in 0..TAB_MAX {
        if !vk.tab[i].buf.b.is_null() && !tab_valid(vk, i) {
            tab_free(vk, i);
        }
    }
}

pub fn free_tabs(vk: &mut SiftVk) {
    for i in 0..TAB_MAX {
        tab_free(vk, i);
    }
}

fn tab_older(vk: &SiftVk, a: usize, b: usize) -> bool {
    let sa = !tab_valid(vk, a);
    let sb = !tab_valid(vk, b);
    if sa != sb {
        sa
    } else {
        vk.tab[a].used < vk.tab[b].used
    }
}

fn tab_slot(vk: &mut SiftVk, bytes: u64) -> usize {
    loop {
        let mut none: Option<usize> = None;
        let mut oldest: Option<usize> = None;
        let mut held = 0u64;
        for i in 0..TAB_MAX {
            held += vk.tab[i].buf.size;
            if vk.tab[i].buf.b.is_null() {
                if none.is_none() {
                    none = Some(i);
                }
            } else if oldest.is_none_or(|o| tab_older(vk, i, o)) {
                oldest = Some(i);
            }
        }
        if let Some(idx) = none
            && held + bytes <= TAB_BYTES_MAX
        {
            return idx;
        }
        if let Some(o) = oldest {
            tab_free(vk, o);
        } else {
            return 0;
        }
    }
}

fn tab_upload(
    vk: &mut SiftVk,
    dst_buf: crate::agg::exec::gpu::vk::abi::VkHandle,
    host: &[u32],
    bytes: u64,
) -> bool {
    // SAFETY: `stage.map` holds at least `UP_CAP >= bytes` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(
            host.as_ptr().cast::<u8>(),
            vk.slot[0].stage.map.cast::<u8>(),
            bytes as usize,
        );
    }
    let stage_b = vk.slot[0].stage.b;
    let cp = VkBufferCopy {
        src_offset: 0,
        dst_offset: 0,
        size: bytes,
    };
    crate::agg::exec::gpu::vk::run::submit_one_shot(vk, None, |vk, ccb| {
        if let Some(copy_cb) = vk.fns.cmd_copy_buf {
            // SAFETY: valid command buffer and staging/destination buffers.
            unsafe { copy_cb(ccb, stage_b, dst_buf, 1, &cp) };
        }
    })
}

pub fn tab_store(vk: &mut SiftVk, job: &SiftVkJob, host: &[u32], slab_gen: u64) -> bool {
    let bytes = tab_bytes(job.ngran, job.ncols);
    if bytes > UP_CAP || bytes > TAB_BYTES_MAX {
        return true;
    }
    for i in 0..TAB_MAX {
        if !vk.tab[i].buf.b.is_null() && vk.tab[i].key == job.tab {
            tab_free(vk, i);
        }
    }
    let idx = tab_slot(vk, bytes);
    let mut b = Buf::default();
    if !buf_new(
        vk,
        &mut b,
        bytes,
        VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
        K_DEVICE,
    ) {
        return false;
    }
    let nrows = u64::from(job.ngran) * u64::from(job.ncols);
    let mut seen = vec![false; vk.nslab as usize];
    let mut slabs = Vec::new();
    let mut sgen = Vec::new();
    for r in 0..nrows as usize {
        let slab = host[r * 8] / SLAB_WORDS;
        if host[r * 8 + 5] != 0 && (slab as usize) < seen.len() && !seen[slab as usize] {
            seen[slab as usize] = true;
            slabs.push(slab);
            sgen.push(vk.slab[slab as usize].slab_gen);
        }
    }
    if !tab_upload(vk, b.b, host, bytes) {
        buf_free(vk, &mut b);
        return false;
    }
    vk.tab_clock += 1;
    let host_copy = if vk.verify_tabs && host_alloc_fits(vk, Some(job), bytes, 0) {
        account_job_host(vk, bytes as i64);
        host.to_vec()
    } else {
        Vec::new()
    };
    vk.tab[idx] = crate::agg::exec::gpu::vk::abi::Tab {
        key: job.tab,
        ngran: job.ngran,
        ncols: job.ncols,
        slab_gen,
        used: vk.tab_clock,
        buf: b,
        slabs,
        sgen,
        host: host_copy,
    };
    true
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn tab_verify(vk: &mut SiftVk, job: &SiftVkJob, idx: usize) -> bool {
    if vk.tab[idx].host.is_empty() {
        return true;
    }
    for g in 0..job.ngran as usize {
        // SAFETY: `job.gran` holds `job.ngran` entries.
        let gr = unsafe { &*job.gran.add(g) };
        for c in 0..job.ncols as usize {
            let ch = gr.col[c];
            let mut want = [0u32, SIFT_VK_DC_ALL_NULL, 0, 0, 0, 0, 0, 0];
            if !ch.is_null() {
                // SAFETY: non-null chunk pointer.
                let chunk = unsafe { &*ch };
                let Some(eidx) = cache_find_idx(vk, &chunk.key) else {
                    return false;
                };
                want = vk.ent[eidx].desc;
            }
            let base = (g * job.ncols as usize + c) * 8;
            if vk.tab[idx].host[base..base + 8] != want {
                write_cstr(
                    &mut vk.err,
                    &format!(
                        "the descriptor table differs from the chunks at granule {g}, column {c}"
                    ),
                );
                return false;
            }
        }
    }
    true
}
