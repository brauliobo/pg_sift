use crate::c::sift_host_check_interrupts;
pub use crate::f2::consts::SIFT_TID_HASH_MIN_ROWS;
use crate::f2::storage::abi::base::{CGranuleDesc, CPendDelRec};
use crate::f2::storage::codec::p1::fmix64;
use crate::f2::storage::col_delta::srv_scan::CdRemapBatch;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::del::pend::tid_block_bit;
use crate::f2::storage::l0::delvec::{
    CDvImage, CDvMark, CXidHorizonCacheBuf, SIFT_H_ABORTED, SIFT_H_COMMITTED_OLD, SIFT_H_RUNNING,
    sift_r3_dv_horizon_init_try, sift_r3_dv_horizon_status_try, xid_is_normal,
};

use sift_abi::HostRel;
use sift_host::SiftError;
pub const SIFT_TID_HASH_MAGIC: u32 = 0x4844_4954;
pub use crate::f2::storage::abi::consts::{SEC_TID_HASH, SEC_TID_INDEX};
pub use crate::f2::storage::build::scan::sparse_part::CTidIndexEntry;
pub use sift_f2_l0::l0_del_delete_wire_types::{CCdRemap, CTidHashHdr};
const _: () = assert!(core::mem::size_of::<CTidIndexEntry>() == 24);
pub(crate) use crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids as sift_r3_del_part_read_tids_try;
pub(crate) use crate::f2::storage::part::base::api::sift_r3_part_read_section as sift_r3_del_part_read_sec_try;
struct DeletePart<'a> {
    rel: &'a HostRel,
    part: &'a sift_pg_col::host::types::CSiftPart,
    dir: &'a [CGranuleDesc],
    dead: Option<&'a CDvImage<'a>>,
    remap: Option<&'a CdRemapBatch<'a>>,
}

