//! C-ABI FFI exports for Format 1 external entry-set spool (`src/col/f1/spool.h`),
//! replacing `src/col/f1/spool.c`.

use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf};

use crate::am_table_ffi::host_helpers::{host_alloc, host_free, host_realloc};
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write,
};
use crate::flip2_f1::f1_limit;

const SIFT_ESET_ROWS: u32 = 16_384;
const SIFT_ESET_FANIN: usize = 64;
const SIFT_ESET_LEVELS: usize = 4;
const SIFT_ESET_BLOCK: usize = 512;
const SIFT_ESET_COMPONENT: u64 = 1u64 << 30;
const BLOCK_BYTES: u64 = (SIFT_ESET_BLOCK as u64) * (size_of::<SiftEntC>() as u64);
const SEEK_SET: i32 = 0;

/// C-ABI mirror of `SiftEnt` in `src/col/f1/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftEntC {
    pub key: i64,
    pub code: u64,
}

const ENT_END: SiftEntC = SiftEntC {
    key: i64::MAX,
    code: u64::MAX,
};

#[inline]
fn ent_less(a: &SiftEntC, b: &SiftEntC) -> bool {
    a.key < b.key || (a.key == b.key && a.code < b.code)
}

/// C-ABI mirror of `SiftEntRun` in `src/col/f1/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEntRunC {
    pub file: *mut HostBufFile,
    pub mem: *mut SiftEntC,
    pub off: u64,
    pub n: u64,
    pub first: SiftEntC,
    pub last: SiftEntC,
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

/// C-ABI mirror of `SiftEntSpill` in `src/col/f1/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEntSpillC {
    pub lev: [[SiftEntRunC; SIFT_ESET_FANIN + 1]; SIFT_ESET_LEVELS],
    pub nlev: [u32; SIFT_ESET_LEVELS],
    pub flat: [SiftEntRunC; SIFT_ESET_FANIN],
    pub file: *mut HostBufFile,
    pub flen: u64,
}

/// C-ABI mirror of `SiftEntSet` in `src/col/f1/spool.h`.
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
    pub raw: *mut HostBufFile,
    pub nraw: u64,
    pub sp: *mut SiftEntSpillC,
    pub solo: SiftEntRunC,
    pub sealed_run: *const SiftEntRunC,
    pub nsealed: u32,
}

/// C-ABI mirror of `SiftEntCur` in `src/col/f1/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEntCurC {
    pub run: *const SiftEntRunC,
    pub nrun: u32,
    pub seq: bool,
    pub cur: u32,
    pub order: [u32; SIFT_ESET_FANIN],
    pub nheap: u32,
    pub nlive: u32,
    pub head: [SiftEntC; SIFT_ESET_FANIN],
    pub lose: [u32; SIFT_ESET_FANIN],
    pub base: [*mut SiftEntC; SIFT_ESET_FANIN],
    pub left: [u64; SIFT_ESET_FANIN],
    pub at: [u64; SIFT_ESET_FANIN],
    pub pos: [u32; SIFT_ESET_FANIN],
    pub cnt: [u32; SIFT_ESET_FANIN],
    pub blk: *mut SiftEntC,
}

/// C-ABI mirror of `SiftEntSrc` in `src/col/f1/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEntSrcC {
    pub vals: *const SiftEntSetC,
    pub nulls: *const SiftEntSetC,
    pub cur: SiftEntCurC,
    pub innulls: bool,
}

fn ent_sort(a: &mut [SiftEntC]) {
    a.sort_unstable_by(|x, y| x.key.cmp(&y.key).then_with(|| x.code.cmp(&y.code)));
}

