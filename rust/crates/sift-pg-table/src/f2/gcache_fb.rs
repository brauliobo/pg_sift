//! Frame and row-pack block caches for `src/table/f2/gcache.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_table_am::gcache`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;
use sift_table_am::gcache::FrameCacheKey;

use crate::f2::gcache::{
    CStrCell, GC, HostBSlot, HostFSlot, SIFT_CELL_F8, SIFT_CELL_STR, SiftF2FrameRs, drop_b_slot,
    drop_f_slot, drop_g_slot, sift_cache_commit, sift_r3_gc_b_init, sift_r3_gc_b_key,
    sift_r3_gc_b_read_cached_try, sift_r3_gc_b_read_unkept_try, sift_r3_gc_f_copy_keep_try,
    sift_r3_gc_f_inflate_try, sift_r3_gc_f_init, sift_r3_gc_f_install_unkept_try, sift_r3_gc_f_key,
    sift_r3_gc_g_refcnt, sift_r3_gc_locate_checked_try, to_bkey, to_fkey, to_loc,
};
use crate::host::{sift_cache_limit_bytes, sift_cache_tick};
use sift_pg_base::c_host::sift_host_free;

/// Entrypoint for `sift_f2_gcache_frame_new`.
pub fn sift_rs_f2_gcache_frame_new(cx: *mut sift_abi::HostMemCtx) -> *mut c_void {
    Box::into_raw(Box::new(SiftF2FrameRs {
        cx,
        key: FrameCacheKey::default(),
        seen: false,
        valid: false,
        off: ptr::null_mut(),
        bytes: ptr::null_mut(),
        f8: ptr::null_mut(),
    }))
    .cast()
}

fn frame_drop_keep(f: &mut SiftF2FrameRs) {
    // SAFETY: frees PG-allocated copies in `f.cx`.
    unsafe {
        if !f.off.is_null() {
            sift_host_free(f.off);
        }
        if !f.bytes.is_null() {
            sift_host_free(f.bytes);
        }
        if !f.f8.is_null() {
            sift_host_free(f.f8);
        }
    }
    f.off = ptr::null_mut();
    f.bytes = ptr::null_mut();
    f.f8 = ptr::null_mut();
    f.valid = false;
}

fn frame_leave_keep(f: &mut SiftF2FrameRs) {
    if f.valid {
        let key = f.key;
        let removed = GC.with(|c| c.borrow_mut().f_remove(&key));
        drop_f_slot(removed);
    }
    frame_drop_keep(f);
}

/// Entrypoint for `sift_f2_gcache_frame_free`.
///
/// # Safety
/// `f_ptr` must be null or returned by `sift_rs_f2_gcache_frame_new`.
pub unsafe fn sift_rs_f2_gcache_frame_free(f_ptr: *mut c_void) {
    if f_ptr.is_null() {
        return;
    }
    // SAFETY: reclaims ownership of `Box<SiftF2FrameRs>`.
    let mut f = unsafe { Box::from_raw(f_ptr.cast::<SiftF2FrameRs>()) };
    frame_leave_keep(&mut f);
}

