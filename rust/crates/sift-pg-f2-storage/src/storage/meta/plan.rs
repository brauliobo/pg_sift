use crate::f2::storage::abi::base::{CRelFileLocator, SIFT_PAGE_PAYLOAD};
use crate::f2::storage::store::types::pg_alloc;
use crate::manifest::page::Page;
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_manifest::wire::{
    SIFT_META_INLINE_MAX_PARTS, SIFT_PARTENTRY_SIZE, SiftColMetaPageData, SiftMetaInlineHeader,
};
use sift_f2_wire::page::crc32c;
use sift_pg_base::pg::RelFields as _;
const META_PLAN_CACHE_SLOTS: usize = 64;
use crate::abi::SIFT_META_QUARANTINED;
use crate::abi::consts::{SIFT_F2_META_PREFIX_QUARANTINED, SIFT_FMT_KNOWN};
use crate::f2::consts::SIFT_F24_PLANNER_COST_SYNOPSIS;
use crate::f2::storage::abi::consts::PAGE_DATA_OFF;
use core::mem::offset_of;
pub use sift_pg_base::abi::engine::CMetaPeek;
const _: () = assert!(core::mem::size_of::<CMetaPeek>() == 20);
#[derive(Default)]
struct MetaPlanSlot {
    epoch: u64,
    locator: CRelFileLocator,
    peek: Option<CMetaPeek>,
    meta: Option<SiftColMetaPageData>,
    tail: Vec<u8>,
    has_inline: bool,
    inline_ents: Vec<u8>,
}
impl MetaPlanSlot {
    fn store(&mut self, page: &Page) {
        let m = page.index_meta();
        self.meta = Some(m.clone());
        self.peek = Some(CMetaPeek {
            status: SIFT_FMT_KNOWN,
            major: m.common.format_major,
            minor: m.common.format_minor,
            flags: if m.state_flags & SIFT_F2_META_PREFIX_QUARANTINED != 0 { SIFT_META_QUARANTINED } else { 0 },
            magic: 0,
            used: 0,
        });
        let payload = &page[PAGE_DATA_OFF..];
        let end = usize::from(m.common.struct_size);
        self.tail.clear();
        if end > m.base_size() {
            self.tail.extend_from_slice(&payload[m.base_size()..end]);
        }
        self.inline_ents.clear();
        self.has_inline = true;
        if m.inline_len != 0 {
            let start = usize::from(m.inline_off);
            let inline = &payload[start..start + usize::from(m.inline_len)];
            let n = usize::from(sift_abi::bytes::u16_at(inline, offset_of!(SiftMetaInlineHeader, n_inline_parts)));
            self.has_inline = n <= SIFT_META_INLINE_MAX_PARTS;
            if self.has_inline {
                let at = sift_abi::bytes::u32_at(inline, offset_of!(SiftMetaInlineHeader, parts_off)) as usize;
                self.inline_ents.extend_from_slice(&inline[at..at + n * SIFT_PARTENTRY_SIZE]);
            }
        }
    }
    unsafe fn copy_inline(&self, entries: *mut *mut c_void, n: *mut c_int) -> Result<(), sift_host::SiftError> {
        unsafe {
            if !entries.is_null() {
                *entries = if self.inline_ents.is_empty() {
                    ptr::null_mut()
                } else {
                    let buf = pg_alloc(ptr::null_mut(), self.inline_ents.len())?;
                    sift_pg_base::guard::write_slice(buf, &self.inline_ents);
                    buf.cast()
                };
            }
            sift_pg_base::guard::write_opt(n, (self.inline_ents.len() / SIFT_PARTENTRY_SIZE) as c_int);
            Ok(())
        }
    }
}
struct MetaPlanCache {
    slots: Vec<MetaPlanSlot>,
    depth: c_int,
    epoch: u64,
    inval: u64,
    cid: u32,
    xact_cc: u64,
    subxid: u32,
}
impl MetaPlanCache {
    fn new() -> Self {
        let mut slots = Vec::with_capacity(META_PLAN_CACHE_SLOTS);
        for _ in 0..META_PLAN_CACHE_SLOTS {
            slots.push(MetaPlanSlot::default());
        }
        Self { slots, depth: 0, epoch: 1, inval: 0, cid: 0, xact_cc: 0, subxid: 0 }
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
            *s = MetaPlanSlot::default();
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
use crate::f2::storage::root::stor::{sift_f2d_meta_cache_stamp, sift_f2d_meta_read_tail_inline_uncached_try};
pub(crate) fn sift_col_meta_plan_put_page(loc: CRelFileLocator, page: &Page) {
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.depth > 0 {
            cache.slot_mut(loc).store(page);
        }
    });
}

