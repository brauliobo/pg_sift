//! Safe Rust state machine for the 32-shard DSM shared-memory FileCache index
//! (`src/col/f2/tier/filecache.c`) and curl/policy/maint helpers.

use crate::cache::{fc_key_hash, fc_shard_and_home};
use crate::cache_engine::ChunkKey;
use crate::s3::{parse_content_range_full, retryable_http_status};
use crate::wire::RemoteRange;

pub const FC_SHARDS: usize = 32;
pub const FC_SHARD_SLOTS: usize = 256;
pub const FC_DIR_COUNT: usize = 32;
pub const FC_DIR_CAP: usize = 480;
pub(crate) const FC_TRAILER_LEN: u64 = 8;

pub(crate) const FC_STATE_EMPTY: u8 = 0;
pub const FC_STATE_LIVE: u8 = 1;
pub const FC_STATE_TOMB: u8 = 2;
pub const FC_STATE_EVICTING: u8 = 3;

/// Safe Rust mirror of `SiftFcLoc`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FcLoc {
    pub bytes: u32,
    pub seg_id: u32,
    pub seg_off: u32,
    pub payload_crc: u32,
}

/// One chunk in shared memory, guarded by the lock of its shard.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FcSlotState {
    pub dir_hash: u64,
    pub hash_hi: u64,
    pub hash_lo: u64,
    pub idx: u32,
    pub bytes: u32,
    pub seg_id: u32,
    pub seg_off: u32,
    pub payload_crc: u32,
    pub tick: u64,
    pub refcount: u32,
    pub state: u8,
    pub dir_id: u8,
}

/// One shard of the chunks in shared memory. Zero bytes are a shard without chunks.
#[repr(C)]
#[derive(Debug)]
pub struct FcShard {
    pub clock: u64,
    pub entries: u32,
    pub bytes: u64,
    pub slots: [FcSlotState; FC_SHARD_SLOTS],
}

impl Default for FcShard {
    fn default() -> Self {
        Self { clock: 0, entries: 0, bytes: 0, slots: [FcSlotState::default(); FC_SHARD_SLOTS] }
    }
}

/// One cache directory in shared memory, guarded by the lock of the directories.
#[repr(C)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FcDirState {
    pub dir_hash: u64,
    pub in_use: bool,
    pub ready: bool,
    pub next_seg_id: u32,
    pub active_seg_id: u32,
    pub recovered_seg_id: u32,
    pub recover_owner_pid: i32,
    pub path: [u8; FC_DIR_CAP],
}

const _: () = assert!(size_of::<FcSlotState>() == 64 && size_of::<FcDirState>() == 512);

impl Default for FcDirState {
    fn default() -> Self {
        Self {
            dir_hash: 0,
            in_use: false,
            ready: false,
            next_seg_id: 0,
            active_seg_id: 0,
            recovered_seg_id: 0,
            recover_owner_pid: 0,
            path: [0u8; FC_DIR_CAP],
        }
    }
}

pub const QUOTA_SLOTS: usize = 32;

/// The bytes that the backends hold in one cache directory.
#[derive(Debug)]
#[repr(C)]
pub struct QuotaSlot {
    pub dir_hash: u64,
    pub bytes: u64,
    pub counted: bool,
}

/// The quotas of all cache directories in shared memory; `lock` is a spinlock of the server.
#[derive(Debug)]
#[repr(C)]
pub struct TierQuota {
    pub lock: u8,
    pub slots: [QuotaSlot; QUOTA_SLOTS],
}

const _: () = assert!(size_of::<TierQuota>() == 8 + 24 * QUOTA_SLOTS);

/// Evicted victim returned to the caller for unlinking.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FcEvictOut {
    pub dir_id: u8,
    pub hash_hi: u64,
    pub hash_lo: u64,
    pub idx: u32,
    pub bytes: u32,
    pub seg_id: u32,
}

pub fn fc_dir_find(dirs: &[FcDirState], dir_hash: u64) -> Option<usize> {
    dirs.iter().position(|d| d.in_use && d.dir_hash == dir_hash)
}

