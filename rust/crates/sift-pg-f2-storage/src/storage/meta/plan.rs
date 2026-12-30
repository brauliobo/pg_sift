use crate::f2::manifest::core_io::sift_rs_f2_meta_seal;
use crate::f2::storage::abi::base::{
    CRelFileLocator, SIFT_PAGE_PAYLOAD, pg_alloc, sift_f2d_rel_locator,
};
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftMetaInlineHeader};
use sift_f2_wire::page::crc32c;
const META_PLAN_CACHE_SLOTS: usize = 64;
const META_SIZE: usize = 432;
use crate::f2::storage::abi::consts::PART_ENTRY_SIZE;
const INLINE_MAX_PARTS: usize = 16;
use crate::abi::SIFT_META_QUARANTINED;
use crate::abi::consts::{SIFT_F2_META_PREFIX_QUARANTINED, SIFT_FMT_KNOWN};
use crate::f2::consts::SIFT_F24_PLANNER_COST_SYNOPSIS;
use crate::f2::storage::abi::consts::PAGE_DATA_OFF;
pub use sift_pg_base::abi::engine::CMetaPeek;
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
    xact_cc: u64,
    subxid: u32,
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
            xact_cc: 0,
            subxid: 0,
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
sift_pg_base::pg_backend_local! {
    static META_PLAN_DEPTH: Cell<c_int> = const { Cell::new(0) };
    static META_PLAN: RefCell<MetaPlanCache> = RefCell::new(MetaPlanCache::new());
}
use crate::f2::manifest::mf::rt_read::sift_struct_read_active;
use crate::f2::storage::root::stor::{
    sift_f2d_meta_cache_stamp, sift_f2d_meta_read_tail_inline_uncached_try,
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
    major: &mut u16,
    minor: &mut u16,
    compat: &mut u64,
) {
    let p = unsafe { &*m.cast::<SiftColMetaPageData>() };
    *major = p.common.format_major;
    *minor = p.common.format_minor;
    *compat = p.common.compat_flags;
}
#[inline]
unsafe fn sift_f2d_meta_set_common(m: *mut u8, minor: u16, compat: u64) {
    let p = unsafe { &mut *m.cast::<SiftColMetaPageData>() };
    p.common.format_minor = minor;
    p.common.compat_flags = compat;
}
#[inline]
unsafe fn sift_f2d_meta_inline_ptr(page: *const u8, n_out: &mut c_int) -> *const u8 {
    unsafe {
        let m = &*page.add(PAGE_DATA_OFF).cast::<SiftColMetaPageData>();
        let ih = &*page
            .add(PAGE_DATA_OFF + usize::from(m.inline_off))
            .cast::<SiftMetaInlineHeader>();
        *n_out = c_int::from(ih.n_inline_parts);
        (ih as *const SiftMetaInlineHeader)
            .cast::<u8>()
            .add(ih.parts_off as usize)
    }
}
#[inline]
unsafe fn sift_f2d_meta_seal(page: *mut u8, size: usize) {
    unsafe { sift_rs_f2_meta_seal(page, size) };
}
use self::sift_struct_read_active as sift_f2d_struct_read_active;
pub unsafe fn sift_col_meta_plan_put_page(locator: *const CRelFileLocator, page: *const u8) {
    unsafe {
        if locator.is_null() || page.is_null() {
            return;
        }
        let loc = *locator;
        META_PLAN.with(|cell| {
            let mut cache = cell.borrow_mut();
            if cache.depth <= 0 {
                return;
            }
            let m = page.add(PAGE_DATA_OFF);
            let base_end = sift_f2d_meta_base_size(m);
            let struct_size = usize::from(sift_f2d_meta_struct_size(m));
            let (mut major, mut minor, mut compat) = (0u16, 0u16, 0u64);
            sift_f2d_meta_common_fields(m, &mut major, &mut minor, &mut compat);
            let state_flags = ptr::read_unaligned(m.add(36).cast::<u32>());
            let inline_len = usize::from(ptr::read_unaligned(m.add(238).cast::<u16>()));
            let slot = cache.slot_mut(loc);
            slot.has_meta = true;
            sift_pg_base::guard::copy_opt(m, slot.meta.as_mut_ptr(), META_SIZE);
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
                magic: 0,
                used: 0,
            };
            slot.has_tail = false;
            slot.tail_len = 0;
            if struct_size > base_end {
                let avail = struct_size - base_end;
                if avail <= SIFT_PAGE_PAYLOAD {
                    slot.tail.resize(avail, 0);
                    sift_pg_base::guard::copy_opt(m.add(base_end), slot.tail.as_mut_ptr(), avail);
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
                let ents_ptr = sift_f2d_meta_inline_ptr(page, &mut ni_i32);
                if ni_i32 >= 0 && (ni_i32 as usize) <= INLINE_MAX_PARTS {
                    let ni = ni_i32 as usize;
                    if ni > 0 && !ents_ptr.is_null() {
                        let bytes = ni * PART_ENTRY_SIZE;
                        slot.inline_ents.resize(bytes, 0);
                        sift_pg_base::guard::copy_opt(
                            ents_ptr,
                            slot.inline_ents.as_mut_ptr(),
                            bytes,
                        );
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
}
unsafe fn with_meta_plan_slot(
    locator: *const CRelFileLocator,
    skip_struct_read: bool,
    f: impl FnOnce(&MetaPlanSlot) -> bool,
) -> bool {
    if locator.is_null()
        || META_PLAN_DEPTH.with(Cell::get) <= 0
        || (skip_struct_read && sift_f2d_struct_read_active())
    {
        return false;
    }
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
pub unsafe fn sift_col_meta_plan_get_meta(locator: *const CRelFileLocator, out: *mut u8) -> bool {
    if out.is_null() {
        return false;
    }
    unsafe {
        with_meta_plan_slot(locator, true, |slot| {
            if !slot.has_meta {
                return false;
            }
            sift_pg_base::guard::copy_opt(slot.meta.as_ptr(), out, META_SIZE);
            true
        })
    }
}
pub unsafe fn sift_col_meta_plan_get_inline(
    locator: *const CRelFileLocator,
    meta_out: *mut u8,
    inline_entries: *mut *mut c_void,
    n: *mut c_int,
) -> bool {
    if meta_out.is_null() {
        return false;
    }
    unsafe {
        with_meta_plan_slot(locator, true, |slot| {
            if !slot.has_meta || !slot.has_inline {
                return false;
            }
            sift_pg_base::guard::write_opt(n, slot.n_inline as i32);
            if !inline_entries.is_null() {
                if slot.n_inline > 0 {
                    let bytes = slot.n_inline * PART_ENTRY_SIZE;
                    let buf = pg_alloc(ptr::null_mut(), bytes, false);
                    sift_pg_base::guard::copy_opt(slot.inline_ents.as_ptr(), buf, bytes);
                    *inline_entries = buf.cast();
                } else {
                    *inline_entries = ptr::null_mut();
                }
            }
            sift_pg_base::guard::copy_opt(slot.meta.as_ptr(), meta_out, META_SIZE);
            true
        })
    }
}
pub(crate) fn sift_meta_plan_epoch() -> u64 {
    META_PLAN.with(|cell| cell.borrow().epoch)
}
pub extern "C" fn sift_meta_plan_cache_begin_glob(glob: *const c_void) {
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.depth == 0 {
            let (inval, cid, xact_cc, subxid) = sift_f2d_meta_cache_stamp();
            if inval != cache.inval
                || cid != cache.cid
                || xact_cc != cache.xact_cc
                || subxid != cache.subxid
            {
                cache.epoch = cache.epoch.wrapping_add(1);
                cache.inval = inval;
                cache.cid = cid;
                cache.xact_cc = xact_cc;
                cache.subxid = subxid;
            }
            cache.glob = glob as usize;
        }
        cache.depth += 1;
        META_PLAN_DEPTH.with(|d| d.set(cache.depth));
    });
}
pub extern "C" fn sift_meta_plan_cache_end_glob(keep_for_glob: bool) {
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.depth -= 1;
        if cache.depth <= 0 {
            cache.depth = 0;
            if !keep_for_glob {
                cache.glob = 0;
            }
        }
        META_PLAN_DEPTH.with(|d| d.set(cache.depth));
    });
}
pub extern "C" fn sift_meta_plan_cache_begin() {
    sift_meta_plan_cache_begin_glob(ptr::null());
}
pub extern "C" fn sift_meta_plan_cache_end() {
    sift_meta_plan_cache_end_glob(false);
}
pub unsafe extern "C" fn sift_col_meta_plan_cache_invalidate(locator: *const CRelFileLocator) {
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        if locator.is_null() {
            cache.epoch = cache.epoch.wrapping_add(1);
            cache.glob = 0;
            return;
        }
        let loc = unsafe { *locator };
        let idx = MetaPlanCache::bucket_idx(loc);
        if cache.slots[idx].epoch == cache.epoch && cache.slots[idx].locator == loc {
            cache.slots[idx].epoch = 0;
        }
    });
    if !locator.is_null() {
        crate::f2::storage::root::cache::invalidate_meta_memo(unsafe { *locator });
    }
}
pub unsafe fn sift_col_meta_plan_cache_peek(
    locator: *const CRelFileLocator,
    out: *mut CMetaPeek,
) -> bool {
    if out.is_null() {
        return false;
    }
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
pub unsafe fn sift_col_meta_plan_cache_put_peek(locator: *const CRelFileLocator, peek: CMetaPeek) {
    if locator.is_null() {
        return;
    }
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
pub unsafe extern "C" fn sift_col_meta_read_tail_inline(
    rel: *mut HostRel,
    inline_entries: *mut *mut sift_abi::handles::SiftPartitionEntry,
    n: *mut c_int,
    tail_buf: *mut u8,
    tail_cap: usize,
    tail_len_out: *mut usize,
) -> SiftColMetaPageData {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, SiftColMetaPageData::default(), |out| {
            sift_rs_col_meta_read_tail_inline(
                rel,
                inline_entries.cast(),
                n,
                tail_buf,
                tail_cap,
                tail_len_out,
                (out as *mut SiftColMetaPageData).cast::<u8>(),
            )
        })
    }
}
pub unsafe extern "C" fn sift_col_meta_read_tail(
    rel: *mut HostRel,
    tail_buf: *mut u8,
    tail_cap: usize,
    tail_len_out: *mut usize,
) -> SiftColMetaPageData {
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
pub unsafe fn sift_rs_col_meta_read_tail_inline(
    rel: *mut HostRel,
    inline_entries: *mut *mut c_void,
    n: *mut c_int,
    tail_buf: *mut u8,
    tail_cap: usize,
    tail_len_out: *mut usize,
    meta_out: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(inline_entries, ptr::null_mut());
        sift_pg_base::guard::write_opt(n, 0);
        sift_pg_base::guard::write_opt(tail_len_out, 0);
        if !sift_f2d_struct_read_active() {
            let mut loc = CRelFileLocator::default();
            sift_f2d_rel_locator(rel, &mut loc);
            let hit = META_PLAN.with(|cell| {
                let cache = cell.borrow();
                if cache.depth <= 0 {
                    return false;
                }
                let Some(slot) = cache.find(loc) else {
                    return false;
                };
                if !slot.has_meta
                    || (!tail_buf.is_null() && (!slot.has_tail || slot.tail_len > tail_cap))
                    || (!inline_entries.is_null() && !slot.has_inline)
                {
                    return false;
                }
                if !tail_buf.is_null() && slot.tail_len > 0 {
                    sift_pg_base::guard::copy_opt(slot.tail.as_ptr(), tail_buf, slot.tail_len);
                    sift_pg_base::guard::write_opt(tail_len_out, slot.tail_len);
                } else {
                    sift_pg_base::guard::write_opt(tail_len_out, 0);
                }
                sift_pg_base::guard::write_opt(n, slot.n_inline as i32);
                if !inline_entries.is_null() && slot.n_inline > 0 {
                    let bytes = slot.n_inline * PART_ENTRY_SIZE;
                    let buf = pg_alloc(ptr::null_mut(), bytes, false);
                    sift_pg_base::guard::copy_opt(slot.inline_ents.as_ptr(), buf, bytes);
                    *inline_entries = buf.cast();
                }
                sift_pg_base::guard::copy_opt(slot.meta.as_ptr(), meta_out, META_SIZE);
                true
            });
            if hit {
                return Ok(());
            }
        }
        sift_f2d_meta_read_tail_inline_uncached_try(
            rel,
            inline_entries,
            n,
            tail_buf,
            tail_cap,
            tail_len_out,
            meta_out,
        )?;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_col_meta_tail_apply(
    page: *mut u8,
    set_flag: u64,
    clear_mask: u64,
    wire: *mut u8,
    syn_bytes: usize,
    crc_off: usize,
    crc_from: usize,
) {
    unsafe {
        let m = page.add(PAGE_DATA_OFF);
        let base_end = sift_f2d_meta_base_size(m);
        let prev_size = usize::from(sift_f2d_meta_struct_size(m));
        let (mut major, mut minor, mut compat) = (0u16, 0u16, 0u64);
        sift_f2d_meta_common_fields(m, &mut major, &mut minor, &mut compat);
        if !wire.is_null() && syn_bytes > 0 && base_end + syn_bytes <= SIFT_PAGE_PAYLOAD {
            if crc_from > 0 && syn_bytes >= crc_from {
                let crc = crc32c(sift_pg_base::guard::opt_slice(
                    wire.add(crc_from),
                    syn_bytes - crc_from,
                ));
                ptr::write_unaligned(wire.add(crc_off).cast::<u32>(), crc);
            }
            sift_pg_base::guard::copy_opt(wire, m.add(base_end), syn_bytes);
            if prev_size > base_end + syn_bytes {
                sift_pg_base::guard::opt_slice_mut(
                    m.add(base_end + syn_bytes),
                    prev_size - (base_end + syn_bytes),
                )
                .fill(sift_pg_base::zero::FromZeros::new_zeroed());
            }
            compat = (compat & !clear_mask) | set_flag;
            if set_flag == SIFT_F24_PLANNER_COST_SYNOPSIS && minor < SIFT_F2_FMT_2_4 {
                minor = SIFT_F2_FMT_2_4;
            }
            sift_f2d_meta_set_common(m, minor, compat);
            sift_f2d_meta_seal(page, base_end + syn_bytes);
            return;
        }
        compat &= !set_flag;
        if prev_size > base_end {
            sift_pg_base::guard::opt_slice_mut(m.add(base_end), prev_size - base_end)
                .fill(sift_pg_base::zero::FromZeros::new_zeroed());
        }
        sift_f2d_meta_set_common(m, minor, compat);
        sift_f2d_meta_seal(page, base_end);
    }
}
pub unsafe fn sift_col_meta_tail_check_hdr(
    meta: *const u8,
    flag: u64,
    tail: *const u8,
    tail_len: usize,
    hdr_len: usize,
    hdr_out: *mut u8,
) -> bool {
    unsafe {
        if meta.is_null() || tail.is_null() || tail_len < hdr_len {
            return false;
        }
        let (mut major, mut minor, mut compat) = (0u16, 0u16, 0u64);
        sift_f2d_meta_common_fields(meta, &mut major, &mut minor, &mut compat);
        if (compat & flag) == 0 {
            return false;
        }
        sift_pg_base::guard::copy_opt(tail, hdr_out, hdr_len);
        true
    }
}
