use crate::c::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact, sift_host_buffile_seek,
    sift_host_buffile_write,
};
use crate::core::f1_limit;
use crate::table::host_helpers::{host_alloc, host_free, host_realloc};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostBufFile, HostMemCtx};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
pub const SIFT_ESET_ROWS: u32 = 16_384;
const SIFT_ESET_FANIN: usize = 64;
const SIFT_ESET_LEVELS: usize = 4;
use crate::table::col::gorder::SIFT_ESET_BLOCK;
const SIFT_ESET_COMPONENT: u64 = 1u64 << 30;
const BLOCK_BYTES: u64 = (SIFT_ESET_BLOCK as u64) * (size_of::<SiftEntC>() as u64);
use crate::abi::consts::SEEK_SET;
pub use crate::table::col::gorder::SiftEntC;
const ENT_END: SiftEntC = SiftEntC { key: i64::MAX, code: u64::MAX };
#[inline]
fn ent_less(a: &SiftEntC, b: &SiftEntC) -> bool {
    a.key < b.key || (a.key == b.key && a.code < b.code)
}
/// C-ABI mirror of `SiftEntRun` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEntRunC {
    file: *mut HostBufFile,
    mem: *mut SiftEntC,
    off: u64,
    n: u64,
    first: SiftEntC,
    last: SiftEntC,
}
impl Default for SiftEntRunC {
    fn default() -> Self {
        Self {
            file: ptr::null_mut(),
            mem: ptr::null_mut(),
            off: 0,
            n: 0,
            first: SiftEntC::default(),
            last: SiftEntC::default(),
        }
    }
}
/// C-ABI mirror of `SiftEntSpill` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEntSpillC {
    lev: [[SiftEntRunC; SIFT_ESET_FANIN + 1]; SIFT_ESET_LEVELS],
    nlev: [u32; SIFT_ESET_LEVELS],
    flat: [SiftEntRunC; SIFT_ESET_FANIN],
    file: *mut HostBufFile,
    flen: u64,
}
/// C-ABI mirror of `SiftEntSet` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEntSetC {
    pub cxt: *mut HostMemCtx,
    pub buf: *mut SiftEntC,
    pub n: u32,
    pub cap: u32,
    pub maxrows: u32,
    pub presort: bool,
    pub sealed: bool,
    pub total: u64,
    raw: *mut HostBufFile,
    nraw: u64,
    sp: *mut SiftEntSpillC,
    solo: SiftEntRunC,
    sealed_run: *const SiftEntRunC,
    nsealed: u32,
}
sift_pg_base::from_zeros!(SiftEntSetC);
/// C-ABI mirror of `SiftEntCur` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEntCurC {
    run: *const SiftEntRunC,
    nrun: u32,
    seq: bool,
    cur: u32,
    order: [u32; SIFT_ESET_FANIN],
    nheap: u32,
    nlive: u32,
    head: [SiftEntC; SIFT_ESET_FANIN],
    lose: [u32; SIFT_ESET_FANIN],
    base: [*mut SiftEntC; SIFT_ESET_FANIN],
    left: [u64; SIFT_ESET_FANIN],
    at: [u64; SIFT_ESET_FANIN],
    pos: [u32; SIFT_ESET_FANIN],
    cnt: [u32; SIFT_ESET_FANIN],
    blk: *mut SiftEntC,
}
sift_pg_base::from_zeros!(SiftEntCurC);
/// C-ABI mirror of `SiftEntSrc` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEntSrcC {
    vals: *const SiftEntSetC,
    nulls: *const SiftEntSetC,
    cur: SiftEntCurC,
    innulls: bool,
}
sift_pg_base::from_zeros!(SiftEntSrcC);
fn ent_sort(a: &mut [SiftEntC]) {
    sift_host::sort::sort_unstable_by(&mut a[..], &mut |x, y| x.key.cmp(&y.key).then_with(|| x.code.cmp(&y.code)));
}
fn bf_create() -> Result<*mut HostBufFile, SiftError> {
    let mut f = ptr::null_mut();
    unsafe { host_result!(sift_host_buffile_create_temp(false, &mut f)) }?;
    Ok(f)
}
fn bf_seek(f: &HostBufFile, at: u64) -> Result<(), SiftError> {
    let (component, at) = ((at / SIFT_ESET_COMPONENT) as i32, (at % SIFT_ESET_COMPONENT) as i64);
    unsafe { host_result!(sift_host_buffile_seek(f.as_ptr(), component, at, SEEK_SET)) }
}
fn bf_write(f: &HostBufFile, data: &[u8]) -> Result<(), SiftError> {
    if data.is_empty() {
        return Ok(());
    }
    unsafe { host_result!(sift_host_buffile_write(f.as_ptr(), data.as_ptr(), data.len())) }
}
fn bf_read_exact(f: &HostBufFile, dst: &mut [u8]) -> Result<(), SiftError> {
    if dst.is_empty() {
        return Ok(());
    }
    unsafe { host_result!(sift_host_buffile_read_exact(f.as_ptr(), dst.as_mut_ptr(), dst.len())) }
}
fn bf_close(f: Option<&HostBufFile>) {
    if let Some(file) = f {
        unsafe { sift_host_buffile_close(file.as_ptr()) };
    }
}
fn eset_spill<'a>(s: &'a mut SiftEntSetC, cxt: Option<&HostMemCtx>) -> Result<&'a mut SiftEntSpillC, SiftError> {
    unsafe {
        if s.sp.is_null() {
            let cxt_p = cxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
            let sp = host_alloc(cxt_p, size_of::<SiftEntSpillC>(), 8, true).cast::<SiftEntSpillC>();
            (&mut *sp).file = bf_create()?;
            s.sp = sp;
        }
        Ok(&mut *s.sp)
    }
}
struct RunOut<'a> {
    sp: &'a mut SiftEntSpillC,
    run: SiftEntRunC,
}
fn runout_begin<'a>(s: &'a mut SiftEntSetC, cxt: Option<&HostMemCtx>) -> Result<RunOut<'a>, SiftError> {
    let sp = eset_spill(s, cxt)?;
    bf_seek(unsafe { &*sp.file }, sp.flen)?;
    let run = SiftEntRunC { file: sp.file, off: sp.flen, ..SiftEntRunC::default() };
    Ok(RunOut { sp, run })
}
fn runout_put(o: &mut RunOut<'_>, e: &[SiftEntC]) -> Result<(), SiftError> {
    unsafe {
        if e.is_empty() {
            return Ok(());
        }
        let file = &*o.sp.file;
        bf_seek(file, o.sp.flen)?;
        let nbytes = core::mem::size_of_val(e);
        let bytes = crate::guard::opt_slice(e.as_ptr().cast::<u8>(), nbytes);
        bf_write(file, bytes)?;
        o.sp.flen += nbytes as u64;
        if o.run.n == 0 {
            o.run.first = e[0];
        }
        o.run.last = e[e.len() - 1];
        o.run.n += e.len() as u64;
        Ok(())
    }
}
fn runout_end(o: &mut RunOut<'_>) -> Result<SiftEntRunC, SiftError> {
    let rest = (0u64.wrapping_sub(o.sp.flen) % BLOCK_BYTES) as usize;
    if rest > 0 {
        let zero = [0u8; SIFT_ESET_BLOCK * size_of::<SiftEntC>()];
        let file = unsafe { &*o.sp.file };
        bf_seek(file, o.sp.flen)?;
        bf_write(file, &zero[..rest])?;
        o.sp.flen += rest as u64;
    }
    Ok(o.run)
}
fn ecur_replay(c: &mut SiftEntCurC, mut w: u32) {
    let mut i = (c.nheap + w) >> 1;
    while i >= 1 {
        let l = c.lose[i as usize];
        if ent_less(&c.head[l as usize], &c.head[w as usize]) {
            c.lose[i as usize] = w;
            w = l;
        }
        i >>= 1;
    }
    c.lose[0] = w;
}
fn ecur_tree(c: &mut SiftEntCurC) {
    let k = c.nheap as usize;
    let mut win = [0u32; 2 * SIFT_ESET_FANIN];
    for j in 0..k {
        let ridx = c.order[j] as usize;
        c.head[j] = unsafe { *c.base[ridx] };
        win[k + j] = j as u32;
    }
    for i in (1..k).rev() {
        let left = ent_less(&c.head[win[2 * i] as usize], &c.head[win[2 * i + 1] as usize]);
        win[i] = if left { win[2 * i] } else { win[2 * i + 1] };
        c.lose[i] = if left { win[2 * i + 1] } else { win[2 * i] };
    }
    c.lose[0] = win[1];
    c.nlive = k as u32;
}
fn ecur_fill(c: &mut SiftEntCurC, i: usize) -> Result<(), SiftError> {
    unsafe {
        let take = c.left[i].min(SIFT_ESET_BLOCK as u64) as u32;
        c.cnt[i] = take;
        c.pos[i] = 0;
        let file = &*opt_slice(c.run, c.nrun as usize)[i].file;
        bf_seek(file, c.at[i])?;
        let nbytes = (take as usize) * size_of::<SiftEntC>();
        let dst_ptr: *mut u8 = c.base[i].cast();
        let dst = opt_slice_mut(dst_ptr, nbytes);
        bf_read_exact(file, dst)?;
        c.left[i] -= u64::from(take);
        c.at[i] += BLOCK_BYTES;
        Ok(())
    }
}
fn ecur_order(c: &mut SiftEntCurC) -> bool {
    unsafe {
        let runs = opt_slice(c.run, c.nrun as usize);
        let (mut k, mut apart) = (0usize, true);
        for (i, ri) in runs.iter().enumerate() {
            if ri.n > 0 {
                let mut j = k;
                k += 1;
                while j > 0 {
                    let prev = &runs[c.order[j - 1] as usize];
                    if !ent_less(&ri.first, &prev.first) {
                        break;
                    }
                    c.order[j] = c.order[j - 1];
                    j -= 1;
                }
                c.order[j] = i as u32;
            }
        }
        for j in 1..k {
            let prev = &runs[c.order[j - 1] as usize];
            let curr = &runs[c.order[j] as usize];
            apart = apart && ent_less(&prev.last, &curr.first);
        }
        c.nheap = k as u32;
        apart
    }
}
fn ecur_open_runs(c: &mut SiftEntCurC, cxt: Option<&HostMemCtx>, runs: &[SiftEntRunC]) -> Result<(), SiftError> {
    unsafe {
        *c = FromZeros::new_zeroed();
        c.run = if runs.is_empty() { ptr::null() } else { runs.as_ptr() };
        c.nrun = runs.len() as u32;
        let nfile = runs.iter().filter(|ri| !ri.file.is_null() && ri.n > 0).count();
        c.blk = if nfile > 0 {
            let cxt_p = cxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
            host_alloc(cxt_p, nfile * SIFT_ESET_BLOCK * size_of::<SiftEntC>(), 8, false).cast::<SiftEntC>()
        } else {
            ptr::null_mut()
        };
        c.seq = ecur_order(c);
        let mut fidx = 0usize;
        for (i, ri) in runs.iter().enumerate() {
            if ri.n == 0 {
                continue;
            }
            if !ri.file.is_null() {
                c.base[i] = c.blk.add(fidx * SIFT_ESET_BLOCK);
                fidx += 1;
                c.left[i] = ri.n;
                c.at[i] = ri.off;
                ecur_fill(c, i)?;
            } else {
                c.base[i] = ri.mem;
                c.cnt[i] = ri.n as u32;
            }
        }
        if !c.seq && c.nheap > 0 {
            ecur_tree(c);
        }
        Ok(())
    }
}
fn ecur_read(c: &mut SiftEntCurC, out: &mut [SiftEntC]) -> Result<u32, SiftError> {
    unsafe {
        let (m, mut got) = (out.len(), 0usize);
        if c.seq {
            loop {
                if got >= m || c.cur >= c.nheap {
                    break;
                }
                let i = c.order[c.cur as usize] as usize;
                let avail = (c.cnt[i] - c.pos[i]) as usize;
                let k = (m - got).min(avail);
                let src = crate::guard::opt_slice(c.base[i].add(c.pos[i] as usize), k);
                out[got..got + k].copy_from_slice(src);
                got += k;
                c.pos[i] += k as u32;
                if c.pos[i] < c.cnt[i] {
                    continue;
                }
                if c.left[i] > 0 {
                    ecur_fill(c, i)?;
                } else {
                    c.cur += 1;
                }
            }
            return Ok(got as u32);
        }
        for dst in out.iter_mut() {
            if c.nlive == 0 {
                break;
            }
            let w = c.lose[0] as usize;
            let i = c.order[w] as usize;
            *dst = c.head[w];
            got += 1;
            c.pos[i] += 1;
            if c.pos[i] == c.cnt[i] && c.left[i] > 0 {
                ecur_fill(c, i)?;
            }
            if c.pos[i] < c.cnt[i] {
                c.head[w] = opt_slice(c.base[i], c.cnt[i] as usize)[c.pos[i] as usize];
            } else {
                c.head[w] = ENT_END;
                c.nlive -= 1;
            }
            ecur_replay(c, w as u32);
        }
        Ok(got as u32)
    }
}
fn ecur_close(c: &mut SiftEntCurC) {
    unsafe {
        if !c.blk.is_null() {
            host_free(c.blk);
        }
        *c = FromZeros::new_zeroed();
    }
}
fn eset_merge_runs(
    s: &mut SiftEntSetC,
    cxt: Option<&HostMemCtx>,
    runs: &[SiftEntRunC],
) -> Result<SiftEntRunC, SiftError> {
    let mut cur: SiftEntCurC = FromZeros::new_zeroed();
    ecur_open_runs(&mut cur, cxt, runs)?;
    let mut out = vec![SiftEntC::default(); SIFT_ESET_BLOCK];
    let mut ro = runout_begin(s, cxt)?;
    loop {
        let m = ecur_read(&mut cur, &mut out)? as usize;
        if m == 0 {
            break;
        }
        runout_put(&mut ro, &out[..m])?;
    }
    ecur_close(&mut cur);
    runout_end(&mut ro)
}
fn eset_push(s: &mut SiftEntSetC, cxt: Option<&HostMemCtx>, run: SiftEntRunC, level: usize) -> Result<(), SiftError> {
    unsafe {
        let nlev = {
            let sp = &mut *s.sp;
            let idx = sp.nlev[level] as usize;
            sp.lev[level][idx] = run;
            sp.nlev[level] += 1;
            sp.nlev[level] as usize
        };
        if nlev == SIFT_ESET_FANIN {
            let runs_copy = (&*s.sp).lev[level];
            let merged = eset_merge_runs(s, cxt, &runs_copy[..SIFT_ESET_FANIN])?;
            (&mut *s.sp).nlev[level] = 0;
            eset_push(s, cxt, merged, level + 1)?;
        }
        Ok(())
    }
}
fn eset_write_run(s: &mut SiftEntSetC, cxt: Option<&HostMemCtx>, buf: &mut [SiftEntC]) -> Result<(), SiftError> {
    ent_sort(buf);
    let mut ro = runout_begin(s, cxt)?;
    runout_put(&mut ro, buf)?;
    let r = runout_end(&mut ro)?;
    s.n = 0;
    eset_push(s, cxt, r, 0)
}
fn eset_write_raw(s: &mut SiftEntSetC, buf: &[SiftEntC]) -> Result<(), SiftError> {
    if s.raw.is_null() {
        s.raw = bf_create()?;
    }
    if !buf.is_empty() {
        let nbytes = core::mem::size_of_val(buf);
        let bytes = unsafe { crate::guard::opt_slice(buf.as_ptr().cast::<u8>(), nbytes) };
        bf_write(unsafe { &*s.raw }, bytes)?;
        s.nraw += buf.len() as u64;
        s.n = 0;
    }
    Ok(())
}
pub unsafe fn sift_eset_init(s: *mut SiftEntSetC, cxt: *mut HostMemCtx, presort: bool, maxrows: u32) {
    unsafe {
        if s.is_null() {
            return;
        }
        sift_pg_base::zero::zero_slice(s, 1);
        let lim = f1_limit(c"eset_rows", SIFT_ESET_ROWS as i64).max(1) as u32;
        let sr = &mut *s;
        sr.cxt = cxt;
        sr.presort = presort;
        sr.maxrows = maxrows.min(lim);
    }
}
pub unsafe fn sift_rs_eset_grow(s: *mut SiftEntSetC) -> Result<(), SiftError> {
    unsafe {
        if s.is_null() {
            return Ok(());
        }
        let sr = &mut *s;
        let rows = sr.maxrows;
        if sr.cap < rows {
            sr.cap = if sr.cap == 0 { 1024u32.min(rows) } else { sr.cap.saturating_mul(2).min(rows) };
            let bytes = (sr.cap as usize) * size_of::<SiftEntC>();
            sr.buf = if sr.buf.is_null() {
                host_alloc(sr.cxt, bytes, 8, false).cast::<SiftEntC>()
            } else {
                host_realloc(sr.buf.cast(), bytes).cast::<SiftEntC>()
            };
        } else if sr.presort {
            let (cxt, buf) = (sr.cxt.as_ref(), opt_slice_mut(sr.buf, sr.n as usize));
            eset_write_run(sr, cxt, buf)?;
        } else {
            let buf = opt_slice(sr.buf, sr.n as usize);
            eset_write_raw(sr, buf)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_eset_seal(s: *mut SiftEntSetC, map: *const i64) -> Result<(), SiftError> {
    unsafe {
        if s.is_null() {
            return Ok(());
        }
        let sr = &mut *s;
        let cxt = sr.cxt.as_ref();
        let kept = sr.n > 0;
        if !sr.raw.is_null() {
            let buf = opt_slice(sr.buf, sr.n as usize);
            eset_write_raw(sr, buf)?;
            let span = sr.maxrows as usize;
            if !sr.buf.is_null() {
                host_free(sr.buf);
                sr.buf = ptr::null_mut();
                sr.cap = 0;
            }
            let mut chunk = vec![SiftEntC::default(); span];
            bf_seek(&*sr.raw, 0)?;
            let mut left = sr.nraw;
            while left > 0 {
                let m = (left.min(span as u64)) as usize;
                let nbytes = m * size_of::<SiftEntC>();
                let dst = crate::guard::opt_slice_mut(chunk.as_mut_ptr().cast::<u8>(), nbytes);
                bf_read_exact(&*sr.raw, dst)?;
                if !map.is_null() && m > 0 {
                    let max_k = chunk[..m].iter().map(|e| e.key as usize).max().unwrap_or(0);
                    let map_sl = opt_slice(map, max_k + 1);
                    for ent in &mut chunk[..m] {
                        ent.key = map_sl[ent.key as usize];
                    }
                }
                ent_sort(&mut chunk[..m]);
                let mut ro = runout_begin(sr, cxt)?;
                runout_put(&mut ro, &chunk[..m])?;
                let r = runout_end(&mut ro)?;
                eset_push(sr, cxt, r, 0)?;
                left -= m as u64;
            }
            bf_close(sr.raw.as_ref());
            sr.raw = ptr::null_mut();
            sr.nraw = 0;
        } else if sr.n > 0 {
            let buf = opt_slice_mut(sr.buf, sr.n as usize);
            if !map.is_null() {
                let max_k = buf.iter().map(|e| e.key as usize).max().unwrap_or(0);
                let map_sl = opt_slice(map, max_k + 1);
                for ent in buf.iter_mut() {
                    ent.key = map_sl[ent.key as usize];
                }
            }
            ent_sort(buf);
        }
        if !sr.sp.is_null() {
            let (mut total, nlev_init) = (u32::from(sr.n > 0), (&*sr.sp).nlev);
            for &nl in &nlev_init {
                total += nl;
            }
            while (total as usize) > SIFT_ESET_FANIN {
                let mut l = 0usize;
                while (&*sr.sp).nlev[l] < 2 {
                    l += 1;
                }
                let (runs_copy, nl) = {
                    let sp_r = &*sr.sp;
                    (sp_r.lev[l], sp_r.nlev[l])
                };
                let merged = eset_merge_runs(sr, cxt, &runs_copy[..nl as usize])?;
                {
                    let sp = &mut *sr.sp;
                    let dst_idx = sp.nlev[l + 1] as usize;
                    sp.lev[l + 1][dst_idx] = merged;
                    sp.nlev[l + 1] += 1;
                    total -= nl - 1;
                    sp.nlev[l] = 0;
                }
            }
            let sp = &mut *sr.sp;
            let mut k = 0usize;
            for l in 0..SIFT_ESET_LEVELS {
                for i in 0..(sp.nlev[l] as usize) {
                    sp.flat[k] = sp.lev[l][i];
                    k += 1;
                }
            }
            if sr.n > 0 {
                let buf_sl = opt_slice(sr.buf, sr.n as usize);
                let (first, last) = (buf_sl[0], buf_sl[buf_sl.len() - 1]);
                sp.flat[k] =
                    SiftEntRunC { file: ptr::null_mut(), mem: sr.buf, off: 0, n: u64::from(sr.n), first, last };
                k += 1;
            }
            sr.sealed_run = sp.flat.as_ptr();
            sr.nsealed = k as u32;
        } else {
            let buf_sl = opt_slice(sr.buf, sr.n as usize);
            sr.solo = SiftEntRunC {
                file: ptr::null_mut(),
                mem: sr.buf,
                off: 0,
                n: u64::from(sr.n),
                first: if !buf_sl.is_empty() { buf_sl[0] } else { SiftEntC::default() },
                last: if !buf_sl.is_empty() { buf_sl[buf_sl.len() - 1] } else { SiftEntC::default() },
            };
            sr.sealed_run = &raw const sr.solo;
            sr.nsealed = u32::from(sr.n > 0);
        }
        if !kept && !sr.buf.is_null() {
            host_free(sr.buf);
        }
        sr.buf = ptr::null_mut();
        sr.cap = 0;
        sr.n = 0;
        sr.sealed = true;
        Ok(())
    }
}
pub unsafe fn sift_eset_free(s: *mut SiftEntSetC) {
    unsafe {
        if s.is_null() {
            return;
        }
        let sr = &mut *s;
        for run in opt_slice(sr.sealed_run, sr.nsealed as usize) {
            if !run.mem.is_null() {
                host_free(run.mem);
            }
        }
        if !sr.sp.is_null() {
            bf_close((&*sr.sp).file.as_ref());
            host_free(sr.sp);
        }
        bf_close(sr.raw.as_ref());
        if !sr.buf.is_null() {
            host_free(sr.buf);
        }
        let (cxt, presort) = (sr.cxt, sr.presort);
        sift_pg_base::zero::zero_slice(s, 1);
        sr.cxt = cxt;
        sr.presort = presort;
    }
}
pub unsafe fn sift_esrc_open(
    r: *mut SiftEntSrcC,
    vals: *const SiftEntSetC,
    nulls: *const SiftEntSetC,
) -> Result<(), SiftError> {
    unsafe {
        if r.is_null() || vals.is_null() {
            return Ok(());
        }
        sift_pg_base::zero::zero_slice(r, 1);
        let (rr, vr) = (&mut *r, &*vals);
        rr.vals = vals;
        rr.nulls = nulls;
        ecur_open_runs(&mut rr.cur, vr.cxt.as_ref(), opt_slice(vr.sealed_run, vr.nsealed as usize))
    }
}
pub unsafe fn sift_esrc_read(r: *mut SiftEntSrcC, out: &mut [SiftEntC], m: u32) -> Result<u32, SiftError> {
    unsafe {
        if r.is_null() || out.is_empty() || m == 0 {
            return Ok(0);
        }
        let (rr, dst) = (&mut *r, out);
        let mut got = ecur_read(&mut rr.cur, dst)?;
        if got < m && !rr.innulls && !rr.nulls.is_null() {
            ecur_close(&mut rr.cur);
            let nr = &*rr.nulls;
            ecur_open_runs(&mut rr.cur, nr.cxt.as_ref(), opt_slice(nr.sealed_run, nr.nsealed as usize))?;
            rr.innulls = true;
            got += ecur_read(&mut rr.cur, &mut dst[got as usize..])?;
        }
        Ok(got)
    }
}
pub unsafe fn sift_esrc_close(r: *mut SiftEntSrcC) {
    if let Some(rr) = unsafe { r.as_mut() } {
        ecur_close(&mut rr.cur);
    }
}