fn bf_create() -> *mut HostBufFile {
    let mut f = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_buffile_create_temp` wraps `BufFileCreateTemp` in `SIFT_HOST_TRY`.
    let _ = unsafe { sift_host_buffile_create_temp(false, &mut f, &mut eb) };
    f
}

fn bf_seek(f: *mut HostBufFile, at: u64) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `f` is a valid `HostBufFile`.
    let _ = unsafe {
        sift_host_buffile_seek(
            f,
            (at / SIFT_ESET_COMPONENT) as i32,
            (at % SIFT_ESET_COMPONENT) as i64,
            SEEK_SET,
            &mut eb,
        )
    };
}

fn bf_write(f: *mut HostBufFile, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `f` is valid and `data` is readable for `data.len()` bytes.
    let _ = unsafe { sift_host_buffile_write(f, data.as_ptr(), data.len(), &mut eb) };
}

fn bf_read_exact(f: *mut HostBufFile, dst: &mut [u8]) {
    if dst.is_empty() {
        return;
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `f` is valid and `dst` is writable for `dst.len()` bytes.
    let _ = unsafe { sift_host_buffile_read_exact(f, dst.as_mut_ptr(), dst.len(), &mut eb) };
}

fn bf_close(f: *mut HostBufFile) {
    if !f.is_null() {
        // SAFETY: `f` was created by `sift_host_buffile_create_temp`.
        unsafe { sift_host_buffile_close(f) };
    }
}

fn eset_spill(s: &mut SiftEntSetC) -> &mut SiftEntSpillC {
    if s.sp.is_null() {
        // SAFETY: allocates zeroed `SiftEntSpillC` in `s.cxt`.
        let sp = unsafe { host_alloc(s.cxt, size_of::<SiftEntSpillC>(), 8, true) }
            .cast::<SiftEntSpillC>();
        // SAFETY: `sp` is freshly allocated and writable.
        unsafe { (*sp).file = bf_create() };
        s.sp = sp;
    }
    // SAFETY: `s.sp` is non-null and valid.
    unsafe { &mut *s.sp }
}

struct RunOut {
    sp: *mut SiftEntSpillC,
    run: SiftEntRunC,
}

fn runout_begin(s: &mut SiftEntSetC) -> RunOut {
    let sp = eset_spill(s);
    bf_seek(sp.file, sp.flen);
    let run = SiftEntRunC {
        file: sp.file,
        off: sp.flen,
        ..SiftEntRunC::default()
    };
    RunOut { sp, run }
}

fn runout_put(o: &mut RunOut, e: &[SiftEntC]) {
    if e.is_empty() {
        return;
    }
    // SAFETY: `o.sp` is valid.
    let sp = unsafe { &mut *o.sp };
    bf_seek(sp.file, sp.flen);
    let nbytes = core::mem::size_of_val(e);
    // SAFETY: `SiftEntC` is plain data (`i64` + `u64`, no padding).
    let bytes = unsafe { slice::from_raw_parts(e.as_ptr().cast::<u8>(), nbytes) };
    bf_write(sp.file, bytes);
    sp.flen += nbytes as u64;
    if o.run.n == 0 {
        o.run.first = e[0];
    }
    o.run.last = e[e.len() - 1];
    o.run.n += e.len() as u64;
}

fn runout_end(o: &mut RunOut) -> SiftEntRunC {
    // SAFETY: `o.sp` is valid.
    let sp = unsafe { &mut *o.sp };
    let rest = (0u64.wrapping_sub(sp.flen) % BLOCK_BYTES) as usize;
    if rest > 0 {
        let zero = [0u8; SIFT_ESET_BLOCK * size_of::<SiftEntC>()];
        bf_seek(sp.file, sp.flen);
        bf_write(sp.file, &zero[..rest]);
        sp.flen += rest as u64;
    }
    o.run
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
        // SAFETY: `c.base[ridx]` holds at least 1 entry.
        c.head[j] = unsafe { *c.base[ridx] };
        win[k + j] = j as u32;
    }
    for i in (1..k).rev() {
        let left = ent_less(
            &c.head[win[2 * i] as usize],
            &c.head[win[2 * i + 1] as usize],
        );
        win[i] = if left { win[2 * i] } else { win[2 * i + 1] };
        c.lose[i] = if left { win[2 * i + 1] } else { win[2 * i] };
    }
    c.lose[0] = win[1];
    c.nlive = k as u32;
}

fn ecur_fill(c: &mut SiftEntCurC, i: usize) {
    let take = c.left[i].min(SIFT_ESET_BLOCK as u64) as u32;
    c.cnt[i] = take;
    c.pos[i] = 0;
    // SAFETY: `i < c.nrun`.
    let file = unsafe { (*c.run.add(i)).file };
    bf_seek(file, c.at[i]);
    let nbytes = (take as usize) * size_of::<SiftEntC>();
    // SAFETY: `c.base[i]` has room for `SIFT_ESET_BLOCK` entries.
    let dst = unsafe { slice::from_raw_parts_mut(c.base[i].cast::<u8>(), nbytes) };
    bf_read_exact(file, dst);
    c.left[i] -= u64::from(take);
    c.at[i] += BLOCK_BYTES;
}

fn ecur_order(c: &mut SiftEntCurC) -> bool {
    let mut k = 0usize;
    let mut apart = true;
    for i in 0..(c.nrun as usize) {
        // SAFETY: `i < c.nrun`.
        let ri = unsafe { &*c.run.add(i) };
        if ri.n > 0 {
            let mut j = k;
            k += 1;
            while j > 0 {
                // SAFETY: `c.order[j - 1] < c.nrun`.
                let prev = unsafe { &*c.run.add(c.order[j - 1] as usize) };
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
        // SAFETY: `c.order[j - 1]` and `c.order[j]` are `< c.nrun`.
        let prev = unsafe { &*c.run.add(c.order[j - 1] as usize) };
        // SAFETY: `c.order[j] < c.nrun`.
        let curr = unsafe { &*c.run.add(c.order[j] as usize) };
        apart = apart && ent_less(&prev.last, &curr.first);
    }
    c.nheap = k as u32;
    apart
}

fn ecur_open_runs(c: *mut SiftEntCurC, cxt: *mut HostMemCtx, run: *const SiftEntRunC, nrun: u32) {
    // SAFETY: `c` is writable; zero-initialize.
    unsafe { ptr::write_bytes(c, 0, 1) };
    // SAFETY: `c` is initialized.
    let cr = unsafe { &mut *c };
    cr.run = run;
    cr.nrun = nrun;
    let mut nfile = 0usize;
    for i in 0..(nrun as usize) {
        // SAFETY: `i < nrun`.
        let ri = unsafe { &*run.add(i) };
        if !ri.file.is_null() && ri.n > 0 {
            nfile += 1;
        }
    }
    cr.blk = if nfile > 0 {
        // SAFETY: allocates block buffer in `cxt`.
        unsafe {
            host_alloc(
                cxt,
                nfile * SIFT_ESET_BLOCK * size_of::<SiftEntC>(),
                8,
                false,
            )
        }
        .cast::<SiftEntC>()
    } else {
        ptr::null_mut()
    };
    cr.seq = ecur_order(cr);
    let mut fidx = 0usize;
    for i in 0..(nrun as usize) {
        // SAFETY: `i < nrun`.
        let ri = unsafe { &*run.add(i) };
        if ri.n == 0 {
            continue;
        }
        if !ri.file.is_null() {
            // SAFETY: `fidx < nfile`, within `cr.blk`.
            cr.base[i] = unsafe { cr.blk.add(fidx * SIFT_ESET_BLOCK) };
            fidx += 1;
            cr.left[i] = ri.n;
            cr.at[i] = ri.off;
            ecur_fill(cr, i);
        } else {
            cr.base[i] = ri.mem;
            cr.cnt[i] = ri.n as u32;
        }
    }
    if !cr.seq && cr.nheap > 0 {
        ecur_tree(cr);
    }
}

fn ecur_read(c: &mut SiftEntCurC, out: &mut [SiftEntC]) -> u32 {
    let m = out.len();
    let mut got = 0usize;
    if c.seq {
        while got < m && c.cur < c.nheap {
            let i = c.order[c.cur as usize] as usize;
            let avail = (c.cnt[i] - c.pos[i]) as usize;
            let k = (m - got).min(avail);
            // SAFETY: `c.base[i] + c.pos[i]` has `k` readable entries.
            let src = unsafe { slice::from_raw_parts(c.base[i].add(c.pos[i] as usize), k) };
            out[got..got + k].copy_from_slice(src);
            got += k;
            c.pos[i] += k as u32;
            if c.pos[i] < c.cnt[i] {
                continue;
            }
            if c.left[i] > 0 {
                ecur_fill(c, i);
            } else {
                c.cur += 1;
            }
        }
        return got as u32;
    }
    while got < m && c.nlive > 0 {
        let w = c.lose[0] as usize;
        let i = c.order[w] as usize;
        out[got] = c.head[w];
        got += 1;
        c.pos[i] += 1;
        if c.pos[i] == c.cnt[i] && c.left[i] > 0 {
            ecur_fill(c, i);
        }
        if c.pos[i] < c.cnt[i] {
            // SAFETY: `c.pos[i] < c.cnt[i]`.
            c.head[w] = unsafe { *c.base[i].add(c.pos[i] as usize) };
        } else {
            c.head[w] = ENT_END;
            c.nlive -= 1;
        }
        ecur_replay(c, w as u32);
    }
    got as u32
}

fn ecur_close(c: *mut SiftEntCurC) {
    // SAFETY: `c` is valid.
    let blk = unsafe { (*c).blk };
    if !blk.is_null() {
        // SAFETY: `blk` was allocated by host allocator.
        unsafe { host_free(blk.cast()) };
    }
    // SAFETY: `c` is writable; zero-initialize.
    unsafe { ptr::write_bytes(c, 0, 1) };
}

fn eset_merge_runs(s: &mut SiftEntSetC, run: *const SiftEntRunC, k: u32) -> SiftEntRunC {
    let mut cur = core::mem::MaybeUninit::<SiftEntCurC>::zeroed();
    ecur_open_runs(cur.as_mut_ptr(), s.cxt, run, k);
    // SAFETY: `ecur_open_runs` fully initialized `cur`.
    let c = unsafe { cur.assume_init_mut() };
    let mut out = vec![SiftEntC::default(); SIFT_ESET_BLOCK];
    let mut ro = runout_begin(s);
    loop {
        let m = ecur_read(c, &mut out) as usize;
        if m == 0 {
            break;
        }
        runout_put(&mut ro, &out[..m]);
    }
    ecur_close(c);
    runout_end(&mut ro)
}

fn eset_push(s: &mut SiftEntSetC, run: SiftEntRunC, level: usize) {
    let nlev = {
        // SAFETY: `s.sp` is non-null.
        let sp = unsafe { &mut *s.sp };
        let idx = sp.nlev[level] as usize;
        sp.lev[level][idx] = run;
        sp.nlev[level] += 1;
        sp.nlev[level] as usize
    };
    if nlev == SIFT_ESET_FANIN {
        // SAFETY: `s.sp` is valid.
        let runs_copy = unsafe { (*s.sp).lev[level] };
        let merged = eset_merge_runs(s, runs_copy.as_ptr(), SIFT_ESET_FANIN as u32);
        // SAFETY: `s.sp` is valid.
        unsafe { (*s.sp).nlev[level] = 0 };
        eset_push(s, merged, level + 1);
    }
}

fn eset_write_run(s: &mut SiftEntSetC) {
    let n = s.n as usize;
    // SAFETY: `s.buf` holds `n` writable entries.
    let buf = unsafe { slice::from_raw_parts_mut(s.buf, n) };
    ent_sort(buf);
    let mut ro = runout_begin(s);
    runout_put(&mut ro, buf);
    s.n = 0;
    let r = runout_end(&mut ro);
    eset_push(s, r, 0);
}

fn eset_write_raw(s: &mut SiftEntSetC) {
    if s.raw.is_null() {
        s.raw = bf_create();
    }
    let n = s.n as usize;
    if n > 0 {
        let nbytes = n * size_of::<SiftEntC>();
        // SAFETY: `s.buf` holds `n` readable entries.
        let bytes = unsafe { slice::from_raw_parts(s.buf.cast::<u8>(), nbytes) };
        bf_write(s.raw, bytes);
        s.nraw += n as u64;
        s.n = 0;
    }
}

/// Initializes a `SiftEntSet` (`sift_eset_init`).
///
/// # Safety
/// `s` must be writable; `cxt` must be a valid `MemoryContext`.
pub unsafe extern "C" fn sift_eset_init(
    s: *mut SiftEntSetC,
    cxt: *mut HostMemCtx,
    presort: bool,
    maxrows: u32,
) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` is writable; zero-initialize.
    unsafe { ptr::write_bytes(s, 0, 1) };
    let lim = f1_limit(c"eset_rows", i64::from(SIFT_ESET_ROWS)).max(1) as u32;
    // SAFETY: `s` is initialized.
    let sr = unsafe { &mut *s };
    sr.cxt = cxt;
    sr.presort = presort;
    sr.maxrows = maxrows.min(lim);
}

