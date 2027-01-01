//! Pure-Rust COW scope span dead-byte accounting, rewrite selection, and bucket hashing (`#![forbid(unsafe_code)]`).

pub const SIFT_SCOPE_COW_TARGET_PACKED: u64 = 6 << 20;
pub const SIFT_SCOPE_COW_PART_LIVE_DENOM: u64 = 2;
pub const SIFT_SCOPE_COW_DEAD_PCT: u64 = 25;

#[derive(Copy, Clone, Debug, Default)]
pub struct CowSpanMeta {
    pub tag: u16,
    pub len: u64,
    pub part_gen: u64,
    pub part_len: u32,
    pub part_slot: u32,
}

pub fn cow_dir_dead_bytes(spans: &[CowSpanMeta]) -> (u64, u64) {
    let n = spans.len();
    let mut part_len = vec![0u64; n];
    let (mut total, mut live_sum) = (0u64, 0u64);
    for s in spans {
        if s.part_gen != 0 {
            let plen = if s.part_len > 0 { u64::from(s.part_len) } else { s.len };
            let slot = s.part_slot as usize;
            if part_len[slot] == 0 {
                part_len[slot] = plen;
                total += plen;
            }
            live_sum += s.len;
        }
    }
    let dead = total.saturating_sub(live_sum);
    (dead, total)
}

pub fn cow_dir_select(spans: &[CowSpanMeta], write_out: Option<&mut [bool]>) -> bool {
    let n = spans.len();
    let mut live = vec![0u64; n];
    let mut part_len = vec![0u64; n];
    let (mut total_len, mut dead_len) = (0u64, 0u64);
    for s in spans {
        if s.part_gen != 0 {
            let slot = s.part_slot as usize;
            live[slot] += s.len;
            if part_len[slot] == 0 {
                part_len[slot] = if s.part_len > 0 { u64::from(s.part_len) } else { s.len };
            }
        } else {
            total_len += s.len;
        }
    }
    for i in 0..n {
        if part_len[i] == 0 {
            continue;
        }
        if live[i] < part_len[i] / SIFT_SCOPE_COW_PART_LIVE_DENOM {
            total_len += live[i];
        } else {
            total_len += part_len[i];
            if part_len[i] > live[i] {
                dead_len += part_len[i] - live[i];
            }
        }
    }
    let index_bloated = total_len > 0 && dead_len * 100 >= total_len * SIFT_SCOPE_COW_DEAD_PCT;
    let (mut sparse, mut write_opt) = (false, write_out);
    for (i, s) in spans.iter().enumerate() {
        let plen = if s.part_len > 0 { u64::from(s.part_len) } else { s.len };
        let slot = s.part_slot as usize;
        let moved = s.part_gen != 0
            && (live[slot] < plen / SIFT_SCOPE_COW_PART_LIVE_DENOM || (index_bloated && live[slot] < plen));
        sparse |= moved;
        if let Some(w) = write_opt.as_deref_mut() {
            w[i] = moved || s.part_gen == 0;
        }
    }
    sparse
}

#[inline]
pub const fn cow_batch_full(pending: u64, len: u64) -> bool {
    pending > 0 && (pending >= SIFT_SCOPE_COW_TARGET_PACKED || len > SIFT_SCOPE_COW_TARGET_PACKED - pending)
}

#[inline]
pub const fn cow_span_bucket(tag: u16, len: u64, crc: u32, mask: usize) -> usize {
    let mut h = ((tag as u64) << 32) | (crc as u64);
    h ^= len.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    (h as usize) & mask
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BorrowedEnd {
    pub end: u64,
    pub total: u64,
}
pub fn packed_offset(borrowed: &[BorrowedEnd], logical: u64) -> u64 {
    let past = borrowed.partition_point(|b| b.end <= logical);
    logical - borrowed[..past].last().map_or(0, |b| b.total)
}
