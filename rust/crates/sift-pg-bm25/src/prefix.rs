//! Portable Rust replacement for `src/bm25/prefix.c` (deleted).
//!
//! Builds the in-memory posting union of a wide leaf (more terms than
//! `sift.max_expansions`) across a segment's superblock range `[sb_lo, sb_hi]`,
//! spilling to temporary BufFile partitions when postings exceed the gather budget.

use crate::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use std::collections::BTreeMap;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};

use crate::SiftTermInfo;
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write,
};
use sift_pg_core::bm25_simd::SiftGrp;

use super::eval_abi::{
    eval_dict_scan_matcher, eval_postw_mem_add, eval_postw_mem_begin, eval_prefix_budget,
    eval_prefix_stat,
};
use super::host::{
    check_interrupts, pg_check_stack, pg_mcxt_create, pg_mcxt_current, pg_mcxt_delete,
    pg_mcxt_reset, set_err,
};
use super::liveness::sift_rs_r3_seg_key_live;
use super::seg_abi::{
    CSiftDocChunk, CSiftScoreRef, CSiftSegment, SIFT_BLK_PAGES, SIFT_FIELD_BASE, SIFT_KERN_PAD,
    SIFT_SB_PAGES, SIFT_SB_SHIFT, SIFT_TERM_INLINE, seg_cur_next, seg_cur_seek, seg_post_group_tf,
    seg_post_open, seg_sr_release, seg_sr_unlock, sift_field_term, sift_key_block,
};
use super::segment::{
    seg_block_field_dl_rs, seg_corrupt, seg_docs_rs, seg_page_rs, seg_sb_dirty_rs,
    sift_rs_r3_seg_nfields,
};

const SLOT_BITS: usize = 17;
const SLOT_OFFS: u32 = 512;
const UNION_SPARSE_MAX: usize = 2048;
const SPILL_PARTS: usize = 16;
const SPILL_IO_CAP: usize = 1024;
const STAT_PASSES: c_int = 0;
const STAT_DICT_SCANS: c_int = 1;
const STAT_WINDOWS: c_int = 2;
const STAT_DIRECT: c_int = 3;
const STAT_PEAK: c_int = 4;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct SpillRec {
    gid: u32,
    val: u32,
}

struct SpillPart {
    lo: u32,
    hi: u32,
    n: u64,
    file: *mut HostBufFile,
}

struct UnionCtx {
    seg: *mut CSiftSegment,
    m: *mut c_void,
    scoring: bool,
    min_bound: u8,
    left_out: u8,
    cx: *mut c_void,
    tcxt: *mut c_void,
    sb: BTreeMap<u32, Vec<u32>>,
    total: u64,
    any: bool,
    w: *mut c_void,
    field: c_int,
    rf: *const CSiftScoreRef,
    budget: u64,
    from: u32,
    to: u32,
    acc: Vec<u8>,
    dirty: [u64; (1 << SLOT_BITS) / 64 / 64],
    spilled: bool,
    nterms: u64,
    parts: Vec<SpillPart>,
    width: u32,
    tids: Vec<u64>,
    tf: Vec<u8>,
    keys: Vec<u64>,
    mtf: Vec<u8>,
    dl: Vec<u16>,
    err: *mut SiftErrBuf,
    status: SiftStatus,
}

#[inline]
fn slot_of(key: u64) -> u32 {
    let page = ((key >> 16) as u32) & ((SIFT_SB_PAGES as u32) - 1);
    let off = (key & 0xFFFF) as u32;
    page * SLOT_OFFS + off - 1
}

#[inline]
fn gid_of(key: u64) -> u32 {
    (key >> (SIFT_SB_SHIFT + 16)) as u32
}

impl UnionCtx {
    #[inline]
    fn direct(&self) -> bool {
        self.from == self.to
    }