/// Rust backend for `sift_eset_grow` (caller switches to `s->cxt`).
///
/// # Safety
/// `s` must be a valid writable `SiftEntSet`.
pub unsafe extern "C" fn sift_rs_eset_grow(s: *mut SiftEntSetC) {
    if s.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &mut *s };
    let rows = sr.maxrows;
    if sr.cap < rows {
        sr.cap = if sr.cap == 0 {
            1024u32.min(rows)
        } else {
            sr.cap.saturating_mul(2).min(rows)
        };
        let bytes = (sr.cap as usize) * size_of::<SiftEntC>();
        sr.buf = if sr.buf.is_null() {
            // SAFETY: allocates in `sr.cxt`.
            unsafe { host_alloc(sr.cxt, bytes, 8, false) }.cast::<SiftEntC>()
        } else {
            // SAFETY: reallocates `sr.buf`.
            unsafe { host_realloc(sr.buf.cast(), bytes) }.cast::<SiftEntC>()
        };
    } else if sr.presort {
        eset_write_run(sr);
    } else {
        eset_write_raw(sr);
    }
}

/// Rust backend for `sift_eset_seal` (caller switches to `s->cxt`).
///
/// # Safety
/// `s` must be valid; `map` must be null or cover all stored keys.
pub unsafe extern "C" fn sift_rs_eset_seal(s: *mut SiftEntSetC, map: *const i64) {
    if s.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &mut *s };
    let kept = sr.n > 0;
    if !sr.raw.is_null() {
        eset_write_raw(sr);
        let span = sr.maxrows as usize;
        if !sr.buf.is_null() {
            // SAFETY: `sr.buf` was allocated by host allocator.
            unsafe { host_free(sr.buf.cast()) };
            sr.buf = ptr::null_mut();
            sr.cap = 0;
        }
        let mut chunk = vec![SiftEntC::default(); span];
        bf_seek(sr.raw, 0);
        let mut left = sr.nraw;
        while left > 0 {
            let m = (left.min(span as u64)) as usize;
            let nbytes = m * size_of::<SiftEntC>();
            // SAFETY: `chunk[..m]` is plain data.
            let dst = unsafe { slice::from_raw_parts_mut(chunk.as_mut_ptr().cast::<u8>(), nbytes) };
            bf_read_exact(sr.raw, dst);
            if !map.is_null() {
                for ent in &mut chunk[..m] {
                    // SAFETY: `ent.key` is a valid index into `map`.
                    ent.key = unsafe { *map.add(ent.key as usize) };
                }
            }
            ent_sort(&mut chunk[..m]);
            let mut ro = runout_begin(sr);
            runout_put(&mut ro, &chunk[..m]);
            let r = runout_end(&mut ro);
            eset_push(sr, r, 0);
            left -= m as u64;
        }
        bf_close(sr.raw);
        sr.raw = ptr::null_mut();
        sr.nraw = 0;
    } else if sr.n > 0 {
        // SAFETY: `sr.buf` holds `sr.n` writable entries.
        let buf = unsafe { slice::from_raw_parts_mut(sr.buf, sr.n as usize) };
        if !map.is_null() {
            for ent in buf.iter_mut() {
                // SAFETY: `ent.key` is a valid index into `map`.
                ent.key = unsafe { *map.add(ent.key as usize) };
            }
        }
        ent_sort(buf);
    }

    if !sr.sp.is_null() {
        let mut total = u32::from(sr.n > 0);
        // SAFETY: `sr.sp` is valid.
        let nlev_init = unsafe { (*sr.sp).nlev };
        for &nl in &nlev_init {
            total += nl;
        }
        while (total as usize) > SIFT_ESET_FANIN {
            let mut l = 0usize;
            // SAFETY: `sr.sp` is valid.
            while unsafe { (*sr.sp).nlev[l] } < 2 {
                l += 1;
            }
            // SAFETY: `sr.sp` is valid.
            let (runs_copy, nl) = unsafe { ((*sr.sp).lev[l], (*sr.sp).nlev[l]) };
            let merged = eset_merge_runs(sr, runs_copy.as_ptr(), nl);
            // SAFETY: `sr.sp` is valid.
            unsafe {
                let sp = &mut *sr.sp;
                let dst_idx = sp.nlev[l + 1] as usize;
                sp.lev[l + 1][dst_idx] = merged;
                sp.nlev[l + 1] += 1;
                total -= nl - 1;
                sp.nlev[l] = 0;
            }
        }
        // SAFETY: `sr.sp` is valid.
        let sp = unsafe { &mut *sr.sp };
        let mut k = 0usize;
        for l in 0..SIFT_ESET_LEVELS {
            for i in 0..(sp.nlev[l] as usize) {
                sp.flat[k] = sp.lev[l][i];
                k += 1;
            }
        }
        if sr.n > 0 {
            // SAFETY: `sr.buf` holds `sr.n` sorted entries.
            let first = unsafe { *sr.buf };
            // SAFETY: `sr.n >= 1`.
            let last = unsafe { *sr.buf.add((sr.n - 1) as usize) };
            sp.flat[k] = SiftEntRunC {
                file: ptr::null_mut(),
                mem: sr.buf,
                off: 0,
                n: u64::from(sr.n),
                first,
                last,
            };
            k += 1;
        }
        sr.sealed_run = sp.flat.as_ptr();
        sr.nsealed = k as u32;
    } else {
        sr.solo = SiftEntRunC {
            file: ptr::null_mut(),
            mem: sr.buf,
            off: 0,
            n: u64::from(sr.n),
            first: if sr.n > 0 {
                // SAFETY: `sr.buf` holds `sr.n` entries.
                unsafe { *sr.buf }
            } else {
                SiftEntC::default()
            },
            last: if sr.n > 0 {
                // SAFETY: `sr.buf` holds `sr.n` entries.
                unsafe { *sr.buf.add((sr.n - 1) as usize) }
            } else {
                SiftEntC::default()
            },
        };
        sr.sealed_run = &raw const sr.solo;
        sr.nsealed = u32::from(sr.n > 0);
    }
    if !kept && !sr.buf.is_null() {
        // SAFETY: `sr.buf` was allocated by host allocator.
        unsafe { host_free(sr.buf.cast()) };
    }
    sr.buf = ptr::null_mut();
    sr.cap = 0;
    sr.n = 0;
    sr.sealed = true;
}

