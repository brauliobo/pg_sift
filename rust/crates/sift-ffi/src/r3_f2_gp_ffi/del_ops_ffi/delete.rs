//! Live C-ABI cutover replacing `src/col/f2/del/delete.c` (locate + TID matching).

use crate::r3_f2_fm_ffi::col_delta_idx::remap::{sift_cd_remap_by_new, sift_cd_remap_supersedes};
use core::ffi::{c_int, c_void};
use core::ptr;
use std::collections::HashSet;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::{CGranuleDesc, CPendDelRec};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::tid_block_bit;
use crate::r3_f2_gp_ffi::delvec_ffi::{CDvImage, sift_dv_image_dead};
use crate::r3_f2_gp_ffi::delvec_ffi::{
    CDvMark, CXidHorizonCacheBuf, SIFT_H_ABORTED, SIFT_H_COMMITTED_OLD, SIFT_H_RUNNING,
    sift_r3_dv_horizon_init_try, sift_r3_dv_horizon_status_try, xid_is_normal,
};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::fmix64;
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_alloc;
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_free, status_from_eb};

pub const SIFT_TID_HASH_MIN_ROWS: u64 = 4096;
pub const SIFT_TID_HASH_MAGIC: u32 = 0x4844_4954;
pub const SEC_TID_HASH: u16 = 0x103;
pub const SEC_TID_INDEX: u16 = 0x101;
pub const DESC_TID_MIN_OFF: usize = 192;
pub const DESC_TID_MAX_OFF: usize = 200;
pub const DESC_LEVEL_OFF: usize = 8;

