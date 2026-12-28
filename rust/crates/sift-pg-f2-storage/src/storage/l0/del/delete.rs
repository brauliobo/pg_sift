use crate::c::sift_host_check_interrupts;
pub use crate::f2::consts::SIFT_TID_HASH_MIN_ROWS;
use crate::f2::manifest::col_delta_idx::remap::{sift_cd_remap_by_new, sift_cd_remap_supersedes};
use crate::f2::storage::abi::base::{CGranuleDesc, CPendDelRec};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::codec::p1::fmix64;
use crate::f2::storage::common::{corrupt_err, err_from_buf, scope_free, status_from_eb};
use crate::f2::storage::l0::del::pend::tid_block_bit;
use crate::f2::storage::l0::delvec::{
    CDvImage, CDvMark, CXidHorizonCacheBuf, SIFT_H_ABORTED, SIFT_H_COMMITTED_OLD, SIFT_H_RUNNING,
    sift_dv_image_dead, sift_r3_dv_horizon_init_try, sift_r3_dv_horizon_status_try, xid_is_normal,
};
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_result_out;
use std::collections::HashSet;
pub const SIFT_TID_HASH_MAGIC: u32 = 0x4844_4954;
pub use crate::f2::storage::abi::consts::{SEC_TID_HASH, SEC_TID_INDEX};
pub use crate::f2::storage::build::scan::sparse_part::CTidIndexEntry;
/// C-ABI mirror of `SiftTidHashHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTidHashHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub log2_buckets: u32,
    pub nrows: u32,
}
/// C-ABI mirror of `SiftTidHashProbe` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTidHashProbe {
    pub hdr: CTidHashHdr,
    pub granule: u32,
    pub _pad: u32,
    pub tids: *mut u64,
}
/// C-ABI mirror of `SiftCdRemap` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCdRemap {
    pub part_gen: u64,
    pub granule_id: u32,
    pub row: u16,
    pub _pad: [u8; 18],
}
const _: () = assert!(core::mem::size_of::<CTidIndexEntry>() == 24);
const _: () = assert!(core::mem::size_of::<CTidHashHdr>() == 16);
const _: () = assert!(core::mem::size_of::<CTidHashProbe>() == 32);
const _: () = assert!(core::mem::size_of::<CCdRemap>() == 32);
#[inline]
pub(crate) unsafe fn sift_r3_del_cd_remap_by_new(rm: *const c_void, tid: u64) -> *const CCdRemap {
    unsafe { sift_cd_remap_by_new(rm.cast(), tid).cast() }
}
#[inline]
pub(crate) unsafe fn sift_r3_del_cd_remap_supersedes(
    rm: *const c_void,
    part_gen: u64,
    g: u32,
    row: u16,
    tid: u64,
) -> bool {
    unsafe { sift_cd_remap_supersedes(rm.cast(), part_gen, g, row, tid) }
}
#[inline]
pub(crate) unsafe fn sift_r3_del_part_section(
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
) -> *const c_void {
    unsafe { crate::f2::storage::part::base::read::sift_part_section(part, tag).cast() }
}
#[inline]
pub(crate) unsafe fn sift_r3_del_part_read_sec_bytes_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    se: *const c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::base::read::sift_r3_part_read_section_bytes(
            rel,
            part,
            se.cast(),
            off,
            len,
            dst.cast(),
            err,
        )
    }
}
pub(crate) use crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids as sift_r3_del_part_read_tids_try;
pub(crate) use crate::f2::storage::part::base::read::sift_r3_part_read_section as sift_r3_del_part_read_sec_try;
#[inline]
pub(crate) fn sift_r3_del_tid_hash_bucket(tid: u64, log2_buckets: u32) -> u32 {
    (sift_f2_l0::wire::fmix64(tid) >> (64 - log2_buckets)) as u32
}
pub(crate) struct SiftR3DelTidHashProbeTryArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part: *const sift_pg_col::host::types::CSiftPart,
    pub(crate) dir: *const CGranuleDesc,
    pub(crate) nrows: u64,
    pub(crate) tid: u64,
    pub(crate) probe: *mut CTidHashProbe,
    pub(crate) cb: unsafe extern "C" fn(*mut c_void, u32, u16),
    pub(crate) arg: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_del_tid_hash_probe_try(
    SiftR3DelTidHashProbeTryArgs {
        rel,
        part,
        dir,
        nrows,
        tid,
        probe,
        cb,
        arg,
        err,
    }: SiftR3DelTidHashProbeTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::part::tid::sift_rs_tid_hash_probe(
                crate::f2::storage::part::tid::SiftRsTidHashProbeArgs {
                    rel,
                    part,
                    dir,
                    nrows,
                    tid,
                    probe,
                    match_fn: cb,
                    arg,
                },
            )
        })
    }
}
pub(crate) struct SiftR3DelBulkRangeTryArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) key_lo: *const u8,
    pub(crate) key_hi: *const u8,
    pub(crate) recs_in: *const CPendDelRec,
    pub(crate) n_in: c_int,
    pub(crate) fold: bool,
    pub(crate) spec: *const sift_pg_base::abi::CSiftPartSpec,
    pub(crate) out_resolved: &'a0 mut c_int,
}
pub(crate) unsafe fn sift_r3_del_bulk_range_try(
    SiftR3DelBulkRangeTryArgs {
        rel,
        part_id,
        key_lo,
        key_hi,
        recs_in,
        n_in,
        fold,
        spec,
        out_resolved,
    }: SiftR3DelBulkRangeTryArgs<'_>,
) -> Result<(), SiftError> {
    let res = unsafe {
        crate::storage::l0::del::bulk_orch::del_bulk_range_orch(
            crate::storage::l0::del::bulk_orch::DelBulkRangeOrchArgs {
                rel,
                part_id,
                key_lo,
                key_hi,
                recs_in,
                n_in,
                fold,
                spec,
            },
        )?
    };
    *out_resolved = res;
    Ok(())
}
#[inline]
fn part_gen_of(part: *const sift_pg_col::host::types::CSiftPart) -> u64 {
    unsafe { *part.byte_add(16).cast::<u64>() }
}
#[inline]
fn part_nrows_of(part: *const sift_pg_col::host::types::CSiftPart) -> u64 {
    unsafe { *part.byte_add(32).cast::<u64>() }
}
#[inline]
fn part_ngranules_of(part: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { *part.byte_add(48).cast::<u32>() }
}
#[inline]
fn row_dead(dead_rows: *const CDvImage, g: u32, row: u16) -> bool {
    !dead_rows.is_null() && unsafe { sift_dv_image_dead(dead_rows, g, row) }
}
pub(crate) struct DelOrder {
    pub recs: *const CPendDelRec,
    pub ord: Vec<u32>,
}
impl DelOrder {
    pub fn build(recs: *const CPendDelRec, n: c_int) -> Self {
        let nu = n.max(0) as usize;
        let mut ord: Vec<u32> = (0..nu as u32).collect();
        let mut ordered = 1usize;
        while ordered < nu && unsafe { (*recs.add(ordered - 1)).tid <= (*recs.add(ordered)).tid } {
            ordered += 1;
        }
        if ordered < nu {
            sift_host::sort::sort_unstable_by(&mut ord[..], &mut |&a, &b| {
                let (ta, tb) =
                    unsafe { ((*recs.add(a as usize)).tid, (*recs.add(b as usize)).tid) };
                ta.cmp(&tb).then_with(|| a.cmp(&b))
            });
        }
        Self { recs, ord }
    }
    pub fn range(&self, lo: u64, hi: u64) -> (usize, usize) {
        unsafe {
            let from = self
                .ord
                .partition_point(|&idx| (*self.recs.add(idx as usize)).tid < lo);
            let rest = &self.ord[from..];
            let to = from + rest.partition_point(|&idx| (*self.recs.add(idx as usize)).tid <= hi);
            (from, to)
        }
    }
}
pub(crate) struct CandSet {
    pub order: DelOrder,
    slots: Vec<u32>,
    mask: usize,
    pub bloom: u64,
}
impl CandSet {
    pub fn build(recs: *const CPendDelRec, n: c_int) -> Self {
        let nu = n.max(0) as usize;
        let size = (2 * nu.max(1)).next_power_of_two();
        let mask = size - 1;
        let order = DelOrder::build(recs, n);
        let mut slots = vec![0u32; size];
        let mut bloom = 0u64;
        for i in 0..nu {
            let tid = unsafe { (*recs.add(order.ord[i] as usize)).tid };
            let mut h = (fmix64(tid) as usize) & mask;
            while slots[h] != 0
                && unsafe { (*recs.add(order.ord[(slots[h] - 1) as usize] as usize)).tid } != tid
            {
                h = (h + 1) & mask;
            }
            if slots[h] == 0 {
                slots[h] = (i + 1) as u32;
            }
            bloom |= tid_block_bit(tid);
        }
        Self {
            order,
            slots,
            mask,
            bloom,
        }
    }
    #[inline]
    fn first_for(&self, tid: u64) -> u32 {
        let mut h = (fmix64(tid) as usize) & self.mask;
        while self.slots[h] != 0
            && unsafe {
                (*self
                    .order
                    .recs
                    .add(self.order.ord[(self.slots[h] - 1) as usize] as usize))
                .tid
            } != tid
        {
            h = (h + 1) & self.mask;
        }
        self.slots[h]
    }
}
fn locate_remapped(
    part: *const sift_pg_col::host::types::CSiftPart,
    rm: *const c_void,
    recs: *const CPendDelRec,
    n: usize,
    done: *mut bool,
    mk: &mut Vec<CDvMark>,
    dead_rows: *const CDvImage,
) -> Result<(), SiftError> {
    unsafe {
        let pgen = part_gen_of(part);
        for i in 0..n {
            sift_pg_base::pg::check_interrupts()?;
            if *done.add(i) {
                continue;
            }
            let rec = *recs.add(i);
            let m = sift_r3_del_cd_remap_by_new(rm, rec.tid);
            if m.is_null() {
                continue;
            }
            let mr = &*m;
            if mr.part_gen != pgen || row_dead(dead_rows, mr.granule_id, mr.row) {
                continue;
            }
            mk.push(CDvMark {
                granule: mr.granule_id,
                row: mr.row,
                _pad: 0,
                xmax: rec.xmax,
                cmax: rec.cmax,
            });
            *done.add(i) = true;
        }
        Ok(())
    }
}
struct HashMatchCtx<'a> {
    part_gen: u64,
    o: &'a DelOrder,
    dead_rows: *const CDvImage,
    rm: *const c_void,
    done: *mut bool,
    cur_ord: usize,
    cur_tid: u64,
    hits: Vec<(u32, u32, u16)>,
    cap: usize,
}
unsafe extern "C" fn hash_match_cb(arg: *mut c_void, g: u32, row: u16) {
    unsafe {
        let ctx = &mut *arg.cast::<HashMatchCtx<'_>>();
        if (!ctx.rm.is_null()
            && sift_r3_del_cd_remap_supersedes(ctx.rm, ctx.part_gen, g, row, ctx.cur_tid))
            || row_dead(ctx.dead_rows, g, row)
        {
            return;
        }
        let mut c = ctx.cur_ord;
        while c < ctx.o.ord.len() && (*ctx.o.recs.add(ctx.o.ord[c] as usize)).tid == ctx.cur_tid {
            let i = ctx.o.ord[c] as usize;
            if !*ctx.done.add(i) {
                *ctx.done.add(i) = true;
                if ctx.hits.len() < ctx.cap {
                    ctx.hits.push((g, i as u32, row));
                }
                break;
            }
            c += 1;
        }
    }
}
struct LocateViaTidHashArgs<'a0, 'a1> {
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    dir: *const CGranuleDesc,
    cs: &'a0 CandSet,
    done: *mut bool,
    remaining: usize,
    mk: &'a1 mut Vec<CDvMark>,
    dead_rows: *const CDvImage,
    rm: *const c_void,
}
fn locate_via_tid_hash(
    LocateViaTidHashArgs {
        rel,
        part,
        dir,
        cs,
        done,
        remaining,
        mk,
        dead_rows,
        rm,
    }: LocateViaTidHashArgs<'_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let nrows = part_nrows_of(part);
        if remaining == 0 || nrows < SIFT_TID_HASH_MIN_ROWS || (remaining as u64) * 32 >= nrows {
            return Ok(false);
        }
        let se = sift_r3_del_part_section(part, SEC_TID_HASH);
        if se.is_null() {
            return Ok(false);
        }
        let se_len = *se.byte_add(16).cast::<u64>();
        let hsz = core::mem::size_of::<CTidHashHdr>() as u64;
        if se_len < hsz {
            return Ok(false);
        }
        let mut hdr = CTidHashHdr::default();
        crate::f2::storage::part::base::read::part_read_section_bytes_impl(
            rel,
            part,
            se.cast(),
            0,
            hsz,
            (&raw mut hdr).cast(),
        )?;
        if hdr.magic != SIFT_TID_HASH_MAGIC
            || (hdr.nrows as u64) != nrows
            || hdr.log2_buckets == 0
            || hdr.log2_buckets > 30
        {
            return Ok(false);
        }
        let o = &cs.order;
        let mut targets: Vec<(u32, usize)> = Vec::with_capacity(remaining);
        let mut k = 0usize;
        while k < o.ord.len() {
            let tid = (*o.recs.add(o.ord[k] as usize)).tid;
            let mut first_unres: Option<usize> = None;
            while k < o.ord.len() && (*o.recs.add(o.ord[k] as usize)).tid == tid {
                if !*done.add(o.ord[k] as usize) && first_unres.is_none() {
                    first_unres = Some(k);
                }
                k += 1;
            }
            if let Some(fu) = first_unres {
                let bkt = sift_r3_del_tid_hash_bucket(tid, hdr.log2_buckets);
                targets.push((bkt, fu));
            }
        }
        if targets.is_empty() {
            return Ok(true);
        }
        targets.sort_unstable();
        let mut probe = CTidHashProbe {
            hdr,
            granule: u32::MAX,
            _pad: 0,
            tids: ptr::null_mut(),
        };
        let mut ctx = HashMatchCtx {
            part_gen: part_gen_of(part),
            o,
            dead_rows,
            rm,
            done,
            cur_ord: 0,
            cur_tid: 0,
            hits: Vec::with_capacity(remaining),
            cap: remaining,
        };
        let mut res = Ok(());
        for &(_, ord_idx) in &targets {
            let mut eb2 = SiftErrBuf::default();
            let st_i = sift_host_check_interrupts(&mut eb2);
            if st_i != SiftStatus::Ok {
                res = Err(err_from_buf(st_i, &eb2));
                break;
            }
            ctx.cur_ord = ord_idx;
            ctx.cur_tid = (*o.recs.add(o.ord[ord_idx] as usize)).tid;
            let st_p = sift_r3_del_tid_hash_probe_try(SiftR3DelTidHashProbeTryArgs {
                rel,
                part,
                dir,
                nrows,
                tid: ctx.cur_tid,
                probe: &mut probe,
                cb: hash_match_cb,
                arg: (&mut ctx as *mut HashMatchCtx<'_>).cast(),
                err: &mut eb2,
            });
            if st_p != SiftStatus::Ok {
                res = Err(err_from_buf(st_p, &eb2));
                break;
            }
        }
        if !probe.tids.is_null() {
            scope_free(probe.tids);
        }
        res?;
        sift_host::sort::sort_unstable_by(&mut ctx.hits[..], &mut |a, b| {
            a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1))
        });
        for (g, target, row) in ctx.hits {
            let rec = *o.recs.add(target as usize);
            mk.push(CDvMark {
                granule: g,
                row,
                _pad: 0,
                xmax: rec.xmax,
                cmax: rec.cmax,
            });
        }
        Ok(true)
    }
}
struct MarkGranuleArgs<'a0, 'a1, 'a2> {
    part_gen: u64,
    g: u32,
    tids: *const u64,
    nrows: u16,
    cs: &'a0 CandSet,
    done: *mut bool,
    mk: &'a1 mut Vec<CDvMark>,
    dead_rows: *const CDvImage,
    rm: *const c_void,
    hits: &'a2 mut Vec<(u32, u16)>,
}
fn mark_granule(
    MarkGranuleArgs {
        part_gen,
        g,
        tids,
        nrows,
        cs,
        done,
        mk,
        dead_rows,
        rm,
        hits,
    }: MarkGranuleArgs<'_, '_, '_>,
) {
    unsafe {
        let o = &cs.order;
        hits.clear();
        for r in 0..nrows {
            let tid = *tids.add(r as usize);
            let first = cs.first_for(tid);
            if first == 0
                || (!rm.is_null() && sift_r3_del_cd_remap_supersedes(rm, part_gen, g, r, tid))
                || row_dead(dead_rows, g, r)
            {
                continue;
            }
            let mut c = (first - 1) as usize;
            while c < o.ord.len() && (*o.recs.add(o.ord[c] as usize)).tid == tid {
                let i = o.ord[c] as usize;
                if !*done.add(i) {
                    *done.add(i) = true;
                    hits.push((i as u32, r));
                    break;
                }
                c += 1;
            }
        }
        sift_host::sort::sort_unstable_by_key(&mut hits[..], |h| h.0);
        for &(target, row) in hits.iter() {
            let rec = *o.recs.add(target as usize);
            mk.push(CDvMark {
                granule: g,
                row,
                _pad: 0,
                xmax: rec.xmax,
                cmax: rec.cmax,
            });
        }
    }
}
pub(crate) struct LocateOrderedImplArgs<'a0, 'a1> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part: *const sift_pg_col::host::types::CSiftPart,
    pub(crate) dir: *const CGranuleDesc,
    pub(crate) cs: &'a0 CandSet,
    pub(crate) done: *mut bool,
    pub(crate) remaining: usize,
    pub(crate) mk: &'a1 mut Vec<CDvMark>,
    pub(crate) dead_rows: *const CDvImage,
    pub(crate) rm: *const c_void,
}
pub(crate) fn locate_ordered_impl(
    LocateOrderedImplArgs {
        rel,
        part,
        dir,
        cs,
        done,
        remaining,
        mk,
        dead_rows,
        rm,
    }: LocateOrderedImplArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let o = &cs.order;
        if !rm.is_null() {
            locate_remapped(part, rm, o.recs, o.ord.len(), done, mk, dead_rows)?;
        }
        if locate_via_tid_hash(LocateViaTidHashArgs {
            rel,
            part,
            dir,
            cs,
            done,
            remaining: remaining.saturating_sub(mk.len()),
            mk,
            dead_rows,
            rm,
        })? {
            return Ok(());
        }
        let ng = part_ngranules_of(part);
        let mut len = 0u64;
        let sec_ptr = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_del_part_read_sec_try(rel, part, SEC_TID_INDEX, &mut len, output, eb)
        })?;
        if sec_ptr.is_null() || len != (ng as u64) * (core::mem::size_of::<CTidIndexEntry>() as u64)
        {
            return Err(corrupt_err("The part has no usable TID index.".to_string()));
        }
        let tix = sec_ptr.cast::<CTidIndexEntry>();
        let pgen = part_gen_of(part);
        let mut hits: Vec<(u32, u16)> = Vec::new();
        for g in 0..ng {
            if mk.len() >= remaining {
                break;
            }
            sift_pg_base::pg::check_interrupts()?;
            let te = *tix.add(g as usize);
            if (te.blk_bloom & cs.bloom) == 0 {
                continue;
            }
            let (from, to) = o.range(te.tid_min, te.tid_max);
            if from == to {
                continue;
            }
            let nrows = *dir.byte_add((g as usize) * 64 + 12).cast::<u16>();
            let tids = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_r3_del_part_read_tids_try(rel, part, dir, g, output, eb)
            })?;
            mark_granule(MarkGranuleArgs {
                part_gen: pgen,
                g,
                tids,
                nrows,
                cs,
                done,
                mk,
                dead_rows,
                rm,
                hits: &mut hits,
            });
            scope_free(tids);
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftDelLocateArgs<'a0> {
    pub p_0: *mut HostRel,
    pub p_1: *const sift_pg_col::host::types::CSiftPart,
    pub p_2: *const CGranuleDesc,
    pub p_3: *const CPendDelRec,
    pub p_4: c_int,
    pub p_5: *mut bool,
    pub p_6: &'a0 mut *mut CDvMark,
    pub p_7: *const CDvImage,
    pub p_8: *const c_void,
}
pub unsafe fn sift_del_locate(
    SiftDelLocateArgs {
        p_0,
        p_1,
        p_2,
        p_3,
        p_4,
        p_5,
        p_6,
        p_7,
        p_8,
    }: SiftDelLocateArgs<'_>,
) -> c_int {
    unsafe {
        pg_result_out(p_0, 0, |out| {
            sift_r3_del_locate(SiftR3DelLocateArgs {
                rel: p_0,
                part: p_1,
                dir: p_2,
                recs: p_3,
                n: p_4,
                done: p_5,
                marks_out: p_6,
                base: p_7,
                rm: p_8,
                out_n: out,
            })
        })
    }
}
#[derive(Debug)]
pub struct SiftR3DelLocateArgs<'a0> {
    pub rel: *mut HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub dir: *const CGranuleDesc,
    pub recs: *const CPendDelRec,
    pub n: c_int,
    pub done: *mut bool,
    pub marks_out: &'a0 mut *mut CDvMark,
    pub base: *const CDvImage,
    pub rm: *const c_void,
    pub out_n: *mut c_int,
}
pub unsafe fn sift_r3_del_locate(
    SiftR3DelLocateArgs {
        rel,
        part,
        dir,
        recs,
        n,
        done,
        marks_out,
        base,
        rm,
        out_n,
    }: SiftR3DelLocateArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let cs = CandSet::build(recs, n);
        let mut remaining = 0usize;
        for i in 0..n.max(0) as usize {
            if !*done.add(i) {
                remaining += 1;
            }
        }
        let mut mk: Vec<CDvMark> = Vec::new();
        locate_ordered_impl(LocateOrderedImplArgs {
            rel,
            part,
            dir,
            cs: &cs,
            done,
            remaining,
            mk: &mut mk,
            dead_rows: base,
            rm,
        })?;
        if mk.is_empty() {
            *marks_out = ptr::null_mut();
            *out_n = 0;
        } else {
            let mut eb = SiftErrBuf::default();
            let cx = sift_r3_mcxt_current();
            let bytes = mk.len() * core::mem::size_of::<CDvMark>();
            let dst = sift_r3_rb_alloc(cx, bytes, false, true, &mut eb);
            if dst.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            sift_pg_base::guard::write_slice(dst.cast::<CDvMark>(), mk.as_ref());
            *marks_out = dst.cast();
            *out_n = mk.len() as i32;
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftDelBulkRangeArgs {
    pub p_0: *mut HostRel,
    pub p_1: u64,
    pub p_2: *const u8,
    pub p_3: *const u8,
    pub p_4: *const CPendDelRec,
    pub p_5: c_int,
    pub p_6: bool,
    pub p_7: *const sift_pg_base::abi::CSiftPartSpec,
}
pub unsafe fn sift_del_bulk_range(
    SiftDelBulkRangeArgs {
        p_0,
        p_1,
        p_2,
        p_3,
        p_4,
        p_5,
        p_6,
        p_7,
    }: SiftDelBulkRangeArgs,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0, 0, |out| {
            sift_r3_del_bulk_range(SiftR3DelBulkRangeArgs {
                rel: p_0,
                part_id: p_1,
                key_lo: p_2,
                key_hi: p_3,
                recs_in: p_4,
                n_in: p_5,
                fold: p_6,
                spec: p_7,
                out_resolved: out,
            })
        })
    }
}
#[derive(Debug)]
pub struct SiftR3DelBulkRangeArgs {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub key_hi: *const u8,
    pub recs_in: *const CPendDelRec,
    pub n_in: c_int,
    pub fold: bool,
    pub spec: *const sift_pg_base::abi::CSiftPartSpec,
    pub out_resolved: *mut c_int,
}
pub unsafe fn sift_r3_del_bulk_range(
    SiftR3DelBulkRangeArgs {
        rel,
        part_id,
        key_lo,
        key_hi,
        recs_in,
        n_in,
        fold,
        spec,
        out_resolved,
    }: SiftR3DelBulkRangeArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut res = 0;
        sift_r3_del_bulk_range_try(SiftR3DelBulkRangeTryArgs {
            rel,
            part_id,
            key_lo,
            key_hi,
            recs_in,
            n_in,
            fold,
            spec,
            out_resolved: &mut res,
        })?;
        *out_resolved = res;
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_del_drop_aborted(
    recs: *mut CPendDelRec,
    n: c_int,
    running_out: *mut bool,
    out_n: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let mut hc = CXidHorizonCacheBuf([0; 528]);
        let mut eb = SiftErrBuf::default();
        sift_r3_dv_horizon_init_try(&mut hc, 0)?;
        let mut out = 0usize;
        for i in 0..n.max(0) as usize {
            let rec = *recs.add(i);
            let hst = if xid_is_normal(rec.xmax) {
                let mut h = 0;
                let st2 = sift_r3_dv_horizon_status_try(&mut hc, rec.xmax, &mut h, &mut eb);
                sift_pg_base::pg::error::check_status(st2, &eb)?;
                h
            } else {
                SIFT_H_COMMITTED_OLD
            };
            if hst != SIFT_H_ABORTED {
                *running_out.add(out) = hst == SIFT_H_RUNNING;
                *recs.add(out) = rec;
                out += 1;
            }
        }
        *out_n = out as i32;
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_del_unresolved_waiting(
    recs: *const CPendDelRec,
    n: c_int,
    done: *const bool,
    running: *const bool,
    keep_all: bool,
    out: *mut CPendDelRec,
) -> c_int {
    unsafe {
        let mut k = 0usize;
        for i in 0..n.max(0) as usize {
            if !(*done.add(i)) && (keep_all || { *running.add(i) }) {
                *out.add(k) = *recs.add(i);
                k += 1;
            }
        }
        let _ = HashSet::<u64>::new;
        k as i32
    }
}
