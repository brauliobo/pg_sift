//! Live C-ABI cutover replacing granule decoding/lookup/cell/tids/tidx in
//! `src/col/f2/gbuf/gbuf.c`, backed by safe `sift_f2_l0::gbuf_algo`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::gbuf_algo::{
    tid_ht_build, tid_ht_cap, tid_row_next_hashed, tid_row_next_sorted, tids_are_sorted,
};
use sift_host::SiftError;

use crate::f2d_storage_ffi::granule_abi::{CChunkRef, CStrCell};
use crate::f2d_storage_ffi::granule_codes_ffi::{
    sift_rs_granule_point_str, sift_rs_granule_point_tag,
};
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_point_f8, sift_rs_granule_point_ints,
    sift_rs_granule_strs_range, sift_rs_granule_tags, sift_rs_granule_tids_head,
};
use crate::r3_f2_gp_ffi::del_ops_ffi::delete::sift_r3_del_part_read_sec_try;
use crate::r3_f2_gp_ffi::gbuf_ffi::{
    CF2Cell, CGbufPtr, CPinPtr, SEC_TID_INDEX, SIFT_F2_POINT_READS, sift_cache_commit,
    sift_cache_delete_cx_raw, sift_cache_resync_context, sift_cache_room, sift_f2_pin_uncache,
    sift_r3_gb_granule_open_part_try, sift_r3_gb_lru_hold, sift_r3_gb_patch_try,
};
use crate::r3_f2_gp_ffi::granule_abi::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CENC_ALL_NULL, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_HAS_KINDS,
    SIFT_CHUNK_HAS_OVERFLOW, SIFT_ENC_MASK, sift_r3_mcxt_switch,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::CLazyGranule;
use crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::{
    sift_r3_lazy_granule_load, sift_r3_lazy_granule_open_desc,
};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{sift_r3_p1_ctx_mem_allocated, sift_r3_p1_mem_release_os};
use crate::r3_f2_gp_ffi::{corrupt_err, raw_slice, raw_slice_mut, scope_alloc};

fn gbuf_resync(gb: CGbufPtr) {
    // SAFETY: `gb` is a valid `SiftF2GranuleBuf` pointer for this call.
    unsafe {
        if !gb.cached() {
            return;
        }
        sift_cache_resync_context(gb.cx());
        if let Some(on_idle) = gb.on_idle() {
            on_idle(gb.cache_entry(), false);
        }
    }
}

fn gbuf_tids_impl(gb: CGbufPtr) -> Result<*const u64, SiftError> {
    // SAFETY: reads `tids` and `nrows` from valid `gb`.
    let (cur_tids, nrows) = unsafe { (*gb.tids(), gb.nrows() as usize) };
    if cur_tids.is_null() {
        // SAFETY: switches to `gb.cx()` for TID buffer allocation, then restores previous context.
        let old = unsafe { sift_r3_mcxt_switch(gb.cx()) };
        let res = (|| -> Result<*mut u64, SiftError> {
            let tids = scope_alloc(nrows.max(1) * 8, false)?.cast::<u64>();
            crate::guard::host_try(|eb| {
                // SAFETY: `tids` holds `nrows` writable `u64` entries.
                unsafe { sift_rs_granule_tids_head(gb.view(), nrows as c_int, tids, eb) }
            })?;
            Ok(tids)
        })();
        // SAFETY: restores previous PG MemoryContext.
        unsafe {
            let _ = sift_r3_mcxt_switch(old);
        }
        let tids = res?;
        // SAFETY: `tids` holds `nrows` initialized TIDs; stores pointers in `gb`.
        let tids_slice = unsafe {
            *gb.tids() = tids;
            raw_slice(tids, nrows)
        };
        gbuf_resync(gb);
        let sorted = tids_are_sorted(tids_slice);
        // SAFETY: writes `tids_sorted` flag in `gb`.
        unsafe { *gb.tids_sorted() = sorted };
        return Ok(tids);
    }
    Ok(cur_tids)
}

