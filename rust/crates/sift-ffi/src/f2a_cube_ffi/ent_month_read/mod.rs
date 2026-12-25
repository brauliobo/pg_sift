//! Live Rust replacement for `src/col/f2/cube/ent_month_read.c`.
//!
//! Reader, streaming output builder (`EmOut`), binary search lookup, presence
//! checks, parallel range splitting, shard stitching, and k-way min-heap
//! streaming section merger for `SEC_SCOPE_ENTITY_MONTH`.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    EM_FENCE, EmKeyC, EmOutC, SIFT_EM_DM_WIDE_LEN, SIFT_ENT_MONTH_MAGIC, SIFT_SCOPE_MEAS_CAP,
    SIFT_SCOPE_NO_MONTH, SIFT_SLA_SKIP, SIFT_SMETA_ENTITY_MONTH, SiftEmDayMasksC, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeEntityMonthEntryC, SiftScopeEntityMonthHeaderC, SiftScopeMetaC,
    SiftScopePoolBudgetC, SiftScopeSectionC, SiftScopeShapeC, StringInfoDataC, sift_f2a_bytes_read,
    sift_f2a_bytes_view, sift_f2a_em_default_pool_limit, sift_f2a_merge_job_em_metas,
    sift_f2a_phase_visit_em_read, sift_f2a_scope_meta_fit, sift_f2a_scope_stream_range,
    sift_f2a_scope_write, sift_f2a_scope_write_pad, sift_f2a_scpool_append,
    sift_f2a_scpool_attach_budget, sift_f2a_scpool_close, sift_f2a_scpool_init,
    sift_f2a_scpool_stream_and_close, sift_f2a_write_len,
};
use crate::f2a_cube_ffi::cube::{
    sift_rs_f2a_scube_merge, sift_scope_shape_compatible, sift_scube_free,
};
use crate::f2a_cube_ffi::cubewire::{
    sift_rs_f2a_scube_read_bytes, sift_rs_f2a_scube_read_leaf_nn, sift_rs_f2a_scube_write,
};
use crate::f2a_cube_ffi::dirty::mm_zero;
use crate::f2a_cube_ffi::ent_month_day::{
    em_dm_wire_len_inner, sift_em_dm_decode, sift_em_dm_merge, sift_rs_f2a_em_dm_encode,
};
use crate::f2a_cube_ffi::ent_month_part::em_key_cmp;
use crate::f2a_cube_ffi::extrema::{mm_and, mm_any, mm_eq, mm_or, mm_set, mm_test};
use crate::f2a_cube_ffi::{palloc, pfree, set_err};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod cursor;
pub(crate) mod merge_sec;

pub use cursor::{
    sift_em_presence_done, sift_rs_f2a_em_read_cube_presence, sift_rs_f2a_scope_entity_month_cube,
    sift_rs_f2a_scope_entity_month_presence, sift_rs_f2a_scope_entity_months,
};
pub use merge_sec::{
    sift_rs_f2a_em_merge_filtered, sift_rs_f2a_em_merge_filtered_parts, sift_rs_f2a_em_merge_range,
    sift_rs_f2a_em_merge_range_budget, sift_rs_f2a_em_merge_sections, sift_rs_f2a_em_split,
    sift_rs_f2a_em_stitch,
};

const EM_SEC_BATCH: usize = 64;

#[inline]
fn mm_clear(m: &mut SiftMeasMaskC, bit: u32) {
    m.w[(bit / 64) as usize] &= !(1u64 << (bit % 64));
}

#[inline]
const fn bytes_fit(s: &SiftScopeSectionC, off: u64, len: u64) -> bool {
    off <= s.len && len <= s.len - off
}

