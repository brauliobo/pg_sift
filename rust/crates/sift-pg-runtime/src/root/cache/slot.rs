use crate::root::cache::lru::{
    DListNode, dlist_delete, dlist_head_node, dlist_is_empty, dlist_push_tail,
};
use crate::root::host_alloc_in;
use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::HostMemCtx;
pub use sift_pg_agg_abi::sys::root_cache_slot::PgMemCtxCallback;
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
unsafe fn slot_at(c: &SiftPinCache, i: c_int) -> *mut SiftCacheSlot {
    unsafe { c.slots.cast::<u8>().add((i as usize) * c.stride) }.cast::<SiftCacheSlot>()
}
#[inline]
unsafe fn lru_add(q: &mut SiftPinLru, node: *mut DListNode, held: bool) {
    unsafe {
        let target = if held {
            ptr::addr_of_mut!(q.held)
        } else {
            ptr::addr_of_mut!(q.eligible)
        };
        dlist_push_tail(target, node);
    }
}
#[inline]
unsafe fn lru_move(q: *mut SiftPinLru, node: *mut DListNode, held: bool) {
    unsafe {
        dlist_delete(node);
        lru_add(&mut *(q), node, held);
    }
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
                sift_pin_cache_drop(pin.cache, pin.slot);
            } else {
                sift_pin_cache_touch(pin.cache, pin.slot);
            }
        }
    }
}
unsafe extern "C" fn pin_gone(arg: *mut c_void) {
    unsafe { sift_pin_cache_unpin(arg.cast::<SiftCachePin>()) };
}
pub unsafe fn sift_pin_cache_drop(c: *mut SiftPinCache, s: *mut SiftCacheSlot) {
    unsafe {
        if c.is_null() || s.is_null() {
            return;
        }
        let (cache, slot) = (&mut *c, &mut *s);
        if !slot.in_use {
            return;
        }
        if slot.pins > 0 {
            slot.stale = true;
            return;
        }
        dlist_delete(ptr::addr_of_mut!(slot.node));
        if let Some(release) = cache.release {
            release(s);
            return;
        }
        if !slot.cx.is_null() {
            crate::crt::cachebudget_ops::sift_cache_delete_context(slot.cx);
        }
        ptr::write_bytes(s.cast::<u8>(), 0, cache.stride);
    }
}
pub unsafe extern "C" fn sift_pin_cache_victim(c: *mut SiftPinCache) -> *mut SiftCacheSlot {
    #[cfg(feature = "testing")]
    {
        sift_test_victim_visits.fetch_add(1, Ordering::Relaxed);
    }
    if c.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let elig = ptr::addr_of_mut!((*c).lru.eligible);
        if dlist_is_empty(elig) {
            ptr::null_mut()
        } else {
            dlist_head_node(elig).cast::<SiftCacheSlot>()
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_oldest(ctx: *mut c_void) -> u64 {
    unsafe {
        let s = sift_pin_cache_victim(ctx.cast::<SiftPinCache>());
        if s.is_null() { u64::MAX } else { (*s).used }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_evict_one(ctx: *mut c_void) -> bool {
    unsafe {
        let c = ctx.cast::<SiftPinCache>();
        let s = sift_pin_cache_victim(c);
        if !s.is_null() {
            sift_pin_cache_drop(c, s);
            true
        } else {
            false
        }
    }
}
pub unsafe fn sift_pin_cache_drop_all(ctx: *mut c_void) {
    unsafe {
        let c = ctx.cast::<SiftPinCache>();
        if c.is_null() {
            return;
        }
        let n = (*c).n;
        for i in 0..n {
            let s = slot_at(&*c, i);
            sift_pin_cache_drop(c, s);
        }
    }
}
pub unsafe fn sift_pin_cache_drop_if(
    c: *mut SiftPinCache,
    hit: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool,
    arg: *const c_void,
) {
    unsafe {
        if c.is_null() {
            return;
        }
        let n = (*c).n;
        for i in 0..n {
            let s = slot_at(&*c, i);
            if (*s).in_use && hit(s, arg) {
                sift_pin_cache_drop(c, s);
            }
        }
    }
}
pub unsafe fn sift_pin_cache_bytes(ctx: *mut c_void) -> usize {
    unsafe {
        let c = ctx.cast::<SiftPinCache>();
        if c.is_null() {
            return 0;
        }
        let (cache, mut bytes) = (&*c, 0usize);
        for i in 0..cache.n {
            let cx = (*slot_at(cache, i)).cx;
            bytes = bytes.wrapping_add(crate::crt::cachebudget_evict::sift_cache_cx_bytes(cx));
        }
        bytes
    }
}
pub unsafe fn sift_pin_cache_claim(c: *mut SiftPinCache) -> *mut SiftCacheSlot {
    unsafe {
        if c.is_null() {
            return ptr::null_mut();
        }
        let n = (*c).n;
        for i in 0..n {
            let s = slot_at(&*c, i);
            if !(*s).in_use {
                return s;
            }
        }
        let s = sift_pin_cache_victim(c);
        if !s.is_null() {
            sift_pin_cache_drop(c, s);
        }
        s
    }
}
pub unsafe extern "C" fn sift_pin_cache_replace(
    c: *mut SiftPinCache,
    same: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool,
    key: *const c_void,
) -> *mut SiftCacheSlot {
    unsafe {
        sift_pin_cache_drop_if(c, same, key);
        sift_pin_cache_claim(c)
    }
}
pub unsafe extern "C" fn sift_pin_cache_touch(c: *mut SiftPinCache, s: *mut SiftCacheSlot) {
    if c.is_null() || s.is_null() {
        return;
    }
    unsafe {
        (*s).used = crate::crt::cachebudget_evict::sift_cache_tick();
        lru_move(
            ptr::addr_of_mut!((*c).lru),
            ptr::addr_of_mut!((*s).node),
            (*s).pins != 0,
        );
    }
}
pub unsafe fn sift_pin_cache_fill(
    c: *mut SiftPinCache,
    s: *mut SiftCacheSlot,
    cx: *mut HostMemCtx,
) {
    if c.is_null() || s.is_null() {
        return;
    }
    unsafe {
        *s = SiftCacheSlot {
            node: DListNode {
                prev: ptr::null_mut(),
                next: ptr::null_mut(),
            },
            cx,
            used: crate::crt::cachebudget_evict::sift_cache_tick(),
            pins: 0,
            in_use: true,
            stale: false,
        };
        lru_add(
            &mut *(ptr::addr_of_mut!((*c).lru)),
            ptr::addr_of_mut!((*s).node),
            false,
        );
    }
}
pub(crate) unsafe fn sift_cache_pin_register(
    pin: *mut SiftCachePin,
    reader: *mut HostMemCtx,
    release: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
) {
    if pin.is_null() {
        return;
    }
    unsafe {
        (*pin).release = release;
        (*pin).arg = arg;
        mcxt_register_cb(reader, ptr::addr_of_mut!((*pin).cb), pin_gone, pin.cast());
    }
}
pub unsafe fn sift_pin_cache_pin(
    c: *mut SiftPinCache,
    s: *mut SiftCacheSlot,
    reader: *mut HostMemCtx,
) -> *mut SiftCachePin {
    unsafe {
        let pin = host_alloc_in(
            reader,
            size_of::<SiftSlotPin>(),
            align_of::<SiftSlotPin>(),
            true,
        )
        .cast::<SiftSlotPin>();
        if pin.is_null() {
            return ptr::null_mut();
        }
        (*pin).cache = c;
        (*pin).slot = s;
        sift_cache_pin_register(
            ptr::addr_of_mut!((*pin).pin),
            reader,
            Some(release_slot),
            pin.cast(),
        );
        (*s).pins += 1;
        sift_pin_cache_touch(c, s);
        ptr::addr_of_mut!((*pin).pin)
    }
}
pub unsafe fn sift_pin_cache_unpin(pin: *mut SiftCachePin) {
    unsafe {
        let Some(p) = pin.as_mut() else {
            return;
        };
        if let Some(release) = p.release.take() {
            release(p.arg);
        }
    }
}