fn tid_table_build(gb: CGbufPtr) -> Result<(), SiftError> {
    // SAFETY: reads `nrows` and switches to `gb.cx()`.
    let (nrows, old) = unsafe { (gb.nrows() as usize, sift_r3_mcxt_switch(gb.cx())) };
    let cap = tid_ht_cap(nrows);
    let mask = (cap - 1) as u32;
    let res = scope_alloc(cap * 2, true);
    // SAFETY: restores previous PG MemoryContext.
    unsafe {
        let _ = sift_r3_mcxt_switch(old);
    }
    let ht_ptr = res?.cast::<u16>();
    // SAFETY: `tids` holds `nrows` entries and `ht_ptr` holds `cap` zeroed `u16` entries.
    let (tids, ht) = unsafe { (raw_slice(*gb.tids(), nrows), raw_slice_mut(ht_ptr, cap)) };
    tid_ht_build(tids, ht);
    // SAFETY: updates hash-table metadata on `gb`.
    unsafe {
        *gb.tid_ht_mask() = mask;
        *gb.tid_ht() = ht_ptr;
    }
    gbuf_resync(gb);
    Ok(())
}

fn gbuf_row_next_impl(gb: CGbufPtr, tid: u64, after: c_int) -> Result<c_int, SiftError> {
    let tids_ptr = gbuf_tids_impl(gb)?;
    // SAFETY: reads `nrows`, `tids_sorted`, and slices `tids_ptr`.
    let (sorted, tids) = unsafe {
        let nr = gb.nrows() as usize;
        (*gb.tids_sorted(), raw_slice(tids_ptr, nr))
    };
    if sorted {
        return Ok(tid_row_next_sorted(tids, tid, after));
    }
    // SAFETY: checks whether `tid_ht` is initialized.
    if unsafe { (*gb.tid_ht()).is_null() } {
        tid_table_build(gb)?;
    }
    // SAFETY: `tid_ht` holds `tid_ht_mask + 1` entries.
    let (ht, mask) = unsafe {
        let m = *gb.tid_ht_mask();
        (raw_slice(*gb.tid_ht(), (m as usize) + 1), m)
    };
    Ok(tid_row_next_hashed(tids, ht, mask, tid, after))
}

#[inline]
fn chunk_ref_of(gb: CGbufPtr, phys: c_int) -> &'static CChunkRef {
    // SAFETY: `view.hdr` points to a `GRN2` header followed by `CChunkRef` array.
    unsafe {
        let hdr = *gb.view().cast::<u8>().add(16).cast::<*const u8>();
        &*hdr.add(16).cast::<CChunkRef>().add((phys + 1) as usize)
    }
}

#[inline]
fn column_has_tags(gb: CGbufPtr, phys: c_int) -> bool {
    (chunk_ref_of(gb, phys).flags & (SIFT_CHUNK_HAS_KINDS | SIFT_CHUNK_HAS_OVERFLOW)) != 0
}

