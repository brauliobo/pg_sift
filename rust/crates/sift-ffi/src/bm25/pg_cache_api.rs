//! Direct PostgreSQL-only C-ABI entrypoints for hitspill, semi-join cache,
//! segment byte cache, and docdir cache (replaces `src/bm25/tbc_pg_host.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::host::{
    r3_host_alloc, r3_host_alloc_aligned, r3_host_mcxt_current, r3_host_mcxt_switch, r3_host_pfree,
    r3_host_spool_budget, r3_host_spool_close, r3_host_spool_read, r3_host_spool_rewind,
    r3_host_spool_write, rs_register_drop,
};
use crate::bm25::host_ops::io_ops::{
    r3_host_cache_limit_bytes, r3_host_cache_tick, r3_host_rel_locator,
};
use crate::bm25::seg_abi::{CSiftDocSBRef, CSiftSegment, CSiftStreamReader};
use crate::bm25_engine::query_api::check_r3;
#[cfg(feature = "testing")]
use crate::tbc_rest_ffi::bm25_pg_rest::sift_rs_segcache_bytes;
use crate::tbc_rest_ffi::bm25_pg_rest::{
    CSemiSlot, sift_rs_hitspill_decode, sift_rs_hitspill_encode, sift_rs_segcache_abort_new,
    sift_rs_segcache_drop_file, sift_rs_segcache_evict_one, sift_rs_segcache_has,
    sift_rs_segcache_insert_pin, sift_rs_segcache_lookup_pin, sift_rs_segcache_oldest,
    sift_rs_segcache_ready, sift_rs_segcache_unpin, sift_rs_semi_clear_slot,
    sift_rs_semi_evict_one, sift_rs_semi_find, sift_rs_semi_insert, sift_rs_semi_oldest,
};

const HIT_BYTES: usize = 20;
const SIFT_SEGCACHE_DOCDIR: c_int = 0;

use crate::bm25::consts::SIFT_SIMD_ALIGN;
use crate::pg::externs::MemoryContextStrdup;

/// Opaque `SiftHitSpill` allocated in caller `MemoryContext`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftHitSpill {
    pub sort: *mut c_void,
    pub ordered: *mut c_void,
    pub remaining: u64,
}

unsafe extern "C" {
    static sift_docdir_min_sb: c_int;
}

#[inline]
#[allow(non_snake_case)]
unsafe fn MemoryContextAllocAligned(
    context: *mut c_void,
    size: usize,
    alignto: usize,
    flags: c_int,
) -> *mut c_void {
    unsafe {
        crate::agg_pwt_ffi::pg_sys::MemoryContextAllocAligned(context.cast(), size, alignto, flags)
    }
}

#[inline]
#[allow(non_snake_case)]
unsafe fn MemoryContextAlloc(context: *mut c_void, size: usize) -> *mut c_void {
    unsafe { crate::agg_pwt_ffi::pg_sys::MemoryContextAlloc(context.cast(), size) }
}

use crate::abi::consts::MCXT_ALLOC_HUGE;
const MCXT_ALLOC_NO_OOM: c_int = 0x02;

