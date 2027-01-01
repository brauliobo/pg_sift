use crate::core::f1_limit;
use crate::table::col::gorder::SIFT_ESET_BLOCK;
pub use crate::table::col::gorder::SiftEntC;
use core::ptr::NonNull;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::{SpillFile, SpillPos};
pub const SIFT_ESET_ROWS: u32 = 16_384;
const SIFT_ESET_FANIN: usize = 64;
const SIFT_ESET_COMPONENT: u64 = 1u64 << 30;
const BLOCK_BYTES: u64 = (SIFT_ESET_BLOCK * size_of::<SiftEntC>()) as u64;
const ENT_END: SiftEntC = SiftEntC { key: i64::MAX, code: u64::MAX };
fn ent_less(a: &SiftEntC, b: &SiftEntC) -> bool {
    (a.key, a.code) < (b.key, b.code)
}
fn position(at: u64) -> SpillPos {
    SpillPos { part: (at / SIFT_ESET_COMPONENT) as i32, at: (at % SIFT_ESET_COMPONENT) as i64 }
}
fn write(file: &SpillFile, entries: &[SiftEntC]) -> Result<(), SiftError> {
    const { assert!(size_of::<SiftEntC>() == 16) };
    // SAFETY: the record consists of two adjacent 64-bit integers without padding.
    file.write(unsafe { crate::guard::opt_slice(entries.as_ptr().cast(), size_of_val(entries)) })
}
fn read(file: &SpillFile, entries: &mut [SiftEntC]) -> Result<(), SiftError> {
    // SAFETY: all bit patterns are valid for both integer fields.
    file.read(unsafe { crate::guard::opt_slice_mut(entries.as_mut_ptr().cast(), size_of_val(entries)) })
}
#[derive(Default, Debug)]
struct Entries(Option<NonNull<[SiftEntC]>>);
impl Entries {
    fn new(cx: &HostMemCtx, count: usize) -> Result<Self, SiftError> {
        if count == 0 {
            return Ok(Self::default());
        }
        let data = sift_pg_base::pg::mem::alloc_typed_in::<SiftEntC>(cx.as_ptr(), count, true)?;
        // SAFETY: the checked allocator returned count initialized entries in the writer context.
        Ok(Self(Some(NonNull::slice_from_raw_parts(unsafe { NonNull::new_unchecked(data) }, count))))
    }
}
impl core::ops::Deref for Entries {
    type Target = [SiftEntC];
    fn deref(&self) -> &[SiftEntC] {
        self.0.map_or(&[], |p| unsafe { p.as_ref() })
    }
}
impl core::ops::DerefMut for Entries {
    fn deref_mut(&mut self) -> &mut [SiftEntC] {
        self.0.map_or(&mut [], |mut p| unsafe { p.as_mut() })
    }
}
impl Entries {
    // The writer can drop after PostgreSQL has deleted its child context.
    fn release(&mut self) {
        if let Some(p) = self.0.take() {
            unsafe { crate::table::host_helpers::host_free(p.cast::<SiftEntC>().as_ptr()) };
        }
    }
}
#[derive(Clone, Copy, Debug, Default)]
struct EntryRun {
    off: u64,
    n: u64,
    first: SiftEntC,
    last: SiftEntC,
}
#[derive(Debug)]
struct EntrySpill {
    file: SpillFile,
    len: u64,
    levels: Vec<Vec<EntryRun>>,
}
#[derive(Default, Debug)]
pub(crate) struct EntrySet {
    buf: Entries,
    n: usize,
    maxrows: usize,
    presort: bool,
    raw: Option<SpillFile>,
    nraw: usize,
    spill: Option<EntrySpill>,
}
struct EntryCursor<'a> {
    memory: &'a [SiftEntC],
    file: Option<&'a SpillFile>,
    runs: &'a [EntryRun],
    seq: bool,
    cur: u32,
    order: [u32; SIFT_ESET_FANIN],
    nheap: u32,
    nlive: u32,
    head: [SiftEntC; SIFT_ESET_FANIN],
    lose: [u32; SIFT_ESET_FANIN],
    left: [u64; SIFT_ESET_FANIN],
    at: [u64; SIFT_ESET_FANIN],
    pos: [u32; SIFT_ESET_FANIN],
    cnt: [u32; SIFT_ESET_FANIN],
    blocks: Entries,
}
impl Drop for EntryCursor<'_> {
    fn drop(&mut self) {
        self.blocks.release();
    }
}
impl EntryCursor<'_> {
    fn entries(&self, i: usize) -> &[SiftEntC] {
        if i == self.runs.len() {
            self.memory
        } else {
            &self.blocks[i * SIFT_ESET_BLOCK..i * SIFT_ESET_BLOCK + self.cnt[i] as usize]
        }
    }
}
fn ent_sort(a: &mut [SiftEntC]) {
    sift_host::sort::sort_unstable_by(&mut a[..], &mut |x, y| x.key.cmp(&y.key).then_with(|| x.code.cmp(&y.code)));
}
fn ecur_replay(c: &mut EntryCursor<'_>, mut w: u32) {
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
fn ecur_tree(c: &mut EntryCursor<'_>) {
    let k = c.nheap as usize;
    let mut win = [0u32; 2 * SIFT_ESET_FANIN];
    for j in 0..k {
        let ridx = c.order[j] as usize;
        c.head[j] = c.entries(ridx)[0];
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
fn ecur_fill(c: &mut EntryCursor<'_>, i: usize) -> Result<(), SiftError> {
    let take = c.left[i].min(SIFT_ESET_BLOCK as u64) as usize;
    let file = c.file.ok_or_else(|| SiftError::invariant("missing ordered run file"))?;
    file.seek(position(c.at[i]))?;
    let start = i * SIFT_ESET_BLOCK;
    read(file, &mut c.blocks[start..start + take])?;
    c.cnt[i] = take as u32;
    c.pos[i] = 0;
    c.left[i] -= take as u64;
    c.at[i] += BLOCK_BYTES;
    Ok(())
}
fn open_runs<'a>(
    cx: &HostMemCtx,
    file: Option<&'a SpillFile>,
    runs: &'a [EntryRun],
    memory: &'a [SiftEntC],
) -> Result<EntryCursor<'a>, SiftError> {
    let k = runs.len() + usize::from(!memory.is_empty());
    let mut c = EntryCursor {
        memory,
        file,
        runs,
        seq: true,
        cur: 0,
        nheap: k as u32,
        nlive: 0,
        order: [0; SIFT_ESET_FANIN],
        head: [ENT_END; SIFT_ESET_FANIN],
        lose: [0; SIFT_ESET_FANIN],
        left: [0; SIFT_ESET_FANIN],
        at: [0; SIFT_ESET_FANIN],
        pos: [0; SIFT_ESET_FANIN],
        cnt: [0; SIFT_ESET_FANIN],
        blocks: Entries::new(cx, runs.len() * SIFT_ESET_BLOCK)?,
    };
    for (i, run) in runs.iter().enumerate() {
        c.left[i] = run.n;
        c.at[i] = run.off;
        ecur_fill(&mut c, i)?;
    }
    if !memory.is_empty() {
        c.cnt[runs.len()] = memory.len() as u32;
    }
    for (i, slot) in c.order[..k].iter_mut().enumerate() {
        *slot = i as u32;
    }
    let first = |i: u32| runs.get(i as usize).map_or_else(|| memory[0], |r| r.first);
    let last = |i: u32| runs.get(i as usize).map_or_else(|| memory[memory.len() - 1], |r| r.last);
    c.order[..k].sort_by_key(|&i| {
        let e = first(i);
        (e.key, e.code)
    });
    c.seq = c.order[..k].windows(2).all(|p| ent_less(&last(p[0]), &first(p[1])));
    if !c.seq {
        ecur_tree(&mut c);
    }
    Ok(c)
}
fn ecur_read(c: &mut EntryCursor<'_>, out: &mut [SiftEntC]) -> Result<u32, SiftError> {
    let (m, mut got) = (out.len(), 0usize);
    if c.seq {
        loop {
            if got >= m || c.cur >= c.nheap {
                break;
            }
            let i = c.order[c.cur as usize] as usize;
            let avail = (c.cnt[i] - c.pos[i]) as usize;
            let k = (m - got).min(avail);
            let start = c.pos[i] as usize;
            let src = &c.entries(i)[start..start + k];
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
            c.head[w] = c.entries(i)[c.pos[i] as usize];
        } else {
            c.head[w] = ENT_END;
            c.nlive -= 1;
        }
        ecur_replay(c, w as u32);
    }
    Ok(got as u32)
}
fn order_entries(buf: &mut [SiftEntC], map: Option<&[i64]>) -> Result<(), SiftError> {
    if let Some(ranks) = map {
        for e in buf.iter_mut() {
            e.key = *ranks
                .get(e.key as usize)
                .ok_or_else(|| SiftError::corrupt_index("Dictionary code outside the sort order"))?;
        }
    }
    ent_sort(buf);
    Ok(())
}
impl EntrySpill {
    fn append(file: &SpillFile, len: &mut u64, entries: &[SiftEntC]) -> Result<(), SiftError> {
        file.seek(position(*len))?;
        write(file, entries)?;
        *len += size_of_val(entries) as u64;
        Ok(())
    }
    fn finish_run(&mut self, run: EntryRun) -> Result<EntryRun, SiftError> {
        let rest = self.len.wrapping_neg() % BLOCK_BYTES;
        if rest != 0 {
            self.file.write(&[0; BLOCK_BYTES as usize][..rest as usize])?;
            self.len += rest;
        }
        Ok(run)
    }
    fn merge(&mut self, cx: &HostMemCtx, runs: &[EntryRun]) -> Result<EntryRun, SiftError> {
        let mut cur = open_runs(cx, Some(&self.file), runs, &[])?;
        let mut out = vec![SiftEntC::default(); SIFT_ESET_BLOCK];
        let mut run = EntryRun { off: self.len, ..Default::default() };
        loop {
            let n = ecur_read(&mut cur, &mut out)? as usize;
            if n == 0 {
                break;
            }
            if run.n == 0 {
                run.first = out[0];
            }
            run.last = out[n - 1];
            run.n += n as u64;
            Self::append(&self.file, &mut self.len, &out[..n])?;
        }
        drop(cur);
        self.finish_run(run)
    }
    fn push(&mut self, cx: &HostMemCtx, mut run: EntryRun, mut level: usize) -> Result<(), SiftError> {
        loop {
            if level == self.levels.len() {
                self.levels.push(Vec::new());
            }
            self.levels[level].push(run);
            if self.levels[level].len() < SIFT_ESET_FANIN {
                return Ok(());
            }
            let runs = core::mem::take(&mut self.levels[level]);
            run = self.merge(cx, &runs)?;
            level += 1;
        }
    }
    fn flatten(&mut self, cx: &HostMemCtx, in_memory: bool) -> Result<(), SiftError> {
        while self.levels.iter().map(Vec::len).sum::<usize>() + usize::from(in_memory) > SIFT_ESET_FANIN {
            let level = self
                .levels
                .iter()
                .position(|v| v.len() > 1)
                .ok_or_else(|| SiftError::invariant("ordered spool has too many levels"))?;
            let runs = core::mem::take(&mut self.levels[level]);
            let run = self.merge(cx, &runs)?;
            self.push(cx, run, level + 1)?;
        }
        self.levels = vec![core::mem::take(&mut self.levels).into_iter().flatten().collect()];
        Ok(())
    }
}
impl EntrySet {
    pub(crate) fn new(presort: bool, maxrows: u32) -> Self {
        let lim = f1_limit(c"eset_rows", SIFT_ESET_ROWS as i64).max(1) as u32;
        Self { presort, maxrows: maxrows.min(lim) as usize, ..Default::default() }
    }
    pub(crate) fn clear(&mut self) {
        self.buf.release();
        *self = Self::default();
    }
    pub(crate) fn initialized(&self) -> bool {
        self.maxrows != 0
    }
    fn flush_run(&mut self, cx: &HostMemCtx) -> Result<(), SiftError> {
        let spill = match &mut self.spill {
            Some(spill) => spill,
            None => self.spill.insert(EntrySpill { file: SpillFile::for_query()?, len: 0, levels: Vec::new() }),
        };
        let entries = &self.buf[..self.n];
        let run = EntryRun { off: spill.len, n: self.n as u64, first: entries[0], last: entries[self.n - 1] };
        EntrySpill::append(&spill.file, &mut spill.len, entries)?;
        let run = spill.finish_run(run)?;
        self.n = 0;
        spill.push(cx, run, 0)
    }
    pub(crate) fn add(&mut self, cx: &HostMemCtx, key: i64, code: u64) -> Result<(), SiftError> {
        if self.n == self.buf.len() {
            #[cfg(feature = "host-pg")]
            let _guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) };
            if self.n < self.maxrows {
                let mut next = Entries::new(cx, (2 * self.n).max(1024).min(self.maxrows))?;
                next[..self.n].copy_from_slice(&self.buf);
                self.buf.release();
                self.buf = next;
            } else if self.presort {
                ent_sort(&mut self.buf);
                self.flush_run(cx)?;
            } else {
                let file = match &self.raw {
                    Some(file) => file,
                    None => self.raw.insert(SpillFile::for_query()?),
                };
                write(file, &self.buf)?;
                self.nraw += self.n;
                self.n = 0;
            }
        }
        self.buf[self.n] = SiftEntC { key, code };
        self.n += 1;
        Ok(())
    }
    pub(crate) fn seal(&mut self, cx: &HostMemCtx, map: Option<&[i64]>) -> Result<(), SiftError> {
        #[cfg(feature = "host-pg")]
        let _guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) };
        if let Some(raw) = self.raw.take() {
            write(&raw, &self.buf[..self.n])?;
            raw.rewind()?;
            let mut left = self.nraw + self.n;
            while left > 0 {
                self.n = left.min(self.maxrows);
                left -= self.n;
                read(&raw, &mut self.buf[..self.n])?;
                order_entries(&mut self.buf[..self.n], map)?;
                self.flush_run(cx)?;
            }
            self.buf.release();
        } else {
            order_entries(&mut self.buf[..self.n], map)?;
        }
        if let Some(spill) = &mut self.spill {
            spill.flatten(cx, self.n > 0)?;
        }
        Ok(())
    }
    fn cursor(&self, cx: &HostMemCtx) -> Result<EntryCursor<'_>, SiftError> {
        let (file, runs) = match &self.spill {
            Some(spill) => (Some(&spill.file), spill.levels[0].as_slice()),
            None => (None, &[][..]),
        };
        open_runs(cx, file, runs, &self.buf[..self.n])
    }
}
pub(crate) fn source<'a>(
    cx: &'a HostMemCtx,
    vals: &'a EntrySet,
    nulls: &'a EntrySet,
) -> Result<impl FnMut(&mut [SiftEntC]) -> Result<u32, SiftError> + 'a, SiftError> {
    let mut cur = vals.cursor(cx)?;
    let mut pending = Some(nulls);
    Ok(move |dst: &mut [SiftEntC]| {
        let mut got = ecur_read(&mut cur, dst)?;
        if (got as usize) < dst.len()
            && let Some(nulls) = pending.take()
        {
            cur.blocks.release();
            cur = nulls.cursor(cx)?;
            got += ecur_read(&mut cur, &mut dst[got as usize..])?;
        }
        Ok(got)
    })
}