    unsafe fn check_key(&self, gid: u32, key: u64) -> Result<(), SiftStatus> {
        // SAFETY: `self.seg` and `(*self.seg).hdr` are valid.
        let (sb_lo, sb_hi) = unsafe { ((*(*self.seg).hdr).sb_lo, (*(*self.seg).hdr).sb_hi) };
        let off = (key & 0xFFFF) as u32;
        if gid < sb_lo || gid > sb_hi || off == 0 || off > SLOT_OFFS {
            // SAFETY: `self.seg` is valid.
            return Err(unsafe {
                seg_corrupt(
                    &*self.seg,
                    c"a posting lies outside the segment's superblocks or has no offset",
                    self.err,
                )
            });
        }
        Ok(())
    }

    fn acc_max(&mut self, slot: u32, tf: u8) {
        if self.acc.is_empty() {
            self.acc.resize(1 << SLOT_BITS, 0);
        }
        let s = slot as usize;
        self.acc[s] = if self.scoring { self.acc[s].max(tf) } else { 1 };
        self.dirty[s >> 12] |= 1u64 << ((s >> 6) & 63);
    }

    fn gather(&mut self, gid: u32, val: u32) {
        self.total += 1;
        self.sb.entry(gid).or_default().push(val);
    }

    unsafe fn add_posting(&mut self, gid: u32, key: u64, tf: u8) -> Result<(), SiftStatus> {
        // SAFETY: forwarded from caller.
        unsafe { self.check_key(gid, key)? };
        if gid < self.from || gid > self.to {
            return Ok(());
        }
        if self.direct() {
            self.total += 1;
            self.acc_max(slot_of(key), tf);
        } else {
            self.gather(gid, (slot_of(key) << 8) | u32::from(tf));
        }
        Ok(())
    }
}

fn spill_init(lo: u32, hi: u32) -> (Vec<SpillPart>, u32) {
    let span = hi - lo + 1;
    let w = span.div_ceil(SPILL_PARTS as u32);
    let n = span.div_ceil(w) as usize;
    let mut parts = Vec::with_capacity(n);
    for i in 0..n {
        let plo = lo + (i as u32) * w;
        let phi = hi.min(plo + w - 1);
        parts.push(SpillPart {
            lo: plo,
            hi: phi,
            n: 0,
            file: ptr::null_mut(),
        });
    }
    (parts, w)
}

unsafe fn spill_write(
    p: &mut SpillPart,
    recs: &[SpillRec],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if recs.is_empty() {
        return Ok(());
    }
    // SAFETY: `sift_host_buffile_*` are non-longjmping portable host callbacks.
    unsafe {
        if p.file.is_null() {
            status_ok(sift_host_buffile_create_temp(false, &raw mut p.file, err))?;
        }
        let bytes = core::mem::size_of_val(recs);
        status_ok(sift_host_buffile_write(
            p.file,
            recs.as_ptr().cast(),
            bytes,
            err,
        ))?;
        p.n += recs.len() as u64;
    }
    Ok(())
}

unsafe fn spill_close_all(parts: &mut [SpillPart]) {
    for p in parts {
        if !p.file.is_null() {
            // SAFETY: valid `HostBufFile`.
            unsafe { sift_host_buffile_close(p.file) };
            p.file = ptr::null_mut();
        }
    }
}

unsafe fn union_spill_start(u: &mut UnionCtx) -> Result<(), SiftStatus> {
    // SAFETY: calls stat helper and `spill_write`.
    unsafe {
        eval_prefix_stat(STAT_PEAK, u.total);
        let (mut parts, w) = spill_init(u.from, u.to);
        let mut buf = [SpillRec::default(); SPILL_IO_CAP];
        let old = core::mem::take(&mut u.sb);
        for (gid, vals) in old {
            let pidx = ((gid - u.from) / w) as usize;
            let sp = &mut parts[pidx];
            let mut j = 0usize;
            while j < vals.len() {
                let k = (vals.len() - j).min(SPILL_IO_CAP);
                for r in 0..k {
                    buf[r] = SpillRec {
                        gid,
                        val: vals[j + r],
                    };
                }
                if let Err(st) = spill_write(sp, &buf[..k], u.err) {
                    spill_close_all(&mut parts);
                    return Err(st);
                }
                j += k;
            }
        }
        u.parts = parts;
        u.width = w;
        u.total = 0;
        u.spilled = true;
    }
    Ok(())
}

