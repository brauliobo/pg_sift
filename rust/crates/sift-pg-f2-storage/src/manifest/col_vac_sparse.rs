use super::col_delta_idx::{CSiftCdRemapCursor, CSiftCdRemapMap};
use super::{
    INVALID_BLOCK_NUMBER, corrupt_err, err_from_buf, sift_fmix64, sift_r3_current_mcxt,
    sift_r3_pfree, sift_tid_block_bit, try_alloc, try_realloc,
};
use crate::c::sift_host_check_interrupts;
use crate::f2::manifest::col_delta_idx::remap::{
    sift_cd_remap_granule_in_dirty, sift_cd_remap_part_cursor_init, sift_cd_remap_supersedes,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::sync::atomic::{AtomicU64, Ordering};
use core::{ptr, slice};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
const SIFT_SPARSE_VACUUM_BLOCKS: usize = 250_000;
const SIFT_SPARSE_DIRTY_SHARE: usize = 16;
const SIFT_SPARSE_HASH_BATCH: usize = 16_384;
const SIFT_SPARSE_SLOT_WINDOW: usize = 16 << 20;
const SIFT_SPARSE_DENSITY_WARMUP: usize = 32;
const SIFT_TID_HASH_VER_V3: u16 = 3;
use crate::f2::consts::SIFT_SEC_FLAG_INLINE;
use crate::f2::manifest::common::MAX_ALLOC_SIZE;
static SPARSE_REMAP_CHECKS: AtomicU64 = AtomicU64::new(0);
static SPARSE_REMAP_DV_READS: AtomicU64 = AtomicU64::new(0);
pub use crate::f2::storage::abi::structs::CSiftByteRange;
pub use sift_abi::ffi::CSiftTidIndexEntry;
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
unsafe fn sift_r3_vac_vm_info(vm: *const c_void, out_all_dirty: &mut bool, out_nheap: &mut u32) {
    let ds = unsafe { &*vm.cast::<crate::f2::storage::compact::vacuum_vm::CVmDirtySet>() };
    (*out_all_dirty, *out_nheap) = (ds.all_dirty, ds.nheap_blocks);
}
fn sift_r3_vac_maint_budget(div: c_int) -> usize {
    crate::host::sift_mem_budget_bytes(2, div, 1)
}
unsafe fn sift_r3_vac_vm_dirty_collect_try(
    vm: *const c_void,
    lo: u32,
    hi: u32,
    out_blks: *mut u32,
    max_blks: c_int,
    out_n: &mut c_int,
) -> Result<(), SiftError> {
    let n = unsafe {
        crate::f2::storage::compact::vacuum_vm::sift_vm_dirty_collect(
            vm.cast(),
            lo,
            hi,
            out_blks,
            max_blks,
        )
    };
    *out_n = n;
    Ok(())
}
struct SiftR3VacOpenPartMasksTryArgs<'a0, 'a1> {
    rel: *mut HostRel,
    e: *const c_void,
    d: *const c_void,
    part_p: *mut *mut sift_pg_col::host::types::CSiftPart,
    dir_p: *mut *mut CSiftGranuleDesc,
    masks_p: *mut *const c_void,
    out_ngranules: &'a0 mut u32,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn sift_r3_vac_open_part_masks_try(
    SiftR3VacOpenPartMasksTryArgs {
        rel,
        e,
        d,
        part_p,
        dir_p,
        masks_p,
        out_ngranules,
        err,
    }: SiftR3VacOpenPartMasksTryArgs<'_, '_>,
) -> SiftStatus {
    use crate::f2::storage::abi::structs::CSiftPartitionEntry;
    use crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir;
    use crate::f2::storage::l0::delvec::sift_r3_dv_read_masks;
    use crate::f2::storage::part::base::sift_r3_part_open_desc;
    unsafe {
        if (*part_p).is_null() {
            let pid = (*e.cast::<CSiftPartitionEntry>()).part_id as u32;
            sift_pg_base::try_status!(sift_r3_part_open_desc(rel, d.cast(), pid, part_p, err));
            let mut gdir = ptr::null_mut();
            sift_pg_base::try_status!(sift_r3_part_granule_dir(
                rel,
                (*part_p).cast_const(),
                &mut gdir,
                err
            ));
            *dir_p = gdir.cast();
        }
        let ng = (*(*part_p)).hdr.ngranules;
        let mut masks = ptr::null_mut();
        sift_pg_base::try_status!(crate::guard::run_ffi(err, || {
            sift_r3_dv_read_masks(rel, d.cast(), (*dir_p).cast(), ng, &mut masks)
        }));
        (*masks_p, *out_ngranules) = (masks.cast(), ng);
    }
    SiftStatus::Ok
}
fn sift_r3_vac_part_ngranules(part: &sift_pg_col::host::types::CSiftPart) -> u32 {
    part.hdr.ngranules
}
unsafe fn sift_r3_vac_dv_mask_has(masks: *const c_void, granule_id: u32, row: u16) -> bool {
    unsafe {
        if masks.is_null() {
            return false;
        }
        let m = &*masks
            .cast::<crate::f2::storage::l0::delvec::CDvMask>()
            .add(granule_id as usize);
        !m.bits.is_null() && (*m.bits.add((row >> 6) as usize) & (1u64 << (row & 63))) != 0
    }
}
unsafe fn sift_r3_vac_part_desc_info(d: *const c_void, pg: &mut u64, dv: &mut u32, nr: &mut u64) {
    let desc = unsafe { &*d.cast::<crate::f2::storage::abi::base::CPartDesc>() };
    (*pg, *dv, *nr) = (desc.part_gen, desc.dv_blk, desc.nrows);
}
struct SiftR3VacTidHashSetupTryArgs<'a0, 'a1, 'a2, 'a3> {
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    nrows: u64,
    out_se_off: &'a0 mut u64,
    out_se_flags: &'a1 mut u32,
    out_inline_payload: &'a2 mut *const u8,
    out_hdr: *mut CSiftTidHashHdr,
    err: &'a3 mut SiftErrBuf,
}
unsafe fn sift_r3_vac_tid_hash_setup_try(
    SiftR3VacTidHashSetupTryArgs {
        rel,
        part,
        nrows,
        out_se_off,
        out_se_flags,
        out_inline_payload,
        out_hdr,
        err,
    }: SiftR3VacTidHashSetupTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let se = crate::f2::storage::part::base::read::sift_part_section(part, 0x0103);
        let p = &*part;
        (*out_se_off, *out_se_flags, *out_inline_payload) =
            ((*se).off, u32::from((*se).flags), p.inline_payload.cast());
        crate::guard::run_ffi(err, || {
            crate::f2::storage::part::tid::sift_rs_tid_hash_read_header(
                rel,
                part,
                se,
                nrows,
                out_hdr.cast(),
            )
        })
    }
}
unsafe fn sift_r3_vac_part_read_ranges_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    ranges: *const CSiftByteRange,
    n: c_int,
    dst: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::base::read::sift_r3_part_read_ranges(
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
use crate::f2::storage::root::stor::{sift_r3_vac_record_tid_try, sift_r3_vac_scan_block_cb_try};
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
pub(crate) fn sift_vac_sparse_range(
    tids: &[u64],
    _ntids: c_int,
    lo: u64,
    hi: u64,
    from: &mut c_int,
    to: &mut c_int,
) {
    let s = tids;
    let a = s.partition_point(|&v| v < lo);
    let b = a + s[a..].partition_point(|&v| v <= hi);
    *from = a as i32;
    *to = b as i32;
}
pub(crate) unsafe fn sift_vac_sparse_granule_hits(
    rm: *const CSiftCdRemapMap,
    vm: *const c_void,
    d: *const c_void,
    t: *const CSiftTidIndexEntry,
    g: u32,
    part_tids: *const u64,
    npart_tids: c_int,
) -> bool {
    unsafe {
        if t.is_null() {
            return true;
        }
        let (mut part_gen, mut dv_blk, mut nrows) = (0u64, 0u32, 0u64);
        sift_r3_vac_part_desc_info(d, &mut part_gen, &mut dv_blk, &mut nrows);
        if !rm.is_null() && sift_cd_remap_granule_in_dirty(rm, part_gen, g, vm) {
            return true;
        }
        if npart_tids <= 0 {
            return false;
        }
        let tidx = &*t;
        let (mut from, mut to) = (0, 0);
        sift_vac_sparse_range(
            opt_slice(part_tids, npart_tids as usize),
            npart_tids,
            tidx.tid_min,
            tidx.tid_max,
            &mut from,
            &mut to,
        );
        for k in from as usize..to as usize {
            if (tidx.blk_bloom & sift_tid_block_bit(*part_tids.add(k))) != 0 {
                return true;
            }
        }
        false
    }
}
pub unsafe extern "C" fn sift_vac_sparse_collect(
    vm: *const sift_abi::handles::SiftVmDirtySet,
    callback: *const c_void,
    callback_state: *mut c_void,
    out_tids: *mut *mut u64,
    out_ntids: *mut c_int,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            sift_rs_vac_sparse_collect(vm.cast(), callback, callback_state, out_tids, out_ntids, ok)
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
) -> Result<(), SiftError> {
    unsafe {
        *out_tids = ptr::null_mut();
        *out_ntids = 0;
        *out_ok = false;
        let (mut all_dirty, mut nheap) = (false, 0u32);
        sift_r3_vac_vm_info(vm, &mut all_dirty, &mut nheap);
        if all_dirty || nheap == 0 {
            return Ok(());
        }
        let dirty_budget = sift_r3_vac_maint_budget(8);
        let max_dirty = SIFT_SPARSE_VACUUM_BLOCKS.min(
            ((nheap as usize) / SIFT_SPARSE_DIRTY_SHARE)
                .min((dirty_budget / size_of::<u32>()).max(64)),
        );
        let mut dirty_blks = vec![0u32; max_dirty.max(1)];
        let mut ndirty_i: c_int = 0;
        let mut eb = SiftErrBuf::default();
        sift_r3_vac_vm_dirty_collect_try(
            vm,
            0,
            nheap - 1,
            dirty_blks.as_mut_ptr(),
            max_dirty as i32,
            &mut ndirty_i,
        )?;
        if ndirty_i < 0 {
            return Ok(());
        }
        if ndirty_i == 0 {
            *out_ok = true;
            return Ok(());
        }
        let ndirty = ndirty_i as usize;
        let dead_budget = sift_r3_vac_maint_budget(4);
        let max_dead = (dead_budget / size_of::<u64>())
            .min(MAX_ALLOC_SIZE / size_of::<u64>())
            .max(64);
        let mut cap = (ndirty * 4).max(64).min(max_dead);
        let cx = sift_r3_current_mcxt();
        let mut dead_tids: *mut u64 = try_alloc(cx, cap * size_of::<u64>(), false, false)?.cast();
        let (mut ndead, mut ok) = (0usize, true);
        let mut blk_buf = [0u64; 512];
        for (b, &blk) in dirty_blks[..ndirty].iter().enumerate() {
            let ist = sift_host_check_interrupts(&mut eb);
            if ist != SiftStatus::Ok {
                sift_r3_pfree(dead_tids);
                return Err(err_from_buf(ist, &eb));
            }
            if sparse_too_dense(ndead, b, ndirty, max_dead) {
                ok = false;
                break;
            }
            let mut nblk_dead: c_int = 0;
            let st2 = sift_r3_vac_scan_block_cb_try(
                callback,
                callback_state,
                blk,
                blk_buf.as_mut_ptr(),
                blk_buf.len() as i32,
                &mut nblk_dead,
                &mut eb,
            );
            if st2 != SiftStatus::Ok {
                sift_r3_pfree(dead_tids);
                return Err(err_from_buf(st2, &eb));
            }
            for &tid in &blk_buf[..nblk_dead as usize] {
                if ndead == cap {
                    if cap >= max_dead {
                        ok = false;
                        break;
                    }
                    cap = (cap * 2).min(max_dead);
                    dead_tids = match try_realloc(dead_tids.cast(), cap * size_of::<u64>(), false) {
                        Ok(p) => p.cast(),
                        Err(e) => {
                            sift_r3_pfree(dead_tids);
                            return Err(e);
                        }
                    };
                }
                *dead_tids.add(ndead) = tid;
                ndead += 1;
            }
            if !ok {
                break;
            }
        }
        if !ok {
            sift_r3_pfree(dead_tids);
            return Ok(());
        }
        *out_tids = dead_tids;
        *out_ntids = ndead as i32;
        *out_ok = true;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_vac_sparse_remaps(
    rel: *mut HostRel,
    e: *const sift_abi::handles::SiftPartitionEntry,
    d: *const c_void,
    rm: *const CSiftCdRemapMap,
    sparse_tids: *const u64,
    sparse_ntids: c_int,
    part_p: *mut *mut sift_pg_col::host::types::CSiftPart,
    dir_p: *mut *mut CSiftGranuleDesc,
    masks_p: *mut *const sift_abi::handles::SiftDvMask,
    record: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_result(rel, || {
            sift_rs_vac_sparse_remaps(SiftRsVacSparseRemapsArgs {
                rel,
                e: e.cast(),
                d,
                rm,
                sparse_tids,
                sparse_ntids,
                part_p,
                dir_p,
                masks_p: masks_p.cast(),
                record,
                arg,
            })
        });
    }
}
pub(crate) struct SiftRsVacSparseRemapsArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) e: *const c_void,
    pub(crate) d: *const c_void,
    pub(crate) rm: *const CSiftCdRemapMap,
    pub(crate) sparse_tids: *const u64,
    pub(crate) sparse_ntids: c_int,
    pub(crate) part_p: *mut *mut sift_pg_col::host::types::CSiftPart,
    pub(crate) dir_p: *mut *mut CSiftGranuleDesc,
    pub(crate) masks_p: *mut *const c_void,
    pub(crate) record: *const c_void,
    pub(crate) arg: *mut c_void,
}
pub(crate) unsafe fn sift_rs_vac_sparse_remaps(
    SiftRsVacSparseRemapsArgs {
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
    }: SiftRsVacSparseRemapsArgs,
) -> Result<(), SiftError> {
    unsafe {
        if rm.is_null() || sparse_ntids <= 0 {
            return Ok(());
        }
        let (mut part_gen, mut dv_blk, mut nrows) = (0u64, INVALID_BLOCK_NUMBER, 0u64);
        sift_r3_vac_part_desc_info(d, &mut part_gen, &mut dv_blk, &mut nrows);
        let mut cur = CSiftCdRemapCursor {
            rm: ptr::null(),
            pos: 0,
            end: 0,
        };
        sift_cd_remap_part_cursor_init(&mut cur, rm, part_gen);
        let tids_slice = slice::from_raw_parts(sparse_tids, sparse_ntids as usize);
        for i in cur.pos as usize..cur.end as usize {
            let m = &*(*rm).slot.add(i);
            SPARSE_REMAP_CHECKS.fetch_add(1, Ordering::Relaxed);
            if tids_slice.binary_search(&m.new_tid).is_err() {
                continue;
            }
            if dv_blk != INVALID_BLOCK_NUMBER {
                let ngranules = if (*masks_p).is_null() {
                    let ng = sift_pg_base::guard::host_out(0u32, |output, eb| {
                        sift_r3_vac_open_part_masks_try(SiftR3VacOpenPartMasksTryArgs {
                            rel,
                            e,
                            d,
                            part_p,
                            dir_p,
                            masks_p,
                            out_ngranules: output,
                            err: eb,
                        })
                    })?;
                    SPARSE_REMAP_DV_READS.fetch_add(1, Ordering::Relaxed);
                    ng
                } else {
                    sift_r3_vac_part_ngranules(&**part_p)
                };
                if m.granule_id >= ngranules
                    || m.row >= (*(*dir_p).add(m.granule_id as usize)).nrows
                {
                    return Err(corrupt_err(
                        "sift: a column delta names a row outside its part",
                    ));
                }
                if sift_r3_vac_dv_mask_has(*masks_p, m.granule_id, m.row) {
                    continue;
                }
            }
            host_result!(sift_r3_vac_record_tid_try(record, arg, m.new_tid))?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_vac_sparse_probe_hash(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    d: *const c_void,
    dir: *const CSiftGranuleDesc,
    masks: *const sift_abi::handles::SiftDvMask,
    rm: *const CSiftCdRemapMap,
    tids: *const u64,
    ntids: c_int,
    record: *const c_void,
    arg: *mut c_void,
    probes_done: *mut u64,
) {
    unsafe {
        pg_result(rel, || {
            sift_rs_vac_sparse_probe_hash(SiftRsVacSparseProbeHashArgs {
                rel,
                part,
                d,
                dir,
                masks: masks.cast(),
                rm,
                tids,
                ntids,
                record,
                arg,
                probes_done,
            })
        });
    }
}
pub(crate) struct SiftRsVacSparseProbeHashArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) part: *const sift_pg_col::host::types::CSiftPart,
    pub(crate) d: *const c_void,
    pub(crate) dir: *const CSiftGranuleDesc,
    pub(crate) masks: *const c_void,
    pub(crate) rm: *const CSiftCdRemapMap,
    pub(crate) tids: *const u64,
    pub(crate) ntids: c_int,
    pub(crate) record: *const c_void,
    pub(crate) arg: *mut c_void,
    pub(crate) probes_done: *mut u64,
}
pub(crate) unsafe fn sift_rs_vac_sparse_probe_hash(
    SiftRsVacSparseProbeHashArgs {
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
    }: SiftRsVacSparseProbeHashArgs,
) -> Result<(), SiftError> {
    unsafe {
        let (mut part_gen, mut dv_blk, mut nrows) = (0u64, 0u32, 0u64);
        sift_r3_vac_part_desc_info(d, &mut part_gen, &mut dv_blk, &mut nrows);
        let (mut se_off, mut se_flags, mut inline_payload) = (0u64, 0u32, ptr::null());
        let mut hdr = CSiftTidHashHdr {
            magic: 0,
            version: 0,
            flags: 0,
            log2_buckets: 0,
            nrows: 0,
        };
        let mut eb = SiftErrBuf::default();
        sift_pg_base::guard::call_host(|__err| {
            sift_r3_vac_tid_hash_setup_try(SiftR3VacTidHashSetupTryArgs {
                rel,
                part,
                nrows,
                out_se_off: &mut se_off,
                out_se_flags: &mut se_flags,
                out_inline_payload: &mut inline_payload,
                out_hdr: &mut hdr,
                err: __err,
            })
        })?;
        let ngranules = sift_r3_vac_part_ngranules(&*part);
        let slot_bytes: u64 = if hdr.version == SIFT_TID_HASH_VER_V3 {
            size_of::<CSiftTidHashSlotV3>() as u64
        } else {
            size_of::<CSiftTidHashSlotV2>() as u64
        };
        let entries_at = size_of::<CSiftTidHashHdr>() as u64
            + ((1u64 << hdr.log2_buckets) + 1) * size_of::<u32>() as u64;
        let is_inline = (se_flags & SIFT_SEC_FLAG_INLINE as u32) != 0;
        let read_ranges = |ranges: &[CSiftByteRange], dst: &mut [u8]| -> Result<(), SiftError> {
            if ranges.is_empty() {
                return Ok(());
            }
            if is_inline {
                for r in ranges {
                    ptr::copy_nonoverlapping(
                        inline_payload.add(r.off as usize),
                        dst.as_mut_ptr().add(r.dst_off as usize),
                        r.len as usize,
                    );
                }
                return Ok(());
            }
            host_result!(sift_r3_vac_part_read_ranges_try(
                rel,
                part,
                ranges.as_ptr(),
                ranges.len() as i32,
                dst.as_mut_ptr()
            ))?;
            Ok(())
        };
        let ntids_u = ntids.max(0) as usize;
        let mut w0 = 0usize;
        while w0 < ntids_u {
            let wn = (ntids_u - w0).min(SIFT_SPARSE_HASH_BATCH);
            let mut cands: Vec<(u32, u64, u16)> = Vec::with_capacity(wn);
            for i in 0..wn {
                let tid = *tids.add(w0 + i);
                cands.push((
                    tid_hash_bucket(tid, hdr.log2_buckets),
                    tid,
                    tid_hash_fp(tid),
                ));
            }
            sift_host::sort::sort_unstable_by(&mut cands[..], &mut |a, b| {
                a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1))
            });
            if !probes_done.is_null() {
                *probes_done += wn as u64;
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
                let (mut nnon, mut total_slot_bytes) = (0usize, 0usize);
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
                                let sl = &*(braw.as_ptr().cast::<CSiftTidHashSlotV3>().add(k));
                                if sl.fp16 != fp {
                                    continue;
                                }
                                (sl.granule_id, sl.row_idx)
                            } else {
                                let sl = &*(braw.as_ptr().cast::<CSiftTidHashSlotV2>().add(k));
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
                            let gd = &*dir.add(g as usize);
                            let row = u64::from(row_idx).wrapping_sub(gd.row_base);
                            if row >= u64::from(gd.nrows) {
                                return Err(corrupt_err(
                                    "sift: an address hash entry names a row outside its granule",
                                ));
                            }
                            let row16 = row as u16;
                            if !masks.is_null() && sift_r3_vac_dv_mask_has(masks, g, row16) {
                                continue;
                            }
                            if !rm.is_null()
                                && sift_cd_remap_supersedes(rm, part_gen, g, row16, tid)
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
                    let gtids = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                        crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids(
                            rel,
                            part,
                            dir.cast(),
                            g,
                            output,
                            eb,
                        )
                    })?;
                    let mut rec_err: Option<SiftError> = None;
                    for j in g0..g1 {
                        if j > g0 && vfy[j].2 == vfy[j - 1].2 && vfy[j].1 == vfy[j - 1].1 {
                            continue;
                        }
                        if *gtids.add(vfy[j].1 as usize) == vfy[j].2 {
                            let st_r = sift_r3_vac_record_tid_try(record, arg, vfy[j].2, &mut eb);
                            if st_r != SiftStatus::Ok {
                                rec_err = Some(err_from_buf(st_r, &eb));
                                break;
                            }
                        }
                    }
                    sift_r3_pfree(gtids);
                    if let Some(e) = rec_err {
                        return Err(e);
                    }
                    g0 = g1;
                }
            }
            w0 += SIFT_SPARSE_HASH_BATCH;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_vac_remap_stats_take(
    checks_out: *mut u64,
    dv_reads_out: *mut u64,
) {
    unsafe {
        *checks_out = SPARSE_REMAP_CHECKS.swap(0, Ordering::Relaxed);
        *dv_reads_out = SPARSE_REMAP_DV_READS.swap(0, Ordering::Relaxed);
    }
}