/// Releases all buffers and temp files of `s` (`sift_eset_free`).
///
/// # Safety
/// `s` must be a valid `SiftEntSet`.
pub unsafe extern "C" fn sift_eset_free(s: *mut SiftEntSetC) {
    if s.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &mut *s };
    for i in 0..(sr.nsealed as usize) {
        // SAFETY: `sr.sealed_run` has `sr.nsealed` entries.
        let mem = unsafe { (*sr.sealed_run.add(i)).mem };
        if !mem.is_null() {
            // SAFETY: `mem` was allocated by host allocator.
            unsafe { host_free(mem.cast()) };
        }
    }
    if !sr.sp.is_null() {
        // SAFETY: `sr.sp` is valid.
        bf_close(unsafe { (*sr.sp).file });
        // SAFETY: `sr.sp` was allocated by host allocator.
        unsafe { host_free(sr.sp.cast()) };
    }
    bf_close(sr.raw);
    if !sr.buf.is_null() {
        // SAFETY: `sr.buf` was allocated by host allocator.
        unsafe { host_free(sr.buf.cast()) };
    }
    let cxt = sr.cxt;
    let presort = sr.presort;
    // SAFETY: `s` is writable; reset struct preserving `cxt` and `presort`.
    unsafe { ptr::write_bytes(s, 0, 1) };
    sr.cxt = cxt;
    sr.presort = presort;
}