pub fn fc_dir_register(dirs: &mut [FcDirState], dir_hash: u64, path: &[u8]) -> Option<usize> {
    if let Some(id) = fc_dir_find(dirs, dir_hash) {
        return Some(id);
    }
    for (i, d) in dirs.iter_mut().enumerate() {
        if !d.in_use {
            d.dir_hash = dir_hash;
            d.in_use = true;
            d.path.fill(0);
            let n = path.len().min(FC_DIR_CAP - 1);
            d.path[..n].copy_from_slice(&path[..n]);
            return Some(i);
        }
    }
    None
}

pub fn fc_dir_ready(dirs: &[FcDirState], dir_hash: u64) -> bool {
    fc_dir_find(dirs, dir_hash).is_some_and(|id| dirs[id].ready)
}

/// The last recovered segment, when the caller is the one to recover the directory.
pub fn fc_dir_recover_begin(
    dirs: &mut [FcDirState],
    dir_hash: u64,
    my_pid: i32,
    pid_is_dead: impl FnOnce(i32) -> bool,
) -> Option<u32> {
    let id = fc_dir_find(dirs, dir_hash)?;
    let d = &mut dirs[id];
    let owner = d.recover_owner_pid;
    if d.ready || (owner != 0 && owner != my_pid && !pid_is_dead(owner)) {
        return None;
    }
    d.recover_owner_pid = my_pid;
    Some(d.recovered_seg_id)
}

pub fn fc_dir_recover_advance(dirs: &mut [FcDirState], dir_hash: u64, seg_id: u32, next_seg_id: u32) {
    if let Some(id) = fc_dir_find(dirs, dir_hash) {
        let d = &mut dirs[id];
        if seg_id > d.recovered_seg_id {
            d.recovered_seg_id = seg_id;
        }
        if next_seg_id > d.next_seg_id {
            d.next_seg_id = next_seg_id;
        }
    }
}

pub fn fc_dir_recover_end(dirs: &mut [FcDirState], dir_hash: u64, my_pid: i32, finished: bool) {
    if let Some(id) = fc_dir_find(dirs, dir_hash) {
        let d = &mut dirs[id];
        if d.recover_owner_pid == my_pid {
            d.recover_owner_pid = 0;
        }
        if finished {
            d.ready = true;
        }
    }
}

pub fn fc_dir_active_seg(dirs: &[FcDirState], dir_hash: u64) -> u32 {
    fc_dir_find(dirs, dir_hash).map_or(0, |id| dirs[id].active_seg_id)
}

pub fn fc_dir_set_active_seg(dirs: &mut [FcDirState], dir_hash: u64, seg_id: u32, next_seg_id: u32) {
    if let Some(id) = fc_dir_find(dirs, dir_hash) {
        let d = &mut dirs[id];
        d.active_seg_id = seg_id;
        d.next_seg_id = d.next_seg_id.max(next_seg_id);
    }
}

pub fn fc_dir_next_seg(dirs: &mut [FcDirState], dir_hash: u64) -> u32 {
    let Some(id) = fc_dir_find(dirs, dir_hash) else { return 1 };
    let next = dirs[id].next_seg_id.max(1);
    dirs[id].next_seg_id = next.wrapping_add(1);
    next
}

fn shard_find(
    slots: &[FcSlotState],
    home: usize,
    dir_hash: u64,
    (hi, lo, idx): ChunkKey,
    match_evicting: bool,
) -> (Option<usize>, Option<usize>) {
    let n = slots.len();
    if n == 0 {
        return (None, None);
    }
    let mut first_free = None;
    for k in 0..n {
        let pos = (home + k) % n;
        let s = &slots[pos];
        if s.state == FC_STATE_EMPTY {
            if first_free.is_none() {
                first_free = Some(pos);
            }
            return (None, first_free);
        }
        if s.state == FC_STATE_TOMB {
            if first_free.is_none() {
                first_free = Some(pos);
            }
            continue;
        }
        if (s.state == FC_STATE_LIVE || (match_evicting && s.state == FC_STATE_EVICTING))
            && s.dir_hash == dir_hash
            && s.hash_hi == hi
            && s.hash_lo == lo
            && s.idx == idx
        {
            return (Some(pos), first_free);
        }
    }
    (None, first_free)
}

pub fn fc_route(dir_hash: u64, (hi, lo, idx): ChunkKey) -> (usize, usize) {
    let h = fc_key_hash(dir_hash, hi, lo, idx);
    let (sh, home) = fc_shard_and_home(h);
    (sh as usize, home as usize)
}

