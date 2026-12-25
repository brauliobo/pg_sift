//! Live C-ABI cutover for `src/core/visibility/visibility.c` (deleted).
//!
//! Drives visibility-map counting (with planner-scoped 4-entry memoization),
//! superblock and range all-visible checks, sorted-block all-visible bitmaps,
//! offset-mask filtering, read-stream lookahead with bounded 4096-entry
//! query-scoped LRU + pinned page-visibility cache (`sift_shm::vis`), and
//! heap/sift_table tuple fetch.

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::pg::INVALID_BUFFER;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::vis::{
    VIS_RANGE_MAP_PAGES, VisPageCache, VmPass, mask_past_heap, set_bit_range, vm_bytes_to_pagemask,
    vm_slice_allvisible,
};

pub const VM_MAPSIZE: usize = 8192 - 24;
pub const VM_MAP_WORDS: usize = VM_MAPSIZE / 8;

#[cfg(feature = "sb-shift-3")]
pub const SIFT_SB_SHIFT: u32 = 3;
#[cfg(not(feature = "sb-shift-3"))]
pub const SIFT_SB_SHIFT: u32 = 8;

pub const SIFT_SB_PAGES: usize = 1usize << SIFT_SB_SHIFT;
pub const SIFT_PAGEMASK_WORDS: usize = SIFT_SB_PAGES.div_ceil(64);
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

thread_local! {
    static VM_MEMO: RefCell<VmMemo> = const { RefCell::new(VmMemo::new()) };
}

pub type SiftVisNextFn = unsafe extern "C" fn(*mut c_void) -> u32;
pub type SiftTidTestFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;

/// Exact C-ABI mirror of `SiftVis` in `src/core/visibility/visibility.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftVis {
    pub heap: *mut c_void,
    pub snapshot: *mut c_void,
    pub use_vm: bool,
    pub index: *mut c_void,
    pub dir_version: u32,
    pub dir_moved: bool,
    pub dirbuf: i32,
    pub vmbuf: i32,
    pub vm_nblocks: u32,
    pub heap_nblocks: u32,
    pub fetch: *mut c_void,
    pub mcxt: *mut c_void,
    pub pagevis: *mut c_void,
    pub stream_offered: u64,
    pub stream_consumed: u64,
    pub stream_buffer_seq: u64,
    pub stream_buffer: i32,
    pub stream_eof: bool,
    pub stream: *mut c_void,
    pub next: Option<SiftVisNextFn>,
    pub whole: bool,
    pub next_arg: *mut c_void,
    pub heap_checks: i64,
    pub heap_pages: i64,
}

use crate::r3_core_ffi::core_vis_dsm_ops::{
    vis_host_begin as sift_vis_host_begin, vis_host_buf_block_num as sift_vis_host_buf_block_num,
    vis_host_buf_contents as sift_vis_host_buf_contents,
    vis_host_call_next as sift_vis_host_call_next, vis_host_dir_check as sift_vis_host_dir_check,
    vis_host_fetch_end as sift_vis_host_fetch_end,
    vis_host_fetch_reset as sift_vis_host_fetch_reset,
    vis_host_fetch_tuple as sift_vis_host_fetch_tuple,
    vis_host_heap_filter_page as sift_vis_host_heap_filter_page,
    vis_host_nblocks as sift_vis_host_nblocks, vis_host_own_cache as sift_vis_host_own_cache,
    vis_host_page_cache_enabled as sift_vis_host_page_cache_enabled,
    vis_host_read_vm_buf as sift_vis_host_read_vm_buf,
    vis_host_release_buf as sift_vis_host_release_buf, vis_host_relid as sift_vis_host_relid,
    vis_host_stream_begin as sift_vis_host_stream_begin,
    vis_host_stream_end as sift_vis_host_stream_end,
    vis_host_stream_next_buf as sift_vis_host_stream_next_buf,
    vis_host_table_filter_page as sift_vis_host_table_filter_page,
    vis_host_test_pause as sift_vis_host_test_pause, vis_host_tid_test as sift_vis_host_tid_test,
    vis_host_vm_nblocks as sift_vis_host_vm_nblocks,
};

