use crate::f2::gcache::{
    CStrCell, GC, HostBSlot, HostFSlot, SIFT_CELL_F8, SIFT_CELL_STR, SiftF2FrameRs, drop_b_slot, drop_f_slot,
    drop_g_slot, sift_cache_commit, sift_r3_gc_b_init, sift_r3_gc_b_key, sift_r3_gc_b_read_cached_try,
    sift_r3_gc_b_read_unkept_try, sift_r3_gc_f_copy_keep_try, sift_r3_gc_f_inflate_try, sift_r3_gc_f_init,
    sift_r3_gc_f_install_unkept_try, sift_r3_gc_f_key, sift_r3_gc_g_refcnt, to_bkey, to_fkey, to_loc,
};
use crate::host::{sift_cache_limit_bytes, sift_cache_tick};
use crate::types::CSiftF2GranuleBuf;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::c::sift_host_free;
use sift_pg_base::pg::McxtRef;
use sift_shm::RelFileLocator;
use sift_table_am::gcache::FrameCacheKey;
pub fn sift_rs_f2_gcache_frame_new(cx: McxtRef<'_>) -> *mut c_void {
    Box::into_raw(Box::new(SiftF2FrameRs {
        cx: cx.as_ptr(),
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
pub unsafe fn sift_rs_f2_gcache_frame_free(f_ptr: *mut SiftF2FrameRs) {
    let Some(mut f) = (unsafe { sift_pg_base::guard::take_raw_box(f_ptr) }) else {
        return;
    };
    frame_leave_keep(&mut f);
}
fn frame_get_rs(
    gb: &CSiftF2GranuleBuf,
    kind: c_int,
    key: FrameCacheKey,
    relhash: u32,
) -> Result<HostFSlot, sift_host::SiftError> {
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
        let inf = sift_r3_gc_f_inflate_try(ptr::from_ref(gb).cast(), kind, key.col, key.frame)?;
        let (off, bytes_buf, nstr, f8, entry_bytes) = (inf.off, inf.bytes, inf.nstr, inf.f8, inf.entry_bytes);
        let (limit, now_tick) = (sift_cache_limit_bytes() / 2, sift_cache_tick());
        let slot = HostFSlot { key, relhash, tick: now_tick, bytes: entry_bytes, off, bytes_buf, nstr, f8 };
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
            let (mut u_off, mut u_bytes, mut u_f8) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            let res = sift_r3_gc_f_install_unkept_try(off, bytes_buf, nstr, f8, &mut u_off, &mut u_bytes, &mut u_f8);
            let removed = GC.with(|c| c.borrow_mut().f_remove(&key));
            drop_f_slot(removed);
            res?;
            let unkept = HostFSlot { off: u_off, bytes_buf: u_bytes, f8: u_f8, ..slot };
            GC.with(|c| c.borrow_mut().f_unkept = Some(unkept));
            return Ok(unkept);
        }
        Ok(slot)
    }
}
#[derive(Debug)]
pub(crate) enum FrameCell {
    Float(f64),
    Text(CStrCell),
}
pub(crate) unsafe fn frame_cell(
    rel: &HostRel,
    gb: &CSiftF2GranuleBuf,
    phys: c_int,
    float: bool,
    row: u16,
    keep: Option<&mut SiftF2FrameRs>,
) -> Result<Option<FrameCell>, sift_host::SiftError> {
    unsafe {
        let kind = if float { SIFT_CELL_F8 } else { SIFT_CELL_STR } as i32;
        let mut raw_key = crate::f2::gcache::FKey::default();
        let mut within = 0u16;
        let mut relhash = 0u32;
        if !sift_r3_gc_f_key(rel, ptr::from_ref(gb).cast(), phys, row, &mut raw_key, &mut within, &mut relhash) {
            return Ok(None);
        }
        let key = to_fkey(raw_key);
        let row = usize::from(within);
        let read = |off: *const u32, bytes: *const core::ffi::c_char, f8: *const f64| {
            if float {
                FrameCell::Float(*f8.add(row))
            } else {
                let start = *off.add(row);
                let end = *off.add(row + 1);
                FrameCell::Text(CStrCell { p: bytes.add(start as usize), len: end - start, isnull: false })
            }
        };
        if let Some(keep) = keep {
            if keep.seen && keep.key == key {
                if !keep.valid {
                    let e = frame_get_rs(gb, kind, key, relhash)?;
                    frame_drop_keep(keep);
                    sift_r3_gc_f_copy_keep_try(
                        &*keep.cx,
                        e.off,
                        e.bytes_buf,
                        e.nstr,
                        e.f8,
                        (&mut keep.off, &mut keep.bytes, &mut keep.f8),
                    )?;
                    keep.key = e.key;
                    keep.valid = true;
                }
                return Ok(Some(read(keep.off, keep.bytes, keep.f8)));
            }
            frame_leave_keep(keep);
            keep.key = key;
            keep.seen = true;
        }
        let e = frame_get_rs(gb, kind, key, relhash)?;
        Ok(Some(read(e.off, e.bytes_buf, e.f8)))
    }
}
pub(crate) unsafe fn with_row_pack_block<T>(
    rel: &HostRel,
    pin: &crate::types::CSiftF2PartPin,
    blk: u32,
    run: impl FnOnce(&crate::row::pack::SiftRowPackBlkC) -> Result<T, sift_host::SiftError>,
) -> Result<T, sift_host::SiftError> {
    unsafe {
        let (raw_key, uncached, relhash) = sift_r3_gc_b_key(rel, pin, blk);
        if sift_cache_limit_bytes() == 0 || uncached {
            return run(&*sift_r3_gc_b_read_unkept_try(rel, pin, blk)?);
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
            return run(&*b.cast());
        }
        let block = sift_r3_gc_b_read_cached_try(rel, pin, blk)?;
        let now_tick = sift_cache_tick();
        let displaced =
            GC.with(|c| c.borrow_mut().b_insert(key, HostBSlot { relhash, tick: now_tick, block: block.cast() }));
        drop_b_slot(displaced);
        if !sift_cache_commit() {
            let removed = GC.with(|c| c.borrow_mut().b_remove(&key));
            drop_b_slot(removed);
            return run(&*sift_r3_gc_b_read_unkept_try(rel, pin, blk)?);
        }
        run(&*block)
    }
}
pub fn sift_rs_f2_gcache_forget(locator: RelFileLocator) {
    let loc = to_loc(locator);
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
pub extern "C" fn sift_rs_test_f2_gcache_refs() -> i64 {
    GC.with(|c| {
        let st = c.borrow();
        let mut refs = 0i64;
        for s in st.g_values() {
            refs += unsafe { sift_r3_gc_g_refcnt(s.gb.cast_const().cast()) } - 1;
        }
        refs
    })
}
