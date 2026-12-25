//! Live C-ABI cutover replacing `src/col/f2/vac_sparse.c`.
//!
//! Global sparse VACUUM dead-TID discovery, binary range search, column-delta
//! remap checking, granule bloom filtering, and hash-bucket ordered
//! `SEC_TID_HASH` batch probing.

use crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_cd_remap_granule_in_dirty;
use crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_cd_remap_part_cursor_init;
use crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_cd_remap_supersedes;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;

use super::col_delta_idx::{CSiftCdRemapCursor, CSiftCdRemapMap};
use super::{
    INVALID_BLOCK_NUMBER, corrupt_err, err_from_buf, r3_alloc, r3_realloc, sift_fmix64,
    sift_r3_current_mcxt, sift_r3_pfree, sift_tid_block_bit,
};

const SIFT_SPARSE_VACUUM_BLOCKS: usize = 250_000;
const SIFT_SPARSE_DIRTY_SHARE: usize = 16;
const SIFT_SPARSE_HASH_BATCH: usize = 16_384;
const SIFT_SPARSE_SLOT_WINDOW: usize = 16 << 20;
const SIFT_SPARSE_DENSITY_WARMUP: usize = 32;
const SIFT_TID_HASH_VER_V3: u16 = 3;
const SIFT_SEC_FLAG_INLINE: u32 = 1 << 1;
const MAX_ALLOC_SIZE: usize = 0x3FFF_FFFF;

static SPARSE_REMAP_CHECKS: AtomicU64 = AtomicU64::new(0);
static SPARSE_REMAP_DV_READS: AtomicU64 = AtomicU64::new(0);

