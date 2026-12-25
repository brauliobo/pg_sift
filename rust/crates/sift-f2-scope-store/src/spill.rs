//! Temporary spill codecs (`Lz4SpillWriter`/`Lz4SpillReader`, `SLZ4`),
//! parallel worker handoff (`HandoffChannel`), memory-bounded external
//! 8-way merge pair spool (`PairSpool`), and two-hop pair resolution
//! (`TwoHopResolver`) matching `src/col/f2/scope/{lz4file.c,handoff.c,spool.c,twohop.c}`.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::Arc;

use sift_f2_cube::pool::{MemSpillFactory, SharedPoolBudget, SpillFile, SpillFileFactory};
use sift_host::SiftError;

use crate::ScopeCodec;

use crate::chunk_wire::SIFT_SCOPE_CHUNK_BYTES;
use crate::overlay::{PairProbe, PairRow};
use crate::{compress, corrupt, le, range_within};

pub const SIFT_LZ4F_MAGIC: u32 = 0x534C_5A34; // "SLZ4"
const LZ4_FOOTER_SIZE: usize = 24;
const SPOOL_FAN_IN: usize = 8;

// ---------------------------------------------------------------------------
// `SLZ4` Block-Compressed Spill File (`lz4file.h` / `lz4file.c`)
// ---------------------------------------------------------------------------

/// 64 KiB block-compressed spill writer over [`SpillFile`] (`SiftLz4Writer`).
#[derive(Debug)]
pub struct Lz4SpillWriter {
    file: Box<dyn SpillFile>,
    blk_size: usize,
    buf: Vec<u8>,
    offsets: Vec<u64>,
    flags: Vec<u8>,
    raw_len: u64,
    disk_len: u64,
}

impl Lz4SpillWriter {
    pub fn new(file: Box<dyn SpillFile>) -> Self {
        Self::with_block_size(file, SIFT_SCOPE_CHUNK_BYTES)
    }

    pub fn with_block_size(file: Box<dyn SpillFile>, blk_size: usize) -> Self {
        Self {
            file,
            blk_size: blk_size.max(4096),
            buf: Vec::with_capacity(blk_size.max(4096)),
            offsets: vec![0u64],
            flags: Vec::new(),
            raw_len: 0,
            disk_len: 0,
        }
    }

    pub fn write(
        &mut self,
        mut bytes: &[u8],
        host: Option<&dyn ScopeCodec>,
    ) -> Result<(), SiftError> {
        while !bytes.is_empty() {
            let room = self.blk_size - self.buf.len();
            let take = room.min(bytes.len());
            self.buf.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.buf.len() == self.blk_size {
                self.flush_block(host)?;
            }
        }
        Ok(())
    }

    fn flush_block(&mut self, host: Option<&dyn ScopeCodec>) -> Result<(), SiftError> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let raw_n = self.buf.len() as u64;
        if let Some(comp) = compress::try_lz4_compress(host, &self.buf) {
            self.file.pwrite(self.disk_len, &comp)?;
            self.disk_len += comp.len() as u64;
            self.flags.push(1);
        } else {
            self.file.pwrite(self.disk_len, &self.buf)?;
            self.disk_len += raw_n;
            self.flags.push(0);
        }
        self.raw_len += raw_n;
        self.offsets.push(self.disk_len);
        self.buf.clear();
        Ok(())
    }

    /// Seals any partial block, appends the offset/flag directory + 24 B `SLZ4`
    /// footer, and returns `(file, total_disk_len, raw_len)`.
    pub fn finish(
        mut self,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<(Box<dyn SpillFile>, u64, u64), SiftError> {
        self.flush_block(host)?;
        let nblks = self.flags.len() as u32;
        let dir_off = self.disk_len;
        let mut pos = dir_off;
        if nblks > 0 {
            let mut off_bytes = Vec::with_capacity(self.offsets.len() * 8);
            for &o in &self.offsets {
                off_bytes.extend_from_slice(&o.to_le_bytes());
            }
            self.file.pwrite(pos, &off_bytes)?;
            pos += off_bytes.len() as u64;
            self.file.pwrite(pos, &self.flags)?;
            pos += self.flags.len() as u64;
        }
        let mut ft = Vec::with_capacity(LZ4_FOOTER_SIZE);
        ft.extend_from_slice(&SIFT_LZ4F_MAGIC.to_le_bytes());
        ft.extend_from_slice(&nblks.to_le_bytes());
        ft.extend_from_slice(&self.raw_len.to_le_bytes());
        ft.extend_from_slice(&dir_off.to_le_bytes());
        self.file.pwrite(pos, &ft)?;
        pos += LZ4_FOOTER_SIZE as u64;
        Ok((self.file, pos, self.raw_len))
    }
}