unsafe fn union_postings(u: &mut UnionCtx, info: &SiftTermInfo) -> Result<(), SiftStatus> {
    let mut buf = [SpillRec::default(); SPILL_IO_CAP];
    // SAFETY: `u.seg`, `u.tcxt`, and `info` are valid.
    unsafe {
        if (info.flags & SIFT_TERM_INLINE) != 0 {
            if !u.spilled && !u.direct() && (u.total + u64::from(info.df)) * 4 > u.budget {
                union_spill_start(u)?;
            }
            for i in 0..(info.df as usize) {
                let key = info.inline_keys[i];
                let gid = gid_of(key);
                let tf = if u.scoring { info.inline_tf[i] } else { 1 };
                u.check_key(gid, key)?;
                if gid < u.from || gid > u.to {
                    continue;
                }
                if u.spilled {
                    let rec = SpillRec {
                        gid,
                        val: (slot_of(key) << 8) | u32::from(tf),
                    };
                    let pidx = ((gid - u.from) / u.width) as usize;
                    spill_write(&mut u.parts[pidx], &[rec], u.err)?;
                } else {
                    u.add_posting(gid, key, tf)?;
                }
            }
            return Ok(());
        }
        let mut pc: *mut c_void = ptr::null_mut();
        status_ok(seg_post_open(
            u.seg,
            info,
            u.tcxt,
            false,
            &raw mut pc,
            u.err,
        ))?;
        seg_sr_unlock(&raw mut (*u.seg).sr);
        let cur = crate::posting_api::sift_post_cursor(pc.cast()).cast();
        let mut g_ptr: *const SiftGrp = ptr::null();
        status_ok(seg_cur_seek(cur, u.from, &raw mut g_ptr, u.err))?;
        while !g_ptr.is_null() && (*g_ptr).gid <= u.to {
            let g = &*g_ptr;
            let n = u64::from(crate::chunk::sift_grp_count(g) as u32);
            check_interrupts(u.err)?;
            if !u.spilled && !u.direct() && (u.total + n) * 4 > u.budget {
                union_spill_start(u)?;
            }
            let need = (n as usize).max(256);
            if u.tids.len() < need {
                u.tids.resize(need, 0);
                u.tf.resize(need + SIFT_KERN_PAD, 0);
            }
            let k = crate::chunk::sift_grp_tids(g, ptr::null(), u.tids.as_mut_ptr()) as usize;
            if u.scoring {
                status_ok(seg_post_group_tf(pc, u.tf.as_mut_ptr(), u.err))?;
            }
            if u.spilled {
                u.check_key(g.gid, 1)?;
                let pidx = ((g.gid - u.from) / u.width) as usize;
                let mut j = 0usize;
                while j < k {
                    let m = (k - j).min(SPILL_IO_CAP);
                    for (r, slot) in buf.iter_mut().enumerate().take(m) {
                        let key = u.tids[j + r];
                        let tf = if u.scoring { u.tf[j + r] } else { 1 };
                        u.check_key(g.gid, key)?;
                        *slot = SpillRec {
                            gid: g.gid,
                            val: (slot_of(key) << 8) | u32::from(tf),
                        };
                    }
                    spill_write(&mut u.parts[pidx], &buf[..m], u.err)?;
                    j += m;
                }
            } else {
                for j in 0..k {
                    let key = u.tids[j];
                    let tf = if u.scoring { u.tf[j] } else { 1 };
                    u.add_posting(g.gid, key, tf)?;
                }
            }
            status_ok(seg_cur_next(cur, &raw mut g_ptr, u.err))?;
        }
        pg_mcxt_reset(u.tcxt);
    }
    Ok(())
}

