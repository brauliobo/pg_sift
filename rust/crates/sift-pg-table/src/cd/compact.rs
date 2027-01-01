use crate::common::SIFT_H_ABORTED;
use crate::host::sift_col_delta_batch_free;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::abi::consts_shared::SIFT_H_COMMITTED_OLD;
use std::collections::{HashMap, HashSet, VecDeque};
const SIFT_CDC_DROP: c_int = 0;
use crate::common::SIFT_CDC_FOLD;
const SIFT_CDC_CARRY_REMAP: c_int = 2;
const SIFT_CDC_CARRY_KEEP: c_int = 3;
const FATE_GONE: u8 = 0;
const FATE_STAYS: u8 = 1;
const FATE_MOVES: u8 = 2;
const FATE_MASK: u8 = 3;
const FATE_SETTLED: u8 = 4;
const FATE_FREEZE: u8 = 8;
use crate::common::{SIFT_COL_DELTA_MAX_REC_BYTES, SIFT_COL_DELTA_RUN_OUT_BYTES};
use sift_pg_base::abi::consts::SIFT_CDENT_FLAG_LEAF_ADDR;
use sift_pg_base::abi::consts_shared::{FIRST_NORMAL_TRANSACTION_ID, FROZEN_TRANSACTION_ID, SIFT_CDENT_FLAG_SUBXID};
const FIRST_COMMAND_ID: u32 = 0;
pub use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr as CSiftColDeltaEntryHdr;
/// C-ABI mirror of `SiftColDeltaHorizon`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaHorizon {
    pub ctx: *mut crate::types::CXidHorizonCache,
    pub status: unsafe extern "C" fn(*mut crate::types::CXidHorizonCache, u32, *mut u64) -> c_int,
}
use super::fold_store::{PgFoldStore, sift_rs_fold_store_new};
#[derive(Debug, Default)]
pub struct CSiftColDeltaCompactPlan {
    pub fate: Vec<u8>,
    pub want: Option<PgFoldStore>,
    pub nwant: c_int,
    pub ncarry: c_int,
    pub nfolded: c_int,
    pub ndropped: c_int,
    pub nrecords: c_int,
    pub stripped: u64,
}
impl Drop for CSiftColDeltaCompactPlan {
    fn drop(&mut self) {
        if let Some(store) = &self.want {
            if store.searches > 0 {
                crate::leaf::cd_visit_id(27);
            }
            if store.splits > 0 {
                crate::leaf::cd_visit_id(28);
            }
            crate::leaf::cd_visit_id(26);
        }
    }
}
/// C-ABI mirror of `SiftColDeltaPageSource`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPageSource {
    pub ctx: *mut c_void,
    pub npages: c_int,
    pub page: unsafe extern "C" fn(*mut c_void, c_int, *mut u32) -> *const c_char,
    pub skip: u32,
}
/// C-ABI mirror of `SiftColDeltaBatch`.
pub use crate::types::CSiftColDeltaBatch;
/// C-ABI mirror of `SiftColDeltaChain`.
pub use crate::types::CSiftColDeltaChain;
#[derive(Debug)]
pub struct SiftColDeltaPassRs<'a> {
    gens: &'a [u64],
    live: &'a [u64],
    hz: CSiftColDeltaHorizon,
    fold_limit: u32,
    blocked: HashMap<(u64, u64), u64>,
}
pub struct SiftColDeltaCarryRs {
    mm: HashMap<u64, (u64, u32, u16)>,
    page: CSiftColDeltaBatch,
    run: crate::types::CSiftColDeltaRun,
    next: u64,
}
impl core::fmt::Debug for SiftColDeltaCarryRs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftColDeltaCarryRs").field("mm_len", &self.mm.len()).finish()
    }
}
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct SeenPatchKey {
    tid: u64,
    part_gen: u64,
    granule_id: u32,
    row_ordinal: u16,
    attnum: i16,
}
struct SeenPatchesRs {
    set: HashSet<SeenPatchKey>,
    fifo: VecDeque<SeenPatchKey>,
    cap: usize,
}
impl SeenPatchesRs {
    fn new(cap: usize) -> Self {
        Self { set: HashSet::with_capacity(cap.min(256)), fifo: VecDeque::with_capacity(cap.min(256)), cap }
    }
    fn insert_was_seen(&mut self, key: SeenPatchKey) -> bool {
        if self.set.contains(&key) {
            return true;
        }
        if self.set.len() >= self.cap
            && let Some(old) = self.fifo.pop_front()
        {
            self.set.remove(&old);
        }
        self.set.insert(key);
        self.fifo.push_back(key);
        false
    }
}
use crate::leaf::cd_disk::{
    cdc_batch_add, cdc_decode_move_tid, cdc_page_recs_begin_try, cdc_page_room, cdc_run_feed, cdc_run_new, cdc_seen_cap,
};
#[inline]
fn in_sorted(v: &[u64], x: u64) -> bool {
    v.binary_search(&x).is_ok()
}
#[inline]
fn class_of(eligible: bool, st: c_int, rewritten: bool) -> c_int {
    if st == SIFT_H_ABORTED {
        return SIFT_CDC_DROP;
    }
    if !rewritten {
        return SIFT_CDC_CARRY_KEEP;
    }
    if st == SIFT_H_COMMITTED_OLD && eligible { SIFT_CDC_FOLD } else { SIFT_CDC_CARRY_REMAP }
}
pub fn sift_col_delta_pass_begin<'a>(
    gens: &'a [u64],
    live: &'a [u64],
    hz: &CSiftColDeltaHorizon,
    fold_limit: u32,
) -> SiftColDeltaPassRs<'a> {
    SiftColDeltaPassRs { gens, live, hz: *hz, fold_limit, blocked: HashMap::new() }
}
pub unsafe fn sift_col_delta_pass_class(
    pass: &mut SiftColDeltaPassRs<'_>,
    h: &CSiftColDeltaEntryHdr,
    seq: u32,
) -> (c_int, bool, u64) {
    unsafe {
        if !in_sorted(pass.live, h.part_gen) {
            return (SIFT_CDC_DROP, false, 0);
        }
        let mut fxid = 0;
        let st = (pass.hz.status)(pass.hz.ctx, h.xmin, &mut fxid);
        let mut cls = class_of(seq < pass.fold_limit, st, in_sorted(pass.gens, h.part_gen));
        let key = (h.part_gen, (u64::from(h.granule_id) << 16) | u64::from(h.row_ordinal & !63));
        let bit = 1u64 << (h.row_ordinal % 64);
        if cls == SIFT_CDC_CARRY_REMAP {
            *pass.blocked.entry(key).or_insert(0) |= bit;
        } else if cls == SIFT_CDC_FOLD && pass.blocked.get(&key).is_some_and(|&bits| (bits & bit) != 0) {
            cls = SIFT_CDC_CARRY_REMAP;
        }
        (cls, st == SIFT_H_COMMITTED_OLD, fxid)
    }
}
#[inline]
fn fate_of(fates: &[u8], seq: usize) -> u8 {
    let idx = seq / 2;
    if idx >= fates.len() {
        return FATE_GONE;
    }
    if seq & 1 == 0 { fates[idx] & 0x0F } else { (fates[idx] >> 4) & 0x0F }
}
#[inline]
fn fate_set(fates: &mut Vec<u8>, seq: usize, fate: u8) {
    let idx = seq / 2;
    if idx >= fates.len() {
        fates.resize(idx + 1, 0);
    }
    if seq & 1 == 0 {
        fates[idx] = (fates[idx] & 0xF0) | (fate & 0x0F);
    } else {
        fates[idx] = (fates[idx] & 0x0F) | ((fate & 0x0F) << 4);
    }
}
fn stream_records_impl(
    src: &CSiftColDeltaPageSource,
    gens: &[u64],
    live: &[u64],
    hz: &CSiftColDeltaHorizon,
    fold_limit: u32,
    freeze: bool,
    plan: &mut CSiftColDeltaCompactPlan,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut pass = sift_col_delta_pass_begin(gens, live, hz, fold_limit);
        *plan = CSiftColDeltaCompactPlan::default();
        let mut fates: Vec<u8> = Vec::new();
        let mut seq = 0u32;
        for i in 0..src.npages {
            sift_pg_base::pg::check_interrupts()?;
            let page = cdc_page_recs_begin_try(src, i)?;
            let n = page.offsets.len() as u32;
            for k in 0..n {
                let rec = page.get(k as usize).as_ptr();
                let h = ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>());
                let (cls, settled, fxid) = sift_col_delta_pass_class(&mut pass, &h, seq);
                if cls == SIFT_CDC_DROP {
                    plan.ndropped += 1;
                } else if cls == SIFT_CDC_FOLD {
                    plan.nfolded += 1;
                    if fxid > plan.stripped {
                        plan.stripped = fxid;
                    }
                } else {
                    let mut f = if cls == SIFT_CDC_CARRY_REMAP { FATE_MOVES } else { FATE_STAYS };
                    if settled {
                        f |= FATE_SETTLED;
                        if freeze && h.xmin >= FIRST_NORMAL_TRANSACTION_ID {
                            f |= FATE_FREEZE;
                            if fxid > plan.stripped {
                                plan.stripped = fxid;
                            }
                        }
                    }
                    fate_set(&mut fates, seq as usize, f);
                    plan.ncarry += 1;
                }
                seq += 1;
            }
        }
        plan.nrecords = seq as i32;
        if plan.ncarry == 0 {
            plan.fate = fates;
            return Ok(());
        }
        let seen_cap = cdc_seen_cap() as usize;
        let mut seen: Option<SeenPatchesRs> = None;
        let mut end_seq = seq;
        let mut attnums = [0i16; 64];
        for i in (0..src.npages).rev() {
            sift_pg_base::pg::check_interrupts()?;
            let page = cdc_page_recs_begin_try(src, i)?;
            let n = page.offsets.len() as u32;
            end_seq -= n;
            for k in (0..n).rev() {
                let cur_seq = (end_seq + k) as usize;
                let f = fate_of(&fates, cur_seq);
                if (f & FATE_MASK) == FATE_GONE {
                    continue;
                }
                let rec = page.get(k as usize).as_ptr();
                let h = ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>());
                if (f & FATE_SETTLED) != 0 && h.ncols > 0 && (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) == 0 {
                    let nc = usize::from(h.ncols);
                    if nc > attnums.len()
                        || !super::exec::sift_rs_cdc_decode_col_attnums(page.get(k as usize), &mut attnums[..nc])
                    {
                        return Err(sift_host::SiftError::corrupt_data("invalid column delta attributes"));
                    }
                    let sp = seen.get_or_insert_with(|| SeenPatchesRs::new(seen_cap));
                    let mut overwritten = true;
                    for &attnum in &attnums[..nc] {
                        overwritten &= sp.insert_was_seen(SeenPatchKey {
                            tid: h.tid(),
                            part_gen: h.part_gen,
                            granule_id: h.granule_id,
                            row_ordinal: h.row_ordinal,
                            attnum,
                        });
                    }
                    if overwritten {
                        fate_set(&mut fates, cur_seq, FATE_GONE);
                        plan.ndropped += 1;
                        plan.ncarry -= 1;
                        continue;
                    }
                }
                if (f & FATE_MASK) == FATE_MOVES {
                    let store = plan.want.get_or_insert_with(|| {
                        crate::leaf::cd_visit_id(25);
                        sift_rs_fold_store_new()
                    });
                    if store.want_add(h.tid())? {
                        plan.nwant += 1;
                    }
                }
            }
        }
        plan.fate = fates;
        Ok(())
    }
}
pub fn sift_rs_col_delta_compact_stream(
    src: &CSiftColDeltaPageSource,
    gens: &[u64],
    live: &[u64],
    hz: &CSiftColDeltaHorizon,
    fold_limit: u32,
    freeze: bool,
    plan: &mut CSiftColDeltaCompactPlan,
) -> Result<(), sift_host::SiftError> {
    stream_records_impl(src, gens, live, hz, fold_limit, freeze, plan)
}
pub unsafe fn sift_col_delta_carry_begin() -> SiftColDeltaCarryRs {
    let run = cdc_run_new();
    SiftColDeltaCarryRs { mm: HashMap::new(), page: crate::types::CSiftColDeltaBatch::default(), run, next: 0 }
}
impl Drop for SiftColDeltaCarryRs {
    fn drop(&mut self) {
        unsafe {
            sift_col_delta_batch_free(&mut self.page);
        }
    }
}
fn carry_put(
    emit: &mut impl FnMut(&mut CSiftColDeltaBatch) -> Result<(), sift_host::SiftError>,
    c: &mut SiftColDeltaCarryRs,
    next: u64,
    mut rest: &[u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let room = cdc_page_room();
        while !rest.is_empty() {
            let h = ptr::read_unaligned(rest.as_ptr().cast::<CSiftColDeltaEntryHdr>());
            if c.page.nentries > 0 && c.page.nbytes + u32::from(h.rec_bytes) > room {
                emit(&mut c.page)?;
                sift_col_delta_batch_free(&mut c.page);
                c.page = crate::types::CSiftColDeltaBatch::default();
            }
            let (rec, tail) = rest.split_at(usize::from(h.rec_bytes));
            cdc_batch_add(&mut c.page, next, rec);
            rest = tail;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_carry_feed(
    emit: &mut impl FnMut(&mut CSiftColDeltaBatch) -> Result<(), sift_host::SiftError>,
    c: &mut SiftColDeltaCarryRs,
    fates: &[u8],
    src: &CSiftColDeltaPageSource,
    next: u64,
    mut remap: Option<&mut PgFoldStore>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        c.next = next;
        let mut seq = 0usize;
        let mut buf = [0u8; SIFT_COL_DELTA_MAX_REC_BYTES];
        let mut out = [0u8; SIFT_COL_DELTA_RUN_OUT_BYTES];
        for i in 0..src.npages {
            sift_pg_base::pg::check_interrupts()?;
            let page = cdc_page_recs_begin_try(src, i)?;
            let n = page.offsets.len() as u32;
            for k in 0..n {
                let f = fate_of(fates, seq);
                seq += 1;
                if (f & FATE_MASK) == FATE_GONE {
                    continue;
                }
                let rec = page.get(k as usize).as_ptr();
                let mut h = ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>());
                let rlen = usize::from(h.rec_bytes);
                buf[..rlen].copy_from_slice(page.get(k as usize));
                if (f & FATE_FREEZE) != 0 {
                    h.xmin = FROZEN_TRANSACTION_ID;
                    h.cid = FIRST_COMMAND_ID;
                    h.flags &= !SIFT_CDENT_FLAG_SUBXID;
                    ptr::write_unaligned(buf.as_mut_ptr().cast::<CSiftColDeltaEntryHdr>(), h);
                }
                if (f & FATE_MASK) == FATE_MOVES {
                    let tid = h.tid();
                    let new_tid = cdc_decode_move_tid(&buf, &h);
                    let placed = if let Some(store) = remap.as_deref_mut() {
                        crate::leaf::cd_fold::cd_phase_visit(7);
                        store.lookup_placed(tid)?
                    } else {
                        None
                    };
                    let Some(location) = placed.or_else(|| c.mm.get(&tid).copied()) else { continue };
                    (h.part_gen, h.granule_id, h.row_ordinal) = location;
                    if new_tid != 0 {
                        c.mm.insert(new_tid, (h.part_gen, h.granule_id, h.row_ordinal));
                    }
                    ptr::write_unaligned(buf.as_mut_ptr().cast::<CSiftColDeltaEntryHdr>(), h);
                }
                let produced = cdc_run_feed(&mut c.run, Some(&buf), &mut out);
                carry_put(emit, c, next, produced)?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_carry_end(
    emit: &mut impl FnMut(&mut CSiftColDeltaBatch) -> Result<(), sift_host::SiftError>,
    mut c: SiftColDeltaCarryRs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut out = [0u8; SIFT_COL_DELTA_RUN_OUT_BYTES];
        let produced = cdc_run_feed(&mut c.run, None, &mut out);
        let next = c.next;
        carry_put(emit, &mut c, next, produced)?;
        if c.page.nentries > 0 {
            emit(&mut c.page)?;
        }
        Ok(())
    }
}