unsafe extern "C" {
    fn sift_tbl_is_table(heap: *mut c_void) -> bool;
}

unsafe extern "C" fn drop_vis_page_cache(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated via `Box::into_raw(Box::new(VisPageCache::default()))`.
        unsafe { drop(Box::from_raw(ptr as *mut VisPageCache)) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_vis_scope(on: bool) {
    VM_MEMO.with(|c| {
        let mut m = c.borrow_mut();
        m.on = on;
        m.len = 0;
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_vis_init() {
    // Hardware popcount dispatch for `sift_vm_run_hw` lives in `flip7_core_root::vis_popcnt`
    // and `VmPass::run_words` uses LLVM's `u64::count_ones()`; nothing to register.
}

/// Core FFI entry for `sift_vis_count`.
///
/// # Safety
/// `heap`, `visible`, and `err` must be valid (`clean` may be null).
pub unsafe extern "C" fn sift_rs_vis_count(
    heap: *mut c_void,
    nblocks: u32,
    visible: *mut u32,
    clean: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `RelationGetRelid(heap)`.
    let relid = unsafe { sift_vis_host_relid(heap) };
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
        // SAFETY: caller provides valid `visible` and optional `clean`.
        unsafe {
            *visible = vis;
            if !clean.is_null() {
                *clean = cln;
            }
        }
        return SiftStatus::Ok;
    }

    let nbytes: u64 = (nblocks as u64).div_ceil(4);
    let nw: u64 = nbytes.div_ceil(8);
    let mut gw: u64 = 0;
    let mut pass = VmPass::new();
    let mut vm_nblocks = 0u32;
    // SAFETY: queries VM fork block count inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_vis_host_vm_nblocks(heap, &mut vm_nblocks, err) });

    static ZERO_WORDS: [u64; VM_MAP_WORDS] = [0u64; VM_MAP_WORDS];
    let mut mapblk = 0u32;
    while gw < nw {
        let mut buf = INVALID_BUFFER;
        let mut raw_ptr: *const u8 = ptr::null();
        let n = (VM_MAP_WORDS as u64).min(nw - gw) as usize;
        if mapblk < vm_nblocks {
            // SAFETY: reads VM page inside `SIFT_HOST_TRY`.
            st_try!(unsafe {
                sift_vis_host_read_vm_buf(heap, mapblk, &mut buf, &mut raw_ptr, err)
            });
        }
        let words: &[u64] = if raw_ptr.is_null() {
            &ZERO_WORDS[..n]
        } else {
            // SAFETY: `PageGetContents` is MAXALIGNed and holds `VM_MAPSIZE` bytes (`VM_MAP_WORDS` u64s).
            unsafe { core::slice::from_raw_parts(raw_ptr as *const u64, n) }
        };
        gw += n as u64;
        if gw == nw {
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
            // SAFETY: releases VM buffer pinned above.
            unsafe { sift_vis_host_release_buf(buf) };
        }
        mapblk += 1;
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

    // SAFETY: caller provides valid `visible` and optional `clean`.
    unsafe {
        *visible = pass.visible;
        if !clean.is_null() {
            *clean = pass.clean;
        }
    }
    SiftStatus::Ok
}

/// Core FFI entry for `sift_vis_begin`.
///
/// # Safety
/// `v`, `heap`, `snapshot`, and `err` must be valid (`index` may be null).
pub unsafe extern "C" fn sift_rs_vis_begin(
    v: *mut CSiftVis,
    heap: *mut c_void,
    snapshot: *mut c_void,
    index: *mut c_void,
    dir_version: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `SiftVis` before initializing fields.
    unsafe { ptr::write_bytes(v, 0, 1) };
    let mut use_vm = false;
    let mut mcxt: *mut c_void = ptr::null_mut();
    let mut fetch: *mut c_void = ptr::null_mut();
    let mut heap_nblocks = 0u32;
    let mut vm_nblocks = 0u32;
    // SAFETY: initializes PG fetch handle, snapshot MVCC flag, and relation block counts inside `SIFT_HOST_TRY`.
    st_try!(unsafe {
        sift_vis_host_begin(
            heap,
            snapshot,
            &mut use_vm,
            &mut mcxt,
            &mut fetch,
            &mut heap_nblocks,
            &mut vm_nblocks,
            err,
        )
    });
    // SAFETY: `v` is valid writable `CSiftVis`.
    let vis = unsafe { &mut *v };
    vis.heap = heap;
    vis.snapshot = snapshot;
    vis.index = index;
    vis.dir_version = dir_version;
    vis.use_vm = use_vm;
    vis.vmbuf = INVALID_BUFFER;
    vis.dirbuf = INVALID_BUFFER;
    vis.mcxt = mcxt;
    vis.fetch = fetch;
    vis.heap_nblocks = heap_nblocks;
    vis.vm_nblocks = vm_nblocks;
    SiftStatus::Ok
}

/// Releases all buffers and resets index fetch state on `v`.
///
/// # Safety
/// `v` must point to a valid initialized `SiftVis`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_end(v: *mut CSiftVis) {
    if v.is_null() {
        return;
    }
    // SAFETY: `v` is valid.
    let vis = unsafe { &mut *v };
    if vis.vmbuf != INVALID_BUFFER {
        // SAFETY: releases pinned VM buffer.
        unsafe { sift_vis_host_release_buf(vis.vmbuf) };
        vis.vmbuf = INVALID_BUFFER;
    }
    if vis.dirbuf != INVALID_BUFFER {
        // SAFETY: releases pinned directory buffer.
        unsafe { sift_vis_host_release_buf(vis.dirbuf) };
        vis.dirbuf = INVALID_BUFFER;
    }
    if !vis.fetch.is_null() {
        // SAFETY: resets and ends table index fetch handle.
        unsafe {
            sift_vis_host_fetch_reset(vis.fetch);
            sift_vis_host_fetch_end(vis.fetch);
        }
        vis.fetch = ptr::null_mut();
    }
}

fn vm_map_slice<'a>(
    v: &mut CSiftVis,
    mapblk: u32,
    err: *mut SiftErrBuf,
) -> Result<Option<&'a [u8]>, SiftStatus> {
    if mapblk >= v.vm_nblocks {
        return Ok(None);
    }
    let need_read =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        v.vmbuf == INVALID_BUFFER || unsafe { sift_vis_host_buf_block_num(v.vmbuf) } != mapblk;
    if need_read {
        if v.vmbuf != INVALID_BUFFER {
            // SAFETY: releases previously pinned VM page buffer.
            unsafe { sift_vis_host_release_buf(v.vmbuf) };
            v.vmbuf = INVALID_BUFFER;
        }
        let mut buf = INVALID_BUFFER;
        let mut contents: *const u8 = ptr::null();
        // SAFETY: pins requested VM page inside `SIFT_HOST_TRY`.
        status_ok(unsafe {
            sift_vis_host_read_vm_buf(v.heap, mapblk, &mut buf, &mut contents, err)
        })?;
        v.vmbuf = buf;
        // SAFETY: `contents` points to `VM_MAPSIZE` bytes of the pinned buffer.
        return Ok(Some(unsafe {
            core::slice::from_raw_parts(contents, VM_MAPSIZE)
        }));
    }
    // SAFETY: `v.vmbuf` is already pinned for `mapblk`.
    let contents = unsafe { sift_vis_host_buf_contents(v.vmbuf) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    Ok(Some(unsafe {
        core::slice::from_raw_parts(contents, VM_MAPSIZE)
    }))
}

fn dir_current(v: &mut CSiftVis, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    if !v.index.is_null() && !v.dir_moved {
        let mut moved = false;
        // SAFETY: pins directory page (if needed) and compares version inside `SIFT_HOST_TRY`.
        status_ok(unsafe {
            sift_vis_host_dir_check(v.index, &mut v.dirbuf, v.dir_version, &mut moved, err)
        })?;
        v.dir_moved = moved;
    }
    Ok(!v.dir_moved)
}

/// Core FFI entry for `sift_vis_sb_mask`.
///
/// # Safety
/// `v`, `pagemask` (`SIFT_PAGEMASK_WORDS` u64s), and `err` must be valid.
pub unsafe extern "C" fn sift_rs_vis_sb_mask(
    v: *mut CSiftVis,
    sb: u32,
    pagemask: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    let vis = unsafe { &mut *v };
    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
    let out = unsafe { core::slice::from_raw_parts_mut(pagemask, SIFT_PAGEMASK_WORDS) };
    if !vis.use_vm {
        out.fill(0);
        return SiftStatus::Ok;
    }
    // SAFETY: optional SIFT_TESTING visibility pause/jitter gate inside `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { sift_vis_host_test_pause(err) });

    let mut bytes = [0u8; SIFT_PAGEMASK_WORDS * 16];
    let first = (sb as u64) * (VM_BYTES_PER_SB as u64);
    let off = (first % (VM_MAPSIZE as u64)) as usize;
    let head = VM_BYTES_PER_SB.min(VM_MAPSIZE - off);
    let mapblk0 = (first / (VM_MAPSIZE as u64)) as u32;

    match vm_map_slice(vis, mapblk0, err) {
        Ok(Some(map)) => bytes[..head].copy_from_slice(&map[off..off + head]),
        Ok(None) => bytes[..head].fill(0),
        Err(st) => return st,
    }
    if head < VM_BYTES_PER_SB {
        let tail = VM_BYTES_PER_SB - head;
        match vm_map_slice(vis, mapblk0 + 1, err) {
            Ok(Some(map)) => bytes[head..head + tail].copy_from_slice(&map[..tail]),
            Ok(None) => bytes[head..head + tail].fill(0),
            Err(st) => return st,
        }
    }

    vm_bytes_to_pagemask(&bytes, out);
    mask_past_heap(vis.heap_nblocks, (sb as u64) * (SIFT_SB_PAGES as u64), out);
    if out.iter().any(|&w| w != 0) {
        match dir_current(vis, err) {
            Ok(true) => {}
            Ok(false) => out.fill(0),
            Err(st) => return st,
        }
    }
    SiftStatus::Ok
}

/// Core FFI entry for `sift_vis_range_allvisible`.
///
/// # Safety
/// `v`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_vis_range_allvisible(
    v: *mut CSiftVis,
    lo: u32,
    hi: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    let vis = unsafe { &mut *v };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *out = false };
    let pages_per_map: u64 = (VM_MAPSIZE as u64) * 4;
    let mut from: u64 = lo as u64;
    let to: u64 = (hi as u64) + 1;

    if !vis.use_vm || lo > hi || hi >= vis.heap_nblocks {
        return SiftStatus::Ok;
    }
    if (to - 1) / pages_per_map - from / pages_per_map >= VIS_RANGE_MAP_PAGES {
        return SiftStatus::Ok;
    }
    while from < to {
        let mapblk = from / pages_per_map;
        let upto = to.min((mapblk + 1) * pages_per_map);
        match vm_map_slice(vis, mapblk as u32, err) {
            Ok(Some(map)) => {
                if !vm_slice_allvisible(
                    map,
                    from - mapblk * pages_per_map,
                    upto - mapblk * pages_per_map,
                ) {
                    return SiftStatus::Ok;
                }
            }
            Ok(None) => return SiftStatus::Ok,
            Err(st) => return st,
        }
        from = upto;
    }
    match dir_current(vis, err) {
        Ok(cur) => {
            // SAFETY: caller provided writable `out`.
            unsafe { *out = cur };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Core FFI entry for `sift_vis_blocks_allvisible`.
///
/// # Safety
/// `v`, `blocks[..n]`, `bits[..(n+63)/64]`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_vis_blocks_allvisible(
    v: *mut CSiftVis,
    blocks: *const u32,
    n: u32,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nwords = (n as usize).div_ceil(64);
    // SAFETY: caller provides `bits[..nwords]`.
    let out = unsafe { core::slice::from_raw_parts_mut(bits, nwords) };
    out.fill(0);
    // SAFETY: caller provides valid `v`.
    let vis = unsafe { &mut *v };
    if !vis.use_vm || n == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: optional test pause gate.
    crate::try_status!(unsafe { sift_vis_host_test_pause(err) });
    // SAFETY: caller provides `blocks[..n]`.
    let blks = unsafe { core::slice::from_raw_parts(blocks, n as usize) };
    let mut curmap = INVALID_BLOCK_NUMBER;
    let mut map_opt: Option<&[u8]> = None;

    let mut i = 0usize;
    while i < n as usize {
        let blk = blks[i];
        let mut j = i + 1;
        while j < n as usize && blks[j] == blk {
            j += 1;
        }
        let byteno = (blk as u64) / 4;
        let mapblk = (byteno / (VM_MAPSIZE as u64)) as u32;
        if mapblk != curmap {
            curmap = mapblk;
            match vm_map_slice(vis, mapblk, err) {
                Ok(m) => map_opt = m,
                Err(st) => return st,
            }
        }
        if let Some(map) = map_opt
            && blk < vis.heap_nblocks
            && ((map[(byteno % (VM_MAPSIZE as u64)) as usize] >> ((blk % 4) * 2)) & 1) != 0
        {
            set_bit_range(out, i as u32, j as u32);
        }
        i = j;
    }
    if out.iter().any(|&w| w != 0) {
        match dir_current(vis, err) {
            Ok(true) => {}
            Ok(false) => out.fill(0),
            Err(st) => return st,
        }
    }
    SiftStatus::Ok
}

/// Core FFI entry for `sift_vis_filter_mask`.
///
/// # Safety
/// `offmask` (`SIFT_OFFMASK_WORDS` u64s), `out_left`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_vis_filter_mask(
    blk: u32,
    offmask: *mut u64,
    test: SiftTidTestFn,
    arg: *mut c_void,
    out_left: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides `offmask[..SIFT_OFFMASK_WORDS]`.
    let words = unsafe { core::slice::from_raw_parts_mut(offmask, SIFT_OFFMASK_WORDS) };
    let mut left: c_int = 0;
    for (wd, slot) in words.iter_mut().enumerate() {
        let mut m = *slot;
        while m != 0 {
            let bit = m.trailing_zeros();
            let off = (wd as u16) * 64 + (bit as u16) + 1;
            let mut is_vis = false;
            // SAFETY: wraps `test(arg, &tid)` in `SIFT_HOST_TRY`.
            st_try!(unsafe { sift_vis_host_tid_test(blk, off, test, arg, &mut is_vis, err) });
            if is_vis {
                left += 1;
            } else {
                *slot &= !(1u64 << bit);
            }
            m &= m - 1;
        }
    }
    // SAFETY: caller provides writable `out_left`.
    unsafe { *out_left = left };
    SiftStatus::Ok
}

/// ReadStream callback invoked from `vis_host.c` `stream_next`.
///
/// # Safety
/// `v`, `out_blk`, `out_seq`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_vis_stream_next(
    v: *mut CSiftVis,
    out_blk: *mut u32,
    out_seq: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    let vis = unsafe { &mut *v };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *out_blk = INVALID_BLOCK_NUMBER };
    let Some(next_fn) = vis.next else {
        return SiftStatus::Ok;
    };
    loop {
        let mut blk = INVALID_BLOCK_NUMBER;
        // SAFETY: invokes `v->next(v->next_arg)` inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_vis_host_call_next(next_fn, vis.next_arg, &mut blk, err) };
        if st != SiftStatus::Ok || blk == INVALID_BLOCK_NUMBER {
            return st;
        }
        vis.stream_offered += 1;
        let seq = vis.stream_offered;
        if !vis.pagevis.is_null() {
            // SAFETY: `vis.pagevis` is owned by `vis.mcxt` and alive during this scan.
            let cache = unsafe { &mut *(vis.pagevis as *mut VisPageCache) };
            if cache.stream_try_skip(blk, seq) {
                continue;
            }
        }
        if blk >= vis.heap_nblocks {
            let mut nblks = 0u32;
            // SAFETY: refreshes heap block count inside `SIFT_HOST_TRY`.
            st_try!(unsafe { sift_vis_host_nblocks(vis.heap, &mut nblks, err) });
            vis.heap_nblocks = nblks;
        }
        if blk < vis.heap_nblocks {
            // SAFETY: caller provided writable out pointers.
            unsafe {
                *out_blk = blk;
                *out_seq = seq;
            }
            return SiftStatus::Ok;
        }
    }
}