unsafe extern "C" fn union_term_cb(
    arg: *mut c_void,
    term: *const u8,
    len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    // SAFETY: `arg` points to `UnionCtx` on `sift_rs_r3_prefix_union_build` stack.
    unsafe {
        let u = &mut *arg.cast::<UnionCtx>();
        if u.status != SiftStatus::Ok {
            return false;
        }
        match crate::eval::relax::eval_matcher_check(u.m, term, len, u.err) {
            Ok(true) => {}
            Ok(false) => return true,
            Err(st) => {
                u.status = st;
                return false;
            }
        }
        u.nterms += 1;
        let info_ref = &*info;
        if info_ref.max_bound < u.min_bound {
            u.left_out = u.left_out.max(info_ref.max_bound);
            return true;
        }
        if let Err(st) = union_postings(u, info_ref) {
            u.status = st;
            return false;
        }
        true
    }
}

unsafe fn union_dl(u: &mut UnionCtx, gid: u32, n: usize) -> Result<(), SiftStatus> {
    // SAFETY: `u.seg` is valid and `u.keys`/`u.dl` have length >= `n`.
    unsafe {
        let mut dc = core::mem::zeroed::<CSiftDocChunk>();
        if !seg_docs_rs(&mut *u.seg, gid, &mut dc, u.err)? {
            return Err(seg_corrupt(
                &*u.seg,
                c"a posting lies in a superblock without documents",
                u.err,
            ));
        }
        let mut j = 0usize;
        while j < n {
            let blk = sift_key_block(u.keys[j]);
            let mut present = [0u64; SIFT_OFFMASK_WORDS];
            let mut row: *const u16 = ptr::null();
            let page = (blk as usize) & (SIFT_SB_PAGES - 1);
            seg_page_rs(
                &mut *u.seg,
                &dc,
                page,
                present.as_mut_ptr(),
                &raw mut row,
                u.err,
            )?;
            if u.field > 0 {
                let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
                let pg = page % SIFT_BLK_PAGES;
                seg_block_field_dl_rs(
                    &mut *u.seg,
                    &dc,
                    page / SIFT_BLK_PAGES,
                    1u32 << pg,
                    (u.field - 1) as usize,
                    rows.as_mut_ptr(),
                    u.err,
                )?;
                row = rows[pg];
            }
            while j < n && sift_key_block(u.keys[j]) == blk {
                let off = (u.keys[j] & 0xFFFF) as i32 - 1;
                if row.is_null()
                    || off < 0
                    || (off as usize) >= SIFT_OFFMASK_WORDS * 64
                    || ((present[(off as usize) / 64] >> ((off as usize) % 64)) & 1) == 0
                {
                    return Err(seg_corrupt(
                        &*u.seg,
                        c"a posting is not a document of the segment",
                        u.err,
                    ));
                }
                u.dl[j] = *row.add(off as usize);
                j += 1;
            }
        }
    }
    Ok(())
}