fn decode_column(gb: CGbufPtr, phys: c_int, kind: c_int) -> Result<(), SiftError> {
    let tagged = column_has_tags(gb, phys);
    // SAFETY: reads `nrows` and `cached` from valid `gb`.
    let (nrows, cached) = unsafe { (gb.nrows() as usize, gb.cached()) };
    if cached {
        let vbytes = if kind == SIFT_CELL_INT as c_int || kind == SIFT_CELL_F8 as c_int {
            8usize
        } else {
            core::mem::size_of::<CStrCell>()
        };
        // SAFETY: cache budget room advisory call.
        let _ = unsafe { sift_cache_room(nrows * (1 + vbytes + usize::from(tagged))) };
    }
    // SAFETY: switches into `gb.cx()` for column allocations.
    let old = unsafe { sift_r3_mcxt_switch(gb.cx()) };
    let res = (|| -> Result<(), SiftError> {
        let p = phys as usize;
        let isnull = scope_alloc(nrows.max(1), false)?.cast::<bool>();
        // SAFETY: installs allocated null array at `col_isnull[p]`.
        unsafe { *gb.col_isnull().add(p) = isnull };
        if kind == SIFT_CELL_INT as c_int {
            let ci = scope_alloc(nrows.max(1) * 8, false)?.cast::<i64>();
            // SAFETY: installs int buffer and decodes granule ints into it.
            unsafe { *gb.col_i().add(p) = ci };
            crate::guard::host_try(|eb| {
                // SAFETY: `ci` and `isnull` hold `nrows` entries.
                unsafe { sift_rs_granule_ints(gb.view(), phys, ci, isnull, eb) }
            })?;
        } else if kind == SIFT_CELL_F8 as c_int {
            let cf = scope_alloc(nrows.max(1) * 8, false)?.cast::<f64>();
            // SAFETY: installs float8 buffer and decodes granule float8s into it.
            unsafe { *gb.col_f().add(p) = cf };
            crate::guard::host_try(|eb| {
                // SAFETY: `cf` and `isnull` hold `nrows` entries.
                unsafe { sift_rs_granule_f8(gb.view(), phys, cf, isnull, eb) }
            })?;
        } else {
            let cs = scope_alloc(nrows.max(1) * core::mem::size_of::<CStrCell>(), false)?
                .cast::<CStrCell>();
            crate::guard::host_try(|eb| {
                // SAFETY: `cs` holds `nrows` writable `CStrCell` entries.
                unsafe {
                    sift_rs_granule_strs_range(gb.view(), phys, 0, nrows as c_int, true, cs, eb)
                }
            })?;
            // SAFETY: installs `cs` and copies `isnull` flags via safe slices.
            let (cs_s, nu_s) = unsafe {
                *gb.col_s().add(p) = cs;
                (raw_slice(cs, nrows), raw_slice_mut(isnull, nrows))
            };
            for (dst, cell) in nu_s.iter_mut().zip(cs_s.iter()) {
                *dst = cell.isnull;
            }
        }
        if tagged {
            let ct = scope_alloc(nrows.max(1), false)?.cast::<u8>();
            let mut n_out = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: `ct` holds `nrows` writable bytes.
                unsafe { sift_rs_granule_tags(gb.view(), phys, ct, &mut n_out, eb) }
            })?;
            // SAFETY: installs tag array at `col_tag[p]`.
            unsafe { *gb.col_tag().add(p) = ct };
        }
        // SAFETY: marks column `p` as decoded.
        unsafe { *gb.col_decoded().add(p) = true };
        Ok(())
    })();
    // SAFETY: restores previous PG MemoryContext.
    unsafe {
        let _ = sift_r3_mcxt_switch(old);
    }
    res?;
    gbuf_resync(gb);
    Ok(())
}

fn gbuf_decode_impl(gb: CGbufPtr, phys: c_int, kind: c_int) -> Result<(), SiftError> {
    decode_column(gb, phys, kind)?;
    // SAFETY: reads optional patch callback on `gb`.
    if let Some(patch) = unsafe { gb.patch() } {
        crate::guard::host_try(|eb| {
            // SAFETY: invokes host-guarded patch hook on `gb`.
            unsafe { sift_r3_gb_patch_try(patch, gb.0.cast(), phys, eb) }
        })?;
    }
    Ok(())
}