impl FcSlotState {
    fn evicted(&self) -> FcEvictOut {
        FcEvictOut {
            dir_id: self.dir_id,
            hash_hi: self.hash_hi,
            hash_lo: self.hash_lo,
            idx: self.idx,
            bytes: self.bytes,
            seg_id: self.seg_id,
        }
    }
}

impl FcShard {
    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    /// Takes a live chunk out of the counts. True when nobody pins it, so that its slot is free.
    fn give_up(&mut self, pos: usize) -> bool {
        let e = &mut self.slots[pos];
        self.bytes = self.bytes.saturating_sub(u64::from(e.bytes) + FC_TRAILER_LEN);
        self.entries = self.entries.saturating_sub(1);
        e.state = if e.refcount == 0 { FC_STATE_TOMB } else { FC_STATE_EVICTING };
        e.refcount == 0
    }

    fn evict(&mut self, pos: usize, evicted: &mut Vec<FcEvictOut>, max_evicted: usize) -> bool {
        let free = self.give_up(pos);
        if free && evicted.len() < max_evicted {
            evicted.push(self.slots[pos].evicted());
        }
        free
    }

    fn oldest(&self) -> Option<usize> {
        let live = self.slots.iter().enumerate().filter(|(_, s)| s.state == FC_STATE_LIVE);
        live.min_by_key(|(_, s)| s.tick).map(|(pos, _)| pos)
    }

    pub fn pin(&mut self, home: usize, dir_hash: u64, key: ChunkKey) -> Option<FcLoc> {
        let pos = shard_find(&self.slots, home, dir_hash, key, false).0?;
        let tick = self.tick();
        let e = &mut self.slots[pos];
        e.tick = tick;
        e.refcount = e.refcount.wrapping_add(1);
        Some(FcLoc { bytes: e.bytes, seg_id: e.seg_id, seg_off: e.seg_off, payload_crc: e.payload_crc })
    }

    /// The chunk itself, when it was evicted while pinned and this was the last pin.
    pub fn unpin(&mut self, home: usize, dir_hash: u64, key: ChunkKey) -> Option<FcEvictOut> {
        let pos = shard_find(&self.slots, home, dir_hash, key, true).0?;
        let e = &mut self.slots[pos];
        e.refcount = e.refcount.saturating_sub(1);
        (e.refcount == 0 && e.state == FC_STATE_EVICTING).then(|| {
            e.state = FC_STATE_TOMB;
            e.evicted()
        })
    }

    /// Adds a chunk, and returns the chunks that had to go for it.
    pub fn insert(
        &mut self,
        home: usize,
        dir_hash: u64,
        dir_id: u8,
        key: ChunkKey,
        loc: FcLoc,
        budget_bytes: u64,
        max_evicted: usize,
    ) -> Vec<FcEvictOut> {
        let mut evicted = Vec::new();
        let shard_budget = (u64::from(loc.bytes) + FC_TRAILER_LEN).max(budget_bytes / (FC_SHARDS as u64));

        let (pos, mut free_pos) = shard_find(&self.slots, home, dir_hash, key, false);
        if let Some(p) = pos {
            let tick = self.tick();
            let e = &mut self.slots[p];
            e.tick = tick;
            if loc.seg_id > 0 {
                e.seg_id = loc.seg_id;
                e.seg_off = loc.seg_off;
                e.payload_crc = loc.payload_crc;
            }
            return evicted;
        }

        if (free_pos.is_none() || self.entries as usize * 4 >= FC_SHARD_SLOTS * 3)
            && let Some(oldest) = self.oldest()
            && self.evict(oldest, &mut evicted, max_evicted)
        {
            free_pos = free_pos.or(Some(oldest));
        }

        if let Some(fp) = free_pos {
            let tick = self.tick();
            self.slots[fp] = FcSlotState {
                dir_hash,
                hash_hi: key.0,
                hash_lo: key.1,
                idx: key.2,
                bytes: loc.bytes,
                seg_id: loc.seg_id,
                seg_off: loc.seg_off,
                payload_crc: loc.payload_crc,
                tick,
                refcount: 0,
                state: FC_STATE_LIVE,
                dir_id,
            };
            self.entries = self.entries.wrapping_add(1);
            self.bytes = self.bytes.saturating_add(u64::from(loc.bytes) + FC_TRAILER_LEN);
        }

        while evicted.len() < max_evicted {
            let (used, old) = shard_dir_bytes_oldest(&self.slots, dir_hash);
            let Some(old_pos) = old else {
                break;
            };
            if used <= shard_budget || Some(old_pos) == free_pos {
                break;
            }
            self.evict(old_pos, &mut evicted, max_evicted);
        }
        evicted
    }

