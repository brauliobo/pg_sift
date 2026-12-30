use crate::f2::storage::abi::base::{CDvXmaxEntry, CPendDelRec};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::common::invalid_err;
use crate::f2::storage::compact::xform::ops::pg_dup_array;
use crate::guard::opt_slice;
use core::ffi::c_int;
use sift_f2_compact::compact_exec::{FilterRowOutcome, classify_filter_row};
/// C-ABI mirror of `SiftCompactDeletes` (`adopt.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactDeletes {
    pub recs: *mut CPendDelRec,
    pub n: c_int,
    pub _pad: u32,
}
sift_pg_base::from_zeros!(CSiftCompactDeletes);
pub use sift_pg_table::types::CSiftCompactResult;
/// Full C-ABI mirror of `SiftDvGran` (`src/col/f2/f2.h`, 40 bytes).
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
/// Full C-ABI mirror of `SiftDv` (`src/col/f2/f2.h`, 48 bytes).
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
/* ---- 2. compact/par.c ---- */
pub(crate) unsafe fn sift_rs_par_res_add(
    to: *mut CSiftCompactResult,
    r: *const CSiftCompactResult,
) -> Result<(), sift_host::SiftError> {
    if to.is_null() || r.is_null() {
        return Err(invalid_err("null par_res_add arg"));
    }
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
}
/* ---- 3. compact/compact.c ---- */
pub fn sift_rs_compact_filter_row_cls(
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
pub(crate) unsafe fn sift_rs_par_collect_slot_outputs(
    slots_base: *const u8,
    slot_stride: usize,
    nout_off: usize,
    out_off: usize,
    nshares: u32,
    out_ptr: &mut *mut CSiftPartDesc,
    nout_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if nout_out.is_null() {
            return Err(invalid_err("null collect_slot_outputs arg"));
        }
        let mut all: Vec<CSiftPartDesc> = Vec::new();
        for s in 0..(nshares as usize) {
            let slot_p = slots_base.add(s * slot_stride);
            let cnt = (slot_p.add(nout_off).cast::<u32>().read_unaligned()) as usize;
            if cnt > 0 {
                let raw = opt_slice(
                    slot_p.add(out_off),
                    cnt.saturating_mul(size_of::<CSiftPartDesc>()),
                );
                for chunk in raw.chunks_exact(size_of::<CSiftPartDesc>()) {
                    all.push(chunk.as_ptr().cast::<CSiftPartDesc>().read_unaligned());
                }
            }
        }
        *out_ptr = pg_dup_array(&all)?;
        *nout_out = all.len() as i32;
        Ok(())
    }
}