fn cell_alone(
    gb: CGbufPtr,
    phys: c_int,
    kind: c_int,
    row: u16,
    c: &mut CF2Cell,
) -> Result<(), SiftError> {
    if kind == SIFT_CELL_INT as c_int {
        crate::guard::host_try(|eb| {
            // SAFETY: decodes single int cell at `row`.
            unsafe {
                sift_rs_granule_point_ints(gb.view(), phys, &row, 1, &mut c.i, &mut c.isnull, eb)
            }
        })?;
    } else if kind == SIFT_CELL_F8 as c_int {
        crate::guard::host_try(|eb| {
            // SAFETY: decodes single f8 cell at `row`.
            unsafe {
                sift_rs_granule_point_f8(gb.view(), phys, &row, 1, &mut c.f, &mut c.isnull, eb)
            }
        })?;
    } else {
        let mut present = false;
        let mut p: *const c_char = ptr::null();
        let mut len = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: decodes single string cell at `row`.
            unsafe {
                sift_rs_granule_point_str(gb.view(), phys, row, &mut p, &mut len, &mut present, eb)
            }
        })?;
        c.isnull = !present;
        c.s = CStrCell {
            p,
            len,
            isnull: c.isnull,
            _pad: [0; 3],
        };
    }
    if column_has_tags(gb, phys) {
        let mut tg = 0u8;
        crate::guard::host_try(|eb| {
            // SAFETY: decodes single tag byte at `row`.
            unsafe { sift_rs_granule_point_tag(gb.view(), phys, row, &mut tg, eb) }
        })?;
        c.tag = tg;
    } else {
        c.tag = 0;
    }
    Ok(())
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_ref(gb_p: *mut c_void) -> *mut c_void {
    let gb = CGbufPtr(gb_p.cast());
    // SAFETY: updates refcount and holds cache LRU slot when transitioning 1 -> 2.
    unsafe {
        let hold = gb.cache_hold();
        if !hold.is_null() && *gb.refcnt() == 1 {
            sift_r3_gb_lru_hold(hold);
        }
        *gb.refcnt() += 1;
    }
    gb_p
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_bytes(gb_p: *const c_void) -> usize {
    let gb = CGbufPtr(gb_p.cast_mut().cast());
    // SAFETY: queries allocated bytes for `gb.cx()`.
    unsafe { sift_r3_p1_ctx_mem_allocated(gb.cx()) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_unref(gb_p: *mut c_void) {
    let gb = CGbufPtr(gb_p.cast());
    // SAFETY: decrements refcount and fires idle/delete hooks on transitions to 1 or 0.
    unsafe {
        *gb.refcnt() -= 1;
        let rc = *gb.refcnt();
        if rc == 1
            && let Some(on_idle) = gb.on_idle()
        {
            on_idle(gb.cache_entry(), true);
        }
        if rc == 0 {
            let freed = sift_r3_p1_ctx_mem_allocated(gb.cx());
            sift_cache_delete_cx_raw(gb.cx());
            sift_r3_p1_mem_release_os(freed);
        }
    }
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_pin_tidx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_tidx(p_0: *mut c_void, p_1: *mut c_void) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null(), |out, eb| {
            sift_r3_pin_tidx(p_0, p_1, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_pin_tidx(
    rel: *mut c_void,
    pin_p: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let pin = CPinPtr(pin_p.cast());
        // SAFETY: checks whether `pin.tidx` is already loaded.
        if unsafe { (*pin.tidx()).is_null() } {
            // SAFETY: switches into `pin.cx()`, reads `SEC_TID_INDEX`, restores context.
            let (st, eb, sec, len, ng) = unsafe {
                let old = sift_r3_mcxt_switch(pin.cx());
                let mut len = 0u64;
                let mut sec = ptr::null_mut();
                let mut eb = SiftErrBuf::uninit_header();
                let st = sift_r3_del_part_read_sec_try(
                    rel,
                    pin.part(),
                    SEC_TID_INDEX,
                    &mut len,
                    &mut sec,
                    eb.as_mut_ptr(),
                );
                let _ = sift_r3_mcxt_switch(old);
                let ng = *pin.part().cast::<u8>().add(48).cast::<u32>() as u64;
                (st, eb, sec, len, ng)
            };
            if st != SiftStatus::Ok {
                // SAFETY: non-Ok C callback populated initialized prefixes in `eb`.
                return Err(unsafe { crate::guard::err_from_uninit(st, &eb) });
            }
            if sec.is_null() || len != ng * 24 {
                return Err(corrupt_err(
                    "The TID index of the part does not hold its granules.".to_string(),
                ));
            }
            // SAFETY: installs `tidx` and updates cache accounting if cached.
            unsafe {
                *pin.tidx() = sec;
                if !pin.uncached() {
                    sift_cache_resync_context(pin.cx());
                    if !sift_cache_commit() {
                        sift_f2_pin_uncache(pin_p);
                    }
                }
            }
        }
        // SAFETY: `out` is writable and `pin.tidx` is populated.
        unsafe { *out = *pin.tidx() };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_gbuf_tids`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_tids(p_0: *mut c_void) -> *const u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), core::ptr::null(), |out, eb| {
            sift_r3_gbuf_tids(p_0, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_gbuf_tids(
    gb_p: *mut c_void,
    out: *mut *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let tids = gbuf_tids_impl(CGbufPtr(gb_p.cast()))?;
        // SAFETY: `out` is writable.
        unsafe { *out = tids };
        Ok(())
    })
}

/// Direct C-ABI entrypoint replacing `sift_f2_gbuf_row_next`.
///
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_gbuf_row_next`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_row_next(gb_p: *mut c_void, tid: u64, after: c_int) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), -1, |r, eb| {
            sift_r3_gbuf_row_next(gb_p, tid, after, r, eb)
        })
    }
}

/// Direct C-ABI entrypoint replacing `sift_f2_gbuf_row_of`.
///
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_gbuf_row_of`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_row_of(gb_p: *mut c_void, tid: u64) -> c_int {
    // SAFETY: delegates to `sift_f2_gbuf_row_next` with `after = -1`.
    unsafe { sift_f2_gbuf_row_next(gb_p, tid, -1) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_gbuf_row_next(
    gb_p: *mut c_void,
    tid: u64,
    after: c_int,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let r = gbuf_row_next_impl(CGbufPtr(gb_p.cast()), tid, after)?;
        // SAFETY: `out` is writable.
        unsafe { *out = r };
        Ok(())
    })
}

/// Direct C-ABI entrypoint replacing `sift_f2_gbuf_decode`.
///
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_gbuf_decode`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_decode(gb_p: *mut c_void, phys: c_int, kind: c_int) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_gbuf_decode(gb_p, phys, kind, eb)
        });
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_gbuf_decode(
    gb_p: *mut c_void,
    phys: c_int,
    kind: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, { gbuf_decode_impl(CGbufPtr(gb_p.cast()), phys, kind) })
}

