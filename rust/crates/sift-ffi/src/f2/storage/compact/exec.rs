//! FFI bridge for `sift-f2-compact::compact_exec` backing
//! `src/col/f2/compact/{adopt,par,compact}.c`.

use core::ffi::c_int;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::compact_exec::{FilterRowOutcome, classify_filter_row};

use crate::f2::storage::abi::base::{CDvXmaxEntry, CPendDelRec};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::common::invalid_err;
use crate::f2::storage::compact::xform_ops::pg_dup_array;
use crate::ffi_guard;
use crate::guard::opt_slice;

/// C-ABI mirror of `SiftCompactDeletes` (`adopt.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactDeletes {
    pub recs: *mut CPendDelRec,
    pub n: c_int,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftCompactResult` (`compact.h`, 120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCompactResult {
    pub new_gen: u64,
    pub rows_in: u64,
    pub rows_out: u64,
    pub dead_dropped: u64,
    pub aborted_dropped: u64,
    pub frozen: u64,
    pub stripped: u64,
    pub granules_copied: u64,
    pub granules_written: u64,
    pub bytes_out: u64,
    pub writer_bytes: u64,
    pub dict_cols_remapped: u64,
    pub dict_codes_remapped: u64,
    pub nparts_in: c_int,
    pub nparts_out: c_int,
    pub promoted: bool,
    pub _pad: [u8; 3],
    pub fail_reason: c_int,
}

/// C-ABI summary of `plan_write_outputs` (`compact.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CW14WritePlanOut {
    pub input_bytes: u64,
    pub total_rows: u64,
    pub dominant: c_int,
    pub max_level: u16,
    pub out_level: u16,
    pub all_l2: bool,
    pub mapped: bool,
    pub drop_dead: bool,
    pub any_dead: bool,
    pub any_unsettled: bool,
    pub defer_preagg: bool,
    pub _pad: [u8; 2],
}

/// Full C-ABI mirror of `SiftDvGran` (`src/col/f2/del/delvec.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDvGran {
    pub granule_id: u32,
    pub granule_rows: u16,
    pub _pad0: u16,
    pub ndead: c_int,
    pub _pad1: u32,
    pub rows: *mut u16,
    pub xmax: *mut CDvXmaxEntry,
    pub xid_max: u64,
}

/// Full C-ABI mirror of `SiftDv` (`src/col/f2/del/delvec.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDv {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub ngranules: u32,
    pub ndirty: c_int,
    pub stream_flags: u16,
    pub _pad0: [u8; 6],
    pub stream_xid_max: u64,
    pub gran: *mut CSiftDvGran,
}

const _: () = assert!(core::mem::size_of::<CSiftDvGran>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftDv>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftCompactDeletes>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftCompactResult>() == 120);

/* ---- 2. compact/par.c ---- */

/// Accumulates `r` into `to` (`res_add` in `par.c`).
///
/// # Safety
/// `to` and `r` must be non-null.
pub(crate) unsafe extern "C" fn sift_rs_par_res_add(
    to: *mut CSiftCompactResult,
    r: *const CSiftCompactResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if to.is_null() || r.is_null() {
            return Err(invalid_err("null par_res_add arg"));
        }
        // SAFETY: `to` and `r` non-null.
        let (dst, src) = unsafe { (&mut *to, &*r) };
        if dst.new_gen == 0 {
            dst.new_gen = src.new_gen;
        }
        for (d, s) in [
            (&mut dst.rows_in, src.rows_in),
            (&mut dst.rows_out, src.rows_out),
            (&mut dst.dead_dropped, src.dead_dropped),
            (&mut dst.aborted_dropped, src.aborted_dropped),
            (&mut dst.frozen, src.frozen),
            (&mut dst.granules_copied, src.granules_copied),
            (&mut dst.granules_written, src.granules_written),
            (&mut dst.bytes_out, src.bytes_out),
            (&mut dst.dict_cols_remapped, src.dict_cols_remapped),
            (&mut dst.dict_codes_remapped, src.dict_codes_remapped),
        ] {
            *d += s;
        }
        dst.stripped = dst.stripped.max(src.stripped);
        dst.writer_bytes = dst.writer_bytes.max(src.writer_bytes);
        Ok(())
    })
}

/* ---- 3. compact/compact.c ---- */

/// Classifies one row in `sift_compact_filter_row` (`compact.c`).
/// Returns packed bits: low 2 bits = outcome (0=keep, 1=freeze, 2=drop dead, 3=drop aborted),
/// bit 2 = mark_settled, bit 3 = strip_xid.
///
/// # Safety
/// Pure scalar computation.
pub unsafe extern "C" fn sift_rs_compact_filter_row_cls(
    keep_dead: bool,
    is_dead: bool,
    xmin: u32,
    xid_status: c_int,
) -> c_int {
    match classify_filter_row(keep_dead, is_dead, xmin, xid_status) {
        FilterRowOutcome::KeepAsIs => 0,
        FilterRowOutcome::KeepFreeze {
            mark_settled,
            strip_xid,
        } => 1 | (if mark_settled { 4 } else { 0 }) | (if strip_xid { 8 } else { 0 }),
        FilterRowOutcome::Drop { dead: true, .. } => 2,
        FilterRowOutcome::Drop { .. } => 3,
    }
}

/// Allocates a `CPartDesc` copy of all outputs across parallel slots (`slot_outputs` in `par.c`).
///
/// # Safety
/// `slots_base` holds `nshares` slots of stride `slot_stride`, with `nout` at `nout_off` and `out` at `out_off`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_par_collect_slot_outputs(
    slots_base: *const u8,
    slot_stride: usize,
    nout_off: usize,
    out_off: usize,
    nshares: u32,
    out_ptr: *mut *mut CSiftPartDesc,
    nout_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_ptr.is_null() || nout_out.is_null() {
            return Err(invalid_err("null collect_slot_outputs arg"));
        }
        let mut all: Vec<CSiftPartDesc> = Vec::new();
        for s in 0..(nshares as usize) {
            // SAFETY: `slots_base + s * slot_stride` is a valid `CompactSlot`.
            let slot_p = unsafe { slots_base.add(s * slot_stride) };
            // SAFETY: `nout_off` points to `uint32 nout`.
            let cnt = unsafe { *slot_p.add(nout_off).cast::<u32>() } as usize;
            if cnt > 0 {
                // SAFETY: `out_off` points to `CSiftPartDesc out[cnt]`.
                let parts = unsafe { opt_slice(slot_p.add(out_off).cast::<CSiftPartDesc>(), cnt) };
                all.extend_from_slice(parts);
            }
        }
        // SAFETY: allocates output array in PG MemoryContext and writes out params.
        unsafe {
            *out_ptr = pg_dup_array(&all)?;
            *nout_out = all.len() as c_int;
        }
        Ok(())
    })
}
