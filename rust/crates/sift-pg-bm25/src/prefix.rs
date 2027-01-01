use super::eval_abi::{eval_prefix_budget, eval_prefix_stat};
use super::host::{check_interrupts_err, check_stack_err, mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset};
use super::liveness::seg_key_live_rs;
use super::seg_abi::{
    CSiftDocChunk, CSiftScoreRef, CSiftSegment, SIFT_BLK_PAGES, SIFT_FIELD_BASE, SIFT_KERN_PAD, SIFT_SB_PAGES,
    SIFT_SB_SHIFT, SIFT_TERM_INLINE, seg_sr_release, seg_sr_unlock, sift_field_term, sift_key_block,
};
use super::segment::{
    seg_block_field_dl_rs, seg_corrupt_err, seg_docs_rs, seg_nfields_rs, seg_page_rs, seg_sb_dirty_rs,
};
use crate::SiftTermInfo;
use crate::bitmap_api::{cur_next, cur_seek};
use crate::c::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact, sift_host_buffile_seek,
    sift_host_buffile_write,
};
use crate::livebounds_api::seg_post_open;
use crate::matcher::TermMatcher;
use crate::posting_tf_api::sift_post_group_tf;
use crate::seg_abi::OffsetMask;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostBufFile, HostMemCtx};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use std::collections::BTreeMap;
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
struct UnionCtx<'a> {
    seg: &'a mut CSiftSegment,
    scoring: bool,
    min_bound: u8,
    left_out: u8,
    cx: &'a HostMemCtx,
    tcxt: &'a HostMemCtx,
    sb: BTreeMap<u32, Vec<u32>>,
    total: u64,
    writer: Option<crate::host::ContextBox<crate::postw_api::CSiftPostingWriter>>,
    field: c_int,
    rf: &'a CSiftScoreRef,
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
impl UnionCtx<'_> {
    #[inline]
    fn direct(&self) -> bool {
        self.from == self.to
    }
    unsafe fn check_key(&self, gid: u32, key: u64) -> Result<(), SiftError> {
        unsafe {
            let (sb_lo, sb_hi) = (self.seg.header().sb_lo, self.seg.header().sb_hi);
            let off = (key & 0xFFFF) as u32;
            if gid < sb_lo || gid > sb_hi || off == 0 || off > SLOT_OFFS {
                return Err(seg_corrupt_err(
                    self.seg,
                    c"a posting lies outside the segment's superblocks or has no offset",
                ));
            }
            Ok(())
        }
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
    unsafe fn add_posting(&mut self, gid: u32, key: u64, tf: u8) -> Result<(), SiftError> {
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
        parts.push(SpillPart { lo: plo, hi: phi, n: 0, file: ptr::null_mut() });
    }
    (parts, w)
}
unsafe fn spill_write(p: &mut SpillPart, recs: &[SpillRec]) -> Result<(), SiftError> {
    if recs.is_empty() {
        return Ok(());
    }
    unsafe {
        if p.file.is_null() {
            host_result!(sift_host_buffile_create_temp(false, &raw mut p.file))?;
        }
        let bytes = core::mem::size_of_val(recs);
        host_result!(sift_host_buffile_write(p.file, recs.as_ptr().cast(), bytes))?;
        p.n += recs.len() as u64;
    }
    Ok(())
}
fn spill_close_all(parts: &mut [SpillPart]) {
    for p in parts {
        if !p.file.is_null() {
            unsafe { sift_host_buffile_close(p.file) };
            p.file = ptr::null_mut();
        }
    }
}
fn union_spill_start(u: &mut UnionCtx<'_>) -> Result<(), SiftError> {
    unsafe {
        eval_prefix_stat(STAT_PEAK, u.total);
        let (mut parts, w) = spill_init(u.from, u.to);
        let mut buf = [SpillRec::default(); SPILL_IO_CAP];
        let old = core::mem::take(&mut u.sb);
        for (gid, vals) in old {
            let pidx = ((gid - u.from) / w) as usize;
            let sp = &mut parts[pidx];
            for chunk in vals.chunks(SPILL_IO_CAP) {
                for (slot, &val) in buf.iter_mut().zip(chunk) {
                    *slot = SpillRec { gid, val };
                }
                if let Err(e) = spill_write(sp, &buf[..chunk.len()]) {
                    spill_close_all(&mut parts);
                    return Err(e);
                }
            }
        }
        u.parts = parts;
        u.width = w;
        u.total = 0;
        u.spilled = true;
    }
    Ok(())
}
fn union_postings(u: &mut UnionCtx<'_>, info: &SiftTermInfo) -> Result<(), SiftError> {
    let mut buf = [SpillRec::default(); SPILL_IO_CAP];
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
                    let rec = SpillRec { gid, val: (slot_of(key) << 8) | u32::from(tf) };
                    let pidx = ((gid - u.from) / u.width) as usize;
                    spill_write(&mut u.parts[pidx], &[rec])?;
                } else {
                    u.add_posting(gid, key, tf)?;
                }
            }
            return Ok(());
        }
        let pc = seg_post_open(u.seg, info, Some(u.tcxt), false);
        seg_sr_unlock(&mut u.seg.sr);
        let cur = crate::posting_api::sift_post_cursor(pc);
        let mut group = cur_seek(&mut *cur, u.from);
        while let Some(g) = group.filter(|g| g.gid <= u.to) {
            let n = u64::from(crate::chunk::sift_grp_count(g) as u32);
            check_interrupts_err()?;
            if !u.spilled && !u.direct() && (u.total + n) * 4 > u.budget {
                union_spill_start(u)?;
            }
            let need = (n as usize).max(256);
            if u.tids.len() < need {
                u.tids.resize(need, 0);
                u.tf.resize(need + SIFT_KERN_PAD, 0);
            }
            let k = crate::chunk::sift_grp_tids(
                g,
                None,
                sift_pg_base::guard::opt_slice_mut(u.tids.as_mut_ptr().cast(), u.tids.len()),
            ) as usize;
            if u.scoring {
                sift_post_group_tf(pc, u.tf.as_mut_ptr());
            }
            if u.spilled {
                u.check_key(g.gid, 1)?;
                let pidx = ((g.gid - u.from) / u.width) as usize;
                for j in (0..k).step_by(SPILL_IO_CAP) {
                    let m = (k - j).min(SPILL_IO_CAP);
                    for (r, slot) in buf.iter_mut().enumerate().take(m) {
                        let key = u.tids[j + r];
                        let tf = if u.scoring { u.tf[j + r] } else { 1 };
                        u.check_key(g.gid, key)?;
                        *slot = SpillRec { gid: g.gid, val: (slot_of(key) << 8) | u32::from(tf) };
                    }
                    spill_write(&mut u.parts[pidx], &buf[..m])?;
                }
            } else {
                for j in 0..k {
                    let key = u.tids[j];
                    let tf = if u.scoring { u.tf[j] } else { 1 };
                    u.add_posting(g.gid, key, tf)?;
                }
            }
            group = cur_next(&mut *cur);
        }
        pg_mcxt_reset(Some(u.tcxt));
    }
    Ok(())
}
fn union_term(u: &mut UnionCtx<'_>, info: &SiftTermInfo) -> Result<bool, SiftError> {
    u.nterms += 1;
    if info.max_bound < u.min_bound {
        u.left_out = u.left_out.max(info.max_bound);
    } else {
        union_postings(u, info)?;
    }
    Ok(true)
}
fn union_dl(u: &mut UnionCtx<'_>, gid: u32, n: usize) -> Result<(), SiftError> {
    unsafe {
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        if !seg_docs_rs(u.seg, gid, &mut dc)? {
            return Err(seg_corrupt_err(u.seg, c"a posting lies in a superblock without documents"));
        }
        let mut j = 0usize;
        for group in u.keys[..n].chunk_by(|a, b| sift_key_block(*a) == sift_key_block(*b)) {
            let blk = sift_key_block(group[0]);
            let mut present = OffsetMask::default();
            let mut row = ptr::null();
            let page = (blk as usize) & (SIFT_SB_PAGES - 1);
            seg_page_rs(u.seg, &dc, page, present.as_mut_ptr(), &raw mut row)?;
            if u.field > 0 {
                let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
                let pg = page % SIFT_BLK_PAGES;
                seg_block_field_dl_rs(
                    u.seg,
                    &dc,
                    page / SIFT_BLK_PAGES,
                    1u32 << pg,
                    (u.field - 1) as usize,
                    rows.as_mut_ptr(),
                )?;
                row = rows[pg];
            }
            for &key in group {
                let off = (key & 0xFFFF) as i32 - 1;
                if row.is_null()
                    || off < 0
                    || (off as usize) >= SIFT_OFFMASK_WORDS * 64
                    || ((present[(off as usize) / 64] >> ((off as usize) % 64)) & 1) == 0
                {
                    return Err(seg_corrupt_err(u.seg, c"a posting is not a document of the segment"));
                }
                u.dl[j] = *row.add(off as usize);
                j += 1;
            }
        }
    }
    Ok(())
}
fn union_emit(u: &mut UnionCtx<'_>, gid: u32) -> Result<(), SiftError> {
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
            for group in vals.chunk_by(|a, b| (a >> 8) == (b >> 8)) {
                let slot = group[0] >> 8;
                let best = (group[group.len() - 1] & 0xFF) as u8;
                u.keys.push(base | (u64::from(slot / SLOT_OFFS) << 16) | u64::from(slot % SLOT_OFFS + 1));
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
    unsafe {
        if seg_sb_dirty_rs(u.seg, gid)? {
            let mut k = 0usize;
            for i in 0..u.keys.len() {
                if seg_key_live_rs(u.seg, u.keys[i])? {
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
        let writer = match &mut u.writer {
            Some(writer) => writer,
            slot @ None => {
                let mut writer = crate::postw_api::CSiftPostingWriter::begin(ptr::null_mut(), u.rf, u.cx)?;
                writer.field(u.field - 1);
                slot.insert(writer)
            }
        };
        writer.add(&u.keys[..n], &u.mtf[..n], &u.dl[..n], None)?;
    }
    Ok(())
}
fn drain_acc(u: &mut UnionCtx<'_>, base: u64) {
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
                u.keys.push(base | (u64::from(slot / SLOT_OFFS) << 16) | u64::from(slot % SLOT_OFFS + 1));
                u.mtf.push(tf);
                u.acc[slot as usize] = 0;
            }
            m &= m - 1;
        }
    }
}
fn union_emit_parts(u: &mut UnionCtx<'_>, mut parts: Vec<SpillPart>) -> Result<(), SiftError> {
    let mut buf = [SpillRec::default(); SPILL_IO_CAP];
    unsafe {
        if let Err(e) = check_stack_err() {
            spill_close_all(&mut parts);
            return Err(e);
        }
        let res = (|| -> Result<(), SiftError> {
            for sp in &mut parts {
                check_interrupts_err()?;
                let mut rem = sp.n;
                if rem == 0 {
                    continue;
                }
                host_result!(sift_host_buffile_seek(sp.file, 0, 0, 0))?;
                if sp.lo < sp.hi && rem * 4 > u.budget {
                    let (mut sub, subw) = spill_init(sp.lo, sp.hi);
                    let mut out = [[SpillRec::default(); 64]; SPILL_PARTS];
                    let mut nout = [0usize; SPILL_PARTS];
                    while rem > 0 {
                        let n = (rem as usize).min(SPILL_IO_CAP);
                        if let Err(e) = host_result!(sift_host_buffile_read_exact(
                            sp.file,
                            buf.as_mut_ptr().cast(),
                            n * size_of::<SpillRec>()
                        )) {
                            spill_close_all(&mut sub);
                            return Err(e);
                        }
                        for rec in &buf[..n] {
                            let idx = ((rec.gid - sp.lo) / subw) as usize;
                            out[idx][nout[idx]] = *rec;
                            nout[idx] += 1;
                            if nout[idx] == 64 {
                                if let Err(e) = spill_write(&mut sub[idx], &out[idx][..64]) {
                                    spill_close_all(&mut sub);
                                    return Err(e);
                                }
                                nout[idx] = 0;
                            }
                        }
                        rem -= n as u64;
                    }
                    for (idx, sp_sub) in sub.iter_mut().enumerate() {
                        if nout[idx] > 0
                            && let Err(e) = spill_write(sp_sub, &out[idx][..nout[idx]])
                        {
                            spill_close_all(&mut sub);
                            return Err(e);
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
                    mut f: impl FnMut(&SpillRec),
                ) -> Result<(), SiftError> {
                    unsafe {
                        while rem > 0 {
                            let n = (rem as usize).min(SPILL_IO_CAP);
                            host_result!(sift_host_buffile_read_exact(
                                sp.file,
                                buf.as_mut_ptr().cast(),
                                n * size_of::<SpillRec>()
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
                    let (h_lo, h_hi) = (u.seg.header().sb_lo, u.seg.header().sb_hi);
                    if h_lo != h_hi {
                        eval_prefix_stat(STAT_DIRECT, 1);
                    }
                    drain_spill(sp, &mut buf, rem, |rec| {
                        u.acc_max(rec.val >> 8, (rec.val & 0xFF) as u8);
                    })?;
                    union_emit(u, sp.lo)?;
                } else {
                    drain_spill(sp, &mut buf, rem, |rec| {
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn build_union(
    seg: &mut CSiftSegment,
    m: &TermMatcher,
    rf: &CSiftScoreRef,
    scoring: bool,
    min_bound: c_int,
    sb_lo: u32,
    sb_hi: u32,
    mcxt: Option<&sift_abi::HostMemCtx>,
    info: &mut SiftTermInfo,
) -> Result<(*const u8, u8, u64), SiftError> {
    unsafe {
        let cx = mcxt_create(pg_mcxt_current().as_ref(), c"sift prefix union", false)?;
        let tcxt = match mcxt_create(cx.as_ref(), c"sift prefix term", false) {
            Ok(t) => t,
            Err(e) => {
                pg_mcxt_delete(cx.as_ref());
                return Err(e);
            }
        };
        *info = sift_pg_base::zero::FromZeros::new_zeroed();
        let nfields = match seg_nfields_rs(seg) {
            Ok(v) => v,
            Err(e) => {
                pg_mcxt_delete(cx.as_ref());
                return Err(e);
            }
        };
        let field = match m.bounds().0.first() {
            Some(&b) if sift_field_term(b, nfields.max(0) as usize) => c_int::from(b - SIFT_FIELD_BASE) + 1,
            _ => 0,
        };
        let dictionary = &mut *seg.dict;
        let mut u = UnionCtx {
            seg,
            scoring,
            min_bound: min_bound.clamp(0, 255) as u8,
            left_out: 0,
            cx: &*cx,
            tcxt: &*tcxt,
            sb: BTreeMap::new(),
            total: 0,
            writer: None,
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
        };
        let res = (|| -> Result<_, SiftError> {
            eval_prefix_stat(STAT_PASSES, 1);
            eval_prefix_stat(STAT_DICT_SCANS, 1);
            let scanned = dictionary.scan_matcher(m, |_, info| union_term(&mut u, info));
            seg_sr_release(&mut u.seg.sr);
            scanned?;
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
            let blob = match &mut u.writer {
                Some(writer) => writer.end_term_mem(info, mcxt)?,
                None => ptr::null(),
            };
            info.ldf = info.df;
            info.slot = -1;
            Ok((blob, u.left_out, u.nterms))
        })();
        spill_close_all(&mut u.parts);
        drop(u);
        pg_mcxt_delete(cx.as_ref());
        res
    }
}