impl DeletePart<'_> {
    fn dead(&self, g: u32, row: u16) -> bool {
        self.dead.is_some_and(|img| img.dead(g, row))
    }
}
pub(crate) struct DelOrder<'a> {
    pub recs: &'a [CPendDelRec],
    pub ord: Vec<u32>,
}
impl<'a> DelOrder<'a> {
    pub fn build(recs: &'a [CPendDelRec]) -> Self {
        let nu = recs.len();
        let mut ord: Vec<u32> = (0..nu as u32).collect();
        let sorted = recs.windows(2).all(|w| w[0].tid <= w[1].tid);
        if !sorted {
            sift_host::sort::sort_unstable_by(&mut ord[..], &mut |&a, &b| {
                let (ta, tb) = (recs[a as usize].tid, recs[b as usize].tid);
                ta.cmp(&tb).then_with(|| a.cmp(&b))
            });
        }
        Self { recs, ord }
    }
    pub fn range(&self, lo: u64, hi: u64) -> (usize, usize) {
        let from = self.ord.partition_point(|&idx| self.recs[idx as usize].tid < lo);
        let rest = &self.ord[from..];
        let to = from + rest.partition_point(|&idx| self.recs[idx as usize].tid <= hi);
        (from, to)
    }
}
pub(crate) struct CandSet<'a> {
    pub order: DelOrder<'a>,
    slots: Vec<(u64, u32)>,
    mask: usize,
    pub bloom: u64,
}
impl<'a> CandSet<'a> {
    pub fn build(recs: &'a [CPendDelRec]) -> Self {
        let nu = recs.len();
        let size = (2 * nu.max(1)).next_power_of_two();
        let mask = size - 1;
        let order = DelOrder::build(recs);
        let mut slots = vec![(0u64, 0u32); size];
        let mut bloom = 0u64;
        for i in 0..nu {
            let tid = recs[order.ord[i] as usize].tid;
            let mut h = (fmix64(tid) as usize) & mask;
            while slots[h].1 != 0 && slots[h].0 != tid {
                h = (h + 1) & mask;
            }
            if slots[h].1 == 0 {
                slots[h] = (tid, (i + 1) as u32);
            }
            bloom |= tid_block_bit(tid);
        }
        Self { order, slots, mask, bloom }
    }
    #[inline]
    pub fn range(&self, lo: u64, hi: u64) -> (usize, usize) {
        self.order.range(lo, hi)
    }
    pub fn may_hold(&self, done: &[bool], tid_min: u64, tid_max: u64) -> bool {
        if tid_max == 0 {
            return true;
        }
        let (from, to) = self.order.range(tid_min, tid_max);
        self.order.ord[from..to].iter().any(|&idx| !done[idx as usize])
    }
    #[inline(always)]
    fn first_for(&self, tid: u64) -> u32 {
        let mut h = (fmix64(tid) as usize) & self.mask;
        loop {
            let (k, s) = self.slots[h];
            if s == 0 || k == tid {
                return s;
            }
            h = (h + 1) & self.mask;
        }
    }
    #[inline]
    fn indices_from(&self, start_1: u32, tid: u64) -> impl Iterator<Item = usize> + '_ {
        let start = (start_1 - 1) as usize;
        self.order.ord[start..].iter().map(|&idx| idx as usize).take_while(move |&i| self.order.recs[i].tid == tid)
    }
}
fn locate_remapped(target: &DeletePart<'_>, cs: &CandSet<'_>, done: &mut [bool], mk: &mut Vec<CDvMark>) {
    let Some(batch) = target.remap else { return };
    let pgen = target.part.hdr().part_gen;
    let o = &cs.order;
    for mr in batch.remapped_for_part(pgen) {
        if (cs.bloom & tid_block_bit(mr.new_tid)) == 0 {
            continue;
        }
        let start = cs.first_for(mr.new_tid);
        if start == 0 || target.dead(mr.granule_id, mr.row) {
            continue;
        }
        for i in cs.indices_from(start, mr.new_tid) {
            if !done[i] {
                let rec = o.recs[i];
                mk.push(CDvMark { granule: mr.granule_id, row: mr.row, _pad: 0, xmax: rec.xmax, cmax: rec.cmax });
                done[i] = true;
            }
        }
    }
}
struct HashMatchCtx<'a> {
    target: &'a DeletePart<'a>,
    o: &'a DelOrder<'a>,
    done: &'a mut [bool],
    cur_ord: usize,
    cur_tid: u64,
    hits: Vec<(u32, u32, u16)>,
    cap: usize,
}
impl HashMatchCtx<'_> {
    fn matched(&mut self, g: u32, row: u16) {
        if self.target.dead(g, row) {
            return;
        }
        for &idx in self.o.ord[self.cur_ord..].iter().take_while(|&&idx| self.o.recs[idx as usize].tid == self.cur_tid)
        {
            let i = idx as usize;
            if !self.done[i] {
                self.done[i] = true;
                if self.hits.len() < self.cap {
                    self.hits.push((g, i as u32, row));
                }
                break;
            }
        }
    }
}

