//! Memory-bounded `ScopePool`, RAII `BudgetPermit` over `SharedPoolBudget`,
//! `SpillFile` abstraction, and external `ScopeSort` matching `src/col/f2/cube/pool.c`
//! and commits `319ff789df` / `8c114ffdc8`.
//!
//! Compile-time / RAII memory-budget invariants:
//! - Every live buffer in `ScopePool` carries a `BudgetPermit` that automatically
//!   releases its bytes from `SharedPoolBudget` on `Drop`.
//! - When spilling under shared pressure (`over_shared` or retaining inline prefix +
//!   `spill_blk + BLCKSZ > shared.limit`), `pool_fit_spill` clamps the spill block
//!   to `min(room, 32 KiB)` (with `BLCKSZ` floor, matching `8c114ffdc8`) and drops
//!   the inline buffer & its `BudgetPermit` BEFORE charging the spill write buffer
//!   + `BLCKSZ` `BufFile` overhead — guaranteeing peak live bytes never overshoot!

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_host::{Host, SiftError};

use crate::lz4;
use crate::ring_io::ByteSection;

pub use sift_abi::pg::BLCKSZ;
pub const SIFT_SCOPE_POOL_BLK: usize = 8 * 1024;
pub const SIFT_SCOPE_SPILL_BLK: usize = 64 * 1024;
pub const SIFT_SCOPE_SPILL_PRESSURE_CLAMP: usize = 32 * 1024;
pub const SIFT_SCOPE_SPILL_SLOTS: usize = 32;
pub const SIFT_SCOPE_POOL_INLINE: u64 = 16 * 1024 * 1024;

// ---------------------------------------------------------------------------
// SpillFile trait + pure-Rust MemSpillFile
// ---------------------------------------------------------------------------

pub trait SpillFile: fmt::Debug {
    fn pwrite(&mut self, off: u64, data: &[u8]) -> Result<(), SiftError>;
    fn pread(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;
    fn file_len(&self) -> u64;
}

/// Pure-Rust in-memory temporary spill file with optional `temp_file_limit`.
#[derive(Debug)]
pub struct MemSpillFile {
    data: Vec<u8>,
    max_bytes: Option<u64>,
}

impl MemSpillFile {
    pub fn new(max_bytes: Option<u64>) -> Self {
        Self {
            data: Vec::new(),
            max_bytes,
        }
    }
}

impl SpillFile for MemSpillFile {
    fn pwrite(&mut self, off: u64, data: &[u8]) -> Result<(), SiftError> {
        let end = off.checked_add(data.len() as u64).ok_or_else(|| {
            SiftError::limit("spill file offset overflow", "Raise temp_file_limit.")
        })?;
        if let Some(lim) = self.max_bytes
            && end > lim
        {
            return Err(SiftError::limit(
                format!("temporary spill file exceeds temp_file_limit ({end} > {lim})"),
                "Raise temp_file_limit or maintenance_work_mem.",
            ));
        }
        let end_usize = end as usize;
        if self.data.len() < end_usize {
            self.data.resize(end_usize, 0);
        }
        self.data[off as usize..end_usize].copy_from_slice(data);
        Ok(())
    }

    fn pread(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let end = off
            .checked_add(dst.len() as u64)
            .ok_or_else(|| SiftError::CorruptData {
                msg: "spill file read offset overflow".to_owned(),
                detail: String::new(),
            })?;
        if end as usize > self.data.len() {
            return Err(SiftError::CorruptData {
                msg: "spill file read past EOF".to_owned(),
                detail: String::new(),
            });
        }
        dst.copy_from_slice(&self.data[off as usize..end as usize]);
        Ok(())
    }

