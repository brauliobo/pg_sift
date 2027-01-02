use crate::root::host_alloc_in;
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::HostMemCtx;
pub use sift_pg_agg_abi::sys::root_cache_slot::PgMemCtxCallback;
use sift_pg_base::pg::dlist;
use sift_pg_sys::pg::dlist_node;
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_victim_visits: AtomicU64 = AtomicU64::new(0);
pub use sift_pg_f2_scope::shared::{SiftCachePin, SiftCacheSlot, SiftPinCache, SiftPinLru};
#[repr(C)]
struct SiftSlotPin {
    pin: SiftCachePin,
    cache: *mut SiftPinCache,
    slot: *mut SiftCacheSlot,
}
use crate::crt::entry::mcxt_register_cb;
#[inline]
fn slot_ptr(c: &SiftPinCache, i: usize) -> Option<*mut SiftCacheSlot> {
    let bytes = unsafe { sift_pg_base::guard::opt_slice(c.slots.cast::<u8>(), c.n.max(0) as usize * c.stride) };
    let off = i.checked_mul(c.stride)?;
    bytes.get(off..off + c.stride).map(|s| s.as_ptr().cast_mut().cast())
}
#[inline]
fn lru_add(q: &mut SiftPinLru, node: &mut dlist_node, held: bool) {
    unsafe {
        let target = if held { ptr::addr_of_mut!(q.held) } else { ptr::addr_of_mut!(q.eligible) };
        dlist::push_last(target, node);
    }
}
#[inline]
fn lru_move(q: &mut SiftPinLru, node: &mut dlist_node, held: bool) {
    unsafe { dlist::unlink(node) };
    lru_add(q, node, held);
}
unsafe extern "C" fn release_slot(arg: *mut c_void) {
    unsafe {
        if arg.is_null() {
            return;
        }
        let pin = &mut *arg.cast::<SiftSlotPin>();
        let s = &mut *pin.slot;
        if s.pins == 0 {
            return;
        }
        s.pins -= 1;
        if s.pins == 0 {
            if s.stale {
                sift_pin_cache_drop(&mut *pin.cache, s);
            } else {
                sift_pin_cache_touch(&mut *pin.cache, s);
            }
        }
    }
}
unsafe extern "C" fn pin_gone(arg: *mut c_void) {
    sift_pin_cache_unpin(unsafe { arg.cast::<SiftCachePin>().as_mut() });
}
pub fn sift_pin_cache_drop(c: &mut SiftPinCache, s: &mut SiftCacheSlot) {
    if !s.in_use {
        return;
    }
    if s.pins > 0 {
        s.stale = true;
        return;
    }
    unsafe {
        dlist::unlink(ptr::addr_of_mut!(s.node));
        if let Some(release) = c.release {
            release(s);
            return;
        }
        if !s.cx.is_null() {
            crate::crt::cachebudget_ops::sift_cache_delete_context(s.cx);
        }
        sift_pg_base::zero::zero_slice(ptr::from_mut(s).cast::<u8>(), c.stride);
    }
}
pub fn sift_pin_cache_victim(c: &SiftPinCache) -> *mut SiftCacheSlot {
    #[cfg(feature = "testing")]
    {
        sift_test_victim_visits.fetch_add(1, Ordering::Relaxed);
    }
    unsafe { dlist::first(&raw const c.lru.eligible).cast() }
}
pub extern "C" fn sift_pin_cache_oldest(ctx: Option<&SiftPinCache>) -> u64 {
    let Some(c) = ctx else { return u64::MAX };
    let s = sift_pin_cache_victim(c);
    if s.is_null() { u64::MAX } else { unsafe { (*s).used } }
}
pub extern "C" fn sift_pin_cache_evict_one(ctx: Option<&mut SiftPinCache>) -> bool {
    let Some(c) = ctx else { return false };
    let s = sift_pin_cache_victim(c);
    if let Some(slot) = unsafe { s.as_mut() } {
        sift_pin_cache_drop(c, slot);
        true
    } else {
        false
    }
}
pub fn sift_pin_cache_drop_all(c: &mut SiftPinCache) {
    for i in 0..c.n.max(0) as usize {
        if let Some(s) = slot_ptr(c, i).and_then(|p| unsafe { p.as_mut() }) {
            sift_pin_cache_drop(c, s);
        }
    }
}
pub unsafe fn sift_pin_cache_drop_if(
    c: &mut SiftPinCache,
    hit: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool,
    arg: *const c_void,
) {
    for i in 0..c.n.max(0) as usize {
        if let Some(s) = slot_ptr(c, i).and_then(|p| unsafe { p.as_mut() })
            && s.in_use
            && unsafe { hit(s, arg) }
        {
            sift_pin_cache_drop(c, s);
        }
    }
}
pub fn sift_pin_cache_bytes(c: &SiftPinCache) -> usize {
    (0..c.n.max(0) as usize)
        .filter_map(|i| slot_ptr(c, i))
        .fold(0usize, |acc, p| unsafe { acc.wrapping_add(crate::crt::cachebudget_evict::sift_cache_cx_bytes((*p).cx)) })
}
pub fn sift_pin_cache_claim(c: &mut SiftPinCache) -> *mut SiftCacheSlot {
    for i in 0..c.n.max(0) as usize {
        if let Some(s) = slot_ptr(c, i)
            && unsafe { !(*s).in_use }
        {
            return s;
        }
    }
    let s = sift_pin_cache_victim(c);
    if let Some(slot) = unsafe { s.as_mut() } {
        sift_pin_cache_drop(c, slot);
    }
    s
}
pub unsafe fn sift_pin_cache_replace(
    c: &mut SiftPinCache,
    same: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool,
    key: *const c_void,
) -> *mut SiftCacheSlot {
    unsafe { sift_pin_cache_drop_if(c, same, key) };
    sift_pin_cache_claim(c)
}
pub fn sift_pin_cache_touch(c: &mut SiftPinCache, s: &mut SiftCacheSlot) {
    s.used = crate::crt::cachebudget_evict::sift_cache_tick();
    lru_move(&mut c.lru, &mut s.node, s.pins != 0);
}
pub fn sift_pin_cache_fill(c: &mut SiftPinCache, s: &mut SiftCacheSlot, cx: *mut HostMemCtx) {
    *s = SiftCacheSlot {
        node: dlist::UNLINKED,
        cx,
        used: crate::crt::cachebudget_evict::sift_cache_tick(),
        pins: 0,
        in_use: true,
        stale: false,
    };
    lru_add(&mut c.lru, &mut s.node, false);
}
fn sift_cache_pin_register(
    pin: &mut SiftCachePin,
    reader: &HostMemCtx,
    release: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
) {
    pin.release = release;
    pin.arg = arg;
    unsafe { mcxt_register_cb(reader.as_ptr(), &raw mut pin.cb, pin_gone, ptr::from_mut(pin).cast()) };
}
pub fn sift_pin_cache_pin(c: &mut SiftPinCache, s: &mut SiftCacheSlot, reader: &HostMemCtx) -> *mut SiftCachePin {
    let pin_ptr = unsafe { host_alloc_in(reader.as_ptr(), size_of::<SiftSlotPin>(), align_of::<SiftSlotPin>(), true) }
        .cast::<SiftSlotPin>();
    let Some(pin) = (unsafe { pin_ptr.as_mut() }) else {
        return ptr::null_mut();
    };
    pin.cache = ptr::from_mut(c);
    pin.slot = ptr::from_mut(s);
    let inner_pin = ptr::from_mut(&mut pin.pin);
    sift_cache_pin_register(&mut pin.pin, reader, Some(release_slot), pin_ptr.cast());
    s.pins += 1;
    sift_pin_cache_touch(c, s);
    inner_pin
}
pub fn sift_pin_cache_unpin(pin: Option<&mut SiftCachePin>) {
    let Some(p) = pin else { return };
    if let Some(release) = p.release.take() {
        unsafe { release(p.arg) };
    }
}