unsafe fn union_emit(u: &mut UnionCtx, gid: u32) -> Result<(), SiftStatus> {
    let vals_opt = u.sb.remove(&gid);
    let has_vals = vals_opt.as_ref().is_some_and(|v| !v.is_empty());
    if !has_vals && !u.direct() {
        return Ok(());
    }
    let base = u64::from(gid) << (SIFT_SB_SHIFT + 16);
    u.keys.clear();
    u.mtf.clear();
    if let Some(mut vals) = vals_opt {
        if vals.len() <= UNION_SPARSE_MAX {
            vals.sort_unstable();
            let mut j = 0usize;
            while j < vals.len() {
                let slot = vals[j] >> 8;
                let mut best = (vals[j] & 0xFF) as u8;
                j += 1;
                while j < vals.len() && (vals[j] >> 8) == slot {
                    best = (vals[j] & 0xFF) as u8;
                    j += 1;
                }
                u.keys.push(
                    base | (u64::from(slot / SLOT_OFFS) << 16) | u64::from(slot % SLOT_OFFS + 1),
                );
                u.mtf.push(if u.scoring { best } else { 1 });
            }
        } else {
            for v in vals {
                u.acc_max(v >> 8, (v & 0xFF) as u8);
            }
            drain_acc(u, base);
        }
    } else if !u.acc.is_empty() {
        drain_acc(u, base);
    }
    // SAFETY: `u.seg` is valid.
    unsafe {
        if seg_sb_dirty_rs(&mut *u.seg, gid, u.err)? {
            let mut k = 0usize;
            for i in 0..u.keys.len() {
                let mut live = false;
                status_ok(sift_rs_r3_seg_key_live(
                    u.seg,
                    u.keys[i],
                    &raw mut live,
                    u.err,
                ))?;
                if live {
                    u.keys[k] = u.keys[i];
                    u.mtf[k] = u.mtf[i];
                    k += 1;
                }
            }
            u.keys.truncate(k);
            u.mtf.truncate(k);
        }
        let n = u.keys.len();
        if n == 0 {
            return Ok(());
        }
        u.dl.resize(n, 0);
        if u.scoring {
            union_dl(u, gid, n)?;
        } else {
            u.dl[..n].fill(0);
        }
        if u.w.is_null() {
            status_ok(eval_postw_mem_begin(
                u.rf,
                u.cx,
                u.field - 1,
                &raw mut u.w,
                u.err,
            ))?;
        }
        status_ok(eval_postw_mem_add(
            u.w,
            u.keys.as_ptr(),
            u.mtf.as_ptr(),
            u.dl.as_ptr(),
            n as c_int,
            u.err,
        ))?;
        u.any = true;
    }
    Ok(())
}

fn drain_acc(u: &mut UnionCtx, base: u64) {
    for w in 0..u.dirty.len() {
        let mut m = u.dirty[w];
        u.dirty[w] = 0;
        while m != 0 {
            let blk = ((w * 64 + m.trailing_zeros() as usize) * 64) as u32;
            for slot in blk..(blk + 64) {
                let tf = u.acc[slot as usize];
                if tf == 0 {
                    continue;
                }
                u.keys.push(
                    base | (u64::from(slot / SLOT_OFFS) << 16) | u64::from(slot % SLOT_OFFS + 1),
                );
                u.mtf.push(tf);
                u.acc[slot as usize] = 0;
            }
            m &= m - 1;
        }
    }
}