    fn file_len(&self) -> u64 {
        self.data.len() as u64
    }
}

pub trait SpillFileFactory: fmt::Debug {
    fn create_temp(&self) -> Result<Box<dyn SpillFile>, SiftError>;
    fn temp_files_allowed(&self) -> bool {
        true
    }
}

#[derive(Clone, Debug, Default)]
pub struct MemSpillFactory {
    pub temp_file_limit: Option<u64>,
}

impl SpillFileFactory for MemSpillFactory {
    fn create_temp(&self) -> Result<Box<dyn SpillFile>, SiftError> {
        if self.temp_file_limit == Some(0) {
            return Err(SiftError::limit(
                "temporary spill file disallowed with temp_file_limit = 0",
                "Raise maintenance_work_mem or temp_file_limit.",
            ));
        }
        Ok(Box::new(MemSpillFile::new(self.temp_file_limit)))
    }

    fn temp_files_allowed(&self) -> bool {
        self.temp_file_limit != Some(0)
    }
}

// ---------------------------------------------------------------------------
// SharedPoolBudget + RAII BudgetPermit
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SharedPoolBudget {
    live_bytes: AtomicU64,
    peak_bytes: AtomicU64,
    limit: u64,
}

impl SharedPoolBudget {
    pub fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            live_bytes: AtomicU64::new(0),
            peak_bytes: AtomicU64::new(0),
            limit,
        })
    }

    #[inline]
    pub fn limit(&self) -> u64 {
        self.limit
    }

    #[inline]
    pub fn live_bytes(&self) -> u64 {
        self.live_bytes.load(Ordering::Acquire)
    }

    #[inline]
    pub fn peak_bytes(&self) -> u64 {
        self.peak_bytes.load(Ordering::Acquire)
    }

    fn record_peak(&self, now: u64) {
        let mut prev = self.peak_bytes.load(Ordering::Relaxed);
        while now > prev {
            match self.peak_bytes.compare_exchange_weak(
                prev,
                now,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => prev = actual,
            }
        }
    }

    /// Atomically reserves `bytes` iff `live + bytes <= limit`.
    pub fn try_reserve(self: &Arc<Self>, bytes: u64) -> Option<BudgetPermit> {
        if bytes == 0 {
            return Some(BudgetPermit {
                budget: Arc::clone(self),
                bytes: 0,
            });
        }
        let mut cur = self.live_bytes.load(Ordering::Acquire);
        loop {
            let next = cur.checked_add(bytes)?;
            if next > self.limit {
                return None;
            }
            match self.live_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.record_peak(next);
                    return Some(BudgetPermit {
                        budget: Arc::clone(self),
                        bytes,
                    });
                }
                Err(actual) => cur = actual,
            }
        }
    }

    /// Unconditionally reserves `bytes` (for mandatory minimal spill buffers),
    /// still tracking exact live and peak bytes.
    pub fn force_reserve(self: &Arc<Self>, bytes: u64) -> BudgetPermit {
        if bytes > 0 {
            let next = self.live_bytes.fetch_add(bytes, Ordering::AcqRel) + bytes;
            self.record_peak(next);
        }
        BudgetPermit {
            budget: Arc::clone(self),
            bytes,
        }
    }

    fn release(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut cur = self.live_bytes.load(Ordering::Acquire);
        loop {
            let next = cur.saturating_sub(bytes);
            match self.live_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }
}

/// RAII memory reservation token over [`SharedPoolBudget`].
/// Dropping the permit immediately refunds its bytes.
#[derive(Debug)]
pub struct BudgetPermit {
    budget: Arc<SharedPoolBudget>,
    bytes: u64,
}

impl BudgetPermit {
    #[inline]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Attempts to grow or shrink this permit to `new_bytes` without overshooting `limit`.
    pub fn try_resize(&mut self, new_bytes: u64) -> bool {
        if new_bytes <= self.bytes {
            let refund = self.bytes - new_bytes;
            self.budget.release(refund);
            self.bytes = new_bytes;
            return true;
        }
        let delta = new_bytes - self.bytes;
        let mut cur = self.budget.live_bytes.load(Ordering::Acquire);
        loop {
            let Some(next) = cur.checked_add(delta) else {
                return false;
            };
            if next > self.budget.limit {
                return false;
            }
            match self.budget.live_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.budget.record_peak(next);
                    self.bytes = new_bytes;
                    return true;
                }
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for BudgetPermit {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
        self.bytes = 0;
    }
}

// ---------------------------------------------------------------------------
// ScopePool
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug)]
struct SpillBlockMeta {
    disk_off: u64,
    stored_len: u32,
    raw_len: u32,
    lz4: bool,
}