fn frame_get_rs(
    gb: *const c_void,
    kind: c_int,
    key: FrameCacheKey,
    relhash: u32,
) -> Result<HostFSlot, sift_host::SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let need_init = GC.with(|c| !core::mem::replace(&mut c.borrow_mut().f_inited, true));
        let tick = {
            if need_init {
                sift_r3_gc_f_init();
            }
            sift_cache_tick()
        };
        if let Some(s) = GC.with(|c| c.borrow_mut().f_touch_get(&key, tick)) {
            return Ok(s);
        }

        let mut off = ptr::null_mut();
        let mut bytes_buf = ptr::null_mut();
        let mut nstr = 0u32;
        let mut f8 = ptr::null_mut();
        let mut entry_bytes: usize = 0;

        sift_r3_gc_f_inflate_try(
            gb,
            kind,
            key.col,
            key.frame,
            &mut off,
            &mut bytes_buf,
            &mut nstr,
            &mut f8,
            &mut entry_bytes,
        )?;
        let (limit, now_tick) = (sift_cache_limit_bytes() / 2, sift_cache_tick());
        let slot = HostFSlot {
            key,
            relhash,
            tick: now_tick,
            bytes: entry_bytes,
            off,
            bytes_buf,
            nstr,
            f8,
        };
        let (evicted, displaced) = GC.with(|c| {
            let mut st = c.borrow_mut();
            let ev = st.f_evict_to(limit, entry_bytes);
            let disp = st.f_insert(slot);
            (ev, disp)
        });
        for s in evicted {
            drop_f_slot(Some(s));
        }
        drop_f_slot(displaced);
        if !sift_cache_commit() {
            let mut u_off = ptr::null_mut();
            let mut u_bytes = ptr::null_mut();
            let mut u_f8 = ptr::null_mut();
            let res = sift_r3_gc_f_install_unkept_try(
                off,
                bytes_buf,
                nstr,
                f8,
                &mut u_off,
                &mut u_bytes,
                &mut u_f8,
            );
            let removed = GC.with(|c| c.borrow_mut().f_remove(&key));
            drop_f_slot(removed);
            res?;
            let unkept = HostFSlot {
                off: u_off,
                bytes_buf: u_bytes,
                f8: u_f8,
                ..slot
            };
            GC.with(|c| c.borrow_mut().f_unkept = Some(unkept));
            return Ok(unkept);
        }
        Ok(slot)
    }
}

fn frame_of_rs(
    rel: *mut HostRel,
    gb: *const c_void,
    phys: c_int,
    kind: c_int,
    row: u16,
    keep_ptr: *mut c_void,
) -> Result<Option<(u16, *const u32, *const c_char, *const f64)>, sift_host::SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut raw_key = crate::f2::gcache::FKey::default();
        let mut within = 0u16;
        let mut relhash = 0u32;
        if !sift_r3_gc_f_key(rel, gb, phys, row, &mut raw_key, &mut within, &mut relhash) {
            return Ok(None);
        }
        let key = to_fkey(raw_key);
        if !keep_ptr.is_null() {
            let keep = &mut *keep_ptr.cast::<SiftF2FrameRs>();
            if keep.seen && keep.key == key {
                if !keep.valid {
                    let e = frame_get_rs(gb, kind, key, relhash)?;
                    frame_drop_keep(keep);

                    sift_r3_gc_f_copy_keep_try(
                        keep.cx,
                        e.off,
                        e.bytes_buf,
                        e.nstr,
                        e.f8,
                        &mut keep.off,
                        &mut keep.bytes,
                        &mut keep.f8,
                    )?;
                    keep.key = e.key;
                    keep.valid = true;
                }
                return Ok(Some((within, keep.off, keep.bytes, keep.f8)));
            }
            frame_leave_keep(keep);
            keep.key = key;
            keep.seen = true;
        }
        let e = frame_get_rs(gb, kind, key, relhash)?;
        Ok(Some((within, e.off, e.bytes_buf, e.f8)))
    }
}

/// Entrypoint for `sift_f2_gcache_cell_str`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_f2_gcache_cell_str(
    rel: *mut HostRel,
    gb: *const c_void,
    phys: c_int,
    row: u16,
    keep: *mut c_void,
    cell_out: *mut CStrCell,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if let Some((within, off, bytes, _f8)) =
            frame_of_rs(rel, gb, phys, SIFT_CELL_STR as i32, row, keep)?
        {
            let start = *off.add(usize::from(within));
            let end = *off.add(usize::from(within) + 1);
            *cell_out = CStrCell {
                p: bytes.add(start as usize),
                len: end - start,
                isnull: false,
            };
            *ok_out = true;
        } else {
            *ok_out = false;
        }
        Ok(())
    }
}