unsafe fn union_emit_parts(u: &mut UnionCtx, mut parts: Vec<SpillPart>) -> Result<(), SiftStatus> {
    let mut buf = [SpillRec::default(); SPILL_IO_CAP];
    // SAFETY: checks stack depth and manipulates temp BufFiles safely.
    unsafe {
        let st = pg_check_stack(u.err);
        if st != SiftStatus::Ok {
            spill_close_all(&mut parts);
            return Err(st);
        }
        let res = (|| -> Result<(), SiftStatus> {
            for sp in &mut parts {
                check_interrupts(u.err)?;
                let mut rem = sp.n;
                if rem == 0 {
                    continue;
                }
                let st = sift_host_buffile_seek(sp.file, 0, 0, 0, u.err);
                if st != SiftStatus::Ok {
                    return Err(set_err(
                        u.err,
                        SiftStatus::ErrInvariant,
                        "sift: could not rewind prefix spill",
                    ));
                }
                if sp.lo < sp.hi && rem * 4 > u.budget {
                    let (mut sub, subw) = spill_init(sp.lo, sp.hi);
                    let mut out = [[SpillRec::default(); 64]; SPILL_PARTS];
                    let mut nout = [0usize; SPILL_PARTS];
                    while rem > 0 {
                        let n = (rem as usize).min(SPILL_IO_CAP);
                        let st = sift_host_buffile_read_exact(
                            sp.file,
                            buf.as_mut_ptr().cast(),
                            n * size_of::<SpillRec>(),
                            u.err,
                        );
                        if st != SiftStatus::Ok {
                            spill_close_all(&mut sub);
                            return Err(st);
                        }
                        for rec in &buf[..n] {
                            let idx = ((rec.gid - sp.lo) / subw) as usize;
                            out[idx][nout[idx]] = *rec;
                            nout[idx] += 1;
                            if nout[idx] == 64 {
                                if let Err(st) = spill_write(&mut sub[idx], &out[idx][..64], u.err)
                                {
                                    spill_close_all(&mut sub);
                                    return Err(st);
                                }
                                nout[idx] = 0;
                            }
                        }
                        rem -= n as u64;
                    }
                    for (idx, sp_sub) in sub.iter_mut().enumerate() {
                        if nout[idx] > 0
                            && let Err(st) = spill_write(sp_sub, &out[idx][..nout[idx]], u.err)
                        {
                            spill_close_all(&mut sub);
                            return Err(st);
                        }
                    }
                    sift_host_buffile_close(sp.file);
                    sp.file = ptr::null_mut();
                    union_emit_parts(u, sub)?;
                    continue;
                }
                u.from = sp.lo;
                u.to = sp.hi;
                u.total = 0;
                eval_prefix_stat(STAT_PASSES, 1);
                eval_prefix_stat(STAT_WINDOWS, 1);
                unsafe fn drain_spill(
                    sp: &mut SpillPart,
                    buf: &mut [SpillRec],
                    mut rem: u64,
                    err: *mut SiftErrBuf,
                    mut f: impl FnMut(&SpillRec),
                ) -> Result<(), SiftStatus> {
                    // SAFETY: `sp.file` is open and `buf` holds `SPILL_IO_CAP` records.
                    unsafe {
                        while rem > 0 {
                            let n = (rem as usize).min(SPILL_IO_CAP);
                            status_ok(sift_host_buffile_read_exact(
                                sp.file,
                                buf.as_mut_ptr().cast(),
                                n * size_of::<SpillRec>(),
                                err,
                            ))?;
                            for rec in &buf[..n] {
                                f(rec);
                            }
                            rem -= n as u64;
                        }
                        sift_host_buffile_close(sp.file);
                        sp.file = ptr::null_mut();
                    }
                    Ok(())
                }
                if sp.lo == sp.hi && rem * 4 > u.budget {
                    let (h_lo, h_hi) = ((*(*u.seg).hdr).sb_lo, (*(*u.seg).hdr).sb_hi);
                    if h_lo != h_hi {
                        eval_prefix_stat(STAT_DIRECT, 1);
                    }
                    drain_spill(sp, &mut buf, rem, u.err, |rec| {
                        u.acc_max(rec.val >> 8, (rec.val & 0xFF) as u8);
                    })?;
                    union_emit(u, sp.lo)?;
                } else {
                    drain_spill(sp, &mut buf, rem, u.err, |rec| {
                        u.gather(rec.gid, rec.val);
                    })?;
                    eval_prefix_stat(STAT_PEAK, u.total);
                    for gid in sp.lo..=sp.hi {
                        union_emit(u, gid)?;
                    }
                }
            }
            Ok(())
        })();
        spill_close_all(&mut parts);
        res
    }
}