/// Core FFI entry for `sift_vis_stream_begin`.
///
/// # Safety
/// `v` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_vis_stream_begin(
    v: *mut CSiftVis,
    next: SiftVisNextFn,
    arg: *mut c_void,
    whole: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `v`.
    let vis = unsafe { &mut *v };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !vis.stream.is_null() || unsafe { sift_tbl_is_table(vis.heap) } {
        return SiftStatus::Ok;
    }
    vis.next = Some(next);
    vis.next_arg = arg;
    vis.whole = whole;
    vis.stream_offered = 0;
    vis.stream_consumed = 0;
    vis.stream_eof = false;
    let mut stream: *mut c_void = ptr::null_mut();
    // SAFETY: starts PG `read_stream_begin_relation` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_vis_host_stream_begin(v, &mut stream, err) };
    if st == SiftStatus::Ok {
        vis.stream = stream;
    }
    st
}

/// Core FFI entry for `sift_vis_stream_end`.
///
/// # Safety
/// `v` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_stream_end(v: *mut CSiftVis) {
    if v.is_null() {
        return;
    }
    // SAFETY: `v` is valid.
    let vis = unsafe { &mut *v };
    if vis.stream.is_null() {
        return;
    }
    if vis.stream_buffer != INVALID_BUFFER {
        // SAFETY: releases buffered lookahead page.
        unsafe { sift_vis_host_release_buf(vis.stream_buffer) };
        vis.stream_buffer = INVALID_BUFFER;
    }
    // SAFETY: ends PG read stream.
    unsafe { sift_vis_host_stream_end(vis.stream) };
    vis.stream = ptr::null_mut();
    if !vis.pagevis.is_null() {
        // SAFETY: unpins all stream-pinned cache entries.
        unsafe { (*(vis.pagevis as *mut VisPageCache)).unpin_all() };
    }
}