pub use sift_abi::ffi::CSiftTidIndexEntry;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftByteRange {
    pub off: u64,
    pub len: u32,
    pub dst_off: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidHashHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub log2_buckets: u32,
    pub nrows: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftTidHashSlotV2 {
    row_idx: u32,
    fp16: u16,
    granule_id: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftTidHashSlotV3 {
    row_idx: u32,
    granule_id: u32,
    fp16: u16,
    pad: u16,
}

pub use sift_abi::ffi::CSiftGranuleDesc;
const _: () = assert!(size_of::<CSiftTidIndexEntry>() == 24);
const _: () = assert!(size_of::<CSiftByteRange>() == 16);
const _: () = assert!(size_of::<CSiftTidHashHdr>() == 16);
const _: () = assert!(size_of::<CSiftGranuleDesc>() == 64);

unsafe fn sift_r3_vac_vm_info(vm: *const c_void, out_all_dirty: *mut bool, out_nheap: *mut u32) {
    let ds = unsafe { &*vm.cast::<crate::r3_f2_pc_ffi::vacuum_vm::CVmDirtySet>() };
    unsafe { (*out_all_dirty, *out_nheap) = (ds.all_dirty, ds.nheap_blocks) };
}

unsafe fn sift_r3_vac_maint_budget(div: c_int) -> usize {
    crate::r3_core_ffi::memtrack::sift_mem_budget_bytes(2, div, 1)
}

unsafe fn sift_r3_vac_vm_dirty_collect_try(
    vm: *const c_void,
    lo: u32,
    hi: u32,
    out_blks: *mut u32,
    max_blks: c_int,
    out_n: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let n = unsafe {
        crate::r3_f2_pc_ffi::vacuum_vm::sift_vm_dirty_collect(vm.cast(), lo, hi, out_blks, max_blks)
    };
    unsafe { *out_n = n };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn sift_r3_vac_open_part_masks_try(
    rel: *mut c_void,
    e: *const c_void,
    d: *const c_void,
    part_p: *mut *mut c_void,
    dir_p: *mut *mut CSiftGranuleDesc,
    masks_p: *mut *const c_void,
    out_ngranules: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftPartitionEntry};
    use crate::r3_f2_gp_ffi::delvec_ffi::sift_r3_dv_read_masks;
    use crate::r3_f2_gp_ffi::f2_part_ffi::sift_r3_part_open_desc;
    use crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_granule_dir;
    unsafe {
        if (*part_p).is_null() {
            let pid = (*e.cast::<CSiftPartitionEntry>()).part_id as u32;
            let st = sift_r3_part_open_desc(rel, d.cast(), pid, part_p, err);
            if st != SiftStatus::Ok {
                return st;
            }
            let mut gdir = ptr::null_mut();
            let st = sift_r3_part_granule_dir(rel, (*part_p).cast_const(), &mut gdir, err);
            if st != SiftStatus::Ok {
                return st;
            }
            *dir_p = gdir.cast();
        }
        let ng = (*(*part_p).cast::<CSiftPart>()).hdr.ngranules;
        let mut masks = ptr::null_mut();
        let st = sift_r3_dv_read_masks(rel, d.cast(), (*dir_p).cast(), ng, &mut masks, err);
        if st != SiftStatus::Ok {
            return st;
        }
        (*masks_p, *out_ngranules) = (masks.cast(), ng);
    }
    SiftStatus::Ok
}

unsafe fn sift_r3_vac_part_ngranules(part: *const c_void) -> u32 {
    unsafe {
        (*part.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>())
            .hdr
            .ngranules
    }
}

unsafe fn sift_r3_vac_dv_mask_has(masks: *const c_void, granule_id: u32, row: u16) -> bool {
    if masks.is_null() {
        return false;
    }
    let m = unsafe {
        &*masks
            .cast::<crate::r3_f2_gp_ffi::delvec_ffi::CDvMask>()
            .add(granule_id as usize)
    };
    !m.bits.is_null() && (unsafe { *m.bits.add((row >> 6) as usize) } & (1u64 << (row & 63))) != 0
}

unsafe fn sift_r3_vac_part_desc_info(d: *const c_void, pg: *mut u64, dv: *mut u32, nr: *mut u64) {
    let desc = unsafe { &*d.cast::<crate::f2d_storage_ffi::abi::CPartDesc>() };
    unsafe { (*pg, *dv, *nr) = (desc.part_gen, desc.dv_blk, desc.nrows) };
}

#[allow(clippy::too_many_arguments)]
unsafe fn sift_r3_vac_tid_hash_setup_try(
    rel: *mut c_void,
    part: *const c_void,
    nrows: u64,
    out_se_off: *mut u64,
    out_se_flags: *mut u32,
    out_inline_payload: *mut *const u8,
    out_hdr: *mut CSiftTidHashHdr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let se = crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section(part, 0x0103);
        let p = &*part.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>();
        (*out_se_off, *out_se_flags, *out_inline_payload) =
            ((*se).off, u32::from((*se).flags), p.inline_payload.cast());
        crate::f2d_storage_ffi::tid_ffi::sift_rs_tid_hash_read_header(
            rel,
            part,
            se.cast(),
            nrows,
            out_hdr.cast(),
            err,
        )
    }
}

unsafe fn sift_r3_vac_part_read_ranges_try(
    rel: *mut c_void,
    part: *const c_void,
    ranges: *const CSiftByteRange,
    n: c_int,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_ranges(
            rel,
            part,
            ranges.cast(),
            n,
            dst.cast(),
            1,
            err,
        )
    }
}

unsafe fn sift_r3_vac_part_read_tids_try(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CSiftGranuleDesc,
    g: u32,
    out_tids: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_part_ffi::read_tids::sift_r3_part_read_tids(
            rel,
            part,
            dir.cast(),
            g,
            out_tids,
            err,
        )
    }
}

use crate::f2d_storage_ffi::stor_pg::{sift_r3_vac_record_tid_try, sift_r3_vac_scan_block_cb_try};

#[inline]
const fn sparse_too_dense(ndead: usize, scanned: usize, ndirty: usize, max_dead: usize) -> bool {
    scanned >= SIFT_SPARSE_DENSITY_WARMUP
        && (ndead as u128) * (ndirty as u128) > (max_dead as u128) * (scanned as u128)
}

#[inline]
fn tid_hash_bucket(tid: u64, log2_buckets: u32) -> u32 {
    (sift_fmix64(tid) >> (64 - log2_buckets)) as u32
}

