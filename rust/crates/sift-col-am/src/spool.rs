//! Portable safe Rust state machine and layout math for `src/core/spool.c` and `src/core/stream.c`.

pub(crate) const SPOOL_FIRST_BYTES: usize = 4096;
pub(crate) const SPOOL_POOL_FIRST_BYTES: usize = 256;
pub const SPOOL_BLOCK_BYTES: usize = 8192;
pub(crate) const SPOOL_DATA_BYTES: usize = SPOOL_BLOCK_BYTES - core::mem::size_of::<usize>();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalWritePlan {
    pub to_mem: usize,
    pub grow_cap: usize,
    pub pool_delta: usize,
    pub dst_off: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharedWriteStep {
    pub need_alloc: bool,
    pub block_off: usize,
    pub chunk_len: usize,
    pub stop: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadPlan {
    pub ok: bool,
    pub buf_off: usize,
    pub buf_len: usize,
    pub arena_len: usize,
    pub file_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekAction {
    OutOfBounds,
    Noop,
    FileSeek(u64),
    RewindAndSkip(u64),
    Skip(u64),
}

#[inline]
pub const fn spool_arena_size(data_off: usize, budget: usize) -> usize {
    data_off + (budget / SPOOL_BLOCK_BYTES) * SPOOL_BLOCK_BYTES
}

#[inline]
pub const fn spool_arena_free(nblocks: usize, used: usize) -> usize {
    nblocks
        .saturating_mul(SPOOL_BLOCK_BYTES)
        .saturating_sub(used)
}

#[inline]
pub const fn spool_resident_bytes(mem: u64) -> usize {
    let db = SPOOL_DATA_BYTES as u64;
    if mem == 0 {
        return 0;
    }
    (((mem - 1) / db) + 1) as usize * SPOOL_BLOCK_BYTES
}

#[inline]
pub const fn spool_limit_resident_blocks(bytes: usize) -> usize {
    bytes / SPOOL_BLOCK_BYTES
}

#[inline]
pub(crate) const fn spool_limit(
    max: usize,
    cap: usize,
    has_pool: bool,
    pool_budget: usize,
    pool_used: usize,
) -> usize {
    if !has_pool {
        return max;
    }
    let avail = pool_budget.saturating_sub(pool_used);
    let lim = cap.saturating_add(avail);
    if lim < max { lim } else { max }
}

/// Computes local-buffer write plan (and optional buffer growth cap + pool delta).
pub fn plan_local_write(
    max: usize,
    cap: usize,
    has_pool: bool,
    pool_budget: usize,
    pool_used: usize,
    mem: u64,
    len: usize,
) -> LocalWritePlan {
    let limit = spool_limit(max, cap, has_pool, pool_budget, pool_used);
    let mem_sz = mem as usize;
    let n = if limit > mem_sz {
        len.min(limit - mem_sz)
    } else {
        0
    };
    if n == 0 {
        return LocalWritePlan::default();
    }
    let need = mem_sz.saturating_add(n);
    let mut grow_cap = 0usize;
    let mut pool_delta = 0usize;
    if need > cap {
        let base = cap.max(if has_pool {
            SPOOL_POOL_FIRST_BYTES
        } else {
            SPOOL_FIRST_BYTES
        });
        let c = if base >= need {
            base
        } else {
            base.saturating_mul(need.div_ceil(base).next_power_of_two())
        }
        .min(limit);
        grow_cap = c;
        if has_pool {
            pool_delta = c.saturating_sub(cap);
        }
    }
    LocalWritePlan {
        to_mem: n,
        grow_cap,
        pool_delta,
        dst_off: mem_sz,
    }
}

/// Computes one chunk step of `shared_write`.
pub const fn plan_shared_write_step(
    mem: u64,
    resident_blocks: usize,
    remaining: usize,
) -> SharedWriteStep {
    if remaining == 0 {
        return SharedWriteStep {
            need_alloc: false,
            block_off: 0,
            chunk_len: 0,
            stop: true,
        };
    }
    let db = SPOOL_DATA_BYTES;
    let off = (mem as usize) % db;
    let n = if remaining < db - off {
        remaining
    } else {
        db - off
    };
    if off == 0 {
        if ((mem as usize) / db) >= resident_blocks {
            return SharedWriteStep {
                need_alloc: false,
                block_off: 0,
                chunk_len: 0,
                stop: true,
            };
        }
        return SharedWriteStep {
            need_alloc: true,
            block_off: 0,
            chunk_len: n,
            stop: false,
        };
    }
    SharedWriteStep {
        need_alloc: false,
        block_off: off,
        chunk_len: n,
        stop: false,
    }
}

/// Validates and splits a spool read/skip of `len` bytes starting at `pos`.
pub const fn plan_spool_read(
    pos: u64,
    len: usize,
    ref_len: u64,
    ref_mem: u64,
    has_buf: bool,
) -> ReadPlan {
    let end = match pos.checked_add(len as u64) {
        Some(v) if v <= ref_len => v,
        _ => {
            return ReadPlan {
                ok: false,
                buf_off: 0,
                buf_len: 0,
                arena_len: 0,
                file_len: 0,
            };
        }
    };
    let _ = end;
    let mut cur = pos;
    let mut left = len;
    let mut buf_off = 0usize;
    let mut buf_len = 0usize;
    if has_buf && cur < ref_mem {
        let avail = (ref_mem - cur) as usize;
        let take = if left < avail { left } else { avail };
        buf_off = cur as usize;
        buf_len = take;
        cur += take as u64;
        left -= take;
    }
    let mut arena_len = 0usize;
    if !has_buf && left > 0 && cur < ref_mem {
        let avail = (ref_mem - cur) as usize;
        let take = if left < avail { left } else { avail };
        arena_len = take;
        left -= take;
    }
    ReadPlan {
        ok: true,
        buf_off,
        buf_len,
        arena_len,
        file_len: left,
    }
}

/// Validates and plans a spool seek to `pos`.
#[inline]
pub const fn plan_spool_seek(
    pos: u64,
    cur_pos: u64,
    ref_len: u64,
    ref_mem: u64,
    has_file: bool,
) -> SeekAction {
    if pos > ref_len {
        return SeekAction::OutOfBounds;
    }
    if pos == cur_pos {
        return SeekAction::Noop;
    }
    if has_file && pos >= ref_mem {
        return SeekAction::FileSeek(pos - ref_mem);
    }
    if pos < cur_pos {
        return SeekAction::RewindAndSkip(pos);
    }
    SeekAction::Skip(pos - cur_pos)
}

/// Computes stream alignment zero-pad bytes for one iteration of `sift_sw_align`.
/// Returns `(pad_bytes, fits_in_page)`.
#[inline]
pub const fn stream_align_step(
    used: usize,
    align: usize,
    page_payload: usize,
    data_offset: usize,
) -> (usize, bool) {
    let room = page_payload.saturating_sub(used);
    let pad = (data_offset.wrapping_add(used)).wrapping_neg() & (align - 1);
    if pad < room {
        (pad, true)
    } else {
        (room, false)
    }
}

/// Narrows `u64` entries to `u32` for `sift_sw_write_spool32`.
pub fn stream_narrow_u64_to_u32(src: &[u64], dst: &mut [u32]) {
    for (s, d) in src.iter().zip(dst.iter_mut()) {
        *d = *s as u32;
    }
}

pub(crate) const CPU_POPCNT: u32 = 0x0001;
pub(crate) const CPU_BMI2: u32 = 0x0002;
pub(crate) const CPU_AVX2: u32 = 0x0008;
pub(crate) const CPU_AVX512: u32 = 0x0010;
pub(crate) const CPU_AVX512_VPOPCNT: u32 = 0x0020;
pub(crate) const CPU_AVX512_VBMI2: u32 = 0x0040;
pub(crate) const CPU_NEON: u32 = 0x0080;
pub(crate) const CPU_AVX512_VBMI: u32 = 0x0100;

/// Returns `true` for AMD family 0x17 (Zen1/Zen2) where PDEP/PEXT are microcoded.
#[inline]
pub const fn cpu_pdep_is_slow(cpuid_eax: u32) -> bool {
    ((cpuid_eax >> 8) & 0xF) + ((cpuid_eax >> 20) & 0xFF) == 0x17
}

/// Computes `SiftSimdLevel` from detected CPU feature flags.
#[inline]
pub const fn cpu_level_from_flags(flags: u32, have_neon: bool) -> i32 {
    if have_neon {
        return ((flags & CPU_NEON) != 0) as i32;
    }
    let avx2 = CPU_AVX2 | CPU_BMI2 | CPU_POPCNT;
    let avx512 = avx2 | CPU_AVX512 | CPU_AVX512_VPOPCNT | CPU_AVX512_VBMI | CPU_AVX512_VBMI2;
    if (flags & avx512) == avx512 {
        2
    } else if (flags & avx2) == avx2 {
        1
    } else {
        0
    }
}

/// Parses a `sift.simd` level name (`None` = auto -> `top`).
pub fn cpu_parse_level(name: Option<&str>, have_neon: bool) -> i32 {
    let top = if have_neon { 1 } else { 2 };
    let Some(s) = name else {
        return top;
    };
    match s {
        "scalar" => 0,
        "auto" | "avx512" => top,
        "neon" => {
            if have_neon {
                1
            } else {
                top
            }
        }
        "avx2" => {
            if have_neon {
                top
            } else {
                1
            }
        }
        _ => -1,
    }
}