fn ensure_page_cache(
    v: &mut CSiftVis,
    err: *mut SiftErrBuf,
) -> Result<&mut VisPageCache, SiftStatus> {
    if v.pagevis.is_null() {
        let raw = Box::into_raw(Box::new(VisPageCache::default())) as *mut c_void;
        // SAFETY: registers `raw` with PG `MemoryContextCallback` so it drops cleanly on context reset/delete.
        let st = unsafe { sift_vis_host_own_cache(v.mcxt, raw, drop_vis_page_cache, err) };
        if st != SiftStatus::Ok {
            // SAFETY: ownership registration failed; drop immediately.
            unsafe { drop(Box::from_raw(raw as *mut VisPageCache)) };
            return Err(st);
        }
        v.pagevis = raw;
    }
    // SAFETY: `v.pagevis` is non-null and owned by `v.mcxt`.
    Ok(unsafe { &mut *(v.pagevis as *mut VisPageCache) })
}

fn stream_take(v: &mut CSiftVis, err: *mut SiftErrBuf) -> Result<i32, SiftStatus> {
    v.stream_consumed += 1;
    if v.stream_buffer == INVALID_BUFFER && !v.stream_eof {
        let mut buf = INVALID_BUFFER;
        let mut seq = 0u64;
        // SAFETY: calls `read_stream_next_buffer` inside `SIFT_HOST_TRY`.
        status_ok(unsafe { sift_vis_host_stream_next_buf(v.stream, &mut buf, &mut seq, err) })?;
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

/// Core FFI entry for `sift_vis_filter_page`.
///
/// # Safety
/// `v`, `offmask` (`SIFT_OFFMASK_WORDS` u64s), `out_left`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_vis_filter_page(
    v: *mut CSiftVis,
    blk: u32,
    offmask: *mut u64,
    out_left: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    let vis = unsafe { &mut *v };
    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
    let words = unsafe { core::slice::from_raw_parts_mut(offmask, SIFT_OFFMASK_WORDS) };
    let mut buf = INVALID_BUFFER;
    if !vis.stream.is_null() {
        match stream_take(vis, err) {
            Ok(b) => buf = b,
            Err(st) => return st,
        }
    }
    if blk >= vis.heap_nblocks {
        let mut nblks = 0u32;
        // SAFETY: refreshes heap block count inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_vis_host_nblocks(vis.heap, &mut nblks, err) };
        if st != SiftStatus::Ok {
            if buf != INVALID_BUFFER {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_vis_host_release_buf(buf) };
            }
            return st;
        }
        vis.heap_nblocks = nblks;
    }
    if blk >= vis.heap_nblocks {
        words.fill(0);
        // SAFETY: caller provides writable `out_left`.
        unsafe { *out_left = 0 };
        return SiftStatus::Ok;
    }
    // SAFETY: dispatches `sift_table` visibility filter.
    if unsafe { sift_tbl_is_table(vis.heap) } {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        return unsafe {
            sift_vis_host_table_filter_page(vis.fetch, vis.snapshot, blk, offmask, out_left, err)
        };
    }

    let mut cache_slot: Option<u32> = None;
    let mut full = false;
    // SAFETY: reads GUC `sift_vis_page_cache`.
    if unsafe { sift_vis_host_page_cache_enabled() } {
        let stream_consumed = vis.stream_consumed;
        let whole = vis.whole;
        let cache = match ensure_page_cache(vis, err) {
            Ok(c) => c,
            Err(st) => {
                if buf != INVALID_BUFFER {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_vis_host_release_buf(buf) };
                }
                return st;
            }
        };
        if let Some((slot, found)) = cache.get_or_insert(blk) {
            if cache.is_full(slot) {
                let last_skip = cache.last_skip(slot);
                if last_skip != 0 && last_skip == stream_consumed {
                    cache.unpin_slot(slot);
                }
                if buf != INVALID_BUFFER {
                    // SAFETY: releases unused lookahead buffer.
                    unsafe { sift_vis_host_release_buf(buf) };
                }
                let cached = cache.vis_words(slot);
                let mut left = 0i32;
                for wd in 0..SIFT_OFFMASK_WORDS {
                    words[wd] &= cached[wd];
                    left += words[wd].count_ones() as i32;
                }
                // SAFETY: caller provides writable `out_left`.
                unsafe { *out_left = left };
                return SiftStatus::Ok;
            }
            cache_slot = Some(slot);
            full = found || whole;
        }
    }

    let mut full_vis_words = [0u64; SIFT_OFFMASK_WORDS];
    let mut left: c_int = 0;
    // SAFETY: locks heap buffer, checks visibility (full or masked), unlocks/releases buffer inside `SIFT_HOST_TRY`.
    st_try!(unsafe {
        sift_vis_host_heap_filter_page(
            v,
            blk,
            buf,
            full,
            full_vis_words.as_mut_ptr(),
            offmask,
            &mut left,
            err,
        )
    });
    if full && let Some(slot) = cache_slot {
        // SAFETY: `vis.pagevis` was initialized above.
        unsafe { (*(vis.pagevis as *mut VisPageCache)).set_full_mask(slot, &full_vis_words) };
        let mut masked_left = 0i32;
        for wd in 0..SIFT_OFFMASK_WORDS {
            words[wd] &= full_vis_words[wd];
            masked_left += words[wd].count_ones() as i32;
        }
        left = masked_left;
    }
    // SAFETY: caller provides writable `out_left`.
    unsafe { *out_left = left };
    SiftStatus::Ok
}

/// Core FFI entry for `sift_vis_fetch`.
///
/// # Safety
/// `v`, `tid`, `slot`, `out_ok`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_vis_fetch(
    v: *mut CSiftVis,
    tid: *mut c_void,
    slot: *mut c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    let vis = unsafe { &mut *v };
    vis.heap_checks += 1;
    // SAFETY: calls `table_index_fetch_tuple` inside `SIFT_HOST_TRY`.
    unsafe { sift_vis_host_fetch_tuple(vis.fetch, tid, vis.snapshot, slot, out_ok, err) }
}
