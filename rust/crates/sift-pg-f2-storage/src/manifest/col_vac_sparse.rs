use super::col_delta_idx::CSiftCdRemapMap;
use super::{INVALID_BLOCK_NUMBER, corrupt_err, sift_fmix64, tid_block_bit};
use crate::c::sift_host_check_interrupts;
use crate::f2::manifest::col_delta_idx::remap::{remaps_for, sift_cd_remap_granule_in_dirty, sift_cd_remap_supersedes};
use crate::storage::abi::base::CPartDesc;
use crate::storage::compact::vacuum_vm::CVmDirtySet;
use crate::storage::{abi::structs::CSiftPartitionEntry, l0::delvec::CDvMask};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::HostRel;
use sift_f2_manifest::manifest_col_vac_sparse_records::{
    CSiftTidHashSlotV2, CSiftTidHashSlotV3, SIFT_SPARSE_DENSITY_WARMUP, SIFT_SPARSE_DIRTY_SHARE,
    SIFT_SPARSE_HASH_BATCH, SIFT_SPARSE_SLOT_WINDOW, SIFT_SPARSE_VACUUM_BLOCKS,
};
pub use sift_f2_part::tid::TidHashHdr as CSiftTidHashHdr;
use sift_host::SiftError;
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
use sift_pg_base::pg::xact;
use sift_pg_base::pg::{McxtOps as _, McxtRef};
use sift_pg_col::host::types::CSiftPart;
const SIFT_TID_HASH_VER_V3: u16 = 3;
use crate::f2::consts::SIFT_SEC_FLAG_INLINE;
use crate::f2::manifest::common::MAX_ALLOC_SIZE;
static SPARSE_REMAP_CHECKS: AtomicU64 = AtomicU64::new(0);
static SPARSE_REMAP_DV_READS: AtomicU64 = AtomicU64::new(0);
use sift_abi::ffi::CByteRange as CSiftByteRange;
pub use sift_abi::ffi::CSiftGranuleDesc;
pub use sift_abi::ffi::CSiftTidIndexEntry;
const _: () = assert!(size_of::<CSiftTidIndexEntry>() == 24);
const _: () = assert!(size_of::<CSiftByteRange>() == 16);
const _: () = assert!(size_of::<CSiftTidHashHdr>() == 16);
const _: () = assert!(size_of::<CSiftGranuleDesc>() == 64);
fn sift_r3_vac_maint_budget(div: c_int) -> usize {
    (crate::host::bindings().crt.sift_mem_budget_bytes)(sift_pg_base::pg::BudgetKind::MAINT_MEM.as_raw(), div, 1)
}
struct VacuumPart<'a> {
    part: &'a CSiftPart,
    dir: &'a [CSiftGranuleDesc],
    masks: Option<&'a [CDvMask]>,
}
impl<'a> VacuumPart<'a> {
    unsafe fn open(rel: &'a HostRel, e: &CSiftPartitionEntry, desc: &CPartDesc) -> Result<Self, SiftError> {
        use crate::storage::granule::part::read_exports::sift_r3_part_granule_dir;
        use crate::storage::part::base::sift_r3_part_open_desc;
        unsafe {
            let part = sift_r3_part_open_desc(rel, desc, e.part_id as u32)?;
            let dir = sift_r3_part_granule_dir(sift_pg_col::host::types::PartReader::borrow(
                rel,
                core::ptr::from_ref(&*part),
            )?)?;
            let n = dir.len();
            Ok(Self { part: part.leak(), dir: sift_pg_base::guard::opt_slice(dir.into_raw().cast(), n), masks: None })
        }
    }
}
unsafe fn sift_r3_vac_dv_mask_has(m: Option<&CDvMask>, row: u16) -> bool {
    unsafe {
        let Some(m) = m else { return false };
        !m.bits.is_null() && (*m.bits.add((row >> 6) as usize) & (1u64 << (row & 63))) != 0
    }
}
unsafe fn sift_r3_vac_part_read_ranges_try(
    rel: &HostRel,
    part: &CSiftPart,
    ranges: &[CSiftByteRange],
    dst: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let part = sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?;
        part.read_ranges(rel, ranges, dst, 1)
    }
}
use crate::f2::storage::root::stor::{sift_r3_vac_record_tid_try, sift_r3_vac_scan_block_cb_try};
use crate::storage::root::HostCallback;
#[inline]
const fn sparse_too_dense(ndead: usize, scanned: usize, ndirty: usize, max_dead: usize) -> bool {
    scanned >= SIFT_SPARSE_DENSITY_WARMUP && (ndead as u128) * (ndirty as u128) > (max_dead as u128) * (scanned as u128)
}
#[inline]
fn tid_hash_bucket(tid: u64, log2_buckets: u32) -> u32 {
    (sift_fmix64(tid) >> (64 - log2_buckets)) as u32
}
#[inline]
fn tid_hash_fp(tid: u64) -> u16 {
    (sift_fmix64(tid) & 0xFFFF) as u16
}
pub(crate) fn sift_vac_sparse_range(tids: &[u64], _ntids: c_int, lo: u64, hi: u64, from: &mut c_int, to: &mut c_int) {
    let s = tids;
    let a = s.partition_point(|&v| v < lo);
    let b = a + s[a..].partition_point(|&v| v <= hi);
    *from = a as i32;
    *to = b as i32;
}
pub(crate) unsafe fn sift_vac_sparse_granule_hits(
    rm: Option<&CSiftCdRemapMap>,
    vm: Option<&CVmDirtySet>,
    part_gen: u64,
    t: Option<&CSiftTidIndexEntry>,
    g: u32,
    tids: &[u64],
) -> bool {
    let Some(t) = t else {
        return true;
    };
    if vm.is_some_and(|vm| unsafe { sift_cd_remap_granule_in_dirty(rm, part_gen, g, vm) }) {
        return true;
    }
    let start = tids.partition_point(|&tid| tid < t.tid_min);
    tids[start..].iter().take_while(|&&tid| tid <= t.tid_max).any(|&tid| t.blk_bloom & tid_block_bit(tid) != 0)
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
            *out_tids = ptr::null_mut();
            *out_ntids = 0;
            if let Some(tids) = sift_rs_vac_sparse_collect(
                McxtRef::from_raw(xact::current_context()),
                &*vm.cast(),
                HostCallback { function: callback, argument: callback_state },
            )? {
                *ok = true;
                *out_ntids = tids.len() as i32;
                if !tids.is_empty() {
                    *out_tids = tids.into_slice()?.into_raw().cast();
                }
            }
            Ok(())
        })
    }
}
unsafe fn sift_rs_vac_sparse_collect<'a>(
    cx: McxtRef<'a>,
    vm: &CVmDirtySet,
    callback: HostCallback,
) -> Result<Option<sift_pg_base::pg::PgVec<'a, u64>>, SiftError> {
    unsafe {
        let (all_dirty, nheap) = (vm.all_dirty, vm.nheap_blocks);
        if all_dirty || nheap == 0 {
            return Ok(None);
        }
        let dirty_budget = sift_r3_vac_maint_budget(8);
        let max_dirty = SIFT_SPARSE_VACUUM_BLOCKS
            .min(((nheap as usize) / SIFT_SPARSE_DIRTY_SHARE).min((dirty_budget / size_of::<u32>()).max(64)));
        let mut dirty_blks = vec![0u32; max_dirty.max(1)];
        let ndirty_i = crate::f2::storage::compact::vacuum_vm::sift_vm_dirty_collect(
            vm,
            0,
            nheap - 1,
            &mut dirty_blks[..max_dirty],
        );
        if ndirty_i < 0 {
            return Ok(None);
        }
        if ndirty_i == 0 {
            return Ok(Some(sift_pg_base::pg::PgVec::new_in(cx)));
        }
        let ndirty = ndirty_i as usize;
        let dead_budget = sift_r3_vac_maint_budget(4);
        let max_dead = (dead_budget / size_of::<u64>()).min(MAX_ALLOC_SIZE / size_of::<u64>()).max(64);
        let cap = (ndirty * 4).max(64).min(max_dead);
        let mut dead = sift_pg_base::pg::PgVec::with_capacity_in(cx, cap)?;
        let mut blk_buf = [0u64; 512];
        for (b, &blk) in dirty_blks[..ndirty].iter().enumerate() {
            sift_pg_base::guard::call_host(|eb| sift_host_check_interrupts(eb))?;
            if sparse_too_dense(dead.len(), b, ndirty, max_dead) {
                return Ok(None);
            }
            let count = sift_r3_vac_scan_block_cb_try(callback, blk, &mut blk_buf)? as usize;
            if dead.len() + count > max_dead {
                return Ok(None);
            }
            if dead.len() + count > dead.capacity() && dead.capacity() * 2 > max_dead {
                let mut last = sift_pg_base::pg::PgVec::with_capacity_in(cx, max_dead)?;
                last.extend_from_slice(&dead)?;
                dead = last;
            }
            dead.extend_from_slice(&blk_buf[..count])?;
        }
        Ok(Some(dead))
    }
}
pub unsafe extern "C" fn sift_vac_sparse_remaps(
    rel: *mut HostRel,
    e: *const sift_abi::handles::SiftPartitionEntry,
    d: *const c_void,
    rm: *const CSiftCdRemapMap,
    sparse_tids: *const u64,
    sparse_ntids: c_int,
    part_p: *mut *mut CSiftPart,
    dir_p: *mut *mut CSiftGranuleDesc,
    masks_p: *mut *const CDvMask,
    record: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_result(rel, || {
            if rm.is_null() || sparse_ntids <= 0 {
                return Ok(());
            }
            let mut state = (*part_p).as_ref().map(|part| {
                let ng = part.hdr().ngranules as usize;
                VacuumPart {
                    part,
                    dir: sift_pg_base::guard::opt_slice(*dir_p, ng),
                    masks: (!(*masks_p).is_null()).then(|| sift_pg_base::guard::opt_slice(*masks_p, ng)),
                }
            });
            let result = sift_rs_vac_sparse_remaps(
                &*rel,
                &*e.cast(),
                &*d.cast(),
                &*rm,
                sift_pg_base::guard::opt_slice(sparse_tids, sparse_ntids as usize),
                &mut state,
                HostCallback { function: record, argument: arg },
            );
            if let Some(v) = state {
                *part_p = core::ptr::from_ref(v.part).cast_mut();
                *dir_p = v.dir.as_ptr().cast_mut();
                if let Some(masks) = v.masks {
                    *masks_p = masks.as_ptr();
                }
            }
            result
        });
    }
}
unsafe fn sift_rs_vac_sparse_remaps<'a>(
    rel: &'a HostRel,
    e: &CSiftPartitionEntry,
    desc: &CPartDesc,
    rm: &CSiftCdRemapMap,
    tids_slice: &[u64],
    state: &mut Option<VacuumPart<'a>>,
    record: HostCallback,
) -> Result<(), SiftError> {
    unsafe {
        let dv_blk = desc.dv_blk;
        for m in remaps_for(Some(rm), desc.part_gen, None) {
            SPARSE_REMAP_CHECKS.fetch_add(1, Ordering::Relaxed);
            if tids_slice.binary_search(&m.new_tid).is_err() {
                continue;
            }
            if dv_blk != INVALID_BLOCK_NUMBER {
                let v = match state {
                    Some(v) => v,
                    None => state.insert(VacuumPart::open(rel, e, desc)?),
                };
                if v.masks.is_none() {
                    let dir = sift_pg_base::guard::opt_slice(v.dir.as_ptr().cast(), v.dir.len());
                    v.masks = Some(crate::storage::l0::delvec::sift_r3_dv_read_masks(rel, desc, dir)?.leak());
                    SPARSE_REMAP_DV_READS.fetch_add(1, Ordering::Relaxed);
                }
                let g = m.granule_id as usize;
                if v.dir.get(g).is_none_or(|d| m.row >= d.nrows) {
                    return Err(corrupt_err("sift: a column delta names a row outside its part"));
                }
                if sift_r3_vac_dv_mask_has(v.masks.and_then(|m| m.get(g)), m.row) {
                    continue;
                }
            }
            sift_r3_vac_record_tid_try(record, m.new_tid)?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_vac_sparse_probe_hash(
    rel: *mut HostRel,
    part: *const CSiftPart,
    d: *const c_void,
    dir: *const CSiftGranuleDesc,
    masks: *const CDvMask,
    rm: *const CSiftCdRemapMap,
    tids: *const u64,
    ntids: c_int,
    record: *const c_void,
    arg: *mut c_void,
    probes_done: *mut u64,
) {
    unsafe {
        pg_result(rel, || {
            let ng = (*part).hdr().ngranules as usize;
            sift_rs_vac_sparse_probe_hash(
                &*rel,
                &*part,
                &*d.cast(),
                sift_pg_base::guard::opt_slice(dir, ng),
                sift_pg_base::guard::opt_slice(masks, ng),
                rm.as_ref(),
                sift_pg_base::guard::opt_slice(tids, ntids.max(0) as usize),
                HostCallback { function: record, argument: arg },
                probes_done.as_mut(),
            )
        });
    }
}

unsafe fn sift_rs_vac_sparse_probe_hash(
    rel: &HostRel,
    part: &CSiftPart,
    desc: &CPartDesc,
    dir: &[CSiftGranuleDesc],
    masks: &[CDvMask],
    rm: Option<&CSiftCdRemapMap>,
    tids: &[u64],
    record: HostCallback,
    mut probes_done: Option<&mut u64>,
) -> Result<(), SiftError> {
    unsafe {
        let (part_gen, nrows) = (desc.part_gen, desc.nrows);
        let section = crate::storage::part::base::api::section_of(
            sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?,
            0x0103,
        )?;
        let se_off = section.entry().off;
        let se_flags = u32::from(section.entry().flags);
        let inline_payload = part.inline_payload_ptr().cast::<u8>();
        let hdr = crate::storage::part::tid::sift_rs_tid_hash_read_header(rel, section, nrows)?;
        let ngranules = (*part).hdr().ngranules;
        let slot_bytes: u64 = if hdr.version == SIFT_TID_HASH_VER_V3 {
            size_of::<CSiftTidHashSlotV3>() as u64
        } else {
            size_of::<CSiftTidHashSlotV2>() as u64
        };
        let entries_at =
            size_of::<CSiftTidHashHdr>() as u64 + ((1u64 << hdr.log2_buckets) + 1) * size_of::<u32>() as u64;
        let is_inline = (se_flags & SIFT_SEC_FLAG_INLINE as u32) != 0;
        let read_ranges = |ranges: &[CSiftByteRange], dst: &mut [u8]| -> Result<(), SiftError> {
            if ranges.is_empty() {
                return Ok(());
            }
            if is_inline {
                for r in ranges {
                    sift_pg_base::guard::copy_opt(
                        inline_payload.add(r.off as usize),
                        dst.as_mut_ptr().add(r.dst_off as usize),
                        r.len as usize,
                    );
                }
                return Ok(());
            }
            sift_r3_vac_part_read_ranges_try(rel, part, ranges, dst)?;
            Ok(())
        };
        let ntids_u = tids.len();
        for w0 in (0..ntids_u).step_by(SIFT_SPARSE_HASH_BATCH) {
            let wn = (ntids_u - w0).min(SIFT_SPARSE_HASH_BATCH);
            let mut cands: Vec<(u32, u64, u16)> = Vec::with_capacity(wn);
            for i in 0..wn {
                let tid = tids[w0 + i];
                cands.push((tid_hash_bucket(tid, hdr.log2_buckets), tid, tid_hash_fp(tid)));
            }
            sift_host::sort::sort_unstable_by(&mut cands[..], &mut |a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            if let Some(probes_done) = probes_done.as_deref_mut() {
                *probes_done += wn as u64;
            }
            let mut uc_span: Vec<(usize, usize)> = Vec::with_capacity(wn);
            let mut branges: Vec<CSiftByteRange> = Vec::with_capacity(wn);
            let mut i = 0usize;
            for grp in cands.chunk_by(|a, b| a.0 == b.0) {
                let end = i + grp.len();
                let b = grp[0].0;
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
            while u0 != nu {
                let mut u1 = u0;
                let (mut nnon, mut total_slot_bytes) = (0usize, 0usize);
                for u in u0..nu {
                    let s0 = spans[2 * u];
                    let s1 = spans[2 * u + 1];
                    if s0 > s1 || u64::from(s1) > nrows {
                        return Err(corrupt_err("sift: an address hash directory has a bucket past its entries"));
                    }
                    let bytes = (s1 - s0) as usize * slot_bytes as usize;
                    if nnon > 0 && total_slot_bytes + bytes > SIFT_SPARSE_SLOT_WINDOW {
                        break;
                    }
                    total_slot_bytes += bytes;
                    if s1 > s0 {
                        nnon += 1;
                    }
                    u1 = u + 1;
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
                                let sl = braw.as_ptr().cast::<CSiftTidHashSlotV3>().add(k).read_unaligned();
                                if sl.fp16 != fp {
                                    continue;
                                }
                                (sl.granule_id, sl.row_idx)
                            } else {
                                let sl = braw.as_ptr().cast::<CSiftTidHashSlotV2>().add(k).read_unaligned();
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
                            let gd = &dir[g as usize];
                            let row = u64::from(row_idx).wrapping_sub(gd.row_base);
                            if row >= u64::from(gd.nrows) {
                                return Err(corrupt_err("sift: an address hash entry names a row outside its granule"));
                            }
                            let row16 = row as u16;
                            if sift_r3_vac_dv_mask_has(masks.get(g as usize), row16) {
                                continue;
                            }
                            if sift_cd_remap_supersedes(rm, part_gen, g, row16, tid) {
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
                for grp in vfy.chunk_by(|a, b| a.0 == b.0) {
                    let g = grp[0].0;
                    let reader = sift_pg_col::host::types::GranuleReader::borrow(rel, part, dir.as_ptr().cast())?;
                    let gtids = crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids(reader, g)?;
                    let mut rec_err: Option<SiftError> = None;
                    for (j, &(_, row, tid)) in grp.iter().enumerate() {
                        if j > 0 && tid == grp[j - 1].2 && row == grp[j - 1].1 {
                            continue;
                        }
                        if gtids[row as usize] == tid {
                            if let Err(e) = sift_r3_vac_record_tid_try(record, tid) {
                                rec_err = Some(e);
                                break;
                            }
                        }
                    }

                    if let Some(e) = rec_err {
                        return Err(e);
                    }
                }
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_vac_remap_stats_take(checks_out: *mut u64, dv_reads_out: *mut u64) {
    unsafe {
        *checks_out = SPARSE_REMAP_CHECKS.swap(0, Ordering::Relaxed);
        *dv_reads_out = SPARSE_REMAP_DV_READS.swap(0, Ordering::Relaxed);
    }
}