/// # Safety
/// Caller provides valid pointers for `seg`, `m`, `rf`, `mcxt`, `info`, and `out_blob`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_prefix_union_build(
    seg: *mut CSiftSegment,
    m: *mut c_void,
    rf: *const CSiftScoreRef,
    scoring: bool,
    min_bound: c_int,
    sb_lo: u32,
    sb_hi: u32,
    mcxt: *mut c_void,
    info: *mut SiftTermInfo,
    left_out: *mut u8,
    nterms_out: *mut u64,
    out_blob: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers; child contexts are always deleted on exit.
    unsafe {
        let mut cx: *mut c_void = ptr::null_mut();
        crate::try_status!(pg_mcxt_create(
            pg_mcxt_current(),
            c"sift prefix union".as_ptr(),
            false,
            &raw mut cx,
            err,
        ));
        let mut tcxt: *mut c_void = ptr::null_mut();
        let st = pg_mcxt_create(cx, c"sift prefix term".as_ptr(), false, &raw mut tcxt, err);
        if st != SiftStatus::Ok {
            pg_mcxt_delete(cx);
            return st;
        }
        ptr::write_bytes(info, 0, 1);
        let mut lo: *const u8 = ptr::null();
        let mut hi: *const u8 = ptr::null();
        let mut lolen = 0;
        let mut hilen = 0;
        crate::dict_read_api::sift_matcher_bounds(
            m.cast(),
            (&raw mut lo).cast(),
            &raw mut lolen,
            (&raw mut hi).cast(),
            &raw mut hilen,
        );
        let mut nfields = 0;
        let st = sift_rs_r3_seg_nfields(seg, &raw mut nfields, err);
        if st != SiftStatus::Ok {
            pg_mcxt_delete(cx);
            return st;
        }
        let field = if lolen > 0 && sift_field_term(*lo, nfields.max(0) as usize) {
            c_int::from(*lo - SIFT_FIELD_BASE) + 1
        } else {
            0
        };
        let mut u = UnionCtx {
            seg,
            m,
            scoring,
            min_bound: min_bound.clamp(0, 255) as u8,
            left_out: 0,
            cx,
            tcxt,
            sb: BTreeMap::new(),
            total: 0,
            any: false,
            w: ptr::null_mut(),
            field,
            rf,
            budget: eval_prefix_budget(),
            from: sb_lo,
            to: sb_hi,
            acc: Vec::new(),
            dirty: [0; (1 << SLOT_BITS) / 64 / 64],
            spilled: false,
            nterms: 0,
            parts: Vec::new(),
            width: 0,
            tids: Vec::new(),
            tf: Vec::new(),
            keys: Vec::new(),
            mtf: Vec::new(),
            dl: Vec::new(),
            err,
            status: SiftStatus::Ok,
        };
        let res = (|| -> Result<*const u8, SiftStatus> {
            eval_prefix_stat(STAT_PASSES, 1);
            eval_prefix_stat(STAT_DICT_SCANS, 1);
            let st =
                eval_dict_scan_matcher((*seg).dict, m, union_term_cb, (&raw mut u).cast(), err);
            seg_sr_release(&raw mut (*seg).sr);
            if u.status != SiftStatus::Ok {
                return Err(u.status);
            }
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if !u.direct() && !u.spilled {
                eval_prefix_stat(STAT_PEAK, u.total);
            }
            if u.spilled {
                let parts = core::mem::take(&mut u.parts);
                union_emit_parts(&mut u, parts)?;
            } else if u.direct() {
                union_emit(&mut u, sb_lo)?;
            } else {
                for gid in sb_lo..=sb_hi {
                    union_emit(&mut u, gid)?;
                }
            }
            let mut blob: *const u8 = ptr::null();
            if u.any {
                status_ok(crate::postw_api::postw_end_term_mem_status(
                    u.w.cast(),
                    info,
                    mcxt,
                    &raw mut blob,
                    err,
                ))?;
            }
            (*info).ldf = (*info).df;
            (*info).slot = -1;
            if !left_out.is_null() {
                *left_out = u.left_out;
            }
            if !nterms_out.is_null() {
                *nterms_out = u.nterms;
            }
            Ok(blob)
        })();
        spill_close_all(&mut u.parts);
        pg_mcxt_delete(cx);
        match res {
            Ok(blob) => {
                *out_blob = blob;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