fn locate_via_tid_hash(
    target: &DeletePart<'_>,
    cs: &CandSet<'_>,
    tid_bounds: (u64, u64),
    done: &mut [bool],
    remaining: usize,
    mk: &mut Vec<CDvMark>,
    mut base_hits: Option<&mut Vec<(u32, u16, usize)>>,
) -> Result<bool, SiftError> {
    let (tid_min, tid_max) = tid_bounds;
    unsafe {
        let o = &cs.order;
        let DeletePart { rel, part, dir, .. } = *target;
        let use_range = tid_max != 0;
        let (from, to) = if use_range { o.range(tid_min, tid_max) } else { (0, o.ord.len()) };
        if use_range && from == to {
            return Ok(true);
        }

        let range_rem = if use_range {
            let mut c = 0usize;
            for &idx in &o.ord[from..to] {
                if !done[idx as usize] {
                    c += 1;
                }
            }
            if c == 0 {
                return Ok(true);
            }
            c
        } else {
            remaining
        };
        let nrows = part.hdr().nrows;
        if range_rem == 0 || nrows < SIFT_TID_HASH_MIN_ROWS || (range_rem as u64) * 32 >= nrows {
            return Ok(false);
        }
        let reader = sift_pg_col::host::types::PartReader::borrow(rel, part)?;
        let view = crate::storage::abi::PartViewRef::from(reader.part);
        let Some(section) = view.section(SEC_TID_HASH) else { return Ok(false) };
        let mut bytes = [0; sift_f2_part::tid::TidHashHdr::WIRE_SIZE];
        if section.entry().len < bytes.len() as u64 {
            return Ok(false);
        }
        section.read_at(rel, 0, &mut bytes)?;
        let hdr = sift_f2_part::tid::TidHashHdr::decode(&bytes)?;
        if hdr.magic != SIFT_TID_HASH_MAGIC
            || (hdr.nrows as u64) != nrows
            || hdr.log2_buckets == 0
            || hdr.log2_buckets > 30
        {
            return Ok(false);
        }
        let mut targets: Vec<(u32, usize)> = Vec::with_capacity(range_rem);
        let mut k = from;
        for grp in o.ord[from..to].chunk_by(|&a, &b| o.recs[a as usize].tid == o.recs[b as usize].tid) {
            let tid = o.recs[grp[0] as usize].tid;
            if let Some(off) = grp.iter().position(|&idx| !done[idx as usize]) {
                let bkt = sift_f2_part::tid::tid_hash_bucket(tid, hdr.log2_buckets);
                targets.push((bkt, k + off));
            }
            k += grp.len();
        }
        if targets.is_empty() {
            return Ok(true);
        }
        targets.sort_unstable();
        let mut probe = crate::storage::part::tid::TidProbe::new(
            sift_pg_col::host::types::GranuleReader { reader, dir },
            nrows,
            hdr,
        );
        let mut ctx = HashMatchCtx {
            target,
            o,
            done,
            cur_ord: 0,
            cur_tid: 0,
            hits: Vec::with_capacity(range_rem),
            cap: range_rem,
        };
        targets.iter().try_for_each(|&(_, ord_idx)| {
            sift_pg_base::host_result!(sift_host_check_interrupts())?;
            ctx.cur_ord = ord_idx;
            ctx.cur_tid = o.recs[o.ord[ord_idx] as usize].tid;
            probe.visit(ctx.cur_tid, |g, row| ctx.matched(g, row))
        })?;
        sift_host::sort::sort_unstable_by(&mut ctx.hits[..], &mut |a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (g, target_idx, row) in ctx.hits {
            let rec = o.recs[target_idx as usize];
            mk.push(CDvMark { granule: g, row, _pad: 0, xmax: rec.xmax, cmax: rec.cmax });
            if let Some(base) = base_hits.as_deref_mut() {
                base.push((g, row, target_idx as usize));
            }
        }
        Ok(true)
    }
}

fn mark_granule(
    target: &DeletePart<'_>,
    g: u32,
    tids: &[u64],
    cs: &CandSet<'_>,
    done: &mut [bool],
    mk: &mut Vec<CDvMark>,
    mut base_hits: Option<&mut Vec<(u32, u16, usize)>>,
) {
    let o = &cs.order;
    let mut hits: Vec<(u32, u16)> = Vec::new();

    for (r, &tid) in tids.iter().enumerate() {
        if (cs.bloom & tid_block_bit(tid)) == 0 {
            continue;
        }
        let start = cs.first_for(tid);
        if start == 0 {
            continue;
        }
        if let Some(i) = cs.indices_from(start, tid).find(|&i| !done[i]) {
            let r = r as u16;
            if target.dead(g, r) {
                continue;
            }
            done[i] = true;
            hits.push((i as u32, r));
        }
    }
    sift_host::sort::sort_unstable_by_key(&mut hits[..], |h| h.0);
    for &(target_idx, row) in hits.iter() {
        let rec = o.recs[target_idx as usize];
        mk.push(CDvMark { granule: g, row, _pad: 0, xmax: rec.xmax, cmax: rec.cmax });
        if let Some(base) = base_hits.as_deref_mut() {
            base.push((g, row, target_idx as usize));
        }
    }
}

fn locate_ordered_impl(
    target: &DeletePart<'_>,
    cs: &CandSet<'_>,
    tid_min: u64,
    tid_max: u64,
    done: &mut [bool],
    mk: &mut Vec<CDvMark>,
) -> Result<(), SiftError> {
    unsafe {
        let o = &cs.order;
        let DeletePart { rel, part, dir, .. } = *target;
        locate_remapped(target, cs, done, mk);
        let pgen = part.hdr().part_gen;
        let track_base = target.remap.is_some_and(|b| b.part_has_moves(pgen));
        let base_start = mk.len();
        let base_remaining = if tid_max != 0 {
            let (from, to) = cs.range(tid_min, tid_max);
            o.ord[from..to].iter().filter(|&&idx| !done[idx as usize]).count()
        } else {
            done.iter().filter(|&&marked| !marked).count()
        };
        let mut base_hits: Vec<(u32, u16, usize)> = Vec::new();
        let used_hash = locate_via_tid_hash(
            target,
            cs,
            (tid_min, tid_max),
            done,
            base_remaining,
            mk,
            track_base.then_some(&mut base_hits),
        )?;
        if !used_hash && base_remaining > 0 {
            let ng = dir.len();
            let section =
                sift_r3_del_part_read_sec_try(sift_pg_col::host::types::PartReader::borrow(rel, part)?, SEC_TID_INDEX)?;
            let len = section.as_ref().map_or(0, |bytes| bytes.len() as u64);
            let sec_ptr = section.map_or(core::ptr::null_mut::<core::ffi::c_void>(), |bytes| bytes.into_raw().cast());
            if sec_ptr.is_null() || len != (ng as u64) * (core::mem::size_of::<CTidIndexEntry>() as u64) {
                return Err(corrupt_err("The part has no usable TID index.".to_string()));
            }
            let tix = crate::storage::abi::plain::records::<CTidIndexEntry>(sift_pg_base::guard::opt_slice(
                sec_ptr.cast::<u8>(),
                len as usize,
            ))?;
            for (g, te) in tix.iter().enumerate() {
                if !track_base && mk.len() - base_start >= base_remaining {
                    break;
                }
                sift_pg_base::pg::check_interrupts()?;

                if (te.blk_bloom & cs.bloom) == 0 {
                    continue;
                }
                let (from, to) = o.range(te.tid_min, te.tid_max);
                if from == to {
                    continue;
                }
                let reader = sift_pg_col::host::types::PartReader::borrow(rel, part)?;
                let tids =
                    sift_r3_del_part_read_tids_try(sift_pg_col::host::types::GranuleReader { reader, dir }, g as u32)?;
                mark_granule(target, g as u32, &tids, cs, done, mk, track_base.then_some(&mut base_hits));
            }
        }
        if let Some(batch) = target.remap.filter(|_| !base_hits.is_empty()) {
            let query: Vec<(u32, u16, u64)> = base_hits.iter().map(|&(g, r, idx)| (g, r, o.recs[idx].tid)).collect();
            let superseded = batch.find_superseded(pgen, &query)?;
            let mut write = base_start;
            for (k, &is_sup) in superseded.iter().enumerate() {
                if is_sup {
                    done[base_hits[k].2] = false;
                } else {
                    mk[write] = mk[base_start + k];
                    write += 1;
                }
            }
            mk.truncate(write);
        }
        Ok(())
    }
}

pub(crate) fn sift_r3_del_locate_with_cs(
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    dir: &[CGranuleDesc],
    cs: &CandSet<'_>,
    tid_min: u64,
    tid_max: u64,
    done: &mut [bool],
    base: Option<&CDvImage<'_>>,
    rm: Option<&CdRemapBatch<'_>>,
) -> Result<Vec<CDvMark>, SiftError> {
    let target = DeletePart { rel, part, dir, dead: base, remap: rm };
    let mut mk: Vec<CDvMark> = Vec::new();
    locate_ordered_impl(&target, cs, tid_min, tid_max, done, &mut mk)?;
    Ok(mk)
}

pub(super) fn sift_r3_del_drop_aborted(
    recs: &mut [CPendDelRec],
    running: &mut [core::mem::MaybeUninit<bool>],
) -> Result<usize, SiftError> {
    {
        let mut hc = CXidHorizonCacheBuf([0; 528]);
        sift_r3_dv_horizon_init_try(&mut hc, 0)?;
        let mut out = 0usize;
        for i in 0..recs.len() {
            let rec = recs[i];
            let hst = if xid_is_normal(rec.xmax) {
                sift_r3_dv_horizon_status_try(&mut hc, rec.xmax)
            } else {
                SIFT_H_COMMITTED_OLD
            };
            if hst != SIFT_H_ABORTED {
                running[out].write(hst == SIFT_H_RUNNING);
                recs[out] = rec;
                out += 1;
            }
        }
        Ok(out)
    }
}
