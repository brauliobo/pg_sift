use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::write_error;
use sift_pg_base::host_result;
use sift_shm::vis::{
    VIS_RANGE_MAP_PAGES, VisPageCache, VmPass, mask_past_heap, set_bit_range, vm_bytes_to_pagemask,
    vm_slice_allvisible,
};
pub const VM_MAPSIZE: usize = 8192 - 24;
pub const VM_MAP_WORDS: usize = VM_MAPSIZE / 8;
pub use crate::common::SIFT_SB_SHIFT;
pub const VM_BYTES_PER_SB: usize = SIFT_SB_PAGES / 4;
const VM_MEMO_MAX: usize = 4;
#[derive(Copy, Clone, Default)]
struct VmMemoEntry {
    relid: u32,
    nblocks: u32,
    visible: u32,
    clean: u32,
}
struct VmMemo {
    entries: [VmMemoEntry; VM_MEMO_MAX],
    len: usize,
    on: bool,
}
impl VmMemo {
    const fn new() -> Self {
        Self {
            entries: [VmMemoEntry {
                relid: 0,
                nblocks: 0,
                visible: 0,
                clean: 0,
            }; VM_MEMO_MAX],
            len: 0,
            on: false,
        }
    }
}
sift_pg_base::pg_backend_local! {
    static VM_MEMO: RefCell<VmMemo> = const { RefCell::new(VmMemo::new()) };
}
pub use sift_pg_base::abi::engine::SiftVisNextFn;
pub type SiftTidTestFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;
pub use crate::abi::consts::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
use crate::crt::host::pg_syms::sift_tbl_is_table;
use crate::crt::vis_dsm::{
    sift_vis_host_begin, sift_vis_host_buf_block_num, sift_vis_host_buf_contents,
    sift_vis_host_call_next, sift_vis_host_dir_check, sift_vis_host_fetch_tuple,
    sift_vis_host_heap_filter_page, sift_vis_host_nblocks, sift_vis_host_read_vm_buf,
    sift_vis_host_relid, sift_vis_host_stream_begin, sift_vis_host_stream_next_buf,
    sift_vis_host_table_filter_page, sift_vis_host_tid_test, sift_vis_host_vm_nblocks,
};
use crate::crt::vis_dsm::{
    vis_host_fetch_end as sift_vis_host_fetch_end,
    vis_host_fetch_reset as sift_vis_host_fetch_reset,
    vis_host_page_cache_enabled as sift_vis_host_page_cache_enabled,
    vis_host_release_buf as sift_vis_host_release_buf,
    vis_host_stream_end as sift_vis_host_stream_end,
    vis_host_test_pause as sift_vis_host_test_pause,
};
pub use sift_pg_base::abi::engine::CSiftVis;
pub extern "C" fn sift_vis_scope(on: bool) {
    VM_MEMO.with(|c| {
        let mut m = c.borrow_mut();
        m.on = on;
        m.len = 0;
    });
}
pub unsafe fn sift_rs_vis_count(
    heap: *mut HostRel,
    nblocks: u32,
    visible: *mut u32,
    clean: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let relid = sift_vis_host_relid(heap);
        let memo_hit = VM_MEMO.with(|c| {
            let m = c.borrow();
            if !m.on {
                return None;
            }
            for e in &m.entries[..m.len] {
                if e.relid == relid && e.nblocks == nblocks {
                    return Some((e.visible, e.clean));
                }
            }
            None
        });
        if let Some((vis, cln)) = memo_hit {
            *visible = vis;
            sift_pg_base::guard::write_opt(clean, cln);
            return SiftStatus::Ok;
        }
        let nbytes: u64 = (nblocks as u64).div_ceil(4);
        let nw: u64 = nbytes.div_ceil(8);
        let mut pass = VmPass::new();
        let mut vm_nblocks = 0u32;
        if let Err(st) = sift_vis_host_vm_nblocks(heap, &mut vm_nblocks, err).into_result() {
            return st;
        }
        static ZERO_WORDS: [u64; VM_MAP_WORDS] = [0u64; VM_MAP_WORDS];
        let step = VM_MAP_WORDS as u64;
        for (mapblk, gw) in (0..nw).step_by(VM_MAP_WORDS).enumerate() {
            let (mut buf, mut raw_ptr) = (INVALID_BUFFER, ptr::null());
            let n = step.min(nw - gw) as usize;
            if (mapblk as u32) < vm_nblocks {
                let st =
                    sift_vis_host_read_vm_buf(heap, mapblk as u32, &mut buf, &mut raw_ptr, err);
                if !st.is_ok() {
                    return st;
                }
            }
            let words: &[u64] = if raw_ptr.is_null() {
                &ZERO_WORDS[..n]
            } else {
                let ptr: *const u64 = raw_ptr.cast();
                sift_pg_base::guard::opt_slice(ptr, n)
            };
            if gw + (n as u64) == nw {
                if n > 1 {
                    pass.run_words(&words[..n - 1]);
                }
                let tail_bytes_len = (nbytes - (nw - 1) * 8) as usize;
                let valid_pages = (nblocks as u64 - (nw - 1) * 32) as u32;
                let last_word_bytes = words[n - 1].to_ne_bytes();
                pass.finish_tail_word(&last_word_bytes[..tail_bytes_len.min(8)], valid_pages);
            } else {
                pass.run_words(words);
            }
            if buf != INVALID_BUFFER {
                sift_vis_host_release_buf(buf);
            }
        }
        pass.finish();
        VM_MEMO.with(|c| {
            let mut m = c.borrow_mut();
            if m.on && m.len < VM_MEMO_MAX {
                let idx = m.len;
                m.entries[idx] = VmMemoEntry {
                    relid,
                    nblocks,
                    visible: pass.visible,
                    clean: pass.clean,
                };
                m.len += 1;
            }
        });
        *visible = pass.visible;
        if !clean.is_null() {
            *clean = pass.clean;
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_vis_begin(
    v: *mut CSiftVis,
    heap: *mut HostRel,
    snapshot: *mut sift_abi::HostSnap,
    index: *mut HostRel,
    dir_version: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::zero::zero_slice(v, 1);
        let mut use_vm = false;
        let mut mcxt = ptr::null_mut();
        let mut fetch = ptr::null_mut();
        let mut heap_nblocks = 0u32;
        let mut vm_nblocks = 0u32;
        if let Err(st) = sift_vis_host_begin(
            heap,
            snapshot,
            &mut use_vm,
            &mut mcxt,
            &mut fetch,
            &mut heap_nblocks,
            &mut vm_nblocks,
            err,
        )
        .into_result()
        {
            return st;
        }
        let vis = &mut *v;
        vis.heap = heap;
        vis.snapshot = snapshot;
        vis.index = index;
        vis.dir_version = dir_version;
        vis.use_vm = use_vm;
        vis.vmbuf = INVALID_BUFFER;
        vis.dirbuf = INVALID_BUFFER;
        vis.mcxt = mcxt;
        vis.fetch = fetch.cast();
        vis.heap_nblocks = heap_nblocks;
        vis.vm_nblocks = vm_nblocks;
        SiftStatus::Ok
    }
}
pub unsafe extern "C" fn sift_vis_end(v: *mut CSiftVis) {
    unsafe {
        if v.is_null() {
            return;
        }
        let vis = &mut *v;
        if vis.vmbuf != INVALID_BUFFER {
            sift_vis_host_release_buf(vis.vmbuf);
            vis.vmbuf = INVALID_BUFFER;
        }
        if vis.dirbuf != INVALID_BUFFER {
            sift_vis_host_release_buf(vis.dirbuf);
            vis.dirbuf = INVALID_BUFFER;
        }
        if !vis.fetch.is_null() {
            sift_vis_host_fetch_reset(vis.fetch.cast());
            sift_vis_host_fetch_end(vis.fetch.cast());
            vis.fetch = ptr::null_mut();
        }
    }
}
fn vm_map_slice<'a>(v: &mut CSiftVis, mapblk: u32) -> Result<Option<&'a [u8]>, SiftError> {
    unsafe {
        if mapblk >= v.vm_nblocks {
            return Ok(None);
        }
        let need_read = v.vmbuf == INVALID_BUFFER || sift_vis_host_buf_block_num(v.vmbuf) != mapblk;
        if need_read {
            if v.vmbuf != INVALID_BUFFER {
                sift_vis_host_release_buf(v.vmbuf);
                v.vmbuf = INVALID_BUFFER;
            }
            let (mut buf, mut contents) = (INVALID_BUFFER, ptr::null());
            host_result!(sift_vis_host_read_vm_buf(
                v.heap,
                mapblk,
                &mut buf,
                &mut contents,
            ))?;
            v.vmbuf = buf;
            return Ok(Some(sift_pg_base::guard::opt_slice(contents, VM_MAPSIZE)));
        }
        let contents = sift_vis_host_buf_contents(v.vmbuf);
        Ok(Some(sift_pg_base::guard::opt_slice(contents, VM_MAPSIZE)))
    }
}
fn dir_current(v: &mut CSiftVis) -> Result<bool, SiftError> {
    if !v.index.is_null() && !v.dir_moved {
        let mut moved = false;
        unsafe {
            host_result!(sift_vis_host_dir_check(
                v.index,
                &mut v.dirbuf,
                v.dir_version,
                &mut moved,
            ))?;
        }
        v.dir_moved = moved;
    }
    Ok(!v.dir_moved)
}
pub unsafe fn sift_rs_vis_sb_mask(
    v: &mut CSiftVis,
    sb: u32,
    pagemask: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let res: Result<(), SiftError> = (|| unsafe {
        let (vis, out) = (
            v,
            sift_pg_base::guard::opt_slice_mut(pagemask, SIFT_PAGEMASK_WORDS),
        );
        if !vis.use_vm {
            out.fill(0);
            return Ok(());
        }
        host_result!(sift_vis_host_test_pause())?;
        let mut bytes = [0u8; SIFT_PAGEMASK_WORDS * 16];
        let first = (sb as u64) * (VM_BYTES_PER_SB as u64);
        let off = (first % (VM_MAPSIZE as u64)) as usize;
        let head = VM_BYTES_PER_SB.min(VM_MAPSIZE - off);
        let mapblk0 = (first / (VM_MAPSIZE as u64)) as u32;
        match vm_map_slice(vis, mapblk0)? {
            Some(map) => bytes[..head].copy_from_slice(&map[off..off + head]),
            None => bytes[..head].fill(0),
        }
        if head < VM_BYTES_PER_SB {
            let tail = VM_BYTES_PER_SB - head;
            match vm_map_slice(vis, mapblk0 + 1)? {
                Some(map) => bytes[head..head + tail].copy_from_slice(&map[..tail]),
                None => bytes[head..head + tail].fill(0),
            }
        }
        vm_bytes_to_pagemask(&bytes, out);
        mask_past_heap(vis.heap_nblocks, (sb as u64) * (SIFT_SB_PAGES as u64), out);
        if out.iter().any(|&w| w != 0) && !dir_current(vis)? {
            out.fill(0);
        }
        Ok(())
    })();
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err, &e) },
    }
}
pub unsafe fn sift_rs_vis_range_allvisible(
    v: *mut CSiftVis,
    lo: u32,
    hi: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: Result<(), SiftError> = (|| unsafe {
        let vis = &mut *v;
        *out = false;
        let pages_per_map: u64 = (VM_MAPSIZE as u64) * 4;
        let from0: u64 = lo as u64;
        let to: u64 = (hi as u64) + 1;
        if !vis.use_vm || lo > hi || hi >= vis.heap_nblocks {
            return Ok(());
        }
        let first_map = from0 / pages_per_map;
        let last_map = (to - 1) / pages_per_map;
        if last_map - first_map >= VIS_RANGE_MAP_PAGES {
            return Ok(());
        }
        for mapblk in first_map..=last_map {
            let seg_from = from0.max(mapblk * pages_per_map);
            let seg_to = to.min((mapblk + 1) * pages_per_map);
            let Some(map) = vm_map_slice(vis, mapblk as u32)? else {
                return Ok(());
            };
            if !vm_slice_allvisible(
                map,
                seg_from - mapblk * pages_per_map,
                seg_to - mapblk * pages_per_map,
            ) {
                return Ok(());
            }
        }
        *out = dir_current(vis)?;
        Ok(())
    })();
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err, &e) },
    }
}
pub unsafe fn sift_rs_vis_blocks_allvisible(
    v: *mut CSiftVis,
    blocks: *const u32,
    n: u32,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: Result<(), SiftError> = (|| unsafe {
        let nwords = (n as usize).div_ceil(64);
        let out = sift_pg_base::guard::opt_slice_mut(bits, nwords);
        out.fill(0);
        let vis = &mut *v;
        if !vis.use_vm || n == 0 {
            return Ok(());
        }
        host_result!(sift_vis_host_test_pause())?;
        let blks = sift_pg_base::guard::opt_slice(blocks, n as usize);
        let mut curmap = INVALID_BLOCK_NUMBER;
        let mut map_opt: Option<&[u8]> = None;
        let mut off = 0usize;
        for run in blks.chunk_by(|a, b| a == b) {
            let blk = run[0];
            let next_off = off + run.len();
            let byteno = (blk as u64) / 4;
            let mapblk = (byteno / (VM_MAPSIZE as u64)) as u32;
            if mapblk != curmap {
                curmap = mapblk;
                map_opt = vm_map_slice(vis, mapblk)?;
            }
            if let Some(map) = map_opt
                && blk < vis.heap_nblocks
                && ((map[(byteno % (VM_MAPSIZE as u64)) as usize] >> ((blk % 4) * 2)) & 1) != 0
            {
                set_bit_range(out, off as u32, next_off as u32);
            }
            off = next_off;
        }
        if out.iter().any(|&w| w != 0) && !dir_current(vis)? {
            out.fill(0);
        }
        Ok(())
    })();
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err, &e) },
    }
}
pub unsafe fn sift_rs_vis_filter_mask(
    blk: u32,
    offmask: *mut u64,
    test: SiftTidTestFn,
    arg: *mut c_void,
    out_left: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let words = sift_pg_base::guard::opt_slice_mut(offmask, SIFT_OFFMASK_WORDS);
        let mut left: c_int = 0;
        for (wd, slot) in words.iter_mut().enumerate() {
            let mut m = *slot;
            while m != 0 {
                let bit = m.trailing_zeros();
                let (off, mut is_vis) = ((wd as u16) * 64 + (bit as u16) + 1, false);
                let st = sift_vis_host_tid_test(blk, off, test, arg, &mut is_vis, err);
                if !st.is_ok() {
                    return st;
                }
                if is_vis {
                    left += 1;
                } else {
                    *slot &= !(1u64 << bit);
                }
                m &= m - 1;
            }
        }
        *out_left = left;
        SiftStatus::Ok
    }
}
pub unsafe extern "C" fn sift_rs_vis_stream_next(
    v: *mut CSiftVis,
    out_blk: *mut u32,
    out_seq: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let vis = &mut *v;
        *out_blk = INVALID_BLOCK_NUMBER;
        let Some(next_fn) = vis.next else {
            return SiftStatus::Ok;
        };
        loop {
            let mut blk = INVALID_BLOCK_NUMBER;
            let st = sift_vis_host_call_next(next_fn, vis.next_arg, &mut blk, err);
            if st != SiftStatus::Ok || blk == INVALID_BLOCK_NUMBER {
                return st;
            }
            vis.stream_offered += 1;
            let seq = vis.stream_offered;
            if !vis.pagevis.is_null() {
                let cache = &mut *(vis.pagevis as *mut VisPageCache);
                if cache.stream_try_skip(blk, seq) {
                    continue;
                }
            }
            if blk >= vis.heap_nblocks {
                let mut nblks = 0u32;
                let st = sift_vis_host_nblocks(vis.heap, &mut nblks, err);
                if !st.is_ok() {
                    return st;
                }
                vis.heap_nblocks = nblks;
            }
            if blk < vis.heap_nblocks {
                *out_blk = blk;
                *out_seq = seq;
                return SiftStatus::Ok;
            }
        }
    }
}
pub unsafe fn sift_rs_vis_stream_begin(
    v: *mut CSiftVis,
    next: SiftVisNextFn,
    arg: *mut c_void,
    whole: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let vis = &mut *v;
        if !vis.stream.is_null() || sift_tbl_is_table(vis.heap) {
            return SiftStatus::Ok;
        }
        vis.next = Some(next);
        vis.next_arg = arg;
        vis.whole = whole;
        vis.stream_offered = 0;
        vis.stream_consumed = 0;
        vis.stream_eof = false;
        let mut stream = ptr::null_mut();
        let st = sift_vis_host_stream_begin(v, &mut stream, err);
        if st == SiftStatus::Ok {
            vis.stream = stream.cast();
        }
        st
    }
}
pub unsafe extern "C" fn sift_vis_stream_end(v: *mut CSiftVis) {
    unsafe {
        if v.is_null() {
            return;
        }
        let vis = &mut *v;
        if vis.stream.is_null() {
            return;
        }
        if vis.stream_buffer != INVALID_BUFFER {
            sift_vis_host_release_buf(vis.stream_buffer);
            vis.stream_buffer = INVALID_BUFFER;
        }
        sift_vis_host_stream_end(vis.stream.cast());
        vis.stream = ptr::null_mut();
        if !vis.pagevis.is_null() {
            (*(vis.pagevis as *mut VisPageCache)).unpin_all();
        }
    }
}
fn ensure_page_cache(v: &mut CSiftVis) -> Result<&mut VisPageCache, SiftError> {
    unsafe {
        if v.pagevis.is_null() {
            let (raw, _owned) =
                sift_pg_base::pg::mcxt::pg_own_box(v.mcxt, VisPageCache::default())?;
            v.pagevis = raw.cast();
        }
        Ok(&mut *(v.pagevis as *mut VisPageCache))
    }
}
fn stream_take(v: &mut CSiftVis) -> Result<i32, SiftError> {
    v.stream_consumed += 1;
    if v.stream_buffer == INVALID_BUFFER && !v.stream_eof {
        let mut buf = INVALID_BUFFER;
        let mut seq = 0u64;
        unsafe {
            host_result!(sift_vis_host_stream_next_buf(
                v.stream.cast(),
                &mut buf,
                &mut seq,
            ))?;
        }
        v.stream_buffer = buf;
        v.stream_eof = buf == INVALID_BUFFER;
        if !v.stream_eof {
            v.stream_buffer_seq = seq;
        }
    }
    if v.stream_eof || v.stream_buffer_seq != v.stream_consumed {
        return Ok(INVALID_BUFFER);
    }
    let buf = v.stream_buffer;
    v.stream_buffer = INVALID_BUFFER;
    Ok(buf)
}
pub unsafe fn sift_rs_vis_filter_page(
    v: *mut CSiftVis,
    blk: u32,
    offmask: *mut u64,
    out_left: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (vis, words) = (
            &mut *v,
            sift_pg_base::guard::opt_slice_mut(offmask, SIFT_OFFMASK_WORDS),
        );
        let mut buf = INVALID_BUFFER;
        if !vis.stream.is_null() {
            match stream_take(vis) {
                Ok(b) => buf = b,
                Err(e) => return write_error(err, &e),
            }
        }
        if blk >= vis.heap_nblocks {
            let mut nblks = 0u32;
            let st = sift_vis_host_nblocks(vis.heap, &mut nblks, err);
            if st != SiftStatus::Ok {
                if buf != INVALID_BUFFER {
                    sift_vis_host_release_buf(buf);
                }
                return st;
            }
            vis.heap_nblocks = nblks;
        }
        if blk >= vis.heap_nblocks {
            words.fill(0);
            *out_left = 0;
            return SiftStatus::Ok;
        }
        if sift_tbl_is_table(vis.heap) {
            return sift_vis_host_table_filter_page(
                vis.fetch.cast(),
                vis.snapshot,
                blk,
                offmask,
                out_left,
                err,
            );
        }
        let mut cache_slot: Option<u32> = None;
        let mut full = false;
        if sift_vis_host_page_cache_enabled() {
            let (stream_consumed, whole) = (vis.stream_consumed, vis.whole);
            let cache = match ensure_page_cache(vis) {
                Ok(c) => c,
                Err(e) => {
                    if buf != INVALID_BUFFER {
                        sift_vis_host_release_buf(buf);
                    }
                    return write_error(err, &e);
                }
            };
            if let Some((slot, found)) = cache.get_or_insert(blk) {
                if cache.is_full(slot) {
                    let last_skip = cache.last_skip(slot);
                    if last_skip != 0 && last_skip == stream_consumed {
                        cache.unpin_slot(slot);
                    }
                    if buf != INVALID_BUFFER {
                        sift_vis_host_release_buf(buf);
                    }
                    let cached = cache.vis_words(slot);
                    let mut left = 0i32;
                    for wd in 0..SIFT_OFFMASK_WORDS {
                        words[wd] &= cached[wd];
                        left += words[wd].count_ones() as i32;
                    }
                    *out_left = left;
                    return SiftStatus::Ok;
                }
                cache_slot = Some(slot);
                full = found || whole;
            }
        }
        let mut full_vis_words = [0u64; SIFT_OFFMASK_WORDS];
        let mut left: c_int = 0;
        let st = sift_vis_host_heap_filter_page(
            v,
            blk,
            buf,
            full,
            full_vis_words.as_mut_ptr(),
            offmask,
            &mut left,
            err,
        );
        if !st.is_ok() {
            return st;
        }
        if full && let Some(slot) = cache_slot {
            (*(vis.pagevis as *mut VisPageCache)).set_full_mask(slot, &full_vis_words);
            let mut masked_left = 0i32;
            for wd in 0..SIFT_OFFMASK_WORDS {
                words[wd] &= full_vis_words[wd];
                masked_left += words[wd].count_ones() as i32;
            }
            left = masked_left;
        }
        *out_left = left;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_vis_fetch(
    v: &mut CSiftVis,
    tid: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    out_ok: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    v.heap_checks += 1;
    unsafe { sift_vis_host_fetch_tuple(v.fetch.cast(), tid.cast(), v.snapshot, slot, out_ok, err) }
}