#[inline]
unsafe fn r3_pg_cache_room(bytes: usize) -> bool {
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_room(bytes) }
}
#[inline]
unsafe fn r3_pg_cache_commit() -> bool {
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_commit() }
}
#[inline]
unsafe extern "C" fn r3_pg_cache_free(ptr: *mut c_void) {
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_free(ptr) };
}
#[inline]
unsafe fn r3_pg_cache_delete_context(cx: *mut c_void) {
    unsafe { crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context(cx) };
}
#[inline]
unsafe fn r3_pg_cache_create_context(name: *const c_char) -> *mut c_void {
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_create_context(name) }
}
#[inline]
unsafe fn r3_pg_cache_create_context_in(parent: *mut c_void, name: *const c_char) -> *mut c_void {
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_create_context_in(parent, name) }
}
#[inline]
unsafe fn r3_pg_cache_adopt(cx: *mut c_void) {
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_adopt(cx) };
}
#[inline]
pub(crate) unsafe fn r3_pg_cache_register_extra(
    slot: c_int,
    name: *const c_char,
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    evict_all: Option<unsafe extern "C" fn(*mut c_void)>,
    bytes: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
) {
    let mut a = crate::bm25::pg_a::host_a::Bm25aCall::default();
    a.i[0] = 0;
    a.i[1] = i64::from(slot);
    a.p[0] = name.cast_mut().cast();
    a.p[1] = oldest as *mut c_void;
    a.p[2] = evict_one as *mut c_void;
    a.p[3] = evict_all.map_or(ptr::null_mut(), |f| f as *mut c_void);
    a.p[4] = bytes.map_or(ptr::null_mut(), |f| f as *mut c_void);
    let _ = unsafe { crate::bm25::pg_a::host_a::bm25a_leaf_sys(70, &mut a, ptr::null_mut()) };
}
#[inline]
unsafe fn r3_pg_cache_alloc_aligned_no_oom(
    cx: *mut c_void,
    size: usize,
    align: usize,
) -> *mut c_void {
    unsafe { MemoryContextAllocAligned(cx, size, align, MCXT_ALLOC_HUGE | MCXT_ALLOC_NO_OOM) }
}
#[inline]
unsafe fn r3_pg_tsort_begin_bytea(
    work_mem_kb: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::bm25::pg_a::host_ranges::bm25a_extract_tsort_bytea_begin_try(
            work_mem_kb,
            false,
            out,
            err,
        )
    }
}
#[inline]
unsafe fn r3_pg_tsort_put_bytes(
    sort: *mut c_void,
    data: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::bm25::pg_a::host_ranges::bm25a_extract_tsort_bytea_put_try(sort, data, len, err)
    }
}
#[inline]
unsafe fn r3_pg_tsort_perform(sort: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::bm25::pg_a::host_ranges::bm25a_extract_tsort_bytea_perform_try(sort, false, err)
    }
}
#[inline]
unsafe fn r3_pg_tsort_get_bytes(
    sort: *mut c_void,
    dst: *mut u8,
    len: usize,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ptr_out = ptr::null();
    let mut len_out = 0usize;
    let st = unsafe {
        crate::bm25::pg_a::host_ranges::bm25a_extract_tsort_bytea_get_try(
            sort,
            &mut ptr_out,
            &mut len_out,
            ok,
            err,
        )
    };
    if st == SiftStatus::Ok && unsafe { *ok } && len_out >= len {
        unsafe { ptr::copy_nonoverlapping(ptr_out, dst, len) };
    }
    st
}
#[inline]
unsafe fn r3_pg_tsort_end(sort: *mut c_void) {
    unsafe { crate::bm25::pg_a::host_ranges::bm25a_extract_tsort_end(sort) };
}
#[inline]
unsafe fn r3_pg_semi_snapshot_ok(snap: *mut c_void, xmax_out: *mut u64) -> bool {
    let mut a = crate::bm25::pg_a::host_a::Bm25aCall::default();
    a.i[0] = 1;
    a.p[0] = snap;
    let _ = unsafe { crate::bm25::pg_a::host_a::bm25a_leaf_sys(70, &mut a, ptr::null_mut()) };
    unsafe { *xmax_out = a.u[0] };
    a.b[0]
}
unsafe extern "C" fn r3_pg_semi_vis_eq(vis: *const c_void, snap: *mut c_void) -> bool {
    unsafe { crate::flip7_core_root::vis_snapkey::sift_snap_vis_equal(vis.cast(), snap) }
}
#[inline]
unsafe fn r3_pg_semi_vis_bytes(snap: *mut c_void) -> usize {
    unsafe { crate::flip7_core_root::vis_snapkey::sift_snap_vis_bytes(snap) }
}
#[inline]
unsafe fn r3_pg_semi_vis_copy(snap: *mut c_void, cx: *mut c_void, xbytes: usize) -> *mut c_void {
    unsafe {
        let vis = MemoryContextAlloc(
            cx,
            size_of::<crate::flip7_core_root::vis_snapkey::SiftSnapVisKey>(),
        )
        .cast::<crate::flip7_core_root::vis_snapkey::SiftSnapVisKey>();
        let xids = if xbytes > 0 {
            MemoryContextAlloc(cx, xbytes).cast::<u32>()
        } else {
            ptr::null_mut()
        };
        *vis = crate::flip7_core_root::vis_snapkey::sift_snap_vis_copy(snap, xids);
        vis.cast()
    }
}
#[inline]
unsafe fn r3_pg_mcxt_strdup(cx: *mut c_void, s: *const c_char) -> *mut c_char {
    unsafe { MemoryContextStrdup(cx, s) }
}
#[inline]
unsafe fn r3_pg_misc_stat_inc(kind: c_int) {
    let mut a = crate::bm25::pg_a::host_a::Bm25aCall::default();
    a.i[0] = 2;
    a.i[1] = i64::from(kind);
    let _ = unsafe { crate::bm25::pg_a::host_a::bm25a_leaf_sys(70, &mut a, ptr::null_mut()) };
}