/// FFI entrypoint for `sift_em_out_init_budget`.
///
/// # Safety
/// `eo` and `out` must be valid; `budget` may be null.
pub unsafe extern "C" fn sift_rs_f2a_em_out_init_budget(
    eo: *mut EmOutC,
    out: *mut c_void,
    mut pool_limit: u64,
    budget: *mut SiftScopePoolBudgetC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if pool_limit == 0 {
        // SAFETY: reads PG-computed default inline pool limit.
        pool_limit = unsafe { sift_f2a_em_default_pool_limit() };
    }
    // SAFETY: zeroes `eo` and initializes basic fields.
    let eor = unsafe {
        ptr::write_bytes(eo, 0, 1);
        &mut *eo
    };
    eor.out = out;
    // SAFETY: reads `out->len`.
    eor.base = unsafe { sift_f2a_write_len(out) };
    // SAFETY: reads current PG memory context.
    let mcxt = unsafe { sift_host_current_mcxt() };
    // SAFETY: initializes `entries_pool`.
    crate::try_status!(unsafe {
        sift_f2a_scpool_init(
            eor.entries_pool.as_mut_ptr().cast::<c_void>(),
            mcxt,
            pool_limit,
            err,
        )
    });
    // SAFETY: initializes `fences_pool`.
    let st = unsafe {
        sift_f2a_scpool_init(
            eor.fences_pool.as_mut_ptr().cast::<c_void>(),
            mcxt,
            pool_limit,
            err,
        )
    };
    if !st.is_ok() {
        let mut eb_c = SiftErrBuf::zeroed();
        // SAFETY: closes already-opened `entries_pool`.
        let _ = unsafe {
            sift_f2a_scpool_close(
                eor.entries_pool.as_mut_ptr().cast::<c_void>(),
                false,
                &mut eb_c,
            )
        };
        return st;
    }
    if !budget.is_null() {
        // SAFETY: attaches shared budget to both pools.
        unsafe {
            sift_f2a_scpool_attach_budget(
                eor.entries_pool.as_mut_ptr().cast::<c_void>(),
                budget.cast::<c_void>(),
            );
            sift_f2a_scpool_attach_budget(
                eor.fences_pool.as_mut_ptr().cast::<c_void>(),
                budget.cast::<c_void>(),
            );
        }
    }
    eor.pools_open = true;
    // SAFETY: initializes `StringInfoData` buffer (1024 bytes, NUL-terminated).
    let buf = unsafe { palloc(1024, false) }.cast::<c_char>();
    if !buf.is_null() {
        // SAFETY: `buf` is valid for 1024 bytes.
        unsafe { *buf = 0 };
    }
    eor.scratch = StringInfoDataC {
        data: buf,
        len: 0,
        maxlen: 1024,
        cursor: 0,
    };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_out_init`.
///
/// # Safety
/// `eo` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_out_init(
    eo: *mut EmOutC,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_f2a_em_out_init_budget`.
    unsafe { sift_rs_f2a_em_out_init_budget(eo, out, 0, ptr::null_mut(), err) }
}

/// FFI entrypoint for `sift_em_out_free`.
///
/// # Safety
/// `eo` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_out_free(
    eo: *mut EmOutC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `eo` is valid.
    let eor = unsafe { &mut *eo };
    // SAFETY: frees scratch and `part_ids`.
    unsafe {
        pfree(eor.scratch.data.cast::<c_void>());
        pfree(eor.part_ids.cast::<c_void>());
    }
    eor.scratch = StringInfoDataC::default();
    eor.part_ids = ptr::null_mut();
    eor.npart_ids = 0;
    eor.cap_part_ids = 0;
    if eor.pools_open {
        eor.pools_open = false;
        // SAFETY: closes both pools.
        let st1 = unsafe {
            sift_f2a_scpool_close(eor.entries_pool.as_mut_ptr().cast::<c_void>(), false, err)
        };
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: closes second pool even if first failed.
        let st2 = unsafe {
            sift_f2a_scpool_close(
                eor.fences_pool.as_mut_ptr().cast::<c_void>(),
                false,
                if st1.is_ok() { err } else { &mut eb2 },
            )
        };
        crate::try_status!(st1);
        return st2;
    }
    SiftStatus::Ok
}

