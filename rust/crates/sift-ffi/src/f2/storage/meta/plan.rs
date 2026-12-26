//! Live C-ABI cutover for `src/col/f2/meta_plan.c`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_F2_FMT_2_4;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftMetaInlineHeader};
use sift_f2_wire::page::crc32c;

use crate::f2_fsm_manifest_ffi::core_io_ops::sift_rs_f2_meta_seal;
use crate::f2d_storage_ffi::abi::{
    CRelFileLocator, SIFT_PAGE_PAYLOAD, pg_alloc, sift_f2d_rel_locator,
};
use crate::ffi_guard;

const META_PLAN_CACHE_SLOTS: usize = 16;
const META_SIZE: usize = 432;
use crate::f2::storage::abi::consts::PART_ENTRY_SIZE;
const INLINE_MAX_PARTS: usize = 16;
use crate::f2::storage::abi::consts::PAGE_DATA_OFF;

const SIFT_FMT_KNOWN: i32 = 1;
use crate::abi::SIFT_META_QUARANTINED;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_F2_META_PREFIX_QUARANTINED;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_F24_PLANNER_COST_SYNOPSIS;

/// C-ABI mirror of `SiftMetaPeek` (20 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMetaPeek {
    pub status: i32,
    pub major: u16,
    pub minor: u16,
    pub flags: u32,
    pub _tail: [u8; 8],
}

const _: () = assert!(core::mem::size_of::<CMetaPeek>() == 20);

struct MetaPlanSlot {
    epoch: u64,
    locator: CRelFileLocator,
    has_peek: bool,
    peek: CMetaPeek,
    has_meta: bool,
    meta: [u8; META_SIZE],
    has_tail: bool,
    tail_len: usize,
    tail: Vec<u8>,
    has_inline: bool,
    n_inline: usize,
    inline_ents: Vec<u8>,
}

impl MetaPlanSlot {
    fn empty() -> Self {
        Self {
            epoch: 0,
            locator: CRelFileLocator::default(),
            has_peek: false,
            peek: CMetaPeek::default(),
            has_meta: false,
            meta: [0u8; META_SIZE],
            has_tail: false,
            tail_len: 0,
            tail: Vec::new(),
            has_inline: false,
            n_inline: 0,
            inline_ents: Vec::new(),
        }
    }
}

struct MetaPlanCache {
    slots: Vec<MetaPlanSlot>,
    depth: c_int,
    epoch: u64,
    glob: usize,
    inval: u64,
    cid: u32,
}

impl MetaPlanCache {
    fn new() -> Self {
        let mut slots = Vec::with_capacity(META_PLAN_CACHE_SLOTS);
        for _ in 0..META_PLAN_CACHE_SLOTS {
            slots.push(MetaPlanSlot::empty());
        }
        Self {
            slots,
            depth: 0,
            epoch: 1,
            glob: 0,
            inval: 0,
            cid: 0,
        }
    }

    #[inline]
    fn bucket_idx(loc: CRelFileLocator) -> usize {
        let h = loc.rel_number ^ loc.db_oid.wrapping_mul(2_654_435_761);
        (h as usize) & (META_PLAN_CACHE_SLOTS - 1)
    }

    fn find(&self, loc: CRelFileLocator) -> Option<&MetaPlanSlot> {
        let s = &self.slots[Self::bucket_idx(loc)];
        (s.epoch == self.epoch && s.locator == loc).then_some(s)
    }

    fn slot_mut(&mut self, loc: CRelFileLocator) -> &mut MetaPlanSlot {
        let idx = Self::bucket_idx(loc);
        let epoch = self.epoch;
        let s = &mut self.slots[idx];
        if s.epoch != epoch || s.locator != loc {
            *s = MetaPlanSlot::empty();
            s.epoch = epoch;
            s.locator = loc;
        }
        s
    }
}

thread_local! {
    static META_PLAN: RefCell<MetaPlanCache> = RefCell::new(MetaPlanCache::new());
}

use crate::f2_fsm_manifest_ffi::mf_rt_read::sift_struct_read_active;

use crate::f2d_storage_ffi::stor_pg::{
    sift_f2d_inval_and_cid, sift_f2d_meta_read_tail_inline_uncached_try,
};