/* =========================================================================
 * 3. HitSpill (`bm25/tbc_pg_host.c` part 1)
 * ========================================================================= */

pub(crate) unsafe fn hitspill_begin_st(
    mcxt: *mut c_void,
    work_mem_kb: c_int,
    ordered: bool,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw: *mut c_void = ptr::null_mut();
    unsafe {
        let old = r3_host_mcxt_switch(mcxt);
        let st1 = r3_host_alloc(mcxt, size_of::<CSiftHitSpill>(), true, false, &mut raw, eb);
        if st1 != SiftStatus::Ok {
            r3_host_mcxt_switch(old);
            return st1;
        }
        let s = raw.cast::<CSiftHitSpill>();
        let st2 = if ordered {
            r3_host_spool_budget(
                (work_mem_kb.max(0) as usize) * 1024,
                &raw mut (*s).ordered,
                eb,
            )
        } else {
            r3_pg_tsort_begin_bytea(work_mem_kb, &raw mut (*s).sort, eb)
        };
        r3_host_mcxt_switch(old);
        if st2 == SiftStatus::Ok {
            *out = s.cast();
        }
        st2
    }
}

pub(crate) unsafe fn hitspill_put_st(
    s: *mut CSiftHitSpill,
    key: u64,
    root: u64,
    score: f32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw = [0u8; HIT_BYTES];
    unsafe {
        sift_rs_hitspill_encode(key, root, score, raw.as_mut_ptr());
        if !(*s).ordered.is_null() {
            let st = r3_host_spool_write((*s).ordered, raw.as_ptr().cast(), HIT_BYTES, eb);
            if st == SiftStatus::Ok {
                (*s).remaining += 1;
            }
            st
        } else {
            r3_pg_tsort_put_bytes((*s).sort, raw.as_ptr(), HIT_BYTES, eb)
        }
    }
}

pub(crate) unsafe fn hitspill_finish_st(s: *mut CSiftHitSpill, eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        if !(*s).ordered.is_null() {
            r3_host_spool_rewind((*s).ordered, eb)
        } else {
            r3_pg_tsort_perform((*s).sort, eb)
        }
    }
}