    /// True when nobody pins the chunk.
    pub fn remove(&mut self, home: usize, dir_hash: u64, key: ChunkKey) -> bool {
        let pos = shard_find(&self.slots, home, dir_hash, key, false).0;
        pos.is_none_or(|pos| self.give_up(pos))
    }

    pub fn remove_segment(&mut self, dir_hash: u64, seg_id: u32) {
        for pos in 0..FC_SHARD_SLOTS {
            let e = &self.slots[pos];
            if e.state == FC_STATE_LIVE && e.dir_hash == dir_hash && e.seg_id == seg_id {
                self.give_up(pos);
            }
        }
    }
}

fn shard_dir_bytes_oldest(slots: &[FcSlotState], dir_hash: u64) -> (u64, Option<usize>) {
    let mut total = 0u64;
    let mut min_t = u64::MAX;
    let mut oldest = None;
    for (i, s) in slots.iter().enumerate() {
        if s.state == FC_STATE_LIVE && s.dir_hash == dir_hash {
            total = total.saturating_add(u64::from(s.bytes) + FC_TRAILER_LEN);
            if s.tick < min_t {
                min_t = s.tick;
                oldest = Some(i);
            }
        }
    }
    (total, oldest)
}

// ---------------------------------------------------------------------------
// Curl HTTP header & retry policy helpers (`src/col/f2/tier/curl.c`)
// ---------------------------------------------------------------------------

pub(crate) const CURL_BACKOFF_FIRST_MS: i64 = 100;
pub(crate) const CURL_BACKOFF_MAX_MS: i64 = 5000;
pub(crate) const CURL_FLOOR_SECS: i64 = 60;
pub(crate) const CURL_FLOOR_BYTES_PER_SEC: u64 = 256 << 10;
pub(crate) const CURL_CLEANUP_SECS: i64 = 10;

/// Parsed effect of one HTTP response header line (`header_cb` in `curl.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CurlHeaderAction {
    None,
    HttpStatus(i64),
    ContentLength(u64),
    ContentRangeOk { start: u64, end: u64, total: u64 },
    ContentRangeBad,
    RetryAfterSecs(i64),
    Etag(String),
}

fn parse_ascii_i64_prefix(s: &str) -> i64 {
    let s = s.trim_start();
    let mut neg = false;
    let bytes = s.as_bytes();
    let mut i = 0;
    if i < bytes.len() && bytes[i] == b'-' {
        neg = true;
        i += 1;
    } else if i < bytes.len() && bytes[i] == b'+' {
        i += 1;
    }
    let mut val = 0i64;
    for &b in bytes[i..].iter().take_while(|b| b.is_ascii_digit()) {
        val = val.saturating_mul(10).saturating_add(i64::from(b - b'0'));
    }
    if neg { -val } else { val }
}

fn parse_ascii_u64_prefix(s: &str) -> u64 {
    let s = s.trim_start();
    let mut val = 0u64;
    for &b in s.as_bytes() {
        if !b.is_ascii_digit() {
            break;
        }
        val = val.saturating_mul(10).saturating_add(u64::from(b - b'0'));
    }
    val
}

pub fn curl_parse_header_line(line: &str, already_has_cr: bool, etag_cap: usize) -> CurlHeaderAction {
    if line.starts_with("HTTP/")
        && let Some(pos) = line.find(' ')
    {
        return CurlHeaderAction::HttpStatus(parse_ascii_i64_prefix(&line[pos..]));
    }
    let lower_prefix_len = line.len().min(16);
    let prefix = &line[..lower_prefix_len];
    if prefix.len() >= 15 && prefix[..15].eq_ignore_ascii_case("content-length:") {
        return CurlHeaderAction::ContentLength(parse_ascii_u64_prefix(&line[15..]));
    }
    if prefix.len() >= 14 && prefix[..14].eq_ignore_ascii_case("content-range:") {
        if already_has_cr {
            return CurlHeaderAction::ContentRangeBad;
        }
        return match parse_content_range_full(&line[14..]) {
            Some((start, end, total)) => CurlHeaderAction::ContentRangeOk { start, end, total },
            None => CurlHeaderAction::ContentRangeBad,
        };
    }
    if prefix.len() >= 12 && prefix[..12].eq_ignore_ascii_case("retry-after:") {
        let secs = parse_ascii_i64_prefix(&line[12..]).clamp(0, CURL_BACKOFF_MAX_MS / 1000);
        return CurlHeaderAction::RetryAfterSecs(secs);
    }
    if prefix.len() >= 5 && prefix[..5].eq_ignore_ascii_case("etag:") {
        let trimmed = line[5..].trim_start_matches([' ', '"']);
        let mut out = String::new();
        for ch in trimmed.chars() {
            if ch == '"' || ch == '\r' || ch == '\n' || out.len() + 1 >= etag_cap {
                break;
            }
            out.push(ch);
        }
        return CurlHeaderAction::Etag(out);
    }
    CurlHeaderAction::None
}