#[inline]
fn tid_hash_fp(tid: u64) -> u16 {
    (sift_fmix64(tid) & 0xFFFF) as u16
}

/// Direct C-ABI export replacing `sift_vac_sparse_range`.
///
/// # Safety
/// `tids` must be valid for `ntids` when `ntids > 0`; `from` and `to` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_sparse_range(
    tids: *const u64,
    ntids: c_int,
    lo: u64,
    hi: u64,
    from: *mut c_int,
    to: *mut c_int,
) {
    let s = if ntids <= 0 || tids.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
        unsafe { slice::from_raw_parts(tids, ntids as usize) }
    };
    let a = s.partition_point(|&v| v < lo);
    let b = a + s[a..].partition_point(|&v| v <= hi);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *from = a as c_int;
        *to = b as c_int;
    }
}

/// Direct C-ABI export replacing `sift_vac_sparse_granule_hits`.
///
/// # Safety
/// Pointers must be valid or null as allowed by C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_sparse_granule_hits(
    rm: *const CSiftCdRemapMap,
    vm: *const c_void,
    d: *const c_void,
    t: *const CSiftTidIndexEntry,
    g: u32,
    part_tids: *const u64,
    npart_tids: c_int,
) -> bool {
    if t.is_null() {
        return true;
    }
    let mut part_gen = 0u64;
    let mut dv_blk = 0u32;
    let mut nrows = 0u64;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_vac_part_desc_info(d, &mut part_gen, &mut dv_blk, &mut nrows) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !rm.is_null() && unsafe { sift_cd_remap_granule_in_dirty(rm, part_gen, g, vm) } {
        return true;
    }
    if npart_tids <= 0 {
        return false;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let tidx = unsafe { &*t };
    let mut from = 0;
    let mut to = 0;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_vac_sparse_range(
            part_tids,
            npart_tids,
            tidx.tid_min,
            tidx.tid_max,
            &mut from,
            &mut to,
        )
    };
    for k in from as usize..to as usize {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if (tidx.blk_bloom & sift_tid_block_bit(unsafe { *part_tids.add(k) })) != 0 {
            return true;
        }
    }
    false
}

/// FFI entrypoint for `sift_vac_sparse_collect`.
///
/// # Safety
/// All pointers must be valid; `err` valid or null.
/// Direct C-ABI entrypoint replacing `sift_vac_sparse_collect`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_vac_sparse_collect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_sparse_collect(
    vm: *const c_void,
    callback: *const c_void,
    callback_state: *mut c_void,
    out_tids: *mut *mut u64,
    out_ntids: *mut c_int,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(ptr::null_mut(), false, |ok, eb| {
            sift_rs_vac_sparse_collect(vm, callback, callback_state, out_tids, out_ntids, ok, eb)
        })
    }
}

