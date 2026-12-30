use crate::gpu::vk::abi::{
    Buf, Ent, K_DEVICE, MIN_SLABS, SIFT_VK_CACHE_MIN, SIFT_VK_DC_ALL_NULL, SLAB_BYTES, SLAB_WORDS,
    SiftVk, SiftVkJob, SiftVkKey, Slab, TAB_BYTES_MAX, TAB_MAX, UP_CAP,
    VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
    VK_BUFFER_USAGE_TRANSFER_SRC_BIT, VK_ENT_NONE, VkBufferCopy,
};
use crate::gpu::vk::mem::{
    account, account_job_host, buf_free, buf_new, cstr_to_str, heap_budget_free, host_alloc_fits,
    write_cstr,
};
use crate::gpu::vk::pipe::{bind_buffers, slots_alloc, slots_release};
use crate::gpu::vk::run::{copy_buffer, settle_all};
use sift_gpu::slab_cache::{
    ENT_PER_SLAB, cache_delete_slot as pure_cache_delete_slot, cache_find_idx_raw,
    cache_slabs_for_budget, compute_ent_sizes, ent_grow_table, release_held_slabs,
    slab_evict as pure_slab_evict, slab_for as pure_slab_for, slab_link as pure_slab_link,
    slab_lru as pure_slab_lru, vk_key_hash,
};
const ARENA_USAGE: u32 = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
    | VK_BUFFER_USAGE_TRANSFER_DST_BIT
    | VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