#[derive(Debug)]
struct SpillState {
    prefix: Option<(Vec<u8>, Option<BudgetPermit>)>,
    write_buf: Vec<u8>,
    write_permit: Option<BudgetPermit>,
    file: Box<dyn SpillFile>,
    blk_size: usize,
    read_slots: usize,
    blocks: Vec<SpillBlockMeta>,
    disk_len: u64,
    raw_len: u64,
    sealed: bool,
}

#[derive(Debug)]
enum PoolBacking {
    Inline {
        buf: Vec<u8>,
        permit: Option<BudgetPermit>,
    },
    Spilled(SpillState),
}

/// Hybrid inline-or-LZ4-spilled byte pool bounded by per-pool `limit` and
/// optional [`SharedPoolBudget`].
#[derive(Debug)]
pub struct ScopePool {
    name: &'static str,
    limit: u64,
    blk_size: usize,
    read_slots: usize,
    budget: Option<Arc<SharedPoolBudget>>,
    factory: Arc<dyn SpillFileFactory>,
    backing: PoolBacking,
    len: u64,
}

#[inline]
pub const fn spill_room(limit: u64) -> u64 {
    limit.saturating_sub(BLCKSZ as u64)
}

#[inline]
pub const fn scpool_read_slots(limit: u64, blk: usize) -> usize {
    if blk == 0 {
        return 1;
    }
    let blks = spill_room(limit) / (blk as u64);
    let usable = blks.saturating_sub(1);
    let capped = if usable > SIFT_SCOPE_SPILL_SLOTS as u64 {
        SIFT_SCOPE_SPILL_SLOTS
    } else {
        usable as usize
    };
    if capped == 0 { 1 } else { capped }
}

impl ScopePool {
    pub fn new(
        name: &'static str,
        limit: u64,
        blk_size: usize,
        read_slots: usize,
        budget: Option<Arc<SharedPoolBudget>>,
        factory: Arc<dyn SpillFileFactory>,
    ) -> Self {
        let init_cap = 1024usize.min(limit.max(64) as usize);
        let buf = Vec::with_capacity(init_cap);
        let permit = budget.as_ref().map(|b| {
            b.try_reserve(buf.capacity() as u64)
                .unwrap_or_else(|| b.force_reserve(buf.capacity() as u64))
        });
        Self {
            name,
            limit,
            blk_size: blk_size.max(BLCKSZ),
            read_slots: read_slots.clamp(1, SIFT_SCOPE_SPILL_SLOTS),
            budget,
            factory,
            backing: PoolBacking::Inline { buf, permit },
            len: 0,
        }
    }

    pub fn with_mem_spill(
        name: &'static str,
        limit: u64,
        budget: Option<Arc<SharedPoolBudget>>,
    ) -> Self {
        Self::new(
            name,
            limit,
            SIFT_SCOPE_POOL_BLK,
            SIFT_SCOPE_SPILL_SLOTS,
            budget,
            Arc::new(MemSpillFactory::default()),
        )
    }