#[inline]
unsafe fn sift_f2d_meta_base_size(m: *const u8) -> usize {
    unsafe { (*m.cast::<SiftColMetaPageData>()).base_size() }
}
#[inline]
unsafe fn sift_f2d_meta_struct_size(m: *const u8) -> u16 {
    unsafe { (*m.cast::<SiftColMetaPageData>()).common.struct_size }
}
#[inline]
unsafe fn sift_f2d_meta_common_fields(
    m: *const u8,
    major: *mut u16,
    minor: *mut u16,
    compat: *mut u64,
) {
    let p = unsafe { &*m.cast::<SiftColMetaPageData>() };
    unsafe {
        *major = p.common.format_major;
        *minor = p.common.format_minor;
        *compat = p.common.compat_flags;
    }
}
#[inline]
unsafe fn sift_f2d_meta_set_common(m: *mut u8, minor: u16, compat: u64) {
    let p = unsafe { &mut *m.cast::<SiftColMetaPageData>() };
    p.common.format_minor = minor;
    p.common.compat_flags = compat;
}
#[inline]
unsafe fn sift_f2d_meta_inline_ptr(page: *const u8, n_out: *mut c_int) -> *const u8 {
    let m = unsafe { &*page.add(PAGE_DATA_OFF).cast::<SiftColMetaPageData>() };
    let ih = unsafe {
        &*page
            .add(PAGE_DATA_OFF + usize::from(m.inline_off))
            .cast::<SiftMetaInlineHeader>()
    };
    unsafe { *n_out = c_int::from(ih.n_inline_parts) };
    unsafe {
        (ih as *const SiftMetaInlineHeader)
            .cast::<u8>()
            .add(ih.parts_off as usize)
    }
}
#[inline]
unsafe fn sift_f2d_meta_seal(page: *mut u8, size: usize) {
    unsafe { sift_rs_f2_meta_seal(page, size) };
}
#[inline]
unsafe fn sift_f2d_struct_read_active() -> bool {
    sift_struct_read_active()
}

/// # Safety
/// `locator` and `page` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_plan_put_page(
    locator: *const CRelFileLocator,
    page: *const u8,
) {
    if locator.is_null() || page.is_null() {
        return;
    }
    // SAFETY: `locator` is readable.
    let loc = unsafe { *locator };
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.depth <= 0 {
            return;
        }
        // SAFETY: `SiftColMetaPageData` starts at `page + PAGE_DATA_OFF`.
        let m = unsafe { page.add(PAGE_DATA_OFF) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let base_end = unsafe { sift_f2d_meta_base_size(m) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let struct_size = usize::from(unsafe { sift_f2d_meta_struct_size(m) });
        let mut major = 0u16;
        let mut minor = 0u16;
        let mut compat = 0u64;
        // SAFETY: reads `m->common` fields.
        unsafe { sift_f2d_meta_common_fields(m, &mut major, &mut minor, &mut compat) };
        // SAFETY: verified offsets into `SiftColMetaPageData`.
        let state_flags = unsafe { ptr::read_unaligned(m.add(36).cast::<u32>()) };
        // SAFETY: verified offset of `SiftColMetaPageData.inline_len`.
        let inline_len = usize::from(unsafe { ptr::read_unaligned(m.add(238).cast::<u16>()) });

        let slot = cache.slot_mut(loc);
        slot.has_meta = true;
        // SAFETY: copies 432-byte `SiftColMetaPageData`.
        unsafe { ptr::copy_nonoverlapping(m, slot.meta.as_mut_ptr(), META_SIZE) };
        slot.has_peek = true;
        slot.peek = CMetaPeek {
            status: SIFT_FMT_KNOWN,
            major,
            minor,
            flags: if (state_flags & SIFT_F2_META_PREFIX_QUARANTINED) != 0 {
                SIFT_META_QUARANTINED
            } else {
                0
            },
            _tail: [0; 8],
        };
        slot.has_tail = false;
        slot.tail_len = 0;
        if struct_size > base_end {
            let avail = struct_size - base_end;
            if avail <= SIFT_PAGE_PAYLOAD {
                slot.tail.resize(avail, 0);
                // SAFETY: `base_end + avail <= SIFT_PAGE_PAYLOAD`.
                unsafe { ptr::copy_nonoverlapping(m.add(base_end), slot.tail.as_mut_ptr(), avail) };
                slot.tail_len = avail;
                slot.has_tail = true;
            }
        } else {
            slot.tail_len = 0;
            slot.has_tail = true;
        }
        slot.has_inline = false;
        slot.n_inline = 0;
        if inline_len != 0 {
            let mut ni_i32: c_int = 0;
            // SAFETY: reads inline partition pointer and count from meta page.
            let ents_ptr = unsafe { sift_f2d_meta_inline_ptr(page, &mut ni_i32) };
            if ni_i32 >= 0 && (ni_i32 as usize) <= INLINE_MAX_PARTS {
                let ni = ni_i32 as usize;
                if ni > 0 && !ents_ptr.is_null() {
                    let bytes = ni * PART_ENTRY_SIZE;
                    slot.inline_ents.resize(bytes, 0);
                    // SAFETY: `ents_ptr` holds `ni` `SiftPartitionEntry` structs.
                    unsafe {
                        ptr::copy_nonoverlapping(ents_ptr, slot.inline_ents.as_mut_ptr(), bytes)
                    };
                }
                slot.n_inline = ni;
                slot.has_inline = true;
            }
        } else {
            slot.n_inline = 0;
            slot.has_inline = true;
        }
    });
}

