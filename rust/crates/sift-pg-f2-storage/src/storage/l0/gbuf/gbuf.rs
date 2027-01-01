use crate::f2::storage::abi::granule::{CChunkRef, CStrCell};
use crate::f2::storage::abi::granule_gp::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CENC_ALL_NULL, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_HAS_KINDS,
    SIFT_CHUNK_HAS_OVERFLOW, SIFT_ENC_MASK,
};
use crate::f2::storage::codec::p1::sift_r3_p1_ctx_mem_allocated;
use crate::f2::storage::common::{PgFreePtr, corrupt_err, raw_slice, raw_slice_mut, scope_alloc};
use crate::f2::storage::granule::codes::{sift_rs_granule_point_str, sift_rs_granule_point_tag};
use crate::f2::storage::granule::core::{
    sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_point_f8, sift_rs_granule_point_ints,
    sift_rs_granule_strs_range, sift_rs_granule_tags, sift_rs_granule_tids_head,
};
use crate::f2::storage::granule::part::CLazyGranule;
use crate::f2::storage::granule::part::read_exports::{sift_r3_lazy_granule_load, sift_r3_lazy_granule_open_desc};
use crate::f2::storage::l0::del::delete::sift_r3_del_part_read_sec_try;
use crate::f2::storage::l0::gbuf::{
    CF2Cell, CSiftF2GranuleBuf, CSiftF2PartPin, SEC_TID_INDEX, SIFT_F2_POINT_READS, sift_cache_delete_cx_raw,
    sift_f2_pin_uncache, sift_r3_gb_granule_open_part_try, sift_r3_gb_lru_hold, sift_r3_gb_patch_try,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftF2PartPin;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::gbuf_algo::{tid_ht_build, tid_ht_cap, tid_row_next_hashed, tid_row_next_sorted, tids_are_sorted};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
fn gbuf_resync(gb: &CSiftF2GranuleBuf) {
    unsafe {
        if !gb.cached {
            return;
        }
        (crate::host::bindings().crt.sift_cache_resync_context)(gb.cx.cast());
        if let Some(on_idle) = gb.on_idle {
            on_idle(gb.cache_entry, false);
        }
    }
}
fn gbuf_tids_impl(gb: &CSiftF2GranuleBuf) -> Result<*const u64, SiftError> {
    unsafe {
        let (cur_tids, nrows) = (gb.tids.get(), gb.nrows as usize);
        if cur_tids.is_null() {
            let tids = {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gb.cx.cast());
                let tids = scope_alloc(nrows.max(1) * 8, true)?.cast::<u64>();
                sift_rs_granule_tids_head(&gb.view, raw_slice_mut(tids, nrows))?;
                tids
            };
            let tids_slice = {
                gb.tids.set(tids);
                raw_slice(tids, nrows)
            };
            gbuf_resync(gb);
            let sorted = tids_are_sorted(tids_slice);
            gb.tids_sorted.set(sorted);
            return Ok(tids);
        }
        Ok(cur_tids)
    }
}
fn tid_table_build(gb: &CSiftF2GranuleBuf) -> Result<(), SiftError> {
    unsafe {
        let nrows = gb.nrows as usize;
        let cap = tid_ht_cap(nrows);
        let mask = (cap - 1) as u32;
        let ht_ptr = {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gb.cx.cast());
            scope_alloc(cap * 2, true)?.cast::<u16>()
        };
        let (tids, ht) = (raw_slice(gb.tids.get(), nrows), raw_slice_mut(ht_ptr, cap));
        tid_ht_build(tids, ht);
        gb.tid_ht_mask.set(mask);
        gb.tid_ht.set(ht_ptr);
        gbuf_resync(gb);
        Ok(())
    }
}
fn gbuf_row_next_impl(gb: &CSiftF2GranuleBuf, tid: u64, after: c_int) -> Result<c_int, SiftError> {
    unsafe {
        let tids_ptr = gbuf_tids_impl(gb)?;
        let (sorted, tids) = {
            let nr = gb.nrows as usize;
            (gb.tids_sorted.get(), raw_slice(tids_ptr, nr))
        };
        if sorted {
            return Ok(tid_row_next_sorted(tids, tid, after));
        }
        if gb.tid_ht.get().is_null() {
            tid_table_build(gb)?;
        }
        let (ht, mask) = {
            let m = gb.tid_ht_mask.get();
            (raw_slice(gb.tid_ht.get(), (m as usize) + 1), m)
        };
        Ok(tid_row_next_hashed(tids, ht, mask, tid, after))
    }
}
#[inline]
fn chunk_ref_of(gb: &CSiftF2GranuleBuf, phys: c_int) -> &'static CChunkRef {
    unsafe {
        let hdr = gb.view.hdr;
        &*hdr.add(1).cast::<CChunkRef>().add((phys + 1) as usize)
    }
}
#[inline]
fn column_has_tags(gb: &CSiftF2GranuleBuf, phys: c_int) -> bool {
    (chunk_ref_of(gb, phys).flags & (SIFT_CHUNK_HAS_KINDS | SIFT_CHUNK_HAS_OVERFLOW)) != 0
}
fn decode_column(gb: &CSiftF2GranuleBuf, phys: c_int, kind: c_int) -> Result<(), SiftError> {
    unsafe {
        let tagged = column_has_tags(gb, phys);
        let (nrows, cached) = (gb.nrows as usize, gb.cached);
        if cached {
            let vbytes = if kind == SIFT_CELL_INT as i32 || kind == SIFT_CELL_F8 as i32 {
                8usize
            } else {
                core::mem::size_of::<CStrCell>()
            };
            let _ = (crate::host::bindings().crt.sift_cache_room)(nrows * (1 + vbytes + usize::from(tagged)));
        }
        {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gb.cx.cast());
            let p = phys as usize;
            let isnull = scope_alloc(nrows.max(1), false)?.cast::<bool>();
            *gb.col_isnull.add(p) = isnull;
            if kind == SIFT_CELL_INT as i32 {
                let ci = scope_alloc(nrows.max(1) * 8, false)?.cast::<i64>();
                *gb.col_i.add(p) = ci;
                sift_rs_granule_ints(
                    &gb.view,
                    phys,
                    sift_pg_base::guard::opt_slice_mut(ci, usize::from((*(gb.view).hdr).nrows)),
                    sift_pg_base::guard::opt_slice_mut(isnull, usize::from((*(gb.view).hdr).nrows)),
                )?;
            } else if kind == SIFT_CELL_F8 as i32 {
                let cf = scope_alloc(nrows.max(1) * 8, false)?.cast::<f64>();
                *gb.col_f.add(p) = cf;
                sift_rs_granule_f8(
                    &gb.view,
                    phys,
                    sift_pg_base::guard::opt_slice_mut(cf, usize::from((*(gb.view).hdr).nrows)),
                    sift_pg_base::guard::opt_slice_mut(isnull, usize::from((*(gb.view).hdr).nrows)),
                )?;
            } else {
                let cs = scope_alloc(nrows.max(1) * core::mem::size_of::<CStrCell>(), false)?.cast::<CStrCell>();
                sift_rs_granule_strs_range(
                    &gb.view,
                    phys,
                    0,
                    nrows as i32,
                    true,
                    sift_pg_base::guard::opt_slice_mut(cs, nrows),
                )?;
                let (cs_s, nu_s) = {
                    *gb.col_s.add(p) = cs;
                    (raw_slice(cs, nrows), raw_slice_mut(isnull, nrows))
                };
                for (dst, cell) in nu_s.iter_mut().zip(cs_s.iter()) {
                    *dst = cell.isnull;
                }
            }
            if tagged {
                let ct = scope_alloc(nrows.max(1), false)?.cast::<u8>();
                sift_rs_granule_tags(&gb.view, phys, sift_pg_base::guard::opt_slice_mut(ct, nrows))?;
                *gb.col_tag.add(p) = ct;
            }
            *gb.col_decoded.add(p) = true;
        }
        gbuf_resync(gb);
        Ok(())
    }
}
fn gbuf_decode_impl(gb: &CSiftF2GranuleBuf, phys: c_int, kind: c_int) -> Result<(), SiftError> {
    unsafe {
        decode_column(gb, phys, kind)?;
        if let Some(patch) = gb.patch {
            sift_r3_gb_patch_try(patch, gb, phys)?;
        }
        Ok(())
    }
}
fn cell_alone(gb: &CSiftF2GranuleBuf, phys: c_int, kind: c_int, row: u16, c: &mut CF2Cell) -> Result<(), SiftError> {
    unsafe {
        if kind == SIFT_CELL_INT as i32 {
            {
                sift_rs_granule_point_ints(
                    &gb.view,
                    phys,
                    &[row],
                    core::slice::from_mut(&mut c.i),
                    core::slice::from_mut(&mut c.isnull),
                )
            }?;
        } else if kind == SIFT_CELL_F8 as i32 {
            {
                sift_rs_granule_point_f8(
                    &gb.view,
                    phys,
                    &[row],
                    core::slice::from_mut(&mut c.f),
                    core::slice::from_mut(&mut c.isnull),
                )
            }?;
        } else {
            let (mut present, mut p, mut len) = (false, ptr::null(), 0u32);
            sift_rs_granule_point_str(&raw const gb.view, phys, row, &mut p, &mut len, &mut present)?;
            c.isnull = !present;
            c.s = CStrCell { p, len, isnull: c.isnull };
        }
        if column_has_tags(gb, phys) {
            let mut tg = 0u8;
            sift_rs_granule_point_tag(&gb.view, phys, row, &mut tg)?;
            c.tag = tg;
        } else {
            c.tag = 0;
        }
        Ok(())
    }
}
pub unsafe fn sift_f2_gbuf_ref(gb_p: *mut c_void) -> *mut c_void {
    unsafe {
        let gb = &*gb_p.cast::<CSiftF2GranuleBuf>();
        let hold = gb.cache_hold;
        if !hold.is_null() && gb.refcnt.get() == 1 {
            sift_r3_gb_lru_hold(&*hold.cast());
        }
        gb.refcnt.set(gb.refcnt.get() + 1);
    }
    gb_p
}
pub unsafe fn sift_f2_gbuf_bytes(gb_p: *const c_void) -> usize {
    unsafe {
        let gb = &*gb_p.cast::<CSiftF2GranuleBuf>();
        sift_r3_p1_ctx_mem_allocated(&*gb.cx.cast())
    }
}
pub unsafe fn sift_f2_gbuf_unref(gb_p: *mut c_void) {
    unsafe {
        let gb = &*gb_p.cast::<CSiftF2GranuleBuf>();
        gb.refcnt.set(gb.refcnt.get() - 1);
        let rc = gb.refcnt.get();
        if rc == 1
            && let Some(on_idle) = gb.on_idle
        {
            on_idle(gb.cache_entry, true);
        }
        if rc == 0 {
            let freed = sift_r3_p1_ctx_mem_allocated(&*gb.cx.cast());
            sift_cache_delete_cx_raw(gb.cx.cast());
            (crate::host::bindings().crt.sift_mem_release_os)(freed);
        }
    }
}
pub unsafe extern "C" fn sift_f2_pin_tidx(
    p_0: *mut HostRel,
    p_1: *mut SiftF2PartPin,
) -> *const sift_abi::ffi::CSiftTidIndexEntry {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0, core::ptr::null(), |out| {
            sift_r3_pin_tidx(p_0, p_1.cast(), core::ptr::from_mut(out).cast())
        })
    }
}
pub unsafe fn sift_r3_pin_tidx(
    rel: *mut HostRel,
    pin_p: *mut c_void,
    out: *mut *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let pin = &*pin_p.cast::<CSiftF2PartPin>();
        if pin.tidx.get().is_null() {
            let section = {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pin.cx.cast());
                let reader = sift_pg_col::host::types::PartReader::borrow(&*rel, pin.part_ptr().cast())?;
                sift_r3_del_part_read_sec_try(reader, SEC_TID_INDEX)?
            };
            let ng = pin.granules().len();
            let sec = section
                .filter(|bytes| bytes.len() == ng * 24)
                .ok_or_else(|| corrupt_err("The TID index of the part does not hold its granules.".to_string()))?;
            pin.tidx.set(sec.into_raw().cast());
            if !pin.uncached.get() {
                (crate::host::bindings().crt.sift_cache_resync_context)(pin.cx.cast());
                if !(crate::host::bindings().crt.sift_cache_commit)() {
                    sift_f2_pin_uncache(pin_p.cast());
                }
            }
        }
        *out = pin.tidx.get();
        Ok(())
    }
}
pub unsafe fn sift_f2_gbuf_tids(p_0: *mut c_void) -> *const u64 {
    unsafe { pg_global::result_out(core::ptr::null(), |out| sift_r3_gbuf_tids(p_0, out)) }
}
pub unsafe fn sift_r3_gbuf_tids(gb_p: *mut c_void, out: *mut *const u64) -> Result<(), SiftError> {
    unsafe { *out = gbuf_tids_impl(&*gb_p.cast::<CSiftF2GranuleBuf>())? };
    Ok(())
}
pub unsafe fn sift_f2_gbuf_row_next(gb_p: *mut c_void, tid: u64, after: c_int) -> c_int {
    unsafe { pg_global::result_out(-1, |r| sift_r3_gbuf_row_next(gb_p, tid, after, r)) }
}
pub unsafe fn sift_f2_gbuf_row_of(gb_p: *mut c_void, tid: u64) -> c_int {
    unsafe { sift_f2_gbuf_row_next(gb_p, tid, -1) }
}
pub unsafe fn sift_r3_gbuf_row_next(
    gb_p: *mut c_void,
    tid: u64,
    after: c_int,
    out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe { *out = gbuf_row_next_impl(&*gb_p.cast::<CSiftF2GranuleBuf>(), tid, after)? };
    Ok(())
}
pub unsafe fn sift_f2_gbuf_decode(gb_p: *mut c_void, phys: c_int, kind: c_int) {
    unsafe {
        pg_global::call(|eb| sift_r3_gbuf_decode(gb_p, phys, kind, eb));
    }
}
pub unsafe fn sift_r3_gbuf_decode(gb_p: *mut c_void, phys: c_int, kind: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || gbuf_decode_impl(&*gb_p.cast::<CSiftF2GranuleBuf>(), phys, kind)) }
}
#[derive(Debug)]
pub struct SiftR3GbufCellArgs {
    pub rel: *mut HostRel,
    pub gb_p: *mut c_void,
    pub phys: c_int,
    pub kind: c_int,
    pub row: u16,
    pub cell: *mut CF2Cell,
    pub out_decoded: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_gbuf_cell(
    SiftR3GbufCellArgs { rel, gb_p, phys, kind, row, cell, out_decoded, err }: SiftR3GbufCellArgs,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            (*gb_p.cast::<CSiftF2GranuleBuf>()).view.dict_rel = rel;
            let gb = &*gb_p.cast::<CSiftF2GranuleBuf>();
            let (c, lazy, is_dec, point_reads) =
                { (&mut *cell, gb.lazy, *gb.col_decoded.add(phys as usize), gb.point_reads.get()) };
            *c = CF2Cell {
                isnull: false,
                tag: 0,
                _pad: [0; 6],
                i: 0,
                f: 0.0,
                s: CStrCell { p: ptr::null(), len: 0, isnull: false },
            };
            let r = chunk_ref_of(gb, phys);
            if !lazy.is_null()
                && r.flags == SIFT_CHUNK_ALL_NULL
                && r.len == 0
                && r.nnonnull == 0
                && (r.enc & SIFT_ENC_MASK) == SIFT_CENC_ALL_NULL
            {
                c.isnull = true;
                *out_decoded = false;
                return Ok(());
            }
            let load_lazy_col = |chunk: c_int| -> Result<u64, SiftError> {
                sift_r3_lazy_granule_load(&*rel, &mut *lazy.cast::<CLazyGranule>(), &[chunk])
            };
            let mut decoded = false;
            if !is_dec && !lazy.is_null() && point_reads < SIFT_F2_POINT_READS {
                let loaded = load_lazy_col(phys + 1)?;
                if loaded == 0 && gb.cached {
                    decode_column(gb, phys, kind)?;
                    decoded = true;
                } else {
                    if loaded > 0 {
                        gbuf_resync(gb);
                    }
                    gb.point_reads.set(gb.point_reads.get() + 1);
                    cell_alone(gb, phys, kind, row, c)?;
                    *out_decoded = false;
                    return Ok(());
                }
            }
            if !is_dec && !decoded {
                if lazy.is_null() {
                    gbuf_decode_impl(gb, phys, kind)?;
                } else {
                    let _ = load_lazy_col(phys + 1)?;
                    decode_column(gb, phys, kind)?;
                }
                decoded = true;
            }
            let (p, ri) = (phys as usize, row as usize);
            c.isnull = *(*gb.col_isnull.add(p)).add(ri);
            let tg = *gb.col_tag.add(p);
            c.tag = if tg.is_null() { 0 } else { *tg.add(ri) };
            if kind == SIFT_CELL_INT as i32 {
                c.i = *(*gb.col_i.add(p)).add(ri);
            } else if kind == SIFT_CELL_F8 as i32 {
                c.f = *(*gb.col_f.add(p)).add(ri);
            } else {
                c.s = *(*gb.col_s.add(p)).add(ri);
            }
            *out_decoded = decoded;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_pin_granule_tids(
    rel: *mut HostRel,
    pin_p: *mut c_void,
    g: u32,
    out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let pin = &*pin_p.cast::<CSiftF2PartPin>();
        let (part, gd) = (pin.part_ptr().cast_const(), core::ptr::from_ref(&pin.granules()[g as usize]));
        let mut lg: CLazyGranule = FromZeros::new_zeroed();
        sift_r3_lazy_granule_open_desc(
            sift_pg_col::host::types::PartReader::borrow(&*rel, part.cast())?,
            g,
            &*gd,
            &mut lg,
        )?;
        let _record = PgFreePtr(lg.rec.cast());
        let tid_chunk: c_int = 0;
        sift_r3_lazy_granule_load(&*rel, &mut lg, &[tid_chunk])?;
        let view = sift_r3_gb_granule_open_part_try(
            sift_pg_col::host::types::PartReader::borrow(&*rel, part.cast())?,
            sift_pg_base::guard::opt_slice(lg.rec.cast::<u8>(), lg.gd.data_len as usize),
            Some(&lg.gd),
        )?;
        sift_rs_granule_tids_head(&view, raw_slice_mut(out, usize::from(lg.gd.nrows)))?;
        Ok(())
    }
}
