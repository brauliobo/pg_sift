use crate::f2::storage::abi::base::{CRelFileLocator, SIFT_PAGE_PAYLOAD};
use crate::storage::abi::structs::CSiftPartitionEntry;
use core::mem::MaybeUninit;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};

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
    fn copy_inline<'a>(
        &self,
        cx: Option<McxtRef<'a>>,
    ) -> Result<Option<PgSlice<'a, CSiftPartitionEntry>>, sift_host::SiftError> {
        let Some(cx) = cx else { return Ok(None) };
        if self.inline_ents.is_empty() {
            return Ok(None);
        }
        let mut entries = cx.zeroed_slice::<CSiftPartitionEntry>(self.inline_ents.len() / SIFT_PARTENTRY_SIZE)?;
        unsafe { sift_pg_base::guard::write_slice(entries.as_mut_ptr().cast::<u8>(), &self.inline_ents) };
        Ok(Some(entries))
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

fn with_meta_plan_slot<T>(
    loc: CRelFileLocator,
    skip_struct_read: bool,
    f: impl FnOnce(&MetaPlanSlot) -> Option<T>,
) -> Option<T> {
    if META_PLAN_DEPTH.with(Cell::get) <= 0 || (skip_struct_read && sift_struct_read_active()) {
        return None;
    }
    META_PLAN.with(|cell| cell.borrow().find(loc).and_then(f))
}
pub(crate) fn sift_col_meta_plan_get_meta(loc: CRelFileLocator, out: &mut SiftColMetaPageData) -> bool {
    with_meta_plan_slot(loc, true, |slot| {
        out.clone_from(slot.meta.as_ref()?);
        Some(())
    })
    .is_some()
}
pub(crate) fn sift_col_meta_plan_get_inline<'a>(
    loc: CRelFileLocator,
    cx: McxtRef<'a>,
) -> Result<Option<(SiftColMetaPageData, Option<PgSlice<'a, CSiftPartitionEntry>>)>, sift_host::SiftError> {
    with_meta_plan_slot(loc, true, |slot| {
        if !slot.has_inline {
            return None;
        }
        let meta = slot.meta.as_ref()?;
        Some(slot.copy_inline(Some(cx)).map(|entries| (meta.clone(), entries)))
    })
    .transpose()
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
pub extern "C" fn sift_col_meta_plan_cache_invalidate(locator: Option<&CRelFileLocator>) {
    META_PLAN.with(|cell| {
        let mut cache = cell.borrow_mut();
        let Some(&loc) = locator else {
            cache.epoch = cache.epoch.wrapping_add(1);
            return;
        };
        let idx = MetaPlanCache::bucket_idx(loc);
        if cache.slots[idx].epoch == cache.epoch && cache.slots[idx].locator == loc {
            cache.slots[idx].epoch = 0;
        }
    });
    if let Some(&loc) = locator {
        crate::f2::storage::root::cache::invalidate_meta_memo(loc);
    }
}
pub fn sift_col_meta_plan_cache_peek(loc: CRelFileLocator) -> Option<CMetaPeek> {
    with_meta_plan_slot(loc, false, |slot| slot.peek)
}
pub fn sift_col_meta_plan_cache_put_peek(loc: CRelFileLocator, peek: CMetaPeek) {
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
            let cx = (!inline_entries.is_null() && !n.is_null()).then(|| &*sift_pg_base::pg::mcxt_current());
            let tail = sift_pg_base::guard::opt_slice_mut(tail_buf.cast(), tail_cap);
            let (entries, copied) = sift_rs_col_meta_read_tail_inline(&*rel, cx, tail, out)?;
            sift_pg_base::guard::write_opt(n, entries.as_ref().map_or(0, |e| e.len() as c_int));
            sift_pg_base::guard::write_opt(inline_entries, entries.map_or(ptr::null_mut(), |e| e.into_raw().cast()));
            sift_pg_base::guard::write_opt(tail_len_out, copied);
            Ok(())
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
pub(crate) fn sift_rs_col_meta_read_tail_inline<'a>(
    rel: &HostRel,
    cx: Option<McxtRef<'a>>,
    tail: &mut [MaybeUninit<u8>],
    meta_out: &mut SiftColMetaPageData,
) -> Result<(Option<PgSlice<'a, CSiftPartitionEntry>>, usize), sift_host::SiftError> {
    if let Some(hit) = with_meta_plan_slot(rel.locator(), true, |slot| {
        let meta = slot.meta.as_ref()?;
        if (!tail.is_empty() && slot.tail.len() > tail.len()) || (cx.is_some() && !slot.has_inline) {
            return None;
        }
        let copied = if tail.is_empty() { 0 } else { slot.tail.len() };
        tail[..copied].write_copy_of_slice(&slot.tail[..copied]);
        meta_out.clone_from(meta);
        Some(slot.copy_inline(cx).map(|entries| (entries, copied)))
    }) {
        return hit;
    }
    sift_f2d_meta_read_tail_inline_uncached_try(rel, cx, tail, meta_out)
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
    // SAFETY: `page` is a writable metadata page and `wire` holds `syn_bytes` writable bytes when non-null.
    let (page, wire) = unsafe {
        (
            &mut *page.cast::<Page>(),
            (!wire.is_null() && syn_bytes > 0).then(|| sift_pg_base::guard::opt_slice_mut(wire, syn_bytes)),
        )
    };
    let base = page.index_meta().base_size();
    let prev = usize::from(page.index_meta().common.struct_size);
    let len = if let Some(wire) = wire.filter(|_| syn_bytes <= SIFT_PAGE_PAYLOAD - base) {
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
pub fn sift_col_meta_tail_check_hdr<T>(meta: &SiftColMetaPageData, flag: u64, tail: &[u8], hdr: &mut T) -> bool {
    if meta.common.compat_flags & flag == 0 || tail.len() < size_of::<T>() {
        return false;
    }
    unsafe { *hdr = ptr::read_unaligned(tail.as_ptr().cast::<T>()) };
    true
}