unsafe fn with_meta_plan_slot(
    locator: *const CRelFileLocator,
    skip_struct_read: bool,
    f: impl FnOnce(&MetaPlanSlot) -> bool,
) -> bool {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    if locator.is_null() || (skip_struct_read && unsafe { sift_f2d_struct_read_active() }) {
        return false;
    }
    // SAFETY: `locator` is readable.
    let loc = unsafe { *locator };
    META_PLAN.with(|cell| {
        let cache = cell.borrow();
        if cache.depth <= 0 {
            return false;
        }
        let Some(slot) = cache.find(loc) else {
            return false;
        };
        f(slot)
    })
}

/// # Safety
/// `locator` and `out` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_plan_get_meta(
    locator: *const CRelFileLocator,
    out: *mut u8,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: reads cached slot for `locator` when active.
    unsafe {
        with_meta_plan_slot(locator, true, |slot| {
            if !slot.has_meta {
                return false;
            }
            // SAFETY: copies cached 432-byte `SiftColMetaPageData`.
            ptr::copy_nonoverlapping(slot.meta.as_ptr(), out, META_SIZE);
            true
        })
    }
}

/// # Safety
/// `locator` and `meta_out` are valid pointers; `inline_entries` and `n` are nullable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_plan_get_inline(
    locator: *const CRelFileLocator,
    meta_out: *mut u8,
    inline_entries: *mut *mut c_void,
    n: *mut c_int,
) -> bool {
    if meta_out.is_null() {
        return false;
    }
    // SAFETY: reads cached slot for `locator` when active.
    unsafe {
        with_meta_plan_slot(locator, true, |slot| {
            if !slot.has_meta || !slot.has_inline {
                return false;
            }
            if !n.is_null() {
                *n = slot.n_inline as c_int;
            }
            if !inline_entries.is_null() {
                if slot.n_inline > 0 {
                    let bytes = slot.n_inline * PART_ENTRY_SIZE;
                    let buf = pg_alloc(ptr::null_mut(), bytes, false);
                    ptr::copy_nonoverlapping(slot.inline_ents.as_ptr(), buf, bytes);
                    *inline_entries = buf.cast::<c_void>();
                } else {
                    *inline_entries = ptr::null_mut();
                }
            }
            ptr::copy_nonoverlapping(slot.meta.as_ptr(), meta_out, META_SIZE);
            true
        })
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_meta_plan_cache_begin_glob(glob: *const c_void) {
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.depth == 0 {
            let mut inval = 0u64;
            let mut cid = 0u32;
            // SAFETY: reads `SharedInvalidMessageCounter` and `GetCurrentCommandId(false)`.
            unsafe { sift_f2d_inval_and_cid(&mut inval, &mut cid) };
            let gaddr = glob as usize;
            if gaddr == 0 || gaddr != cache.glob || inval != cache.inval || cid != cache.cid {
                cache.epoch = cache.epoch.wrapping_add(1);
                cache.glob = gaddr;
                cache.inval = inval;
                cache.cid = cid;
            }
        }
        cache.depth += 1;
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_meta_plan_cache_end_glob(keep_for_glob: bool) {
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.depth -= 1;
        if cache.depth <= 0 {
            cache.depth = 0;
            if !keep_for_glob {
                cache.epoch = cache.epoch.wrapping_add(1);
                cache.glob = 0;
            }
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_meta_plan_cache_begin() {
    sift_meta_plan_cache_begin_glob(ptr::null());
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_meta_plan_cache_end() {
    sift_meta_plan_cache_end_glob(false);
}

/// # Safety
/// `locator` is null or points to a readable `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_plan_cache_invalidate(locator: *const CRelFileLocator) {
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.depth <= 0 && cache.glob == 0 {
            return;
        }
        if locator.is_null() {
            cache.epoch = cache.epoch.wrapping_add(1);
            cache.glob = 0;
            return;
        }
        // SAFETY: `locator` is readable.
        let loc = unsafe { *locator };
        let idx = MetaPlanCache::bucket_idx(loc);
        if cache.slots[idx].epoch == cache.epoch && cache.slots[idx].locator == loc {
            cache.slots[idx].epoch = 0;
        }
    });
}

/// # Safety
/// `locator` and `out` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_plan_cache_peek(
    locator: *const CRelFileLocator,
    out: *mut CMetaPeek,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: reads cached slot for `locator` when active.
    unsafe {
        with_meta_plan_slot(locator, false, |slot| {
            if !slot.has_peek {
                return false;
            }
            *out = slot.peek;
            true
        })
    }
}

/// # Safety
/// `locator` points to a readable `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_plan_cache_put_peek(
    locator: *const CRelFileLocator,
    peek: CMetaPeek,
) {
    if locator.is_null() {
        return;
    }
    // SAFETY: `locator` is readable.
    let loc = unsafe { *locator };
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.depth <= 0 {
            return;
        }
        let slot = cache.slot_mut(loc);
        slot.has_peek = true;
        slot.peek = peek;
    });
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_col_meta_read_tail_inline`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_read_tail_inline(
    rel: *mut c_void,
    inline_entries: *mut *mut c_void,
    n: *mut c_int,
    tail_buf: *mut u8,
    tail_cap: usize,
    tail_len_out: *mut usize,
) -> SiftColMetaPageData {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, SiftColMetaPageData::default(), |out, eb| {
            sift_rs_col_meta_read_tail_inline(
                rel,
                inline_entries,
                n,
                tail_buf,
                tail_cap,
                tail_len_out,
                (out as *mut SiftColMetaPageData).cast::<u8>(),
                eb,
            )
        })
    }
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_col_meta_read_tail`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_read_tail(
    rel: *mut c_void,
    tail_buf: *mut u8,
    tail_cap: usize,
    tail_len_out: *mut usize,
) -> SiftColMetaPageData {
    // SAFETY: delegates to `sift_col_meta_read_tail_inline` with null inline outputs.
    unsafe {
        sift_col_meta_read_tail_inline(
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            tail_buf,
            tail_cap,
            tail_len_out,
        )
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_col_meta_read_tail_inline`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_meta_read_tail_inline(
    rel: *mut c_void,
    inline_entries: *mut *mut c_void,
    n: *mut c_int,
    tail_buf: *mut u8,
    tail_cap: usize,
    tail_len_out: *mut usize,
    meta_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !inline_entries.is_null() {
            // SAFETY: `inline_entries` is writable.
            unsafe { *inline_entries = ptr::null_mut() };
        }
        if !n.is_null() {
            // SAFETY: `n` is writable.
            unsafe { *n = 0 };
        }
        if !tail_len_out.is_null() {
            // SAFETY: `tail_len_out` is writable.
            unsafe { *tail_len_out = 0 };
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        if !unsafe { sift_f2d_struct_read_active() } {
            let mut loc = CRelFileLocator::default();
            // SAFETY: reads `rel->rd_locator`.
            unsafe { sift_f2d_rel_locator(rel, &mut loc) };
            let hit = META_PLAN.with(|cell| {
                let cache = cell.borrow();
                if cache.depth <= 0 {
                    return false;
                }
                let Some(slot) = cache.find(loc) else {
                    return false;
                };
                if !slot.has_meta
                    || !slot.has_tail
                    || (!inline_entries.is_null() && !slot.has_inline)
                    || slot.tail_len > tail_cap
                {
                    return false;
                }
                if !tail_buf.is_null() && slot.tail_len > 0 {
                    // SAFETY: `slot.tail_len <= tail_cap`.
                    unsafe {
                        ptr::copy_nonoverlapping(slot.tail.as_ptr(), tail_buf, slot.tail_len)
                    };
                }
                if !tail_len_out.is_null() {
                    // SAFETY: `tail_len_out` is writable.
                    unsafe { *tail_len_out = slot.tail_len };
                }
                if !n.is_null() {
                    // SAFETY: `n` is writable.
                    unsafe { *n = slot.n_inline as c_int };
                }
                if !inline_entries.is_null() && slot.n_inline > 0 {
                    let bytes = slot.n_inline * PART_ENTRY_SIZE;
                    // SAFETY: allocates inline entries in CurrentMemoryContext.
                    let buf = unsafe { pg_alloc(ptr::null_mut(), bytes, false) };
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe {
                        ptr::copy_nonoverlapping(slot.inline_ents.as_ptr(), buf, bytes);
                        *inline_entries = buf.cast::<c_void>();
                    }
                }
                // SAFETY: copies cached 432-byte `SiftColMetaPageData`.
                unsafe { ptr::copy_nonoverlapping(slot.meta.as_ptr(), meta_out, META_SIZE) };
                true
            });
            if hit {
                return Ok(());
            }
        }
        crate::guard::host_try(|eb| {
            // SAFETY: performs uncached block-0 read under SIFT_HOST_TRY and populates cache.
            unsafe {
                sift_f2d_meta_read_tail_inline_uncached_try(
                    rel,
                    inline_entries,
                    n,
                    tail_buf,
                    tail_cap,
                    tail_len_out,
                    meta_out,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}

/// # Safety
/// `page` points to an 8192-byte PG page; `wire` holds `syn_bytes` bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_tail_apply(
    page: *mut u8,
    set_flag: u64,
    clear_mask: u64,
    wire: *mut u8,
    syn_bytes: usize,
    crc_off: usize,
    crc_from: usize,
) {
    // SAFETY: `SiftColMetaPageData` starts at `page + PAGE_DATA_OFF`.
    let m = unsafe { page.add(PAGE_DATA_OFF) };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let base_end = unsafe { sift_f2d_meta_base_size(m) };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let prev_size = usize::from(unsafe { sift_f2d_meta_struct_size(m) });
    let mut major = 0u16;
    let mut minor = 0u16;
    let mut compat = 0u64;
    // SAFETY: reads `m->common` fields.
    unsafe { sift_f2d_meta_common_fields(m, &mut major, &mut minor, &mut compat) };

    if !wire.is_null() && syn_bytes > 0 && base_end + syn_bytes <= SIFT_PAGE_PAYLOAD {
        if crc_from > 0 && syn_bytes >= crc_from {
            // SAFETY: computes CRC32C over `wire[crc_from..syn_bytes]`.
            let crc =
                crc32c(unsafe { slice::from_raw_parts(wire.add(crc_from), syn_bytes - crc_from) });
            // SAFETY: writes CRC32C at `wire + crc_off`.
            unsafe { ptr::write_unaligned(wire.add(crc_off).cast::<u32>(), crc) };
        }
        // SAFETY: copies tail synopsis into page payload.
        unsafe { ptr::copy_nonoverlapping(wire, m.add(base_end), syn_bytes) };
        if prev_size > base_end + syn_bytes {
            // SAFETY: zeroes trailing stale tail bytes.
            unsafe {
                ptr::write_bytes(
                    m.add(base_end + syn_bytes),
                    0,
                    prev_size - (base_end + syn_bytes),
                )
            };
        }
        compat = (compat & !clear_mask) | set_flag;
        if set_flag == SIFT_F24_PLANNER_COST_SYNOPSIS && minor < SIFT_F2_FMT_2_4 {
            minor = SIFT_F2_FMT_2_4;
        }
        // SAFETY: updates common fields and seals page.
        unsafe {
            sift_f2d_meta_set_common(m, minor, compat);
            sift_f2d_meta_seal(page, base_end + syn_bytes);
        }
        return;
    }
    compat &= !set_flag;
    if prev_size > base_end {
        // SAFETY: zeroes removed tail bytes.
        unsafe { ptr::write_bytes(m.add(base_end), 0, prev_size - base_end) };
    }
    // SAFETY: updates common fields and seals page.
    unsafe {
        sift_f2d_meta_set_common(m, minor, compat);
        sift_f2d_meta_seal(page, base_end);
    }
}

/// # Safety
/// `meta`, `tail`, and `hdr_out` are valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_tail_check_hdr(
    meta: *const u8,
    flag: u64,
    tail: *const u8,
    tail_len: usize,
    hdr_len: usize,
    hdr_out: *mut u8,
) -> bool {
    if meta.is_null() || tail.is_null() || tail_len < hdr_len {
        return false;
    }
    let mut major = 0u16;
    let mut minor = 0u16;
    let mut compat = 0u64;
    // SAFETY: reads `meta->common.compat_flags`.
    unsafe { sift_f2d_meta_common_fields(meta, &mut major, &mut minor, &mut compat) };
    if (compat & flag) == 0 {
        return false;
    }
    // SAFETY: `tail_len >= hdr_len` and `hdr_out` is writable.
    unsafe { ptr::copy_nonoverlapping(tail, hdr_out, hdr_len) };
    true
}