/// Direct C-ABI entrypoint replacing `sift_f2_gbuf_cell`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_gbuf_cell`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_cell(
    rel: *mut c_void,
    gb_p: *mut c_void,
    phys: c_int,
    kind: c_int,
    row: u16,
    cell: *mut CF2Cell,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, false, |dec, eb| {
            sift_r3_gbuf_cell(rel, gb_p, phys, kind, row, cell, dec, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_gbuf_cell(
    rel: *mut c_void,
    gb_p: *mut c_void,
    phys: c_int,
    kind: c_int,
    row: u16,
    cell: *mut CF2Cell,
    out_decoded: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let gb = CGbufPtr(gb_p.cast());
        // SAFETY: binds `view.dict_rel` and borrows `cell` for output.
        let (c, lazy, is_dec, point_reads) = unsafe {
            *gb.view().cast::<u8>().add(40).cast::<*mut c_void>() = rel;
            (
                &mut *cell,
                gb.lazy(),
                *gb.col_decoded().add(phys as usize),
                *gb.point_reads(),
            )
        };
        *c = CF2Cell {
            isnull: false,
            tag: 0,
            _pad: [0; 6],
            i: 0,
            f: 0.0,
            s: CStrCell {
                p: ptr::null(),
                len: 0,
                isnull: false,
                _pad: [0; 3],
            },
        };
        let r = chunk_ref_of(gb, phys);
        if !lazy.is_null()
            && r.flags == SIFT_CHUNK_ALL_NULL
            && r.len == 0
            && r.nnonnull == 0
            && (r.enc & SIFT_ENC_MASK) == SIFT_CENC_ALL_NULL
        {
            c.isnull = true;
            // SAFETY: `out_decoded` is writable.
            unsafe { *out_decoded = false };
            return Ok(());
        }
        let load_lazy_col = |chunk: c_int| -> Result<u64, SiftError> {
            let mut bytes = 0u64;
            crate::guard::host_try(|eb| {
                // SAFETY: loads chunk `chunk` via lazy granule handle.
                unsafe {
                    sift_r3_lazy_granule_load(
                        rel,
                        lazy.cast::<CLazyGranule>(),
                        &chunk,
                        1,
                        &mut bytes,
                        eb,
                    )
                }
            })?;
            Ok(bytes)
        };
        let mut decoded = false;
        if !is_dec && !lazy.is_null() && point_reads < SIFT_F2_POINT_READS {
            let loaded = load_lazy_col(phys + 1)?;
            // A second point read on an already-loaded chunk in a cached granule (`loaded == 0`)
            // promotes that column once so repeated lookups skip re-decoding compressed chunks.
            // SAFETY: `gb` is valid.
            if loaded == 0 && unsafe { gb.cached() } {
                decode_column(gb, phys, kind)?;
                decoded = true;
            } else {
                if loaded > 0 {
                    gbuf_resync(gb);
                }
                // SAFETY: increments `point_reads`.
                unsafe { *gb.point_reads() += 1 };
                cell_alone(gb, phys, kind, row, c)?;
                // SAFETY: `out_decoded` is writable.
                unsafe { *out_decoded = false };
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
        let p = phys as usize;
        let ri = row as usize;
        // SAFETY: column `p` is decoded and holds `nrows > ri` entries.
        unsafe {
            c.isnull = *(*gb.col_isnull().add(p)).add(ri);
            let tg = *gb.col_tag().add(p);
            c.tag = if tg.is_null() { 0 } else { *tg.add(ri) };
            if kind == SIFT_CELL_INT as c_int {
                c.i = *(*gb.col_i().add(p)).add(ri);
            } else if kind == SIFT_CELL_F8 as c_int {
                c.f = *(*gb.col_f().add(p)).add(ri);
            } else {
                c.s = *(*gb.col_s().add(p)).add(ri);
            }
            *out_decoded = decoded;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_pin_granule_tids`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_granule_tids(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: u32,
    p_3: *mut u64,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| sift_r3_pin_granule_tids(p_0, p_1, p_2, p_3, eb))
    };
}

pub unsafe extern "C" fn sift_r3_pin_granule_tids(
    rel: *mut c_void,
    pin_p: *mut c_void,
    g: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let pin = CPinPtr(pin_p.cast());
        // SAFETY: `pin_p` is valid; reads `part` and `gdir[g]`.
        let (part, gd) = unsafe { (pin.part().cast_const(), pin.gdir().add(g as usize)) };
        let mut lg = core::mem::MaybeUninit::<CLazyGranule>::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: opens lazy granule descriptor `g` via Rust `granule_part_ffi`.
            unsafe { sift_r3_lazy_granule_open_desc(rel, part, g, gd, lg.as_mut_ptr(), eb) }
        })?;
        // SAFETY: `sift_r3_lazy_granule_open_desc` initialized `lg`.
        let mut lg = unsafe { lg.assume_init() };
        let tid_chunk: c_int = 0;
        let mut bytes = 0u64;
        crate::guard::host_try(|eb| {
            // SAFETY: loads TID chunk 0 via Rust `granule_part_ffi`.
            unsafe { sift_r3_lazy_granule_load(rel, &mut lg, &tid_chunk, 1, &mut bytes, eb) }
        })?;
        let mut view =
            core::mem::MaybeUninit::<crate::f2d_storage_ffi::granule_abi::CGranuleView>::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: opens granule view over `lg.rec`.
            unsafe {
                sift_r3_gb_granule_open_part_try(
                    rel,
                    part,
                    lg.rec,
                    lg.gd.data_len,
                    &lg.gd,
                    view.as_mut_ptr(),
                    eb,
                )
            }
        })?;
        // SAFETY: `view` is initialized and `out` holds `lg.gd.nrows` writable `u64` entries.
        let view = unsafe { view.assume_init() };
        crate::guard::host_try(|eb| {
            // SAFETY: decodes all TIDs from `view` into `out`.
            unsafe { sift_rs_granule_tids_head(&view, c_int::from(lg.gd.nrows), out, eb) }
        })?;
        Ok(())
    })
}