/// Random-access reader over a finalized `SLZ4` spill file (`SiftLz4Reader`).
#[derive(Debug)]
pub struct Lz4SpillReader {
    file: Box<dyn SpillFile>,
    blk_size: usize,
    nblks: u32,
    raw_len: u64,
    offsets: Vec<u64>,
    flags: Vec<u8>,
}

impl Lz4SpillReader {
    pub fn open(file: Box<dyn SpillFile>, disk_len: u64) -> Result<Self, SiftError> {
        Self::open_with_block_size(file, disk_len, SIFT_SCOPE_CHUNK_BYTES)
    }

    pub fn open_with_block_size(
        file: Box<dyn SpillFile>,
        disk_len: u64,
        blk_size: usize,
    ) -> Result<Self, SiftError> {
        if disk_len < LZ4_FOOTER_SIZE as u64 {
            return Err(corrupt("lz4file: truncated file"));
        }
        let mut ft = [0u8; LZ4_FOOTER_SIZE];
        file.pread(disk_len - LZ4_FOOTER_SIZE as u64, &mut ft)?;
        let magic = le::u32_at(&ft, 0);
        let nblks = le::u32_at(&ft, 4);
        let raw_len = le::u64_at(&ft, 8);
        let dir_off = le::u64_at(&ft, 16);
        if magic != SIFT_LZ4F_MAGIC {
            return Err(corrupt("lz4file: bad footer magic"));
        }
        let dir_bytes = if nblks == 0 {
            0u64
        } else {
            (u64::from(nblks) + 1) * 8 + u64::from(nblks)
        };
        if dir_off > disk_len - LZ4_FOOTER_SIZE as u64
            || disk_len - LZ4_FOOTER_SIZE as u64 - dir_off != dir_bytes
        {
            return Err(corrupt("lz4file: invalid block directory size"));
        }
        let expected_blks = if raw_len == 0 {
            0
        } else {
            raw_len.div_ceil(blk_size as u64)
        };
        if expected_blks != u64::from(nblks) {
            return Err(corrupt("lz4file: raw_len does not match block count"));
        }
        let mut offsets = Vec::with_capacity(if nblks == 0 { 0 } else { nblks as usize + 1 });
        let mut flags = vec![0u8; nblks as usize];
        if nblks > 0 {
            let mut off_buf = vec![0u8; (nblks as usize + 1) * 8];
            file.pread(dir_off, &mut off_buf)?;
            for i in 0..=nblks as usize {
                offsets.push(le::u64_at(&off_buf, i * 8));
            }
            file.pread(dir_off + off_buf.len() as u64, &mut flags)?;
        }
        Ok(Self {
            file,
            blk_size,
            nblks,
            raw_len,
            offsets,
            flags,
        })
    }

    #[inline]
    pub fn raw_len(&self) -> u64 {
        self.raw_len
    }

    #[inline]
    pub fn nblks(&self) -> u32 {
        self.nblks
    }

    pub fn read_at(
        &self,
        mut off: u64,
        mut dst: &mut [u8],
        host: Option<&dyn ScopeCodec>,
    ) -> Result<(), SiftError> {
        if !range_within(off, dst.len() as u64, self.raw_len) {
            return Err(corrupt("lz4file: read past EOF"));
        }
        while !dst.is_empty() {
            let b = (off / self.blk_size as u64) as usize;
            let in_b = (off % self.blk_size as u64) as usize;
            let raw_b_len = (self.blk_size as u64)
                .min(self.raw_len - (b as u64) * (self.blk_size as u64))
                as usize;
            let disk_start = self.offsets[b];
            let disk_end = self.offsets[b + 1];
            let stored_len = (disk_end - disk_start) as usize;
            let mut raw = vec![0u8; raw_b_len];
            if self.flags[b] != 0 {
                let mut comp = vec![0u8; stored_len];
                self.file.pread(disk_start, &mut comp)?;
                compress::lz4_decompress_exact(host, &comp, &mut raw)?;
            } else {
                if stored_len != raw_b_len {
                    return Err(corrupt("lz4file: raw block stored_len mismatch"));
                }
                self.file.pread(disk_start, &mut raw)?;
            }
            let take = dst.len().min(raw_b_len - in_b);
            dst[..take].copy_from_slice(&raw[in_b..in_b + take]);
            off += take as u64;
            dst = &mut dst[take..];
        }
        Ok(())
    }