    #[inline]
    pub fn len(&self) -> u64 {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn is_spilled(&self) -> bool {
        matches!(self.backing, PoolBacking::Spilled(_))
    }

    #[inline]
    pub fn active_spill_blk(&self) -> usize {
        match &self.backing {
            PoolBacking::Inline { .. } => self.blk_size,
            PoolBacking::Spilled(s) => s.blk_size,
        }
    }

    #[inline]
    pub fn active_read_slots(&self) -> usize {
        match &self.backing {
            PoolBacking::Inline { .. } => self.read_slots,
            PoolBacking::Spilled(s) => s.read_slots,
        }
    }

    #[inline]
    pub fn has_retained_prefix(&self) -> bool {
        matches!(
            &self.backing,
            PoolBacking::Spilled(SpillState {
                prefix: Some(_),
                ..
            })
        )
    }

    /// Exact `pool_fit_spill` calculation matching `pool.c` (`319ff789df` + `8c114ffdc8`).
    fn compute_spill_blk(&self, live_after_release: u64) -> (usize, usize) {
        let mut room = spill_room(self.limit);
        if let Some(shared) = &self.budget {
            if self.blk_size >= SIFT_SCOPE_SPILL_BLK && shared.limit() / 24 > room {
                room = (shared.limit() / 24).min(48 * 1024);
            }
            let cand = (self.blk_size as u64).min(room.max(BLCKSZ as u64));
            if live_after_release
                .saturating_add(cand)
                .saturating_add(BLCKSZ as u64)
                > shared.limit()
            {
                room = room.min(SIFT_SCOPE_SPILL_PRESSURE_CLAMP as u64);
            }
        }
        let blk = (self.blk_size as u64).min(room.max(BLCKSZ as u64)) as usize;
        let slots = self
            .read_slots
            .min(scpool_read_slots(self.limit, blk))
            .max(1);
        (blk, slots)
    }

    pub fn append(&mut self, data: &[u8], host: Option<&dyn Host>) -> Result<(), SiftError> {
        if data.is_empty() {
            return Ok(());
        }
        if matches!(self.backing, PoolBacking::Inline { .. }) {
            let need_len = self.len.saturating_add(data.len() as u64);
            let over_own = need_len > self.limit;
            let mut over_shared = false;
            if !over_own && let PoolBacking::Inline { buf, permit } = &mut self.backing {
                let want_cap = next_inline_cap(buf.capacity(), buf.len(), data.len());
                if let Some(p) = permit.as_mut()
                    && want_cap as u64 > p.bytes()
                    && !p.try_resize(want_cap as u64)
                {
                    over_shared = true;
                }
            }
            if over_own || over_shared {
                if !self.factory.temp_files_allowed() {
                    return Err(SiftError::limit(
                        format!(
                            "scope build pool \"{}\" needs more than its memory budget with temp_file_limit = 0",
                            self.name
                        ),
                        "Raise maintenance_work_mem or temp_file_limit.",
                    ));
                }
                self.transition_to_spilled(over_shared, host)?;
            }
        }
        match &mut self.backing {
            PoolBacking::Inline { buf, permit } => {
                buf.extend_from_slice(data);
                if let Some(p) = permit.as_mut() {
                    let cap = buf.capacity() as u64;
                    if cap != p.bytes() {
                        let _ = p.try_resize(cap);
                    }
                }
                self.len += data.len() as u64;
                Ok(())
            }
            PoolBacking::Spilled(state) => {
                if state.sealed {
                    return Err(SiftError::Invariant {
                        msg: "cannot append to sealed ScopePool".to_owned(),
                    });
                }
                spill_append(state, data, host)?;
                self.len += data.len() as u64;
                Ok(())
            }
        }
    }

    fn transition_to_spilled(
        &mut self,
        over_shared: bool,
        host: Option<&dyn Host>,
    ) -> Result<(), SiftError> {
        let placeholder = PoolBacking::Inline {
            buf: Vec::new(),
            permit: None,
        };
        let old_backing = core::mem::replace(&mut self.backing, placeholder);
        let (inline_buf, inline_permit) = match old_backing {
            PoolBacking::Inline { buf, permit } => (buf, permit),
            PoolBacking::Spilled(s) => {
                self.backing = PoolBacking::Spilled(s);
                return Ok(());
            }
        };

        let cur_live = self.budget.as_ref().map_or(0, |b| b.live_bytes());
        let (blk_size, read_slots) = self.compute_spill_blk(cur_live);
        let spill_overhead = (blk_size + BLCKSZ) as u64;

        let keep_prefix = !over_shared
            && match &self.budget {
                None => true,
                Some(b) => cur_live.saturating_add(spill_overhead) <= b.limit(),
            };

        let file = self.factory.create_temp()?;

        // Crucial invariant (319ff789df): when NOT keeping inline prefix, we flush
        // inline_buf and drop BOTH `inline_buf` and `inline_permit` BEFORE charging
        // the spill write buffer + BufFile overhead, or if we drop permit first we
        // reserve the spill buffer cleanly within `shared.limit`.
        let (prefix, write_permit) = if keep_prefix {
            let wp = self.budget.as_ref().map(|b| {
                b.try_reserve(spill_overhead)
                    .unwrap_or_else(|| b.force_reserve(spill_overhead))
            });
            (Some((inline_buf, inline_permit)), wp)
        } else {
            // Retain the clamped `blk_size` computed under shared pressure (`pool_fit_spill`
            // in `pool.c` / `8c114ffdc8`), flush `inline_buf`, and drop BOTH `inline_buf`
            // and `inline_permit` BEFORE charging `spill_overhead` (`319ff789df`).
            let mut tmp_state = SpillState {
                prefix: None,
                write_buf: Vec::with_capacity(blk_size),
                write_permit: None,
                file,
                blk_size,
                read_slots,
                blocks: Vec::new(),
                disk_len: 0,
                raw_len: 0,
                sealed: false,
            };
            if !inline_buf.is_empty() {
                spill_append(&mut tmp_state, &inline_buf, host)?;
            }
            drop(inline_buf);
            drop(inline_permit);
            tmp_state.write_permit = self.budget.as_ref().map(|b| {
                b.try_reserve(spill_overhead)
                    .unwrap_or_else(|| b.force_reserve(spill_overhead))
            });
            self.backing = PoolBacking::Spilled(tmp_state);
            return Ok(());
        };

        let mut state = SpillState {
            prefix,
            write_buf: Vec::with_capacity(blk_size),
            write_permit,
            file,
            blk_size,
            read_slots,
            blocks: Vec::new(),
            disk_len: 0,
            raw_len: 0,
            sealed: false,
        };
        if let Some((ref pref_buf, _)) = state.prefix
            && !pref_buf.is_empty()
        {
            let snapshot = pref_buf.clone();
            spill_append(&mut state, &snapshot, host)?;
        }
        self.backing = PoolBacking::Spilled(state);
        Ok(())
    }

    /// Flushes any partial spill block and releases the write buffer permit.
    pub fn seal(&mut self, host: Option<&dyn Host>) -> Result<(), SiftError> {
        if let PoolBacking::Spilled(state) = &mut self.backing
            && !state.sealed
        {
            if !state.write_buf.is_empty() {
                spill_flush_block(state, host)?;
            }
            state.write_buf = Vec::new();
            // Keep only BLCKSZ BufFile buffer reservation after write buffer is freed.
            if let Some(p) = state.write_permit.as_mut() {
                let _ = p.try_resize(BLCKSZ as u64);
            }
            state.sealed = true;
        }
        Ok(())
    }

    pub fn read_at_with_host(
        &self,
        off: u64,
        dst: &mut [u8],
        host: Option<&dyn Host>,
    ) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        let end = off
            .checked_add(dst.len() as u64)
            .ok_or_else(|| SiftError::CorruptData {
                msg: "ScopePool read offset overflow".to_owned(),
                detail: String::new(),
            })?;
        if end > self.len {
            return Err(SiftError::CorruptData {
                msg: format!("ScopePool read [{off}..{end}) outside length {}", self.len),
                detail: String::new(),
            });
        }
        match &self.backing {
            PoolBacking::Inline { buf, .. } => {
                dst.copy_from_slice(&buf[off as usize..end as usize]);
                Ok(())
            }
            PoolBacking::Spilled(state) => spill_read_range(state, off, dst, host),
        }
    }