fn cache_slabs(vk: &SiftVk, bytes: u64) -> u32 {
    cache_slabs_for_budget(vk.props.max_storage_buffer_range(), vk.envelope, bytes)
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
        let name = cstr_to_str(unsafe {
            crate::guard::opt_slice(
                vk.props.device_name().as_ptr().cast::<core::ffi::c_char>(),
                100,
            )
        })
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
    let (nent, nent_max) = compute_ent_sizes(n);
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
    cache_find_idx_raw(&vk.ent, k)
}
pub fn cache_touch(vk: &mut SiftVk, idx: usize) {
    let si = vk.ent[idx].slab as usize;
    vk.clock += 1;
    vk.slab[si].stamp = vk.clock;
    vk.slab[si].pin = vk.batch;
}
pub fn cache_remove_key(vk: &mut SiftVk, k: &SiftVkKey) {
    if let Some(idx) = cache_find_idx(vk, k) {
        pure_cache_delete_slot(&mut vk.slab, &mut vk.ent, &mut vk.used, idx as u32);
    }
}
fn slab_evict(vk: &mut SiftVk, si: usize) {
    pure_slab_evict(
        &mut vk.slab,
        &mut vk.ent,
        &mut vk.used,
        &mut vk.evict_gen,
        si,
    );
}
fn ent_grow(vk: &mut SiftVk) -> bool {
    let delta = ent_grow_table(&mut vk.slab, &mut vk.ent, vk.nslab as usize);
    account(vk, delta);
    true
}
pub fn cache_insert(vk: &mut SiftVk, k: &SiftVkKey, words: u32, woff: &mut u32) -> Option<usize> {
    while u64::from(vk.used) * 4 >= (vk.ent.len() as u64) * 3 {
        if (vk.ent.len() as u32) < vk.nent_max && ent_grow(vk) {
            continue;
        }
        let lru = pure_slab_lru(&vk.slab, vk.nslab as usize, vk.done_batch)?;
        pure_slab_evict(
            &mut vk.slab,
            &mut vk.ent,
            &mut vk.used,
            &mut vk.evict_gen,
            lru,
        );
    }
    let si = pure_slab_for(
        &mut vk.slab,
        &mut vk.ent,
        vk.nslab as usize,
        vk.cur,
        vk.done_batch,
        &mut vk.used,
        &mut vk.evict_gen,
        words,
    )?;
    vk.cur = si as i64;
    let h = vk_key_hash(k) as u32;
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
    pure_slab_link(&mut vk.slab, &mut vk.ent, i);
    Some(i as usize)
}
pub unsafe fn job_resident(vk: &mut SiftVk, job: &SiftVkJob) -> bool {
    unsafe {
        for gr in sift_pg_base::guard::opt_slice(job.gran, job.ngran as usize) {
            for c in 0..job.ncols as usize {
                let ch = gr.col[c];
                if ch.is_null() {
                    continue;
                }
                let chunk = &*ch;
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
}
pub fn job_release(vk: &mut SiftVk) {
    release_held_slabs(&mut vk.slab, vk.nslab as usize);
}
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
    for base in (0..n).step_by(res.len()) {
        let take = (n - base).min(res.len() as u32);
        hit +=
            unsafe { sift_vk_resident_batch(vk, keys.add(base as usize), take, res.as_mut_ptr()) };
    }
    f64::from(hit) / f64::from(n)
}
pub unsafe fn sift_vk_resident_batch(
    vk: *mut SiftVk,
    keys: *const SiftVkKey,
    n: u32,
    resident: *mut u8,
) -> u32 {
    unsafe {
        let v = &*vk;
        if v.released {
            if n > 0 {
                sift_pg_base::guard::opt_slice_mut(resident, n as usize).fill(0);
            }
            return 0;
        }
        let mut hit = 0u32;
        for (i, k) in sift_pg_base::guard::opt_slice(keys, n as usize)
            .iter()
            .enumerate()
        {
            let present = u8::from(cache_find_idx(v, k).is_some());
            *resident.add(i) = present;
            hit += u32::from(present);
        }
        hit
    }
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
pub unsafe extern "C" fn sift_vk_set_cache(vk: *mut SiftVk, bytes: u64) -> bool {
    let v = unsafe { &mut *vk };
    let n = cache_slabs(v, bytes);
    if !v.released && !resize_cache(v, n) {
        return false;
    }
    v.cache_want = bytes;
    v.caps.cache_bytes = u64::from(n) * SLAB_BYTES;
    true
}
pub unsafe extern "C" fn sift_vk_fit_cache(vk: *mut SiftVk, tables: u64) -> bool {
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
pub unsafe fn sift_vk_release(vk: *mut SiftVk, cache: bool) -> bool {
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
    vk.tab[idx] = crate::gpu::vk::abi::Tab::default();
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
    dst_buf: crate::gpu::vk::abi::VkHandle,
    host: &[u32],
    bytes: u64,
) -> bool {
    unsafe {
        sift_pg_base::guard::copy_opt(
            host.as_ptr().cast::<u8>(),
            vk.slot[0].stage.map.cast::<u8>(),
            bytes as usize,
        );
        let stage_b = vk.slot[0].stage.b;
        let cp = VkBufferCopy {
            src_offset: 0,
            dst_offset: 0,
            size: bytes,
        };
        crate::gpu::vk::run::submit_one_shot(vk, None, |vk, ccb| {
            if let Some(copy_cb) = vk.fns.cmd_copy_buf {
                copy_cb(ccb, stage_b, dst_buf, 1, &cp);
            }
        })
    }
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
    let (mut slabs, mut sgen) = (Vec::new(), Vec::new());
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
    vk.tab[idx] = crate::gpu::vk::abi::Tab {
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
pub unsafe fn tab_verify(vk: &mut SiftVk, job: &SiftVkJob, idx: usize) -> bool {
    unsafe {
        if vk.tab[idx].host.is_empty() {
            return true;
        }
        for (g, gr) in (sift_pg_base::guard::opt_slice(job.gran, job.ngran as usize))
            .iter()
            .enumerate()
        {
            for c in 0..job.ncols as usize {
                let ch = gr.col[c];
                let mut want = [0u32, SIFT_VK_DC_ALL_NULL, 0, 0, 0, 0, 0, 0];
                if !ch.is_null() {
                    let chunk = &*ch;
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
}