    pub fn read_all(&self, host: Option<&dyn ScopeCodec>) -> Result<Vec<u8>, SiftError> {
        let mut out = vec![0u8; self.raw_len as usize];
        self.read_at(0, &mut out, host)?;
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Parallel Worker Handoff Channel (`handoff.h` / `handoff.c`)
// ---------------------------------------------------------------------------

/// Descriptor handed from a parallel build worker to the leader (`SiftHandoffLen`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct HandoffLen {
    pub shm_len: u64,
    pub raw_len: u64,
    pub disk_len: u64,
}

/// Inline-memory + `SLZ4`-spill handoff channel (`SiftHandoffWriter` + `SiftHandoffReader`).
#[derive(Debug)]
pub struct HandoffChannel {
    shm_cap: usize,
    shm: Vec<u8>,
    spill: Option<Lz4SpillWriter>,
    reader: Option<Lz4SpillReader>,
    len: HandoffLen,
    factory: Arc<dyn SpillFileFactory>,
}

impl HandoffChannel {
    pub fn new(shm_cap: usize, factory: Option<Arc<dyn SpillFileFactory>>) -> Self {
        Self {
            shm_cap,
            shm: Vec::new(),
            spill: None,
            reader: None,
            len: HandoffLen::default(),
            factory: factory.unwrap_or_else(|| Arc::new(MemSpillFactory::default())),
        }
    }

    pub fn write(
        &mut self,
        mut data: &[u8],
        host: Option<&dyn ScopeCodec>,
    ) -> Result<(), SiftError> {
        if self.reader.is_some() {
            return Err(SiftError::Invariant {
                msg: "cannot write to finished HandoffChannel".to_owned(),
            });
        }
        if self.shm.len() < self.shm_cap {
            let room = self.shm_cap - self.shm.len();
            let take = room.min(data.len());
            self.shm.extend_from_slice(&data[..take]);
            self.len.shm_len += take as u64;
            self.len.raw_len += take as u64;
            data = &data[take..];
        }
        if !data.is_empty() {
            if self.spill.is_none() {
                let file = self.factory.create_temp()?;
                self.spill = Some(Lz4SpillWriter::new(file));
            }
            if let Some(w) = self.spill.as_mut() {
                w.write(data, host)?;
            }
            self.len.raw_len += data.len() as u64;
        }
        Ok(())
    }

    pub fn finish(&mut self, host: Option<&dyn ScopeCodec>) -> Result<HandoffLen, SiftError> {
        if let Some(w) = self.spill.take() {
            let (file, disk_len, _) = w.finish(host)?;
            self.len.disk_len = disk_len;
            self.reader = Some(Lz4SpillReader::open(file, disk_len)?);
        }
        Ok(self.len)
    }

    pub fn len(&self) -> HandoffLen {
        self.len
    }

    pub fn read_all(&self, host: Option<&dyn ScopeCodec>) -> Result<Vec<u8>, SiftError> {
        let mut out = Vec::with_capacity(self.len.raw_len as usize);
        out.extend_from_slice(&self.shm);
        if let Some(r) = &self.reader {
            out.extend_from_slice(&r.read_all(host)?);
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Memory-Bounded External PairSpool (`spool.h` / `spool.c`)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Eq, PartialEq)]
struct RunHeapItem {
    row: PairRow,
    run_idx: usize,
}

impl Ord for RunHeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .row
            .cmp(&self.row)
            .then_with(|| other.run_idx.cmp(&self.run_idx))
    }
}

impl PartialOrd for RunHeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Memory-bounded external merge sorter for `(member, scope_key)` pairs (`SiftScopeSpool`).
#[derive(Debug)]
pub struct PairSpool {
    run_limit_rows: usize,
    budget: Option<Arc<SharedPoolBudget>>,
    factory: Arc<dyn SpillFileFactory>,
    in_mem: Vec<PairRow>,
    runs: Vec<(Box<dyn SpillFile>, usize)>,
    total: u64,
    pub spill_runs: u32,
}