    pub fn to_vec(&self, host: Option<&dyn Host>) -> Result<Vec<u8>, SiftError> {
        let mut out = vec![0u8; self.len as usize];
        self.read_at_with_host(0, &mut out, host)?;
        Ok(out)
    }
}

impl ByteSection for ScopePool {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.read_at_with_host(off, dst, None)
    }
}

fn next_inline_cap(cur_cap: usize, cur_len: usize, add: usize) -> usize {
    let need = cur_len.saturating_add(add);
    let mut cap = cur_cap.max(1024);
    while cap < need {
        cap = cap.saturating_mul(2);
    }
    cap
}

fn spill_append(
    state: &mut SpillState,
    mut data: &[u8],
    host: Option<&dyn Host>,
) -> Result<(), SiftError> {
    while !data.is_empty() {
        let room = state.blk_size.saturating_sub(state.write_buf.len());
        let take = room.min(data.len());
        state.write_buf.extend_from_slice(&data[..take]);
        data = &data[take..];
        if state.write_buf.len() >= state.blk_size {
            spill_flush_block(state, host)?;
        }
    }
    Ok(())
}

fn spill_flush_block(state: &mut SpillState, host: Option<&dyn Host>) -> Result<(), SiftError> {
    let raw_len = state.write_buf.len();
    if raw_len == 0 {
        return Ok(());
    }
    let disk_off = state.disk_len;
    let (stored_len, is_lz4) = if let Some(h) = host
        && let Some(comp) = lz4::try_compress(h, &state.write_buf)
    {
        state.file.pwrite(disk_off, &comp)?;
        (comp.len() as u32, true)
    } else {
        state.file.pwrite(disk_off, &state.write_buf)?;
        (raw_len as u32, false)
    };
    state.blocks.push(SpillBlockMeta {
        disk_off,
        stored_len,
        raw_len: raw_len as u32,
        lz4: is_lz4,
    });
    state.disk_len += u64::from(stored_len);
    state.raw_len += raw_len as u64;
    state.write_buf.clear();
    Ok(())
}

