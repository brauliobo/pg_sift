use crate::common::{SIFT_H_ABORTED, err_from_buf};
use crate::host::sift_col_delta_batch_free;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::abi::consts_shared::SIFT_H_COMMITTED_OLD;
use sift_pg_base::host_result;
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
use crate::common::{
    SIFT_COL_DELTA_MAX_REC_BYTES, SIFT_COL_DELTA_PAGE_ROOM, SIFT_COL_DELTA_RUN_OUT_BYTES,
};
use sift_pg_base::abi::consts::SIFT_CDENT_FLAG_LEAF_ADDR;
use sift_pg_base::abi::consts_shared::FIRST_NORMAL_TRANSACTION_ID;
use sift_pg_base::abi::consts_shared::FROZEN_TRANSACTION_ID;
use sift_pg_base::abi::consts_shared::SIFT_CDENT_FLAG_SUBXID;
const FIRST_COMMAND_ID: u32 = 0;
/// C-ABI mirror of `SiftColDeltaEntryHdr` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaEntryHdr {
    pub part_gen: u64,
    pub granule_id: u32,
    pub tid_blk: u32,
    pub tid_off: u16,
    pub row_ordinal: u16,
    pub rec_bytes: u16,
    pub ncols: u8,
    pub flags: u8,
    pub xmin: u32,
    pub cid: u32,
}
sift_pg_base::from_zeros!(CSiftColDeltaEntryHdr);
const _: () = assert!(core::mem::size_of::<CSiftColDeltaEntryHdr>() == 32);
impl CSiftColDeltaEntryHdr {
    #[inline]
    pub const fn tid(&self) -> u64 {
        ((self.tid_blk as u64) << 16) | (self.tid_off as u64)
    }
}
/// C-ABI mirror of `SiftColDeltaHorizon`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaHorizon {
    pub ctx: *mut crate::types::CXidHorizonCache,
    pub status: unsafe extern "C" fn(*mut crate::types::CXidHorizonCache, u32, *mut u64) -> c_int,
}
/// C-ABI mirror of `SiftColDeltaCompactPlan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaCompactPlan {
    pub fate: *mut c_void,
    pub want: *mut c_void,
    pub nwant: c_int,
    pub ncarry: c_int,
    pub nfolded: c_int,
    pub ndropped: c_int,
    pub nrecords: c_int,
    pub stripped: u64,
}
sift_pg_base::from_zeros!(CSiftColDeltaCompactPlan);
/// C-ABI mirror of `SiftColDeltaPageSource`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPageSource {
    pub ctx: *mut c_void,
    pub npages: c_int,
    pub page: unsafe extern "C" fn(*mut c_void, c_int, *mut u32) -> *const c_char,
    pub skip: u32,
}
/// C-ABI mirror of `SiftColDeltaRemap`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaRemap {
    pub ctx: *mut c_void,
    pub locate: unsafe extern "C" fn(*mut c_void, u64, *mut u64, *mut u32, *mut u16) -> bool,
}
/// C-ABI mirror of `SiftColDeltaBatch`.
pub use crate::types::CSiftColDeltaBatch;
/// C-ABI mirror of `SiftColDeltaChain`.
pub use crate::types::CSiftColDeltaChain;
#[derive(Debug)]
pub struct SiftColDeltaPassRs {
    gens: Vec<u64>,
    live: Vec<u64>,
    hz: CSiftColDeltaHorizon,
    fold_limit: u32,
    blocked: HashMap<(u64, u64), u64>,
}
pub struct SiftColDeltaCarryRs {
    mm: HashMap<u64, (u64, u32, u16)>,
    page: CSiftColDeltaBatch,
    run_opaque: *mut c_void,
    next: u64,
    emit: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    emit_ctx: *mut c_void,
}
impl core::fmt::Debug for SiftColDeltaCarryRs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftColDeltaCarryRs")
            .field("mm_len", &self.mm.len())
            .finish()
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
        Self {
            set: HashSet::with_capacity(cap.min(256)),
            fifo: VecDeque::with_capacity(cap.min(256)),
            cap,
        }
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
    cdc_batch_add_try, cdc_decode_col_attnums, cdc_decode_move_tid, cdc_emit_try, cdc_fate_free,
    cdc_page_recs_begin_try, cdc_page_room, cdc_run_feed, cdc_run_free, cdc_run_new, cdc_seen_cap,
    cdc_want_add,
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
    if st == SIFT_H_COMMITTED_OLD && eligible {
        SIFT_CDC_FOLD
    } else {
        SIFT_CDC_CARRY_REMAP
    }
}
pub unsafe fn sift_col_delta_pass_begin(
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: &CSiftColDeltaHorizon,
    fold_limit: u32,
) -> *mut SiftColDeltaPassRs {
    unsafe {
        let g = if !gens.is_null() && ngens > 0 {
            core::slice::from_raw_parts(gens, ngens as usize).to_vec()
        } else {
            Vec::new()
        };
        let l = if !live.is_null() && nlive > 0 {
            core::slice::from_raw_parts(live, nlive as usize).to_vec()
        } else {
            Vec::new()
        };
        let hz_copy = *hz;
        Box::into_raw(Box::new(SiftColDeltaPassRs {
            gens: g,
            live: l,
            hz: hz_copy,
            fold_limit,
            blocked: HashMap::new(),
        }))
    }
}
pub unsafe fn sift_col_delta_pass_end(p: *mut SiftColDeltaPassRs) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p) });
    }
}
pub unsafe fn sift_col_delta_pass_class(
    p: &mut SiftColDeltaPassRs,
    rec: *const u8,
    seq: u32,
    settled: &mut bool,
    fxid: &mut u64,
) -> c_int {
    unsafe {
        let (pass, h) = (p, ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>()));
        *settled = false;
        if !in_sorted(&pass.live, h.part_gen) {
            return SIFT_CDC_DROP;
        }
        let st = (pass.hz.status)(pass.hz.ctx, h.xmin, fxid);
        *settled = st == SIFT_H_COMMITTED_OLD;
        let mut cls = class_of(seq < pass.fold_limit, st, in_sorted(&pass.gens, h.part_gen));
        let key = (
            h.part_gen,
            (u64::from(h.granule_id) << 16) | u64::from(h.row_ordinal & !63),
        );
        let bit = 1u64 << (h.row_ordinal % 64);
        if cls == SIFT_CDC_CARRY_REMAP {
            *pass.blocked.entry(key).or_insert(0) |= bit;
        } else if cls == SIFT_CDC_FOLD
            && pass
                .blocked
                .get(&key)
                .is_some_and(|&bits| (bits & bit) != 0)
        {
            cls = SIFT_CDC_CARRY_REMAP;
        }
        cls
    }
}
#[inline]
fn fate_of(fates: &[u8], seq: usize) -> u8 {
    let idx = seq / 2;
    if idx >= fates.len() {
        return FATE_GONE;
    }
    if seq & 1 == 0 {
        fates[idx] & 0x0F
    } else {
        (fates[idx] >> 4) & 0x0F
    }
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
struct StreamRecordsImplArgs<'a0, 'a1, 'a2> {
    src: &'a0 CSiftColDeltaPageSource,
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: &'a1 CSiftColDeltaHorizon,
    fold_limit: u32,
    freeze: bool,
    plan: &'a2 mut CSiftColDeltaCompactPlan,
}
fn stream_records_impl(
    StreamRecordsImplArgs {
        src,
        gens,
        ngens,
        live,
        nlive,
        hz,
        fold_limit,
        freeze,
        plan,
    }: StreamRecordsImplArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pass = sift_col_delta_pass_begin(gens, ngens, live, nlive, hz, fold_limit);
        struct PassGuard(*mut SiftColDeltaPassRs);
        impl Drop for PassGuard {
            fn drop(&mut self) {
                unsafe { sift_col_delta_pass_end(self.0) };
            }
        }
        let _pg = PassGuard(pass);
        *plan = CSiftColDeltaCompactPlan {
            fate: ptr::null_mut(),
            want: ptr::null_mut(),
            nwant: 0,
            ncarry: 0,
            nfolded: 0,
            ndropped: 0,
            nrecords: 0,
            stripped: 0,
        };
        let mut fates: Vec<u8> = Vec::new();
        let mut seq = 0u32;
        for i in 0..src.npages {
            sift_pg_base::pg::check_interrupts()?;
            let mut recs = ptr::null_mut();
            let mut offs = ptr::null_mut();
            let n: u32 = sift_pg_base::guard::host_out(0, |output, eb| {
                cdc_page_recs_begin_try(src, i, &mut recs, &mut offs, output, eb)
            })?;
            for k in 0..n {
                let rec = recs.add(*offs.add(k as usize) as usize);
                let h = ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>());
                let mut fxid = 0u64;
                let mut settled = false;
                let cls = sift_col_delta_pass_class(&mut *pass, rec, seq, &mut settled, &mut fxid);
                if cls == SIFT_CDC_DROP {
                    plan.ndropped += 1;
                } else if cls == SIFT_CDC_FOLD {
                    plan.nfolded += 1;
                    if fxid > plan.stripped {
                        plan.stripped = fxid;
                    }
                } else {
                    let mut f = if cls == SIFT_CDC_CARRY_REMAP {
                        FATE_MOVES
                    } else {
                        FATE_STAYS
                    };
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
            crate::c::sift_host_free(recs);
            crate::c::sift_host_free(offs);
        }
        plan.nrecords = seq as i32;
        if plan.ncarry == 0 {
            plan.fate = Box::into_raw(Box::new(fates)).cast::<c_void>();
            return Ok(());
        }
        let seen_cap = cdc_seen_cap() as usize;
        let mut seen: Option<SeenPatchesRs> = None;
        let mut end_seq = seq;
        let mut attnums = [0i16; 64];
        for i in (0..src.npages).rev() {
            sift_pg_base::pg::check_interrupts()?;
            let mut recs = ptr::null_mut();
            let mut offs = ptr::null_mut();
            let n: u32 = sift_pg_base::guard::host_out(0, |output, eb| {
                cdc_page_recs_begin_try(src, i, &mut recs, &mut offs, output, eb)
            })?;
            end_seq -= n;
            for k in (0..n).rev() {
                let cur_seq = (end_seq + k) as usize;
                let f = fate_of(&fates, cur_seq);
                if (f & FATE_MASK) == FATE_GONE {
                    continue;
                }
                let rec = recs.add(*offs.add(k as usize) as usize);
                let h = ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>());
                if (f & FATE_SETTLED) != 0
                    && h.ncols > 0
                    && (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) == 0
                {
                    let nc = usize::from(h.ncols).min(attnums.len());
                    cdc_decode_col_attnums(rec, h.rec_bytes, h.ncols, attnums.as_mut_ptr());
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
                    cdc_want_add(plan, h.tid());
                }
            }
            crate::c::sift_host_free(recs);
            crate::c::sift_host_free(offs);
        }
        plan.fate = Box::into_raw(Box::new(fates)).cast();
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsColDeltaCompactStreamArgs<'a0, 'a1, 'a2> {
    pub src: &'a0 CSiftColDeltaPageSource,
    pub gens: *const u64,
    pub ngens: c_int,
    pub live: *const u64,
    pub nlive: c_int,
    pub hz: &'a1 CSiftColDeltaHorizon,
    pub fold_limit: u32,
    pub freeze: bool,
    pub plan: &'a2 mut CSiftColDeltaCompactPlan,
}
pub fn sift_rs_col_delta_compact_stream(
    SiftRsColDeltaCompactStreamArgs {
        src,
        gens,
        ngens,
        live,
        nlive,
        hz,
        fold_limit,
        freeze,
        plan,
    }: SiftRsColDeltaCompactStreamArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    stream_records_impl(StreamRecordsImplArgs {
        src,
        gens,
        ngens,
        live,
        nlive,
        hz,
        fold_limit,
        freeze,
        plan: &mut *plan,
    })
}
pub unsafe fn sift_col_delta_compact_plan_free(plan: *mut CSiftColDeltaCompactPlan) {
    unsafe {
        if plan.is_null() {
            return;
        }
        let p = &mut *plan;
        if !p.fate.is_null() {
            drop(Box::from_raw(p.fate.cast::<Vec<u8>>()));
            p.fate = ptr::null_mut();
        }
        cdc_fate_free(plan);
        ptr::write_bytes(plan, 0, 1);
    }
}
pub unsafe fn sift_col_delta_carry_begin(
    emit: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    emit_ctx: *mut c_void,
) -> *mut SiftColDeltaCarryRs {
    let run_opaque = unsafe { cdc_run_new() };
    Box::into_raw(Box::new(SiftColDeltaCarryRs {
        mm: HashMap::new(),
        page: crate::types::CSiftColDeltaBatch::default(),
        run_opaque,
        next: 0,
        emit,
        emit_ctx,
    }))
}
pub unsafe fn sift_col_delta_carry_free(c: *mut SiftColDeltaCarryRs) {
    unsafe {
        if c.is_null() {
            return;
        }
        let mut b = Box::from_raw(c);
        sift_col_delta_batch_free((&raw mut b.page));
        cdc_run_free(b.run_opaque);
    }
}
fn carry_put(
    c: &mut SiftColDeltaCarryRs,
    next: u64,
    recs: &[u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let room = cdc_page_room();
        let (_, mut off) = (SIFT_COL_DELTA_PAGE_ROOM, 0usize);
        while off < recs.len() {
            let h = ptr::read_unaligned(recs.as_ptr().add(off).cast::<CSiftColDeltaEntryHdr>());
            if c.page.nentries > 0 && c.page.nbytes + u32::from(h.rec_bytes) > room {
                host_result!(cdc_emit_try(c.emit, c.emit_ctx, &mut c.page))?;
                c.page = crate::types::CSiftColDeltaBatch::default();
            }
            cdc_batch_add_try(&mut c.page, next, recs.as_ptr().add(off))?;
            off += usize::from(h.rec_bytes);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_carry_feed(
    c: &mut SiftColDeltaCarryRs,
    plan: &CSiftColDeltaCompactPlan,
    src: &CSiftColDeltaPageSource,
    next: u64,
    remap: *const CSiftColDeltaRemap,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let fates: &[u8] = if plan.fate.is_null() {
            &[]
        } else {
            (&*plan.fate.cast::<Vec<u8>>()).as_slice()
        };
        c.next = next;
        let mut seq = 0usize;
        let mut buf = [0u8; SIFT_COL_DELTA_MAX_REC_BYTES];
        let mut out = [0u8; SIFT_COL_DELTA_RUN_OUT_BYTES];
        for i in 0..src.npages {
            sift_pg_base::pg::check_interrupts()?;
            let mut recs = ptr::null_mut();
            let mut offs = ptr::null_mut();
            let n: u32 = sift_pg_base::guard::host_out(0, |output, eb| {
                cdc_page_recs_begin_try(src, i, &mut recs, &mut offs, output, eb)
            })?;
            for k in 0..n {
                let f = fate_of(fates, seq);
                seq += 1;
                if (f & FATE_MASK) == FATE_GONE {
                    continue;
                }
                let rec = recs.add(*offs.add(k as usize) as usize);
                let mut h = ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>());
                let rlen = usize::from(h.rec_bytes);
                ptr::copy_nonoverlapping(rec, buf.as_mut_ptr(), rlen);
                if (f & FATE_FREEZE) != 0 {
                    h.xmin = FROZEN_TRANSACTION_ID;
                    h.cid = FIRST_COMMAND_ID;
                    h.flags &= !SIFT_CDENT_FLAG_SUBXID;
                    ptr::write_unaligned(buf.as_mut_ptr().cast::<CSiftColDeltaEntryHdr>(), h);
                }
                if (f & FATE_MASK) == FATE_MOVES {
                    let tid = h.tid();
                    let new_tid = cdc_decode_move_tid(buf.as_ptr(), &h);
                    let mut located = false;
                    if !remap.is_null() {
                        let rm = &*remap;
                        located = (rm.locate)(
                            rm.ctx,
                            tid,
                            &mut h.part_gen,
                            &mut h.granule_id,
                            &mut h.row_ordinal,
                        );
                    }
                    if !located && let Some(&(pg, gr, rw)) = c.mm.get(&tid) {
                        h.part_gen = pg;
                        h.granule_id = gr;
                        h.row_ordinal = rw;
                        located = true;
                    }
                    if !located {
                        continue;
                    }
                    if new_tid != 0 {
                        c.mm.insert(new_tid, (h.part_gen, h.granule_id, h.row_ordinal));
                    }
                    ptr::write_unaligned(buf.as_mut_ptr().cast::<CSiftColDeltaEntryHdr>(), h);
                }
                let produced = cdc_run_feed(c.run_opaque, buf.as_ptr(), out.as_mut_ptr()) as usize;
                carry_put(c, next, &out[..produced])?;
            }
            crate::c::sift_host_free(recs);
            crate::c::sift_host_free(offs);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_carry_end(
    c_ptr: *mut SiftColDeltaCarryRs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let c = &mut *c_ptr;
        let mut out = [0u8; SIFT_COL_DELTA_RUN_OUT_BYTES];
        let produced = cdc_run_feed(c.run_opaque, ptr::null(), out.as_mut_ptr()) as usize;
        let next = c.next;
        let res = carry_put(c, next, &out[..produced]);
        if let Err(e) = res {
            sift_col_delta_carry_free(c_ptr);
            return Err(e);
        }
        if c.page.nentries > 0 {
            let mut eb = SiftErrBuf::default();
            let st = cdc_emit_try(c.emit, c.emit_ctx, &mut c.page, &mut eb);
            if st != SiftStatus::Ok {
                sift_col_delta_carry_free(c_ptr);
                return Err(err_from_buf(st, &eb));
            }
        }
        sift_col_delta_carry_free(c_ptr);
        Ok(())
    }
}