impl PairSpool {
    pub fn new(
        run_limit_rows: usize,
        budget: Option<Arc<SharedPoolBudget>>,
        factory: Option<Arc<dyn SpillFileFactory>>,
    ) -> Self {
        Self {
            run_limit_rows: run_limit_rows.max(SPOOL_FAN_IN),
            budget,
            factory: factory.unwrap_or_else(|| Arc::new(MemSpillFactory::default())),
            in_mem: Vec::new(),
            runs: Vec::new(),
            total: 0,
            spill_runs: 0,
        }
    }

    pub fn is_spilled(&self) -> bool {
        !self.runs.is_empty()
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn put(&mut self, member: i64, scope_key: i64) -> Result<(), SiftError> {
        self.in_mem.push(PairRow { member, scope_key });
        self.total += 1;
        let over_budget = self
            .budget
            .as_ref()
            .is_some_and(|b| ((self.in_mem.len() * 16) as u64) > b.limit() / 4);
        if self.in_mem.len() >= self.run_limit_rows || over_budget {
            self.spill_run()?;
        }
        Ok(())
    }

    fn spill_run(&mut self) -> Result<(), SiftError> {
        if self.in_mem.is_empty() {
            return Ok(());
        }
        self.in_mem.sort_unstable();
        let mut file = self.factory.create_temp()?;
        let mut raw = Vec::with_capacity(self.in_mem.len() * 16);
        for p in &self.in_mem {
            raw.extend_from_slice(&p.member.to_le_bytes());
            raw.extend_from_slice(&p.scope_key.to_le_bytes());
        }
        file.pwrite(0, &raw)?;
        let count = self.in_mem.len();
        self.in_mem.clear();
        self.runs.push((file, count));
        self.spill_runs += 1;
        Ok(())
    }

    /// Finalizes and k-way merges all sorted runs into a sorted, deduplicated
    /// `Vec<PairRow>` (keeping duplicate pairs if `multiset == true`).
    pub fn finish(mut self, multiset: bool) -> Result<Vec<PairRow>, SiftError> {
        if self.runs.is_empty() {
            self.in_mem.sort_unstable();
            if !multiset {
                self.in_mem.dedup();
            }
            return Ok(self.in_mem);
        }
        if !self.in_mem.is_empty() {
            self.spill_run()?;
        }
        // Load cursors for k-way merge.
        struct RunCursor {
            file: Box<dyn SpillFile>,
            pos: usize,
            total: usize,
        }
        impl RunCursor {
            fn next_row(&mut self) -> Result<Option<PairRow>, SiftError> {
                if self.pos >= self.total {
                    return Ok(None);
                }
                let mut buf = [0u8; 16];
                self.file.pread((self.pos * 16) as u64, &mut buf)?;
                self.pos += 1;
                Ok(Some(PairRow {
                    member: le::i64_at(&buf, 0),
                    scope_key: le::i64_at(&buf, 8),
                }))
            }
        }
        let mut cursors: Vec<RunCursor> = self
            .runs
            .into_iter()
            .map(|(file, total)| RunCursor {
                file,
                pos: 0,
                total,
            })
            .collect();
        let mut heap = BinaryHeap::new();
        for (idx, cur) in cursors.iter_mut().enumerate() {
            if let Some(row) = cur.next_row()? {
                heap.push(RunHeapItem { row, run_idx: idx });
            }
        }
        let mut out = Vec::with_capacity(self.total as usize);
        while let Some(top) = heap.pop() {
            if multiset || out.last().copied() != Some(top.row) {
                out.push(top.row);
            }
            if let Some(next_row) = cursors[top.run_idx].next_row()? {
                heap.push(RunHeapItem {
                    row: next_row,
                    run_idx: top.run_idx,
                });
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Two-Hop Pair Resolver (`twohop.c`)
// ---------------------------------------------------------------------------

/// Resolves direct `(member, key)` pairs unioned with two-hop
/// `(group, key) ⋈ (group, member)` pairs into a [`PairProbe`] via [`PairSpool`].
#[derive(Debug, Default)]
pub struct TwoHopResolver;

impl TwoHopResolver {
    pub fn resolve(
        direct_pairs: &[PairRow],
        group_to_key: &[(i64, i64)],
        group_to_member: &[(i64, i64)],
        run_limit_rows: usize,
    ) -> Result<PairProbe, SiftError> {
        let mut spool = PairSpool::new(run_limit_rows, None, None);
        for &p in direct_pairs {
            spool.put(p.member, p.scope_key)?;
        }
        if !group_to_key.is_empty() && !group_to_member.is_empty() {
            let mut gk = group_to_key.to_vec();
            let mut gm = group_to_member.to_vec();
            gk.sort_unstable();
            gm.sort_unstable();

            let mut i = 0usize;
            let mut j = 0usize;
            while i < gk.len() && j < gm.len() {
                let g1 = gk[i].0;
                let g2 = gm[j].0;
                match g1.cmp(&g2) {
                    Ordering::Less => i += 1,
                    Ordering::Greater => j += 1,
                    Ordering::Equal => {
                        let i_end = i + gk[i..].partition_point(|&(g, _)| g == g1);
                        let j_end = j + gm[j..].partition_point(|&(g, _)| g == g2);
                        for &(_, key) in &gk[i..i_end] {
                            for &(_, member) in &gm[j..j_end] {
                                spool.put(member, key)?;
                            }
                        }
                        i = i_end;
                        j = j_end;
                    }
                }
            }
        }
        let sorted = spool.finish(false)?;
        Ok(PairProbe::from_pairs(sorted))
    }
}

/// Resolves an optional transient negative code `code < 0` through `codes[-1 - code]`.
#[inline]
pub fn resolve_transient_code(codes: Option<&[u32]>, code: i64) -> i64 {
    match codes {
        Some(c) if code < 0 => i64::from(c[(-1 - code) as usize]),
        _ => code,
    }
}

/// Streaming cursor trait for `#![forbid(unsafe_code)]` external two-hop join
/// (`join_via` in `src/col/f2/scope/twohop.c`).
pub trait SpoolStream {
    type Error;

    fn sort(&mut self) -> Result<(), Self::Error>;
    fn next_pair(&mut self) -> Result<Option<(i64, i64)>, Self::Error>;
    fn seek(&mut self, pos: u64) -> Result<(), Self::Error>;
    fn put_pair(&mut self, a: i64, b: i64) -> Result<(), Self::Error>;
}

/// The steps of [`join_via_spools`] its host counts.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum JoinStep {
    NextGroup,
    EmitKeys,
}

/// Rows `start..end` of the sorted groups stream hold the group last passed; `next` is the row after them.
struct GroupRun {
    next: Option<(i64, i64)>,
    start: u64,
    end: u64,
}

impl GroupRun {
    fn advance<S: SpoolStream>(
        &mut self,
        groups: &mut S,
        check_interrupts: &mut impl FnMut() -> Result<(), S::Error>,
    ) -> Result<(), S::Error> {
        let group = self.next.map(|(g, _)| g);
        self.start = self.end;
        loop {
            check_interrupts()?;
            self.end += 1;
            self.next = groups.next_pair()?;
            if self.next.map(|(g, _)| g) != group {
                return Ok(());
            }
        }
    }
}

/// Joins sorted `(group, key)` stream `groups` with `(group, member)` stream `hop`,
/// emitting deduplicated `(member, key)` pairs into `out`.
pub fn join_via_spools<S: SpoolStream>(
    groups: &mut S,
    hop: &mut S,
    out: &mut S,
    mut check_interrupts: impl FnMut() -> Result<(), S::Error>,
    mut step: impl FnMut(JoinStep),
) -> Result<(), S::Error> {
    groups.sort()?;
    hop.sort()?;

    let mut run = GroupRun {
        next: groups.next_pair()?,
        start: 0,
        end: 0,
    };
    let mut active_group = None;

    while let Some((group, member)) = hop.next_pair()? {
        check_interrupts()?;
        if active_group != Some(group) {
            while matches!(run.next, Some((g, _)) if g < group) {
                step(JoinStep::NextGroup);
                run.advance(groups, &mut check_interrupts)?;
            }
            if !matches!(run.next, Some((g, _)) if g == group) {
                continue;
            }
            step(JoinStep::NextGroup);
            run.advance(groups, &mut check_interrupts)?;
            active_group = Some(group);
        }
        step(JoinStep::EmitKeys);
        groups.seek(run.start)?;
        let mut prev = 0i64;
        for i in run.start..run.end {
            check_interrupts()?;
            if let Some((_, key)) = groups.next_pair()? {
                if i == run.start || key != prev {
                    out.put_pair(member, key)?;
                }
                prev = key;
            }
        }
        if run.next.is_some() {
            groups.seek(run.end + 1)?;
        }
    }
    Ok(())
}