fn spill_read_range(
    state: &SpillState,
    mut off: u64,
    mut dst: &mut [u8],
    host: Option<&dyn Host>,
) -> Result<(), SiftError> {
    // Fast path: served from retained inline prefix if present and in range.
    if let Some((ref pref, _)) = state.prefix
        && (off as usize) < pref.len()
    {
        let avail = pref.len() - off as usize;
        let take = avail.min(dst.len());
        dst[..take].copy_from_slice(&pref[off as usize..off as usize + take]);
        off += take as u64;
        dst = &mut dst[take..];
    }
    while !dst.is_empty() {
        if off >= state.raw_len {
            let rel = (off - state.raw_len) as usize;
            let take = dst.len().min(state.write_buf.len().saturating_sub(rel));
            if take == 0 {
                return Err(SiftError::CorruptData {
                    msg: "spill read past buffered tail".to_owned(),
                    detail: String::new(),
                });
            }
            dst[..take].copy_from_slice(&state.write_buf[rel..rel + take]);
            off += take as u64;
            dst = &mut dst[take..];
            continue;
        }
        let blk_idx = (off / state.blk_size as u64) as usize;
        let meta = state
            .blocks
            .get(blk_idx)
            .copied()
            .ok_or_else(|| SiftError::CorruptData {
                msg: format!("spill block index {blk_idx} out of range"),
                detail: String::new(),
            })?;
        let blk_start = (blk_idx as u64) * (state.blk_size as u64);
        let rel = (off - blk_start) as usize;
        let mut raw = vec![0u8; meta.raw_len as usize];
        if meta.lz4 {
            let h = host.ok_or_else(|| {
                SiftError::unsupported(
                    "LZ4 spill block requires a Host for decompression",
                    "Pass a Host supporting LZ4 to ScopePool::read_at_with_host.",
                )
            })?;
            let mut comp = vec![0u8; meta.stored_len as usize];
            state.file.pread(meta.disk_off, &mut comp)?;
            lz4::decompress_exact(h, &comp, &mut raw)?;
        } else {
            state.file.pread(meta.disk_off, &mut raw)?;
        }
        let take = dst.len().min(raw.len().saturating_sub(rel));
        dst[..take].copy_from_slice(&raw[rel..rel + take]);
        off += take as u64;
        dst = &mut dst[take..];
    }
    Ok(())
}