pub(crate) unsafe fn hitspill_next_pair_st(
    s: *mut CSiftHitSpill,
    key: *mut u64,
    root: *mut u64,
    score: *mut f32,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw = [0u8; HIT_BYTES];
    unsafe {
        if !(*s).ordered.is_null() {
            if (*s).remaining == 0 {
                *out_ok = false;
                return SiftStatus::Ok;
            }
            let st = r3_host_spool_read((*s).ordered, raw.as_mut_ptr().cast(), HIT_BYTES, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            (*s).remaining -= 1;
        } else {
            let mut ok = false;
            let st = r3_pg_tsort_get_bytes((*s).sort, raw.as_mut_ptr(), HIT_BYTES, &mut ok, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            if !ok {
                *out_ok = false;
                return SiftStatus::Ok;
            }
        }
        sift_rs_hitspill_decode(raw.as_ptr(), key, root, score);
        *out_ok = true;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hitspill_begin(
    mcxt: *mut c_void,
    work_mem_kb: c_int,
    ordered: bool,
) -> *mut CSiftHitSpill {
    let mut out: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { hitspill_begin_st(mcxt, work_mem_kb, ordered, &mut out, &mut eb) };
    unsafe { check_r3(st, &eb) };
    out.cast()
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hitspill_put(s: *mut CSiftHitSpill, key: u64, root: u64, score: f32) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { hitspill_put_st(s, key, root, score, &mut eb) };
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hitspill_finish(s: *mut CSiftHitSpill) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { hitspill_finish_st(s, &mut eb) };
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hitspill_next_pair(
    s: *mut CSiftHitSpill,
    key: *mut u64,
    root: *mut u64,
    score: *mut f32,
) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { hitspill_next_pair_st(s, key, root, score, &mut ok, &mut eb) };
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hitspill_next(
    s: *mut CSiftHitSpill,
    key: *mut u64,
    score: *mut f32,
) -> bool {
    // SAFETY: delegates to `sift_hitspill_next_pair`.
    unsafe { sift_hitspill_next_pair(s, ptr::null_mut(), key, score) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hitspill_end(s: *mut CSiftHitSpill) {
    // SAFETY: closes spool or tuplesort and frees `s`.
    unsafe {
        if !(*s).ordered.is_null() {
            r3_host_spool_close((*s).ordered);
        } else {
            r3_pg_tsort_end((*s).sort);
        }
        r3_host_pfree(s.cast());
    }
}

/* =========================================================================
 * 4. Semi-join cache (`bm25/tbc_pg_host.c` part 2)
 * ========================================================================= */

static SEMI_REG: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn semi_oldest_cb(_ctx: *mut c_void) -> u64 {
    sift_rs_semi_oldest()
}

unsafe extern "C" fn semi_evict_cb(_ctx: *mut c_void) -> bool {
    let cx = sift_rs_semi_evict_one();
    if cx.is_null() {
        return false;
    }
    // SAFETY: deletes evicted semi-set memory context.
    unsafe { r3_pg_cache_delete_context(cx) };
    true
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_semi_cache_get(
    dim: u32,
    attno: i16,
    quals: *const c_char,
    snapshot: *mut c_void,
    into: *mut c_void,
    set: *mut *mut i64,
    nset: *mut c_int,
) -> bool {
    let mut xmax: u64 = 0;
    let mut src: *const i64 = ptr::null();
    let mut n: c_int = 0;
    // SAFETY: checks snapshot eligibility and probes Rust semi-set cache.
    unsafe {
        if !r3_pg_semi_snapshot_ok(snapshot, &mut xmax)
            || !sift_rs_semi_find(
                dim,
                attno,
                quals,
                xmax,
                snapshot,
                r3_pg_semi_vis_eq,
                r3_host_cache_tick(),
                &mut src,
                &mut n,
            )
        {
            return false;
        }
        r3_pg_misc_stat_inc(0);
        *nset = n;
        *set = ptr::null_mut();
        if n > 0 {
            let mut raw: *mut c_void = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            let bytes = (n as usize) * size_of::<i64>();
            check_r3(
                r3_host_alloc(into, bytes, false, false, &mut raw, &mut eb),
                &eb,
            );
            ptr::copy_nonoverlapping(src, raw.cast::<i64>(), n as usize);
            *set = raw.cast::<i64>();
        }
        true
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_semi_cache_put(
    dim: u32,
    attno: i16,
    quals: *const c_char,
    snapshot: *mut c_void,
    set: *const i64,
    nset: c_int,
) {
    let mut xmax: u64 = 0;
    // SAFETY: validates snapshot, checks cache room, clones into cache context, registers slot.
    unsafe {
        if !r3_pg_semi_snapshot_ok(snapshot, &mut xmax) {
            return;
        }
        let xbytes = r3_pg_semi_vis_bytes(snapshot);
        let qlen = core::ffi::CStr::from_ptr(quals).to_bytes().len();
        let need = qlen + 1 + (nset.max(0) as usize) * size_of::<i64>() + xbytes;
        if !SEMI_REG.load(Ordering::Relaxed) {
            r3_pg_cache_register_extra(
                1,
                c"bm25_semi_sets".as_ptr(),
                semi_oldest_cb,
                semi_evict_cb,
                None,
                None,
            );
            SEMI_REG.store(true, Ordering::Relaxed);
        }
        if !r3_pg_cache_room(need + 1024)
            || sift_rs_semi_find(
                dim,
                attno,
                quals,
                xmax,
                snapshot,
                r3_pg_semi_vis_eq,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        {
            return;
        }
        let cx =
            r3_pg_cache_create_context_in(r3_host_mcxt_current(), c"sift cache semi set".as_ptr());
        let vis = r3_pg_semi_vis_copy(snapshot, cx, xbytes);
        let mut copy: *mut i64 = ptr::null_mut();
        if nset > 0 {
            let mut raw: *mut c_void = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            let bytes = (nset as usize) * size_of::<i64>();
            check_r3(
                r3_host_alloc(cx, bytes, false, false, &mut raw, &mut eb),
                &eb,
            );
            ptr::copy_nonoverlapping(set, raw.cast::<i64>(), nset as usize);
            copy = raw.cast::<i64>();
        }
        let slot = CSemiSlot {
            cx,
            dim,
            attno,
            _pad: 0,
            quals: r3_pg_mcxt_strdup(cx, quals),
            xmax,
            vis,
            nset,
            _pad2: 0,
            set: copy,
            used: r3_host_cache_tick(),
        };
        let mut idx = sift_rs_semi_insert(&slot);
        if idx < 0 {
            let _ = semi_evict_cb(ptr::null_mut());
            idx = sift_rs_semi_insert(&slot);
        }
        r3_pg_cache_adopt(cx);
        if idx < 0 || !r3_pg_cache_commit() {
            if idx >= 0 {
                sift_rs_semi_clear_slot(idx);
            }
            r3_pg_cache_delete_context(cx);
        }
    }
}

/* =========================================================================
 * 5. Segment byte cache & docdir (`bm25/tbc_pg_host.c` part 3)
 * ========================================================================= */

static SEGCACHE_CX: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

unsafe extern "C" fn seg_unpin_void(handle_ptr: *mut c_void) {
    let h = handle_ptr as usize as u64;
    // SAFETY: unpins segment cache entry and frees evicted buffer if any.
    unsafe {
        let obj = sift_rs_segcache_unpin(h, r3_host_cache_tick());
        if !obj.is_null() {
            r3_pg_cache_free(obj);
        }
    }
}

unsafe extern "C" fn seg_oldest_cb(_ctx: *mut c_void) -> u64 {
    sift_rs_segcache_oldest()
}

unsafe extern "C" fn seg_evict_cb(_ctx: *mut c_void) -> bool {
    let obj = sift_rs_segcache_evict_one();
    if obj.is_null() {
        return false;
    }
    // SAFETY: frees evicted buffer and notes stat.
    unsafe {
        r3_pg_cache_free(obj);
        r3_pg_misc_stat_inc(1);
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_segcache_can_keep(size: usize) -> bool {
    // SAFETY: reads global cache byte limit.
    size <= unsafe { r3_host_cache_limit_bytes() } / 4
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segcache_get(
    sr: *const CSiftStreamReader,
    kind: c_int,
    id: u64,
    size: usize,
    mcxt: *mut c_void,
    obj: *mut *mut c_void,
    handle: *mut *mut c_void,
) -> bool {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: looks up or inserts cache entry pinned to `mcxt`.
    unsafe {
        *handle = ptr::null_mut();
        if sift_segcache_can_keep(size) {
            let mut scx = SEGCACHE_CX.load(Ordering::Relaxed);
            if scx.is_null() {
                scx = r3_pg_cache_create_context(c"sift cache segments".as_ptr());
                r3_pg_cache_register_extra(
                    2,
                    c"bm25_segcache".as_ptr(),
                    seg_oldest_cb,
                    seg_evict_cb,
                    None,
                    None,
                );
                SEGCACHE_CX.store(scx, Ordering::Relaxed);
            }
            let loc = r3_host_rel_locator((*sr).index).cast();
            let mut ready = false;
            let mut o: *mut c_void = ptr::null_mut();
            let mut h = sift_rs_segcache_lookup_pin(
                loc,
                (*sr).seg_gen,
                id,
                size,
                kind,
                r3_host_cache_tick(),
                &mut o,
                &mut ready,
            );
            if h == 0 && r3_pg_cache_room(size) {
                o = r3_pg_cache_alloc_aligned_no_oom(scx, size, SIFT_SIMD_ALIGN);
                if !o.is_null() {
                    h = sift_rs_segcache_insert_pin(
                        loc,
                        (*sr).seg_gen,
                        id,
                        size,
                        kind,
                        o,
                        r3_host_cache_tick(),
                    );
                    if !r3_pg_cache_commit() {
                        let d = sift_rs_segcache_abort_new(h);
                        if !d.is_null() {
                            r3_pg_cache_free(d);
                        }
                        h = 0;
                    }
                }
            }
            if h != 0 {
                rs_register_drop(mcxt, h as usize as *mut c_void, seg_unpin_void);
                *obj = o;
                *handle = h as usize as *mut c_void;
                return ready;
            }
        }
        r3_pg_misc_stat_inc(2);
        let mut raw: *mut c_void = ptr::null_mut();
        check_r3(
            r3_host_alloc_aligned(mcxt, size, SIFT_SIMD_ALIGN, false, &mut raw, &mut eb),
            &eb,
        );
        *obj = raw;
        false
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segcache_has(
    sr: *const CSiftStreamReader,
    kind: c_int,
    id: u64,
    size: usize,
) -> bool {
    // SAFETY: `sr` is valid.
    unsafe {
        sift_rs_segcache_has(
            r3_host_rel_locator((*sr).index).cast(),
            (*sr).seg_gen,
            id,
            size,
            kind,
        )
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segcache_drop_file(loc: *const CRelFileLocator) {
    // SAFETY: drops all cached segment entries for `loc`.
    unsafe { sift_rs_segcache_drop_file(loc.cast(), r3_pg_cache_free) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_segcache_ready(handle: *mut c_void) {
    if !handle.is_null() {
        sift_rs_segcache_ready(handle as usize as u64);
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_segcache_bytes() -> usize {
    sift_rs_segcache_bytes()
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_docdir_get(
    seg: *mut CSiftSegment,
    nsb: u32,
    dir: *mut *mut CSiftDocSBRef,
    rank_base: *mut *mut u64,
    handle: *mut *mut c_void,
) -> bool {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: fetches or allocates docmap SB directory and rank_base arrays.
    unsafe {
        *handle = ptr::null_mut();
        if (*seg).uncached || (nsb as c_int) < sift_docdir_min_sb {
            let mut d_raw: *mut c_void = ptr::null_mut();
            let mut r_raw: *mut c_void = ptr::null_mut();
            check_r3(
                r3_host_alloc(
                    (*seg).mcxt,
                    (nsb as usize) * size_of::<CSiftDocSBRef>(),
                    false,
                    false,
                    &mut d_raw,
                    &mut eb,
                ),
                &eb,
            );
            check_r3(
                r3_host_alloc(
                    (*seg).mcxt,
                    ((nsb as usize) + 1) * size_of::<u64>(),
                    false,
                    false,
                    &mut r_raw,
                    &mut eb,
                ),
                &eb,
            );
            *dir = d_raw.cast();
            *rank_base = r_raw.cast();
            return false;
        }
        let mut obj: *mut c_void = ptr::null_mut();
        let bytes =
            (nsb as usize) * (size_of::<CSiftDocSBRef>() + size_of::<u64>()) + size_of::<u64>();
        let ready = sift_segcache_get(
            &raw const (*seg).sr,
            SIFT_SEGCACHE_DOCDIR,
            u64::from((*seg).entry.header_blk),
            bytes,
            (*seg).mcxt,
            &mut obj,
            handle,
        );
        let rb = obj.cast::<u64>();
        *rank_base = rb;
        *dir = rb.add((nsb as usize) + 1).cast::<CSiftDocSBRef>();
        if !(*handle).is_null() {
            r3_pg_misc_stat_inc(if ready { 3 } else { 4 });
        }
        ready
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_docdir_ready(handle: *mut c_void) {
    sift_segcache_ready(handle);
}