pub(crate) unsafe fn sift_rs_vac_sparse_collect(
    vm: *const c_void,
    callback: *const c_void,
    callback_state: *mut c_void,
    out_tids: *mut *mut u64,
    out_ntids: *mut c_int,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *out_tids = ptr::null_mut();
            *out_ntids = 0;
            *out_ok = false;
        }
        let mut all_dirty = false;
        let mut nheap = 0u32;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_vac_vm_info(vm, &mut all_dirty, &mut nheap) };
        if all_dirty || nheap == 0 {
            return Ok(());
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let dirty_budget = unsafe { sift_r3_vac_maint_budget(8) };
        let max_dirty = SIFT_SPARSE_VACUUM_BLOCKS.min(
            ((nheap as usize) / SIFT_SPARSE_DIRTY_SHARE)
                .min((dirty_budget / size_of::<u32>()).max(64)),
        );
        let mut dirty_blks = vec![0u32; max_dirty.max(1)];
        let mut ndirty_i: c_int = 0;
        let mut eb = SiftErrBuf::default();
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_vac_vm_dirty_collect_try(
                    vm,
                    0,
                    nheap - 1,
                    dirty_blks.as_mut_ptr(),
                    max_dirty as c_int,
                    &mut ndirty_i,
                    eb,
                )
            }
        })?;
        if ndirty_i < 0 {
            return Ok(());
        }
        if ndirty_i == 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = true };
            return Ok(());
        }
        let ndirty = ndirty_i as usize;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let dead_budget = unsafe { sift_r3_vac_maint_budget(4) };
        let max_dead = (dead_budget / size_of::<u64>())
            .min(MAX_ALLOC_SIZE / size_of::<u64>())
            .max(64);
        let mut cap = (ndirty * 4).max(64).min(max_dead);
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cx = unsafe { sift_r3_current_mcxt() };
        let mut dead_tids: *mut u64 =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { r3_alloc(cx, cap * size_of::<u64>(), false, false)?.cast() };
        let mut ndead = 0usize;
        let mut ok = true;
        let mut blk_buf = [0u64; 512];
        for (b, &blk) in dirty_blks[..ndirty].iter().enumerate() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let ist = unsafe { sift_host_check_interrupts(&mut eb) };
            if ist != SiftStatus::Ok {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_pfree(dead_tids.cast()) };
                return Err(err_from_buf(ist, &eb));
            }
            if sparse_too_dense(ndead, b, ndirty, max_dead) {
                ok = false;
                break;
            }
            let mut nblk_dead: c_int = 0;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st2 = unsafe {
                sift_r3_vac_scan_block_cb_try(
                    callback,
                    callback_state,
                    blk,
                    blk_buf.as_mut_ptr(),
                    blk_buf.len() as c_int,
                    &mut nblk_dead,
                    &mut eb,
                )
            };
            if st2 != SiftStatus::Ok {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_pfree(dead_tids.cast()) };
                return Err(err_from_buf(st2, &eb));
            }
            for &tid in &blk_buf[..nblk_dead as usize] {
                if ndead == cap {
                    if cap >= max_dead {
                        ok = false;
                        break;
                    }
                    cap = (cap * 2).min(max_dead);
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    dead_tids = match unsafe {
                        r3_realloc(dead_tids.cast(), cap * size_of::<u64>(), false)
                    } {
                        Ok(p) => p.cast(),
                        Err(e) => {
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            unsafe { sift_r3_pfree(dead_tids.cast()) };
                            return Err(e);
                        }
                    };
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *dead_tids.add(ndead) = tid };
                ndead += 1;
            }
            if !ok {
                break;
            }
        }
        if !ok {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_pfree(dead_tids.cast()) };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *out_tids = dead_tids;
            *out_ntids = ndead as c_int;
            *out_ok = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_vac_sparse_remaps`.
///
/// # Safety
/// All pointers must be valid or null as allowed; `err` valid or null.
/// Direct C-ABI entrypoint replacing `sift_vac_sparse_remaps`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_vac_sparse_remaps`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_sparse_remaps(
    rel: *mut c_void,
    e: *const c_void,
    d: *const c_void,
    rm: *const CSiftCdRemapMap,
    sparse_tids: *const u64,
    sparse_ntids: c_int,
    part_p: *mut *mut c_void,
    dir_p: *mut *mut CSiftGranuleDesc,
    masks_p: *mut *const c_void,
    record: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
            sift_rs_vac_sparse_remaps(
                rel,
                e,
                d,
                rm,
                sparse_tids,
                sparse_ntids,
                part_p,
                dir_p,
                masks_p,
                record,
                arg,
                eb,
            )
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vac_sparse_remaps(
    rel: *mut c_void,
    e: *const c_void,
    d: *const c_void,
    rm: *const CSiftCdRemapMap,
    sparse_tids: *const u64,
    sparse_ntids: c_int,
    part_p: *mut *mut c_void,
    dir_p: *mut *mut CSiftGranuleDesc,
    masks_p: *mut *const c_void,
    record: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if rm.is_null() || sparse_ntids <= 0 {
            return Ok(());
        }
        let mut part_gen = 0u64;
        let mut dv_blk = INVALID_BLOCK_NUMBER;
        let mut nrows = 0u64;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_vac_part_desc_info(d, &mut part_gen, &mut dv_blk, &mut nrows) };
        let mut cur = CSiftCdRemapCursor {
            rm: ptr::null(),
            pos: 0,
            end: 0,
        };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_cd_remap_part_cursor_init(&mut cur, rm, part_gen) };
        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
        let tids_slice = unsafe { slice::from_raw_parts(sparse_tids, sparse_ntids as usize) };
        for i in cur.pos as usize..cur.end as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let m = unsafe { &*(*rm).slot.add(i) };
            SPARSE_REMAP_CHECKS.fetch_add(1, Ordering::Relaxed);
            if tids_slice.binary_search(&m.new_tid).is_err() {
                continue;
            }
            if dv_blk != INVALID_BLOCK_NUMBER {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let ngranules = if unsafe { (*masks_p).is_null() } {
                    let mut ng = 0u32;
                    crate::guard::host_try(|eb| {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe {
                            sift_r3_vac_open_part_masks_try(
                                rel, e, d, part_p, dir_p, masks_p, &mut ng, eb,
                            )
                        }
                    })?;
                    SPARSE_REMAP_DV_READS.fetch_add(1, Ordering::Relaxed);
                    ng
                } else {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_vac_part_ngranules(*part_p) }
                };
                if m.granule_id >= ngranules
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    || m.row >= unsafe { (*(*dir_p).add(m.granule_id as usize)).nrows }
                {
                    return Err(corrupt_err(
                        "sift: a column delta names a row outside its part",
                    ));
                }
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                if unsafe { sift_r3_vac_dv_mask_has(*masks_p, m.granule_id, m.row) } {
                    continue;
                }
            }
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_vac_record_tid_try(record, arg, m.new_tid, eb) }
            })?;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_vac_sparse_probe_hash`.
///
/// # Safety
/// All pointers must be valid or null as allowed; `err` valid or null.
/// Direct C-ABI entrypoint replacing `sift_vac_sparse_probe_hash`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_vac_sparse_probe_hash`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_sparse_probe_hash(
    rel: *mut c_void,
    part: *const c_void,
    d: *const c_void,
    dir: *const CSiftGranuleDesc,
    masks: *const c_void,
    rm: *const CSiftCdRemapMap,
    tids: *const u64,
    ntids: c_int,
    record: *const c_void,
    arg: *mut c_void,
    probes_done: *mut u64,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
            sift_rs_vac_sparse_probe_hash(
                rel,
                part,
                d,
                dir,
                masks,
                rm,
                tids,
                ntids,
                record,
                arg,
                probes_done,
                eb,
            )
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vac_sparse_probe_hash(
    rel: *mut c_void,
    part: *const c_void,
    d: *const c_void,
    dir: *const CSiftGranuleDesc,
    masks: *const c_void,
    rm: *const CSiftCdRemapMap,
    tids: *const u64,
    ntids: c_int,
    record: *const c_void,
    arg: *mut c_void,
    probes_done: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut part_gen = 0u64;
        let mut dv_blk = 0u32;
        let mut nrows = 0u64;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_vac_part_desc_info(d, &mut part_gen, &mut dv_blk, &mut nrows) };
        let mut se_off = 0u64;
        let mut se_flags = 0u32;
        let mut inline_payload: *const u8 = ptr::null();
        let mut hdr = CSiftTidHashHdr {
            magic: 0,
            version: 0,
            flags: 0,
            log2_buckets: 0,
            nrows: 0,
        };
        let mut eb = SiftErrBuf::default();
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_vac_tid_hash_setup_try(
                    rel,
                    part,
                    nrows,
                    &mut se_off,
                    &mut se_flags,
                    &mut inline_payload,
                    &mut hdr,
                    eb,
                )
            }
        })?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let ngranules = unsafe { sift_r3_vac_part_ngranules(part) };
        let slot_bytes: u64 = if hdr.version == SIFT_TID_HASH_VER_V3 {
            size_of::<CSiftTidHashSlotV3>() as u64
        } else {
            size_of::<CSiftTidHashSlotV2>() as u64
        };
        let entries_at = size_of::<CSiftTidHashHdr>() as u64
            + ((1u64 << hdr.log2_buckets) + 1) * size_of::<u32>() as u64;
        let is_inline = (se_flags & SIFT_SEC_FLAG_INLINE) != 0;

        let read_ranges = |ranges: &[CSiftByteRange], dst: &mut [u8]| -> Result<(), SiftError> {
            if ranges.is_empty() {
                return Ok(());
            }
            if is_inline {
                for r in ranges {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            inline_payload.add(r.off as usize),
                            dst.as_mut_ptr().add(r.dst_off as usize),
                            r.len as usize,
                        );
                    }
                }
                return Ok(());
            }
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_vac_part_read_ranges_try(
                        rel,
                        part,
                        ranges.as_ptr(),
                        ranges.len() as c_int,
                        dst.as_mut_ptr(),
                        eb,
                    )
                }
            })?;
            Ok(())
        };

        let ntids_u = ntids.max(0) as usize;
        let mut w0 = 0usize;
        while w0 < ntids_u {
            let wn = (ntids_u - w0).min(SIFT_SPARSE_HASH_BATCH);
            let mut cands: Vec<(u32, u64, u16)> = Vec::with_capacity(wn);
            for i in 0..wn {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let tid = unsafe { *tids.add(w0 + i) };
                cands.push((
                    tid_hash_bucket(tid, hdr.log2_buckets),
                    tid,
                    tid_hash_fp(tid),
                ));
            }
            cands.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            if !probes_done.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *probes_done += wn as u64 };
            }
            let mut uc_span: Vec<(usize, usize)> = Vec::with_capacity(wn);
            let mut branges: Vec<CSiftByteRange> = Vec::with_capacity(wn);
            let mut i = 0usize;
            while i < wn {
                let b = cands[i].0;
                let mut end = i + 1;
                while end < wn && cands[end].0 == b {
                    end += 1;
                }
                let nu = uc_span.len();
                uc_span.push((i, end));
                branges.push(CSiftByteRange {
                    off: se_off + size_of::<CSiftTidHashHdr>() as u64 + u64::from(b) * 4,
                    len: 8,
                    dst_off: (nu * 8) as u32,
                });
                i = end;
            }
            let nu = uc_span.len();
            let mut span_bytes = vec![0u8; nu * 8];
            read_ranges(&branges, &mut span_bytes)?;
            let mut spans = vec![0u32; nu * 2];
            for idx in 0..nu * 2 {
                spans[idx] = u32::from_ne_bytes([
                    span_bytes[idx * 4],
                    span_bytes[idx * 4 + 1],
                    span_bytes[idx * 4 + 2],
                    span_bytes[idx * 4 + 3],
                ]);
            }

            let mut vfy: Vec<(u32, u32, u64)> = Vec::new();
            let mut u0 = 0usize;
            while u0 < nu {
                let mut u1 = u0;
                let mut nnon = 0usize;
                let mut total_slot_bytes = 0usize;
                while u1 < nu {
                    let s0 = spans[2 * u1];
                    let s1 = spans[2 * u1 + 1];
                    if s0 > s1 || u64::from(s1) > nrows {
                        return Err(corrupt_err(
                            "sift: an address hash directory has a bucket past its entries",
                        ));
                    }
                    let bytes = (s1 - s0) as usize * slot_bytes as usize;
                    if nnon > 0 && total_slot_bytes + bytes > SIFT_SPARSE_SLOT_WINDOW {
                        break;
                    }
                    total_slot_bytes += bytes;
                    if s1 > s0 {
                        nnon += 1;
                    }
                    u1 += 1;
                }
                if nnon == 0 {
                    u0 = u1;
                    continue;
                }
                let mut sranges: Vec<CSiftByteRange> = Vec::with_capacity(nnon);
                let mut soff = vec![0usize; u1 - u0];
                let mut cur_off = 0usize;
                for u in u0..u1 {
                    let s0 = spans[2 * u];
                    let s1 = spans[2 * u + 1];
                    if s1 == s0 {
                        continue;
                    }
                    soff[u - u0] = cur_off;
                    let len = (s1 - s0) as usize * slot_bytes as usize;
                    sranges.push(CSiftByteRange {
                        off: se_off + entries_at + u64::from(s0) * slot_bytes,
                        len: len as u32,
                        dst_off: cur_off as u32,
                    });
                    cur_off += len;
                }
                let mut raw = vec![0u8; cur_off.max(1)];
                read_ranges(&sranges, &mut raw)?;
                for u in u0..u1 {
                    let s0 = spans[2 * u];
                    let s1 = spans[2 * u + 1];
                    let cnt = (s1 - s0) as usize;
                    if cnt == 0 {
                        continue;
                    }
                    let braw = &raw[soff[u - u0]..];
                    let (c_from, c_to) = uc_span[u];
                    for &(_, tid, fp) in &cands[c_from..c_to] {
                        for k in 0..cnt {
                            let (g, row_idx) = if hdr.version == SIFT_TID_HASH_VER_V3 {
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                let sl = unsafe {
                                    &*(braw.as_ptr().cast::<CSiftTidHashSlotV3>().add(k))
                                };
                                if sl.fp16 != fp {
                                    continue;
                                }
                                (sl.granule_id, sl.row_idx)
                            } else {
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                let sl = unsafe {
                                    &*(braw.as_ptr().cast::<CSiftTidHashSlotV2>().add(k))
                                };
                                if sl.fp16 != fp {
                                    continue;
                                }
                                (u32::from(sl.granule_id), sl.row_idx)
                            };
                            if g >= ngranules || u64::from(row_idx) >= nrows {
                                return Err(corrupt_err(
                                    "sift: an address hash directory names a row that its part does not have",
                                ));
                            }
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            let gd = unsafe { &*dir.add(g as usize) };
                            let row = u64::from(row_idx).wrapping_sub(gd.row_base);
                            if row >= u64::from(gd.nrows) {
                                return Err(corrupt_err(
                                    "sift: an address hash entry names a row outside its granule",
                                ));
                            }
                            let row16 = row as u16;
                            if !masks.is_null()
                                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                                && unsafe { sift_r3_vac_dv_mask_has(masks, g, row16) }
                            {
                                continue;
                            }
                            if !rm.is_null()
                                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                                && unsafe { sift_cd_remap_supersedes(rm, part_gen, g, row16, tid) }
                            {
                                continue;
                            }
                            vfy.push((g, row as u32, tid));
                        }
                    }
                }
                u0 = u1;
            }
            if !vfy.is_empty() {
                vfy.sort_unstable();
                let mut g0 = 0usize;
                while g0 < vfy.len() {
                    let g = vfy[g0].0;
                    let mut g1 = g0 + 1;
                    while g1 < vfy.len() && vfy[g1].0 == g {
                        g1 += 1;
                    }
                    let mut gtids: *mut u64 = ptr::null_mut();
                    crate::guard::host_try(|eb| {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { sift_r3_vac_part_read_tids_try(rel, part, dir, g, &mut gtids, eb) }
                    })?;
                    let mut rec_err: Option<SiftError> = None;
                    for j in g0..g1 {
                        if j > g0 && vfy[j].2 == vfy[j - 1].2 && vfy[j].1 == vfy[j - 1].1 {
                            continue;
                        }
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        if unsafe { *gtids.add(vfy[j].1 as usize) } == vfy[j].2 {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            let st_r = unsafe {
                                sift_r3_vac_record_tid_try(record, arg, vfy[j].2, &mut eb)
                            };
                            if st_r != SiftStatus::Ok {
                                rec_err = Some(err_from_buf(st_r, &eb));
                                break;
                            }
                        }
                    }
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_pfree(gtids.cast()) };
                    if let Some(e) = rec_err {
                        return Err(e);
                    }
                    g0 = g1;
                }
            }
            w0 += SIFT_SPARSE_HASH_BATCH;
        }
        Ok(())
    })
}

/// Testing counter reader/resetter for `sift_test_f2_vac_remap_stats`.
///
/// # Safety
/// `checks_out` and `dv_reads_out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_vac_remap_stats_take(
    checks_out: *mut u64,
    dv_reads_out: *mut u64,
) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *checks_out = SPARSE_REMAP_CHECKS.swap(0, Ordering::Relaxed);
        *dv_reads_out = SPARSE_REMAP_DV_READS.swap(0, Ordering::Relaxed);
    }
}
