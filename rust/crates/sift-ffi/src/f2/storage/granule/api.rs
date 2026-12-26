//! Direct C-ABI granule collector replacing `src/col/f2/granules.c`.

use crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_read;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{CSiftManifestRead, CSiftPart, CSiftPartitionEntry};

use crate::f2::storage::abi::consts::SEC_GRANULE_TSTRIDE;
use crate::f2::storage::abi::consts::SIFT_GDESC_ALL_FROZEN;
use crate::f2::storage::abi::consts::SIFT_GDESC_HAS_PREAGG;

/// One row emitted for `sift.col_granules(rel)`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColGranuleRow {
    pub part_id: i64,
    pub part_gen: i64,
    pub granule: i32,
    pub nrows: i32,
    pub dead_rows: i32,
    pub bytes: i32,
    pub all_frozen: bool,
    pub has_preagg: bool,
    pub has_tstride: bool,
    pub _pad0: u8,
    pub min_xid: u32,
    pub max_xid: u32,
}

unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    d: *const SiftPartDesc,
    part_id: u32,
) -> *mut CSiftPart {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, d.cast(), part_id).cast()
    }
}

#[inline]
unsafe fn sift_manifest_read_range(
    rel: *mut c_void,
    lo: *const c_void,
    hi: *const c_void,
) -> CSiftManifestRead {
    unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_range(
            rel,
            lo.cast(),
            hi.cast(),
        )
    }
}

#[inline]
unsafe fn sift_manifest_read_parts(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    nparts: *mut c_int,
) -> *mut SiftPartDesc {
    (unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_parts(
            rel, entry, nparts,
        )
    })
    .cast()
}

#[inline]
unsafe fn sift_part_granule_dir(rel: *mut c_void, part: *const CSiftPart) -> *mut CGranuleDesc {
    (unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_granule_dir(rel, part.cast()) }).cast()
}

/// Emits granule rows for one Format 2 part into `rsi` (`sift_f2_granules_emit_part`).
///
/// # Safety
/// `rel`, `d`, and `arg` (`ReturnSetInfo *`) must be valid.
pub(crate) unsafe fn sift_f2_granules_emit_part(
    rel: *mut c_void,
    part_id: u64,
    d: *const SiftPartDesc,
    arg: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals; reads part metadata and emits each granule row.
    unsafe {
        let desc = &*d;
        let part = sift_part_open_desc(rel, d, part_id as u32);
        let dir = sift_part_granule_dir(rel, part);
        let tstride = !sift_part_section(part.cast(), SEC_GRANULE_TSTRIDE).is_null();
        let ngranules = (*part).hdr.ngranules;
        let mut dv: *mut c_void = ptr::null_mut();
        if desc.dv_blk != INVALID_BLOCK_NUMBER {
            let rows = host_alloc_bytes((ngranules.max(1) as usize) * size_of::<u16>(), false)
                .cast::<u16>();
            for g in 0..ngranules as usize {
                *rows.add(g) = (*dir.add(g)).nrows;
            }
            dv = sift_dv_read(rel, d.cast(), part_id as u32, rows).cast();
        }
        for g in 0..ngranules {
            let gd = &*dir.add(g as usize);
            let dead = if dv.is_null() {
                0
            } else {
                let dg = sift_dv_granule(dv.cast(), g);
                if dg.is_null() { 0 } else { (*dg).ndead }
            };
            use crate::f2d_storage_ffi::f2_root_maint_ffi::maint_sql::{F2eField, emit_fields};
            let fs = [
                F2eField::i64(part_id as i64),
                F2eField::i64(desc.part_gen as i64),
                F2eField::i32(g as i32),
                F2eField::i32(i32::from(gd.nrows)),
                F2eField::i32(dead),
                F2eField::i32(gd.data_len as i32),
                F2eField::bool((gd.flags & SIFT_GDESC_ALL_FROZEN) != 0),
                F2eField::bool((gd.flags & SIFT_GDESC_HAS_PREAGG) != 0),
                F2eField::bool(tstride),
                F2eField::xid(gd.min_xid as u32),
                F2eField::xid(gd.max_xid as u32),
            ];
            let _ = emit_fields(ptr::null_mut(), arg, &fs);
        }
    }
}

/// Walks all manifest parts of a Format 2 relation and emits their granules (`sift_f2_granules_walk_manifest`).
///
/// # Safety
/// `rel` and `rsi` must be valid.
pub(crate) unsafe fn sift_f2_granules_walk_manifest(rel: *mut c_void, rsi: *mut c_void) {
    // SAFETY: zero live `Drop` locals; reads manifest partitions and parts.
    unsafe {
        let mr = sift_manifest_read_range(rel, ptr::null(), ptr::null());
        for i in 0..mr.n.max(0) as usize {
            let entry = mr.entries.add(i);
            let mut np: c_int = 0;
            let pd = sift_manifest_read_parts(rel, entry, &mut np);
            for p in 0..np.max(0) as usize {
                sift_f2_granules_emit_part(rel, (*entry).part_id, pd.add(p), rsi);
            }
        }
    }
}
