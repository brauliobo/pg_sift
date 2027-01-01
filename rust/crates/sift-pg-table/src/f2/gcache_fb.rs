use crate::f2::gcache::{
    CStrCell, FrameState, GC, HostBSlot, HostFSlot, SIFT_CELL_F8, SIFT_CELL_STR, SiftF2FrameRs, drop_b_slot,
    drop_f_slot, drop_g_slot, ensure_cache, sift_cache_commit, sift_r3_gc_b_key, sift_r3_gc_f_copy_keep_try,
    sift_r3_gc_f_inflate_try, sift_r3_gc_f_install_unkept_try, sift_r3_gc_f_key, to_bkey, to_fkey, to_loc,
};
use crate::host::{sift_cache_limit_bytes, sift_cache_tick};
use crate::leaf::cache::{CacheKind, read_pack_block};
use crate::types::CSiftF2GranuleBuf;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_pg_base::pg::McxtRef;
use sift_shm::RelFileLocator;
use sift_table_am::gcache::FrameCacheKey;
impl SiftF2FrameRs {
    pub(crate) fn new(cx: McxtRef<'_>) -> Self {
        Self { cx: cx.as_ptr(), state: FrameState::Empty }
    }
}
fn frame_leave_keep(f: &mut SiftF2FrameRs) {
    if let FrameState::Kept(slot) = core::mem::replace(&mut f.state, FrameState::Empty) {
        let removed = GC.with(|c| c.borrow_mut().f_remove(&slot.key));
        drop_f_slot(removed);
        unsafe {
            sift_pg_base::guard::free_opt(slot.off);
            sift_pg_base::guard::free_opt(slot.bytes_buf);
            sift_pg_base::guard::free_opt(slot.f8);
        }
    }
}
impl Drop for SiftF2FrameRs {
    fn drop(&mut self) {
        frame_leave_keep(self);
    }
}
fn frame_get_rs(
    gb: &CSiftF2GranuleBuf,
    kind: c_int,
    key: FrameCacheKey,
    relhash: u32,
) -> Result<HostFSlot, sift_host::SiftError> {
    unsafe {
        ensure_cache(CacheKind::Frames, |cache| &mut cache.f_inited)?;
        let tick = sift_cache_tick();
        if let Some(s) = GC.with(|c| c.borrow_mut().f_touch_get(&key, tick)) {
            return Ok(s);
        }
        let inf = sift_r3_gc_f_inflate_try(gb, kind, key.col, key.frame)?;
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
            let res = sift_r3_gc_f_install_unkept_try(slot);
            let removed = GC.with(|c| c.borrow_mut().f_remove(&key));
            drop_f_slot(removed);
            let unkept = res?;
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
        let Some((raw_key, within, relhash)) = sift_r3_gc_f_key(rel, gb, phys, row) else {
            return Ok(None);
        };
        let key = to_fkey(raw_key);
        let row = usize::from(within);
        let read = |slot: &HostFSlot| {
            if float {
                FrameCell::Float(*slot.f8.add(row))
            } else {
                let offsets = sift_pg_base::guard::opt_slice(slot.off, slot.nstr as usize + 1);
                let (start, end) = (offsets[row], offsets[row + 1]);
                FrameCell::Text(CStrCell { p: slot.bytes_buf.add(start as usize), len: end - start, isnull: false })
            }
        };
        if let Some(keep) = keep {
            match &keep.state {
                FrameState::Kept(e) if e.key == key => return Ok(Some(read(e))),
                FrameState::Seen(seen) if *seen == key => {
                    let slot = frame_get_rs(gb, kind, key, relhash)?;
                    let e = sift_r3_gc_f_copy_keep_try(&*keep.cx, slot)?;
                    keep.state = FrameState::Kept(e);
                    return Ok(Some(read(&e)));
                }
                _ => {
                    frame_leave_keep(keep);
                    keep.state = FrameState::Seen(key);
                }
            }
        }
        let e = frame_get_rs(gb, kind, key, relhash)?;
        Ok(Some(read(&e)))
    }
}
pub(crate) unsafe fn with_row_pack_block<T>(
    rel: &HostRel,
    pin: &crate::types::CSiftF2PartPin,
    blk: u32,
    run: impl FnOnce(
        sift_pg_base::pg::borrow::PgRef<'_, crate::row::pack::SiftRowPackBlkC>,
    ) -> Result<T, sift_host::SiftError>,
) -> Result<T, sift_host::SiftError> {
    unsafe {
        let (raw_key, uncached, relhash) = sift_r3_gc_b_key(rel, pin, blk);
        if sift_cache_limit_bytes() == 0 || uncached {
            return run(read_pack_block(rel, pin, blk, false)?);
        }
        let key = to_bkey(raw_key);
        ensure_cache(CacheKind::Blocks, |cache| &mut cache.b_inited)?;
        let tick = sift_cache_tick();
        if let Some(b) = GC.with(|c| c.borrow_mut().b_touch_get(&key, tick)) {
            return run(sift_pg_base::pg::borrow::PgRef::from_raw(b.cast())
                .ok_or_else(|| sift_host::SiftError::invariant("missing cached block"))?);
        }
        let block = read_pack_block(rel, pin, blk, true)?;
        let now_tick = sift_cache_tick();
        let displaced = GC.with(|c| {
            c.borrow_mut().b_insert(key, HostBSlot { relhash, tick: now_tick, block: block.as_ptr().cast() })
        });
        drop_b_slot(displaced);
        if !sift_cache_commit() {
            let removed = GC.with(|c| c.borrow_mut().b_remove(&key));
            drop_b_slot(removed);
            return run(read_pack_block(rel, pin, blk, false)?);
        }
        run(block)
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
            refs += i64::from(unsafe { (*s.gb).refcnt.get() }) - 1;
        }
        refs
    })
}