pub fn curl_timeout_secs(cleanup: bool, body_bytes: u64) -> i64 {
    if cleanup { CURL_CLEANUP_SECS } else { CURL_FLOOR_SECS + (body_bytes / CURL_FLOOR_BYTES_PER_SEC) as i64 }
}

pub fn curl_backoff_ms(attempt: i32, retry_after_s: i64) -> i64 {
    let shift = (attempt.saturating_sub(1)).clamp(0, 16) as u32;
    let exp = (CURL_BACKOFF_FIRST_MS << shift).min(CURL_BACKOFF_MAX_MS);
    let ra = retry_after_s.saturating_mul(1000).min(CURL_BACKOFF_MAX_MS);
    exp.max(ra)
}

pub fn curl_is_transient_status(status: i64) -> bool {
    u16::try_from(status).is_ok_and(retryable_http_status)
}

// ---------------------------------------------------------------------------
// Tier maintenance helpers (`src/col/f2/tier/maint.c`)
// ---------------------------------------------------------------------------

/// Input section descriptor for building `.siftpart` checksum ranges (`object_ranges`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SecRangeSpec {
    pub tag: u16,
    pub flags: u16,
    pub off: u64,
    pub len: u64,
}

const SIFT_SEC_FLAG_INLINE: u16 = 2;
const OBJECT_RANGE_BYTES: u64 = 1 << 16;

/// Builds sorted 64 KiB `RemoteRange` descriptors for all non-inline sections (`object_ranges`).
pub fn build_object_ranges(secs: &[SecRangeSpec]) -> Vec<RemoteRange> {
    let mut active: Vec<SecRangeSpec> =
        secs.iter().copied().filter(|s| (s.flags & SIFT_SEC_FLAG_INLINE) == 0 && s.len > 0).collect();
    sift_host::sort::sort_by_key(&mut active[..], |s| s.off);
    let mut ranges = Vec::new();
    for s in active {
        for at in (0..s.len).step_by(OBJECT_RANGE_BYTES as usize) {
            let len = OBJECT_RANGE_BYTES.min(s.len - at) as u32;
            ranges.push(RemoteRange {
                col: u32::from(s.tag),
                granule: (at / OBJECT_RANGE_BYTES) as u32,
                off: s.off + at,
                len,
                crc32c: 0,
            });
        }
    }
    ranges
}

/// Estimates backlog of untiered eligible parts across partitions (`tier_backlog_estimate`).
pub fn estimate_tier_backlog(entries: &[(bool, bool, i64, u32, u32)], cutoff: i64, ntiered: u64) -> u64 {
    let mut cand = 0u64;
    for &(has_col_delta, has_time, time_min, nparts, l0_count) in entries {
        if has_col_delta {
            continue;
        }
        if has_time && time_min >= cutoff {
            continue;
        }
        if nparts > l0_count {
            cand = cand.saturating_add(u64::from(nparts - l0_count));
        }
    }
    cand.saturating_sub(ntiered)
}

/// Strips local relation extents and `SIFT_PART_F21_WIDE` from an inline header page image
/// (`object_image` in `src/col/f2/tier/maint.c`).
pub fn strip_object_image_extents(image: &mut [u8], extents_off: usize, ninline_extents: usize, extent_size: usize) {
    let ext_bytes = ninline_extents.saturating_mul(extent_size);
    if extents_off.saturating_add(ext_bytes) <= image.len() {
        image[extents_off..extents_off + ext_bytes].fill(0);
    }
}