/// Opens an entry source streaming `vals` followed by `nulls` (`sift_esrc_open`).
///
/// # Safety
/// `r`, `vals`, `nulls` must be valid pointers (`vals` and `nulls` sealed).
pub unsafe extern "C" fn sift_esrc_open(
    r: *mut SiftEntSrcC,
    vals: *const SiftEntSetC,
    nulls: *const SiftEntSetC,
) {
    if r.is_null() || vals.is_null() {
        return;
    }
    // SAFETY: `r` is writable; zero-initialize.
    unsafe { ptr::write_bytes(r, 0, 1) };
    // SAFETY: `r` and `vals` are valid.
    let rr = unsafe { &mut *r };
    // SAFETY: `vals` is valid.
    let vr = unsafe { &*vals };
    rr.vals = vals;
    rr.nulls = nulls;
    ecur_open_runs(&raw mut rr.cur, vr.cxt, vr.sealed_run, vr.nsealed);
}

/// Reads up to `m` next ordered entries from `r` into `out` (`sift_esrc_read`).
///
/// # Safety
/// `r` must be valid; `out` must hold `m` writable `SiftEnt` entries.
pub unsafe extern "C" fn sift_esrc_read(r: *mut SiftEntSrcC, out: *mut SiftEntC, m: u32) -> u32 {
    if r.is_null() || out.is_null() || m == 0 {
        return 0;
    }
    // SAFETY: caller guarantees valid `r` and `out[0..m]`.
    let rr = unsafe { &mut *r };
    // SAFETY: `out` has `m` writable entries.
    let dst = unsafe { slice::from_raw_parts_mut(out, m as usize) };
    let mut got = ecur_read(&mut rr.cur, dst);
    if got < m && !rr.innulls && !rr.nulls.is_null() {
        ecur_close(&raw mut rr.cur);
        // SAFETY: `rr.nulls` is valid.
        let nr = unsafe { &*rr.nulls };
        ecur_open_runs(&raw mut rr.cur, nr.cxt, nr.sealed_run, nr.nsealed);
        rr.innulls = true;
        got += ecur_read(&mut rr.cur, &mut dst[got as usize..]);
    }
    got
}

/// Closes an entry source (`sift_esrc_close`).
///
/// # Safety
/// `r` must be a valid `SiftEntSrc`.
pub unsafe extern "C" fn sift_esrc_close(r: *mut SiftEntSrcC) {
    if !r.is_null() {
        // SAFETY: `r` is valid.
        ecur_close(unsafe { &raw mut (*r).cur });
    }
}