/// C-ABI mirror of `SiftTidIndexEntry` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTidIndexEntry {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
}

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
    // SAFETY: forwards directly to Rust `sift_cd_remap_by_new`.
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
    // SAFETY: forwards directly to Rust `sift_cd_remap_supersedes`.
    unsafe { sift_cd_remap_supersedes(rm.cast(), part_gen, g, row, tid) }
}
#[inline]
pub(crate) unsafe fn sift_r3_del_part_section(part: *const c_void, tag: u16) -> *const c_void {
    // SAFETY: forwards directly to Rust `sift_part_section`.
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section(part, tag).cast() }
}
#[inline]
pub(crate) unsafe fn sift_r3_del_part_read_sec_bytes_try(
    rel: *mut c_void,
    part: *const c_void,
    se: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_section_bytes`.
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section_bytes(
            rel,
            part,
            se.cast(),
            off,
            len,
            dst,
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_del_part_read_sec_try(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_section`.
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section(
            rel, part, tag, len_out, out, err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_del_part_read_tids_try(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    g: u32,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_tids`.
    unsafe {
        crate::r3_f2_gp_ffi::granule_part_ffi::read_tids::sift_r3_part_read_tids(
            rel, part, dir, g, out, err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_del_tid_hash_bucket(tid: u64, log2_buckets: u32) -> u32 {
    (sift_f2_l0::wire::fmix64(tid) >> (64 - log2_buckets)) as u32
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_del_tid_hash_probe_try(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    nrows: u64,
    tid: u64,
    probe: *mut CTidHashProbe,
    cb: unsafe extern "C" fn(*mut c_void, u32, u16),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::tid_ffi::sift_rs_tid_hash_probe(
            rel,
            part,
            dir.cast(),
            nrows,
            tid,
            probe.cast(),
            cb,
            arg,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_del_bulk_range_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    recs_in: *const CPendDelRec,
    n_in: c_int,
    fold: bool,
    spec: *const c_void,
    out_resolved: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let res = unsafe {
            super::bulk_orch::del_bulk_range_orch(
                rel, part_id, key_lo, key_hi, recs_in, n_in, fold, spec,
            )?
        };
        unsafe { *out_resolved = res };
        Ok(())
    })
}

#[inline]
fn part_gen_of(part: *const c_void) -> u64 {
    // `SiftPart.hdr.part_gen` is at offset 16.
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *part.cast::<u8>().add(16).cast::<u64>() }
}

#[inline]
fn part_nrows_of(part: *const c_void) -> u64 {
    // `SiftPart.hdr.nrows` is at offset 32.
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *part.cast::<u8>().add(32).cast::<u64>() }
}

#[inline]
fn part_ngranules_of(part: *const c_void) -> u32 {
    // `SiftPart.hdr.ngranules` is at offset 48.
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *part.cast::<u8>().add(48).cast::<u32>() }
}

#[inline]
fn row_dead(dead_rows: *const CDvImage, g: u32, row: u16) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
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
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        while ordered < nu && unsafe { (*recs.add(ordered - 1)).tid <= (*recs.add(ordered)).tid } {
            ordered += 1;
        }
        if ordered < nu {
            ord.sort_unstable_by(|&a, &b| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let ta = unsafe { (*recs.add(a as usize)).tid };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let tb = unsafe { (*recs.add(b as usize)).tid };
                ta.cmp(&tb).then_with(|| a.cmp(&b))
            });
        }
        Self { recs, ord }
    }

    pub fn range(&self, lo: u64, hi: u64) -> (usize, usize) {
        let from = self
            .ord
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            .partition_point(|&idx| unsafe { (*self.recs.add(idx as usize)).tid } < lo);
        let rest = &self.ord[from..];
        let to =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            from + rest.partition_point(|&idx| unsafe { (*self.recs.add(idx as usize)).tid } <= hi);
        (from, to)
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
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let tid = unsafe { (*recs.add(order.ord[i] as usize)).tid };
            let mut h = (fmix64(tid) as usize) & mask;
            while slots[h] != 0
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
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
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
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
    part: *const c_void,
    rm: *const c_void,
    recs: *const CPendDelRec,
    n: usize,
    done: *mut bool,
    mk: &mut Vec<CDvMark>,
    dead_rows: *const CDvImage,
) -> Result<(), SiftError> {
    let pgen = part_gen_of(part);
    for i in 0..n {
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *done.add(i) } {
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rec = unsafe { *recs.add(i) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let m = unsafe { sift_r3_del_cd_remap_by_new(rm, rec.tid) };
        if m.is_null() {
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mr = unsafe { &*m };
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
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *done.add(i) = true };
    }
    Ok(())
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
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ctx = unsafe { &mut *arg.cast::<HashMatchCtx<'_>>() };
    if (!ctx.rm.is_null()
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        && unsafe { sift_r3_del_cd_remap_supersedes(ctx.rm, ctx.part_gen, g, row, ctx.cur_tid) })
        || row_dead(ctx.dead_rows, g, row)
    {
        return;
    }
    let mut c = ctx.cur_ord;
    while c < ctx.o.ord.len()
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        && unsafe { (*ctx.o.recs.add(ctx.o.ord[c] as usize)).tid } == ctx.cur_tid
    {
        let i = ctx.o.ord[c] as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !unsafe { *ctx.done.add(i) } {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *ctx.done.add(i) = true };
            if ctx.hits.len() < ctx.cap {
                ctx.hits.push((g, i as u32, row));
            }
            break;
        }
        c += 1;
    }
}

fn locate_via_tid_hash(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    cs: &CandSet,
    done: *mut bool,
    remaining: usize,
    mk: &mut Vec<CDvMark>,
    dead_rows: *const CDvImage,
    rm: *const c_void,
) -> Result<bool, SiftError> {
    let nrows = part_nrows_of(part);
    if remaining == 0 || nrows < SIFT_TID_HASH_MIN_ROWS || (remaining as u64) * 32 >= nrows {
        return Ok(false);
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let se = unsafe { sift_r3_del_part_section(part, SEC_TID_HASH) };
    if se.is_null() {
        return Ok(false);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let se_len = unsafe { *se.cast::<u8>().add(16).cast::<u64>() };
    let hsz = core::mem::size_of::<CTidHashHdr>() as u64;
    if se_len < hsz {
        return Ok(false);
    }
    let mut hdr = CTidHashHdr::default();
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_del_part_read_sec_bytes_try(
                rel,
                part,
                se,
                0,
                hsz,
                (&mut hdr as *mut CTidHashHdr).cast(),
                eb,
            )
        }
    })?;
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
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let tid = unsafe { (*o.recs.add(o.ord[k] as usize)).tid };
        let mut first_unres: Option<usize> = None;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        while k < o.ord.len() && unsafe { (*o.recs.add(o.ord[k] as usize)).tid } == tid {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !unsafe { *done.add(o.ord[k] as usize) } && first_unres.is_none() {
                first_unres = Some(k);
            }
            k += 1;
        }
        if let Some(fu) = first_unres {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let bkt = unsafe { sift_r3_del_tid_hash_bucket(tid, hdr.log2_buckets) };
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
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st_i = unsafe { sift_host_check_interrupts(&mut eb2) };
        if st_i != SiftStatus::Ok {
            res = Err(err_from_buf(st_i, &eb2));
            break;
        }
        ctx.cur_ord = ord_idx;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        ctx.cur_tid = unsafe { (*o.recs.add(o.ord[ord_idx] as usize)).tid };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let st_p = unsafe {
            sift_r3_del_tid_hash_probe_try(
                rel,
                part,
                dir,
                nrows,
                ctx.cur_tid,
                &mut probe,
                hash_match_cb,
                (&mut ctx as *mut HashMatchCtx<'_>).cast(),
                &mut eb2,
            )
        };
        if st_p != SiftStatus::Ok {
            res = Err(err_from_buf(st_p, &eb2));
            break;
        }
    }
    if !probe.tids.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(probe.tids.cast()) };
    }
    res?;
    ctx.hits
        .sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (g, target, row) in ctx.hits {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rec = unsafe { *o.recs.add(target as usize) };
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

#[allow(clippy::too_many_arguments)]
fn mark_granule(
    part_gen: u64,
    g: u32,
    tids: *const u64,
    nrows: u16,
    cs: &CandSet,
    done: *mut bool,
    mk: &mut Vec<CDvMark>,
    dead_rows: *const CDvImage,
    rm: *const c_void,
    hits: &mut Vec<(u32, u16)>,
) {
    let o = &cs.order;
    hits.clear();
    for r in 0..nrows {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let tid = unsafe { *tids.add(r as usize) };
        let first = cs.first_for(tid);
        if first == 0
            || (!rm.is_null()
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                && unsafe { sift_r3_del_cd_remap_supersedes(rm, part_gen, g, r, tid) })
            || row_dead(dead_rows, g, r)
        {
            continue;
        }
        let mut c = (first - 1) as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        while c < o.ord.len() && unsafe { (*o.recs.add(o.ord[c] as usize)).tid } == tid {
            let i = o.ord[c] as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !unsafe { *done.add(i) } {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *done.add(i) = true };
                hits.push((i as u32, r));
                break;
            }
            c += 1;
        }
    }
    hits.sort_unstable_by_key(|h| h.0);
    for &(target, row) in hits.iter() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rec = unsafe { *o.recs.add(target as usize) };
        mk.push(CDvMark {
            granule: g,
            row,
            _pad: 0,
            xmax: rec.xmax,
            cmax: rec.cmax,
        });
    }
}

pub(crate) fn locate_ordered_impl(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    cs: &CandSet,
    done: *mut bool,
    remaining: usize,
    mk: &mut Vec<CDvMark>,
    dead_rows: *const CDvImage,
    rm: *const c_void,
) -> Result<(), SiftError> {
    let o = &cs.order;
    if !rm.is_null() {
        locate_remapped(part, rm, o.recs, o.ord.len(), done, mk, dead_rows)?;
    }
    if locate_via_tid_hash(
        rel,
        part,
        dir,
        cs,
        done,
        remaining.saturating_sub(mk.len()),
        mk,
        dead_rows,
        rm,
    )? {
        return Ok(());
    }
    let ng = part_ngranules_of(part);
    let mut len = 0u64;
    let mut sec_ptr = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_del_part_read_sec_try(rel, part, SEC_TID_INDEX, &mut len, &mut sec_ptr, eb)
        }
    })?;
    if sec_ptr.is_null() || len != (ng as u64) * (core::mem::size_of::<CTidIndexEntry>() as u64) {
        return Err(corrupt_err("The part has no usable TID index.".to_string()));
    }
    let tix = sec_ptr.cast::<CTidIndexEntry>();
    let pgen = part_gen_of(part);
    let mut hits: Vec<(u32, u16)> = Vec::new();
    for g in 0..ng {
        if mk.len() >= remaining {
            break;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let te = unsafe { *tix.add(g as usize) };
        if (te.blk_bloom & cs.bloom) == 0 {
            continue;
        }
        let (from, to) = o.range(te.tid_min, te.tid_max);
        if from == to {
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let nrows = unsafe { *dir.cast::<u8>().add((g as usize) * 64 + 12).cast::<u16>() };
        let mut tids = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_del_part_read_tids_try(rel, part, dir, g, &mut tids, eb) }
        })?;
        mark_granule(pgen, g, tids, nrows, cs, done, mk, dead_rows, rm, &mut hits);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(tids.cast()) };
    }
    Ok(())
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_del_locate`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_del_locate(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const CGranuleDesc,
    p_3: *const CPendDelRec,
    p_4: c_int,
    p_5: *mut bool,
    p_6: *mut *mut CDvMark,
    p_7: *const CDvImage,
    p_8: *const c_void,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_r3_del_locate(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, p_8, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_del_locate(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    recs: *const CPendDelRec,
    n: c_int,
    done: *mut bool,
    marks_out: *mut *mut CDvMark,
    base: *const CDvImage,
    rm: *const c_void,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let cs = CandSet::build(recs, n);
        let mut remaining = 0usize;
        for i in 0..n.max(0) as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !unsafe { *done.add(i) } {
                remaining += 1;
            }
        }
        let mut mk: Vec<CDvMark> = Vec::new();
        locate_ordered_impl(rel, part, dir, &cs, done, remaining, &mut mk, base, rm)?;
        if mk.is_empty() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *marks_out = ptr::null_mut();
                *out_n = 0;
            }
        } else {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let cx = unsafe { sift_r3_mcxt_current() };
            let bytes = mk.len() * core::mem::size_of::<CDvMark>();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let dst = unsafe { sift_r3_rb_alloc(cx, bytes, false, true, &mut eb) };
            if dst.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(mk.as_ptr(), dst.cast::<CDvMark>(), mk.len());
                *marks_out = dst.cast();
                *out_n = mk.len() as c_int;
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_del_bulk_range`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_del_bulk_range(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const u8,
    p_3: *const u8,
    p_4: *const CPendDelRec,
    p_5: c_int,
    p_6: bool,
    p_7: *const c_void,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_r3_del_bulk_range(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_del_bulk_range(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    recs_in: *const CPendDelRec,
    n_in: c_int,
    fold: bool,
    spec: *const c_void,
    out_resolved: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut res = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_del_bulk_range_try(
                    rel, part_id, key_lo, key_hi, recs_in, n_in, fold, spec, &mut res, eb,
                )
            }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_resolved = res };
        Ok(())
    })
}

/// Pure helper exported for `r3_del_bulk_pg.c` so `delete.c`'s `drop_aborted` / `unresolved_waiting`
/// / `part_may_hold` live in Rust too.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_del_drop_aborted(
    recs: *mut CPendDelRec,
    n: c_int,
    running_out: *mut bool,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut hc = CXidHorizonCacheBuf([0; 528]);
        let mut eb = SiftErrBuf::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_dv_horizon_init_try(&mut hc, 0, eb) }
        })?;
        let mut out = 0usize;
        for i in 0..n.max(0) as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rec = unsafe { *recs.add(i) };
            let hst = if xid_is_normal(rec.xmax) {
                let mut h = 0;
                let st2 =
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_dv_horizon_status_try(&mut hc, rec.xmax, &mut h, &mut eb) };
                if st2 != SiftStatus::Ok {
                    return Err(err_from_buf(st2, &eb));
                }
                h
            } else {
                SIFT_H_COMMITTED_OLD
            };
            if hst != SIFT_H_ABORTED {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *running_out.add(out) = hst == SIFT_H_RUNNING;
                    *recs.add(out) = rec;
                }
                out += 1;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_n = out as c_int };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_del_unresolved_waiting(
    recs: *const CPendDelRec,
    n: c_int,
    done: *const bool,
    running: *const bool,
    keep_all: bool,
    out: *mut CPendDelRec,
) -> c_int {
    let mut k = 0usize;
    for i in 0..n.max(0) as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !unsafe { *done.add(i) } && (keep_all || unsafe { *running.add(i) }) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out.add(k) = *recs.add(i) };
            k += 1;
        }
    }
    let _ = HashSet::<u64>::new;
    k as c_int
}