fn with_meta_plan_slot(loc: CRelFileLocator, skip_struct_read: bool, f: impl FnOnce(&MetaPlanSlot) -> bool) -> bool {
    if META_PLAN_DEPTH.with(Cell::get) <= 0 || (skip_struct_read && sift_struct_read_active()) {
        return false;
    }
    META_PLAN.with(|cell| cell.borrow().find(loc).is_some_and(f))
}
pub(crate) fn sift_col_meta_plan_get_meta(loc: CRelFileLocator, out: &mut SiftColMetaPageData) -> bool {
    with_meta_plan_slot(loc, true, |slot| {
        let Some(meta) = &slot.meta else { return false };
        out.clone_from(meta);
        true
    })
}
pub(crate) unsafe fn sift_col_meta_plan_get_inline(
    loc: CRelFileLocator,
    out: &mut SiftColMetaPageData,
    inline_entries: *mut *mut c_void,
    n: *mut c_int,
) -> Result<bool, sift_host::SiftError> {
    let mut copied = Ok(());
    let hit = with_meta_plan_slot(loc, true, |slot| {
        let Some(meta) = &slot.meta else { return false };
        if !slot.has_inline {
            return false;
        }
        copied = unsafe { slot.copy_inline(inline_entries, n) };
        out.clone_from(meta);
        true
    });
    copied.map(|()| hit)
}
pub(crate) fn sift_meta_plan_epoch() -> u64 {
    META_PLAN.with(|cell| cell.borrow().epoch)
}
pub extern "C" fn sift_meta_plan_cache_begin_glob(_glob: *const c_void) {
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.depth == 0 {
            let (inval, cid, xact_cc, subxid) = sift_f2d_meta_cache_stamp();
            if inval != cache.inval || cid != cache.cid || xact_cc != cache.xact_cc || subxid != cache.subxid {
                cache.epoch = cache.epoch.wrapping_add(1);
                cache.inval = inval;
                cache.cid = cid;
                cache.xact_cc = xact_cc;
                cache.subxid = subxid;
            }
        }
        cache.depth += 1;
        META_PLAN_DEPTH.with(|d| d.set(cache.depth));
    });
}
pub extern "C" fn sift_meta_plan_cache_end_glob(_keep_for_glob: bool) {
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.depth -= 1;
        if cache.depth <= 0 {
            cache.depth = 0;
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
pub unsafe fn sift_col_meta_plan_cache_peek(locator: *const CRelFileLocator, out: *mut CMetaPeek) -> bool {
    let Some(&loc) = (unsafe { locator.as_ref() }) else { return false };
    if out.is_null() {
        return false;
    }
    with_meta_plan_slot(loc, false, |slot| {
        let Some(peek) = slot.peek else { return false };
        unsafe { out.write(peek) };
        true
    })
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
        slot.peek = Some(peek);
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
            sift_rs_col_meta_read_tail_inline(&*rel, inline_entries.cast(), n, tail_buf, tail_cap, tail_len_out, out)
        })
    }
}
pub unsafe extern "C" fn sift_col_meta_read_tail(
    rel: *mut HostRel,
    tail_buf: *mut u8,
    tail_cap: usize,
    tail_len_out: *mut usize,
) -> SiftColMetaPageData {
    unsafe { sift_col_meta_read_tail_inline(rel, ptr::null_mut(), ptr::null_mut(), tail_buf, tail_cap, tail_len_out) }
}
pub unsafe fn sift_rs_col_meta_read_tail_inline(
    rel: &HostRel,
    inline_entries: *mut *mut c_void,
    n: *mut c_int,
    tail_buf: *mut u8,
    tail_cap: usize,
    tail_len_out: *mut usize,
    meta_out: &mut SiftColMetaPageData,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(inline_entries, ptr::null_mut());
        sift_pg_base::guard::write_opt(n, 0);
        sift_pg_base::guard::write_opt(tail_len_out, 0);
        let mut copied = Ok(());
        let hit = with_meta_plan_slot(rel.locator(), true, |slot| {
            let Some(meta) = &slot.meta else { return false };
            if (!tail_buf.is_null() && slot.tail.len() > tail_cap) || (!inline_entries.is_null() && !slot.has_inline) {
                return false;
            }
            if !tail_buf.is_null() {
                sift_pg_base::guard::write_slice(tail_buf, &slot.tail);
                sift_pg_base::guard::write_opt(tail_len_out, slot.tail.len());
            }
            copied = slot.copy_inline(inline_entries, n);
            meta_out.clone_from(meta);
            true
        });
        if hit {
            return copied;
        }
        let cx = (!inline_entries.is_null() && !n.is_null()).then(|| &*sift_pg_base::pg::mcxt_current());
        let (entries, copied) = sift_f2d_meta_read_tail_inline_uncached_try(
            rel,
            cx,
            sift_pg_base::guard::opt_slice_mut(tail_buf.cast(), tail_cap),
            meta_out,
        )?;
        if let Some(entries) = entries {
            *n = entries.len() as c_int;
            *inline_entries = entries.into_raw().cast();
        }
        sift_pg_base::guard::write_opt(tail_len_out, copied);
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
    let page = unsafe { &mut *page.cast::<Page>() };
    let base = page.index_meta().base_size();
    let prev = usize::from(page.index_meta().common.struct_size);
    let len = if !wire.is_null() && syn_bytes > 0 && syn_bytes <= SIFT_PAGE_PAYLOAD - base {
        let wire = unsafe { sift_pg_base::guard::opt_slice_mut(wire, syn_bytes) };
        if crc_from > 0 && syn_bytes >= crc_from {
            let crc = crc32c(&wire[crc_from..]);
            wire[crc_off..crc_off + 4].copy_from_slice(&crc.to_ne_bytes());
        }
        page[PAGE_DATA_OFF + base..PAGE_DATA_OFF + base + syn_bytes].copy_from_slice(wire);
        let common = &mut page.index_meta_mut().common;
        common.compat_flags = (common.compat_flags & !clear_mask) | set_flag;
        if set_flag == SIFT_F24_PLANNER_COST_SYNOPSIS {
            common.format_minor = common.format_minor.max(SIFT_F2_FMT_2_4);
        }
        base + syn_bytes
    } else {
        page.index_meta_mut().common.compat_flags &= !set_flag;
        base
    };
    if prev > len {
        page[PAGE_DATA_OFF + len..PAGE_DATA_OFF + prev].fill(0);
    }
    sift_f2_manifest::meta::meta_seal_buf(page, len);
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
        if (*meta.cast::<SiftColMetaPageData>()).common.compat_flags & flag == 0 {
            return false;
        }
        sift_pg_base::guard::copy_opt(tail, hdr_out, hdr_len);
        true
    }
}