unsafe fn em_out_part_slot(eo: &mut EmOutC, part_id: u64) -> u32 {
    if part_id == 0 {
        return 0;
    }
    if eo.npart_ids > 0 {
        // SAFETY: `eo.npart_ids - 1 < eo.cap_part_ids`.
        if unsafe { *eo.part_ids.add((eo.npart_ids - 1) as usize) } == part_id {
            return eo.npart_ids;
        }
    }
    for i in 0..eo.npart_ids {
        // SAFETY: `i < eo.npart_ids`.
        if unsafe { *eo.part_ids.add(i as usize) } == part_id {
            return i + 1;
        }
    }
    // SAFETY: appends `part_id` to `eo.part_ids`.
    unsafe {
        crate::f2a_cube_ffi::pg_vec_push(
            &mut eo.part_ids,
            &mut eo.npart_ids,
            &mut eo.cap_part_ids,
            16,
            part_id,
        );
    }
    eo.npart_ids
}

/// FFI entrypoint for `sift_em_out_push`.
///
/// # Safety
/// `eo` and `k` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_out_push(
    eo: *mut EmOutC,
    k: *const EmKeyC,
    cube_off: u64,
    cube_len: u32,
    day_mask_len: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `eo` and `k` are valid.
    let (eor, kr) = unsafe { (&mut *eo, &*k) };
    // SAFETY: registers/looks up partition slot.
    let part_slot = unsafe { em_out_part_slot(eor, kr.part_id) };
    let e = SiftScopeEntityMonthEntryC {
        entity_id: kr.entity_id,
        month_id: kr.month_id,
        cube_len,
        cube_off,
        is_excl: kr.is_excl,
        day_mask_len,
        pad: [0; 2],
        part_slot,
    };
    if (eor.n % EM_FENCE) == 0 {
        // SAFETY: appends fence entity_id.
        crate::try_status!(unsafe {
            sift_f2a_scpool_append(
                eor.fences_pool.as_mut_ptr().cast::<c_void>(),
                ptr::from_ref(&kr.entity_id).cast::<c_void>(),
                size_of::<i64>() as u64,
                err,
            )
        });
        eor.nfences += 1;
    }
    // SAFETY: appends entry to `entries_pool`.
    crate::try_status!(unsafe {
        sift_f2a_scpool_append(
            eor.entries_pool.as_mut_ptr().cast::<c_void>(),
            ptr::from_ref(&e).cast::<c_void>(),
            size_of::<SiftScopeEntityMonthEntryC>() as u64,
            err,
        )
    });
    eor.n += 1;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_out_emit_cube`.
///
/// # Safety
/// `eo`, `k`, and `cube` must be valid; `dm` may be null.
pub unsafe extern "C" fn sift_rs_f2a_em_out_emit_cube(
    eo: *mut EmOutC,
    k: *const EmKeyC,
    cube: *const SiftScopeCubeAccC,
    dm: *const SiftEmDayMasksC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `eo` and `cube` are valid.
    let (eor, cr) = unsafe { (&mut *eo, &*cube) };
    // SAFETY: reads `eor.out->len`.
    let off = unsafe { sift_f2a_write_len(eor.out) } - eor.base;
    eor.scratch.len = 0;
    eor.scratch.cursor = 0;
    if !eor.scratch.data.is_null() {
        // SAFETY: NUL-terminates scratch string.
        unsafe { *eor.scratch.data = 0 };
    }
    // SAFETY: encodes cube into `eor.scratch`.
    crate::try_status!(unsafe {
        sift_rs_f2a_scube_write(ptr::from_mut(&mut eor.scratch).cast::<c_void>(), cube, err)
    });
    let clen = eor.scratch.len as u32;
    let mut dmlen = 0u8;
    if !dm.is_null() {
        // SAFETY: encodes day masks into `eor.scratch`.
        crate::try_status!(unsafe {
            sift_rs_f2a_em_dm_encode(
                dm,
                u32::from(cr.shape.nmeas),
                ptr::from_mut(&mut eor.scratch).cast::<c_void>(),
                &mut dmlen,
                err,
            )
        });
    }
    // SAFETY: writes serialized cube + day masks to `eor.out`.
    crate::try_status!(unsafe {
        sift_f2a_scope_write(
            eor.out,
            eor.scratch.data.cast::<c_void>(),
            eor.scratch.len as u64,
            err,
        )
    });
    // SAFETY: pushes directory entry.
    unsafe { sift_rs_f2a_em_out_push(eo, k, off, clen, dmlen, err) }
}

/// FFI entrypoint for `sift_em_out_finish`.
///
/// # Safety
/// `eo` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_out_finish(
    eo: *mut EmOutC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `eo` is valid.
    let eor = unsafe { &mut *eo };
    // SAFETY: pads output to 8 bytes.
    crate::try_status!(unsafe { sift_f2a_scope_write_pad(eor.out, err) });
    let stream_and_close = |pool: *mut c_void| -> Result<u64, SiftStatus> {
        // SAFETY: reads `eor.out->len` and streams/closes `pool`.
        let off = unsafe { sift_f2a_write_len(eor.out) } - eor.base;
        // SAFETY: streams and closes `pool`.
        let st = unsafe { sift_f2a_scpool_stream_and_close(eor.out, pool, err) };
        if st.is_ok() { Ok(off) } else { Err(st) }
    };
    let fences_off = match stream_and_close(eor.fences_pool.as_mut_ptr().cast::<c_void>()) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let entries_off = match stream_and_close(eor.entries_pool.as_mut_ptr().cast::<c_void>()) {
        Ok(v) => v,
        Err(st) => return st,
    };
    eor.pools_open = false;
    if eor.npart_ids > 0 {
        // SAFETY: writes partition id table.
        crate::try_status!(unsafe {
            sift_f2a_scope_write(
                eor.out,
                eor.part_ids.cast::<c_void>(),
                u64::from(eor.npart_ids) * (size_of::<u64>() as u64),
                err,
            )
        });
    }
    let hdr = SiftScopeEntityMonthHeaderC {
        magic: SIFT_ENT_MONTH_MAGIC,
        nentries: eor.n,
        nfences: eor.nfences,
        npart_ids: eor.npart_ids,
        fences_off,
        entries_off,
        cubes_off: 0,
    };
    // SAFETY: writes footer header.
    unsafe { crate::f2a_cube_ffi::write_pod_st(eor.out, &hdr, err) }
}

/// FFI entrypoint for `sift_em_open_sec_hdr`.
///
/// # Safety
/// `sec`, `hdr`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_open_sec_hdr(
    sec: *const SiftScopeSectionC,
    hdr: *mut SiftScopeEntityMonthHeaderC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sec`, `hdr`, `ok_out` are valid.
    let (sr, hr) = unsafe {
        *ok_out = false;
        (&*sec, &mut *hdr)
    };
    let hsz = size_of::<SiftScopeEntityMonthHeaderC>() as u64;
    if sr.len < hsz {
        return SiftStatus::Ok;
    }
    let body_end = sr.len - hsz;
    // SAFETY: reads footer header.
    crate::try_status!(unsafe {
        sift_f2a_bytes_read(
            sec.cast::<c_void>(),
            body_end,
            hsz,
            hdr.cast::<c_void>(),
            err,
        )
    });
    let ent_bytes = u64::from(hr.nentries) * (size_of::<SiftScopeEntityMonthEntryC>() as u64);
    let ok = hr.magic == SIFT_ENT_MONTH_MAGIC
        && hr.nfences == hr.nentries.div_ceil(EM_FENCE)
        && hr.cubes_off <= body_end
        && hr.fences_off <= body_end
        && hr.entries_off <= body_end
        && u64::from(hr.nfences) * (size_of::<i64>() as u64) <= body_end - hr.fences_off
        && ent_bytes <= body_end - hr.entries_off
        && u64::from(hr.npart_ids) * (size_of::<u64>() as u64)
            <= body_end - hr.entries_off - ent_bytes;
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_has_parts`.
///
/// # Safety
/// `sec` and `has_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_has_parts(
    sec: *const SiftScopeSectionC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hdr = SiftScopeEntityMonthHeaderC::default();
    let mut ok = false;
    // SAFETY: reads section header.
    crate::try_status!(unsafe { sift_rs_f2a_em_open_sec_hdr(sec, &mut hdr, &mut ok, err) });
    // SAFETY: `has_out` is valid.
    unsafe { *has_out = ok && hdr.npart_ids > 0 };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_has_unowned`.
///
/// # Safety
/// `sec` and `has_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_has_unowned(
    sec: *const SiftScopeSectionC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `has_out` is valid.
    unsafe { *has_out = false };
    let mut hdr = SiftScopeEntityMonthHeaderC::default();
    let mut ok = false;
    // SAFETY: reads section header.
    let st = unsafe { sift_rs_f2a_em_open_sec_hdr(sec, &mut hdr, &mut ok, err) };
    if !st.is_ok() || !ok || hdr.npart_ids == 0 {
        return st;
    }
    let mut buf = [SiftScopeEntityMonthEntryC::default(); 64];
    let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
    for pos in 0..hdr.nentries {
        let off = (pos as usize) % buf.len();
        if off == 0 {
            let take = (buf.len() as u32).min(hdr.nentries - pos);
            // SAFETY: reads batch of entries.
            crate::try_status!(unsafe {
                sift_f2a_bytes_read(
                    sec.cast::<c_void>(),
                    hdr.entries_off + u64::from(pos) * esz,
                    u64::from(take) * esz,
                    buf.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            });
        }
        if buf[off].part_slot == 0 {
            // SAFETY: `has_out` is valid.
            unsafe { *has_out = true };
            return SiftStatus::Ok;
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_nentries`.
///
/// # Safety
/// `sec` and `n_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_nentries(
    sec: *const SiftScopeSectionC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hdr = SiftScopeEntityMonthHeaderC::default();
    let mut ok = false;
    // SAFETY: reads section header.
    crate::try_status!(unsafe { sift_rs_f2a_em_open_sec_hdr(sec, &mut hdr, &mut ok, err) });
    // SAFETY: `n_out` is valid.
    unsafe { *n_out = if ok { hdr.nentries } else { 0 } };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_find_entity`.
///
/// # Safety
/// `sec`, `hdr`, and `pos_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_find_entity(
    sec: *const SiftScopeSectionC,
    hdr: *const SiftScopeEntityMonthHeaderC,
    entity_id: i64,
    pos_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `hdr` and `pos_out` are valid.
    let hr = unsafe {
        *pos_out = 0;
        &*hdr
    };
    if hr.nentries == 0 {
        return SiftStatus::Ok;
    }
    let mut lo = 0u32;
    let mut hi = hr.nfences;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut fv = 0i64;
        // SAFETY: reads fence entry `mid`.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                sec.cast::<c_void>(),
                hr.fences_off + u64::from(mid) * 8,
                8,
                ptr::from_mut(&mut fv).cast::<c_void>(),
                err,
            )
        });
        if fv < entity_id {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let f = if lo == 0 { 0 } else { lo - 1 };
    lo = f * EM_FENCE;
    hi = hr.nentries.min(lo + EM_FENCE);
    let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads `SiftScopeEntityMonthEntryC` from section.
        let e: SiftScopeEntityMonthEntryC = match unsafe {
            crate::f2a_cube_ffi::read_pod(
                sec.cast::<c_void>(),
                hr.entries_off + u64::from(mid) * esz,
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if e.entity_id < entity_id {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    // SAFETY: `pos_out` is valid.
    unsafe { *pos_out = lo };
    SiftStatus::Ok
}

unsafe fn em_merge_cube(
    acc: *mut SiftScopeCubeAccC,
    c: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks shape compatibility.
    let compat = unsafe { sift_scope_shape_compatible(&(*acc).shape, &(*c).shape) };
    if !compat {
        // SAFETY: frees temporary cube before returning error.
        unsafe { sift_scube_free(c) };
        return set_err(
            err,
            SiftStatus::ErrCorruptOtherData,
            "corrupt scope object: the cubes of an entity and month differ in shape",
        );
    }
    // SAFETY: merges `c` into `acc` and frees `c`.
    let st = unsafe { sift_rs_f2a_scube_merge(acc, c, ptr::null(), err) };
    // SAFETY: frees `c`.
    unsafe { sift_scube_free(c) };
    st
}