/// Entrypoint for `sift_f2_gcache_cell_f8`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_f2_gcache_cell_f8(
    rel: *mut HostRel,
    gb: *const c_void,
    phys: c_int,
    row: u16,
    keep: *mut c_void,
    val_out: *mut f64,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if let Some((within, _off, _bytes, f8)) =
            frame_of_rs(rel, gb, phys, SIFT_CELL_F8 as i32, row, keep)?
        {
            *val_out = *f8.add(usize::from(within));
            *ok_out = true;
        } else {
            *ok_out = false;
        }
        Ok(())
    }
}

/// Entrypoint for `sift_f2_gcache_row_pack_block`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_f2_gcache_row_pack_block(
    rel: *mut HostRel,
    pin: *mut c_void,
    blk: u32,
    out: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut uncached = false;
        let mut relhash = 0u32;
        let mut raw_key = crate::f2::gcache::BKey::default();
        let limit = {
            sift_r3_gc_b_key(rel, pin, blk, &mut uncached, &mut relhash, &mut raw_key);
            sift_cache_limit_bytes()
        };
        if limit == 0 || uncached {
            sift_r3_gc_b_read_unkept_try(rel, pin, blk, out)?;
            return Ok(());
        }
        let key = to_bkey(raw_key);
        let need_init = GC.with(|c| !core::mem::replace(&mut c.borrow_mut().b_inited, true));
        let tick = {
            if need_init {
                sift_r3_gc_b_init();
            }
            sift_cache_tick()
        };
        if let Some(b) = GC.with(|c| c.borrow_mut().b_touch_get(&key, tick)) {
            *out = b;
            return Ok(());
        }
        let mut block = ptr::null_mut();
        sift_r3_gc_b_read_cached_try(rel, pin, blk, &mut block)?;
        let now_tick = sift_cache_tick();
        let displaced = GC.with(|c| {
            c.borrow_mut().b_insert(
                key,
                HostBSlot {
                    relhash,
                    tick: now_tick,
                    block,
                },
            )
        });
        drop_b_slot(displaced);
        if !sift_cache_commit() {
            let removed = GC.with(|c| c.borrow_mut().b_remove(&key));
            drop_b_slot(removed);
            sift_r3_gc_b_read_unkept_try(rel, pin, blk, out)?;
            return Ok(());
        }
        *out = block;
        Ok(())
    }
}

/// Entrypoint for `sift_f2_gcache_forget`.
///
/// # Safety
/// `locator` must be a valid `*const RelFileLocator`.
pub unsafe fn sift_rs_f2_gcache_forget(locator: *const RelFileLocator) {
    // SAFETY: caller passes valid locator pointer.
    let loc = to_loc(unsafe { *locator });
    let (gs, fs, bs) = GC.with(|c| {
        let mut st = c.borrow_mut();
        (
            st.g_drain_matching(|k, _| k.locator == loc),
            st.f_drain_matching(|k, _| k.granule.locator == loc),
            st.b_drain_matching(|k, _| k.locator == loc),
        )
    });
    for s in gs {
        drop_g_slot(Some(s));
    }
    for s in fs {
        drop_f_slot(Some(s));
    }
    for s in bs {
        drop_b_slot(Some(s));
    }
}

/// Entrypoint for `sift_f2_locate_cached_read`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_f2_locate_cached_read(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    tid: u64,
    loc: *mut c_void,
    found_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `sift_f2_locate_checked` inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_r3_gc_locate_checked_try(rel, store.cast(), tid, loc, found_out)
        })
    }
}

/// Test helper for `sift_test_f2_gcache_refs`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_test_f2_gcache_refs() -> i64 {
    GC.with(|c| {
        let st = c.borrow();
        let mut refs = 0i64;
        for s in st.g_values() {
            // SAFETY: reads `gb->refcnt`.
            refs += unsafe { sift_r3_gc_g_refcnt(s.gb) } - 1;
        }
        refs
    })
}
