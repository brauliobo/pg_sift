//! Safe Rust state machine for the 32-shard DSM shared-memory FileCache index
//! (`src/col/f2/tier/filecache.c`) and curl/policy/maint helpers.

use crate::cache::{fc_key_hash, fc_shard_and_home};
use crate::s3::{parse_content_range_full, retryable_http_status};
use crate::wire::RemoteRange;

pub(crate) const FC_SHARDS: usize = 32;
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

/// Safe Rust mirror of `FcSlot` (excluding PG atomic wrapper; caller holds shard `LWLock`).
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

/// Safe Rust mirror of `FcDirEntry`.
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

pub(crate) fn fc_dir_find(dirs: &[FcDirState], dir_hash: u64) -> Option<usize> {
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

pub fn fc_dir_ready_op(dirs: &mut [FcDirState], dir_hash: u64, publish: bool) -> bool {
    let Some(id) = fc_dir_find(dirs, dir_hash) else {
        return false;
    };
    if publish {
        dirs[id].ready = true;
        dirs[id].recover_owner_pid = 0;
    }
    dirs[id].ready
}

pub fn fc_dir_recover_begin_op(
    dirs: &mut [FcDirState],
    dir_hash: u64,
    my_pid: i32,
    mut pid_is_dead: impl FnMut(i32) -> bool,
) -> (bool, u32) {
    let Some(id) = fc_dir_find(dirs, dir_hash) else {
        return (false, 0);
    };
    let d = &mut dirs[id];
    if d.ready {
        return (false, 0);
    }
    if d.recover_owner_pid == 0 || d.recover_owner_pid == my_pid || pid_is_dead(d.recover_owner_pid)
    {
        d.recover_owner_pid = my_pid;
        (true, d.recovered_seg_id)
    } else {
        (false, 0)
    }
}

pub fn fc_dir_recover_advance_op(
    dirs: &mut [FcDirState],
    dir_hash: u64,
    seg_id: u32,
    next_seg_id: u32,
) {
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

pub fn fc_dir_recover_end_op(dirs: &mut [FcDirState], dir_hash: u64, my_pid: i32, finished: bool) {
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

pub fn fc_dir_seg_op(
    dirs: &mut [FcDirState],
    dir_hash: u64,
    op: i32,
    seg_id: u32,
    next_seg_id: u32,
) -> u32 {
    let Some(id) = fc_dir_find(dirs, dir_hash) else {
        return if op == 2 { 1 } else { 0 };
    };
    let d = &mut dirs[id];
    match op {
        0 => d.active_seg_id,
        1 => {
            d.active_seg_id = seg_id;
            if next_seg_id > d.next_seg_id {
                d.next_seg_id = next_seg_id;
            }
            seg_id
        }
        _ => {
            if d.next_seg_id == 0 {
                d.next_seg_id = 1;
            }
            let out = d.next_seg_id;
            d.next_seg_id = d.next_seg_id.wrapping_add(1);
            out
        }
    }
}

fn shard_find(
    slots: &[FcSlotState],
    home: usize,
    dir_hash: u64,
    hi: u64,
    lo: u64,
    idx: u32,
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

pub fn fc_route(dir_hash: u64, hi: u64, lo: u64, idx: u32) -> (usize, usize) {
    let h = fc_key_hash(dir_hash, hi, lo, idx);
    let (sh, home) = fc_shard_and_home(h);
    (sh as usize, home as usize)
}

pub fn fc_shard_pin_loc(
    slots: &mut [FcSlotState],
    clock: &mut u64,
    home: usize,
    dir_hash: u64,
    hi: u64,
    lo: u64,
    idx: u32,
) -> Option<FcLoc> {
    let (pos, _) = shard_find(slots, home, dir_hash, hi, lo, idx, false);
    let pos = pos?;
    let e = &mut slots[pos];
    *clock = clock.wrapping_add(1);
    e.tick = *clock;
    e.refcount = e.refcount.wrapping_add(1);
    Some(FcLoc {
        bytes: e.bytes,
        seg_id: e.seg_id,
        seg_off: e.seg_off,
        payload_crc: e.payload_crc,
    })
}

pub fn fc_shard_unpin(
    slots: &mut [FcSlotState],
    home: usize,
    dir_hash: u64,
    hi: u64,
    lo: u64,
    idx: u32,
) -> Option<FcEvictOut> {
    let (pos, _) = shard_find(slots, home, dir_hash, hi, lo, idx, true);
    let pos = pos?;
    let e = &mut slots[pos];
    let prev = e.refcount;
    if prev > 0 {
        e.refcount = prev - 1;
    }
    if prev <= 1 && e.state == FC_STATE_EVICTING {
        let out = FcEvictOut {
            dir_id: e.dir_id,
            hash_hi: e.hash_hi,
            hash_lo: e.hash_lo,
            idx: e.idx,
            bytes: e.bytes,
            seg_id: e.seg_id,
        };
        e.state = FC_STATE_TOMB;
        return Some(out);
    }
    None
}

fn evict_slot(
    slots: &mut [FcSlotState],
    total_entries: &mut u32,
    total_bytes: &mut u64,
    cache_gen_delta: &mut u64,
    vic: usize,
    evicted: &mut Vec<FcEvictOut>,
    max_evicted: usize,
) -> bool {
    let e = &mut slots[vic];
    *cache_gen_delta = cache_gen_delta.wrapping_add(1);
    *total_bytes = total_bytes.saturating_sub(u64::from(e.bytes) + FC_TRAILER_LEN);
    *total_entries = total_entries.saturating_sub(1);
    if e.refcount == 0 {
        if evicted.len() < max_evicted {
            evicted.push(FcEvictOut {
                dir_id: e.dir_id,
                hash_hi: e.hash_hi,
                hash_lo: e.hash_lo,
                idx: e.idx,
                bytes: e.bytes,
                seg_id: e.seg_id,
            });
        }
        e.state = FC_STATE_TOMB;
        return true;
    }
    e.state = FC_STATE_EVICTING;
    false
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

#[derive(Debug)]
pub struct FcShardInsertLocArgs<'a0, 'a1, 'a2, 'a3> {
    pub slots: &'a0 mut [FcSlotState],
    pub clock: &'a1 mut u64,
    pub total_entries: &'a2 mut u32,
    pub total_bytes: &'a3 mut u64,
    pub home: usize,
    pub dir_hash: u64,
    pub dir_id: u8,
    pub hi: u64,
    pub lo: u64,
    pub idx: u32,
    pub loc: FcLoc,
    pub budget_bytes: u64,
    pub max_evicted: usize,
}
pub fn fc_shard_insert_loc(
    FcShardInsertLocArgs {
        slots,
        clock,
        total_entries,
        total_bytes,
        home,
        dir_hash,
        dir_id,
        hi,
        lo,
        idx,
        loc,
        budget_bytes,
        max_evicted,
    }: FcShardInsertLocArgs<'_, '_, '_, '_>,
) -> (Vec<FcEvictOut>, u64) {
    let mut evicted = Vec::new();
    let mut gen_delta = 0u64;
    let shard_budget =
        (u64::from(loc.bytes) + FC_TRAILER_LEN).max(budget_bytes / (FC_SHARDS as u64));

    let (pos, mut free_pos) = shard_find(slots, home, dir_hash, hi, lo, idx, false);
    if let Some(p) = pos {
        let e = &mut slots[p];
        *clock = clock.wrapping_add(1);
        e.tick = *clock;
        if loc.seg_id > 0 {
            e.seg_id = loc.seg_id;
            e.seg_off = loc.seg_off;
            e.payload_crc = loc.payload_crc;
        }
        return (evicted, gen_delta);
    }

    if free_pos.is_none() || usize::try_from(*total_entries).unwrap_or(0) * 4 >= slots.len() * 3 {
        let mut min_t = u64::MAX;
        let mut vic = None;
        for (i, s) in slots.iter().enumerate() {
            if s.state == FC_STATE_LIVE && s.tick < min_t {
                min_t = s.tick;
                vic = Some(i);
            }
        }
        if let Some(v) = vic
            && evict_slot(
                slots,
                total_entries,
                total_bytes,
                &mut gen_delta,
                v,
                &mut evicted,
                max_evicted,
            )
            && free_pos.is_none()
        {
            free_pos = Some(v);
        }
    }

    if let Some(fp) = free_pos {
        *clock = clock.wrapping_add(1);
        slots[fp] = FcSlotState {
            dir_hash,
            hash_hi: hi,
            hash_lo: lo,
            idx,
            bytes: loc.bytes,
            seg_id: loc.seg_id,
            seg_off: loc.seg_off,
            payload_crc: loc.payload_crc,
            tick: *clock,
            refcount: 0,
            state: FC_STATE_LIVE,
            dir_id,
        };
        *total_entries = total_entries.wrapping_add(1);
        *total_bytes = total_bytes.saturating_add(u64::from(loc.bytes) + FC_TRAILER_LEN);
        gen_delta = gen_delta.wrapping_add(1);
    }

    while evicted.len() < max_evicted {
        let (used, old) = shard_dir_bytes_oldest(slots, dir_hash);
        let Some(old_pos) = old else {
            break;
        };
        if used <= shard_budget || Some(old_pos) == free_pos {
            break;
        }
        let _ = evict_slot(
            slots,
            total_entries,
            total_bytes,
            &mut gen_delta,
            old_pos,
            &mut evicted,
            max_evicted,
        );
    }
    (evicted, gen_delta)
}

#[derive(Debug)]
pub struct FcShardRemoveArgs<'a0, 'a1, 'a2> {
    pub slots: &'a0 mut [FcSlotState],
    pub total_entries: &'a1 mut u32,
    pub total_bytes: &'a2 mut u64,
    pub home: usize,
    pub dir_hash: u64,
    pub hi: u64,
    pub lo: u64,
    pub idx: u32,
}
pub fn fc_shard_remove(
    FcShardRemoveArgs {
        slots,
        total_entries,
        total_bytes,
        home,
        dir_hash,
        hi,
        lo,
        idx,
    }: FcShardRemoveArgs<'_, '_, '_>,
) -> (bool, u64) {
    let (pos, _) = shard_find(slots, home, dir_hash, hi, lo, idx, false);
    let Some(p) = pos else {
        return (true, 0);
    };
    let e = &mut slots[p];
    *total_bytes = total_bytes.saturating_sub(u64::from(e.bytes) + FC_TRAILER_LEN);
    *total_entries = total_entries.saturating_sub(1);
    if e.refcount == 0 {
        e.state = FC_STATE_TOMB;
        (true, 1)
    } else {
        e.state = FC_STATE_EVICTING;
        (false, 1)
    }
}

pub fn fc_shard_remove_seg(
    slots: &mut [FcSlotState],
    total_entries: &mut u32,
    total_bytes: &mut u64,
    dir_hash: u64,
    seg_id: u32,
) -> u64 {
    let mut gen_delta = 0u64;
    for e in slots.iter_mut() {
        if e.state == FC_STATE_LIVE && e.dir_hash == dir_hash && e.seg_id == seg_id {
            gen_delta = gen_delta.wrapping_add(1);
            *total_bytes = total_bytes.saturating_sub(u64::from(e.bytes) + FC_TRAILER_LEN);
            *total_entries = total_entries.saturating_sub(1);
            e.state = if e.refcount == 0 {
                FC_STATE_TOMB
            } else {
                FC_STATE_EVICTING
            };
        }
    }
    gen_delta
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
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        val = val
            .saturating_mul(10)
            .saturating_add(i64::from(bytes[i] - b'0'));
        i += 1;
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

pub fn curl_parse_header_line(
    line: &str,
    already_has_cr: bool,
    etag_cap: usize,
) -> CurlHeaderAction {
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
    if cleanup {
        CURL_CLEANUP_SECS
    } else {
        CURL_FLOOR_SECS + (body_bytes / CURL_FLOOR_BYTES_PER_SEC) as i64
    }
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
    let mut active: Vec<SecRangeSpec> = secs
        .iter()
        .copied()
        .filter(|s| (s.flags & SIFT_SEC_FLAG_INLINE) == 0 && s.len > 0)
        .collect();
    sift_host::sort::sort_by_key(&mut active[..], |s| s.off);
    let mut ranges = Vec::new();
    for s in active {
        let mut at = 0u64;
        while at < s.len {
            let len = OBJECT_RANGE_BYTES.min(s.len - at) as u32;
            ranges.push(RemoteRange {
                col: u32::from(s.tag),
                granule: (at / OBJECT_RANGE_BYTES) as u32,
                off: s.off + at,
                len,
                crc32c: 0,
            });
            at += OBJECT_RANGE_BYTES;
        }
    }
    ranges
}

/// Estimates backlog of untiered eligible parts across partitions (`tier_backlog_estimate`).
pub fn estimate_tier_backlog(
    entries: &[(bool, bool, i64, u32, u32)],
    cutoff: i64,
    ntiered: u64,
) -> u64 {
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
pub fn strip_object_image_extents(
    image: &mut [u8],
    extents_off: usize,
    ninline_extents: usize,
    extent_size: usize,
) {
    let ext_bytes = ninline_extents.saturating_mul(extent_size);
    if extents_off.saturating_add(ext_bytes) <= image.len() {
        image[extents_off..extents_off + ext_bytes].fill(0);
    }
}
