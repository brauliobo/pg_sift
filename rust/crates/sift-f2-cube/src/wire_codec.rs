//! Pure-Rust scope cube wire flags, varint/zigzag codecs, and extrema top-2 packing helpers (`#![forbid(unsafe_code)]`).

pub use sift_abi::varint::put_varint as put_var;

#[derive(Debug)]
pub struct VarWriter<'a> {
    bytes: &'a mut [u8],
    pos: usize,
}

impl VarWriter<'_> {
    #[inline(always)]
    pub fn put(&mut self, v: u64) {
        if v < 128 {
            self.bytes[self.pos] = v as u8;
            self.pos += 1;
        } else {
            self.pos += sift_abi::varint::write_varint(&mut self.bytes[self.pos..], v);
        }
    }
}

pub trait DimWrite {
    fn put_vars(&mut self, max_values: usize, write: impl FnOnce(&mut VarWriter<'_>));
    fn put_dim_ext_counts(&mut self, counts: impl Iterator<Item = [u32; 2]> + Clone);
}

impl DimWrite for Vec<u8> {
    #[inline]
    fn put_vars(&mut self, max_values: usize, write: impl FnOnce(&mut VarWriter<'_>)) {
        let start = self.len();
        self.resize(start + max_values * sift_abi::varint::VARINT_MAX_BYTES, 0);
        let mut writer = VarWriter { bytes: &mut self[start..], pos: 0 };
        write(&mut writer);
        let end = start + writer.pos;
        self.truncate(end);
    }

    #[inline]
    fn put_dim_ext_counts(&mut self, counts: impl Iterator<Item = [u32; 2]> + Clone) {
        let start = self.len();
        let mut n = 0;
        counts.clone().enumerate().for_each(|(k, [lo, hi])| {
            if k % 4 == 0 {
                self.push(0);
            }
            let flags = u8::from(lo >= 2) | (u8::from(hi >= 2) << 1);
            self[start + k / 4] |= flags << (2 * (k % 4));
            n += usize::from(lo >= 2) + usize::from(hi >= 2);
        });
        if n > 0 {
            self.put_vars(n, |w| {
                counts.for_each(|[lo, hi]| {
                    if lo >= 2 {
                        w.put(u64::from(lo - 2));
                    }
                    if hi >= 2 {
                        w.put(u64::from(hi - 2));
                    }
                });
            });
        }
    }
}

pub const SIFT_EXT_WIRE_COUNTS: u8 = 1;
pub const SIFT_EXT_WIRE_TOP2: u8 = 2;
pub const SIFT_EXT_WIRE_TOP2_FULL: u8 = 4;
pub const SIFT_EXT_TOP2_MAX_CNT: u64 = 1;
pub const SIFT_EXT_TOP2_DELTA_MAX: u64 = 0x00FF_FFFF;

pub const SIFT_SCUBE_LZ4: u16 = 1 << 0;
pub const SIFT_SCUBE_HAS_DSETS: u16 = 1 << 1;
pub const SIFT_SCUBE_HAS_ROLLUP: u16 = 1 << 2;
pub const SIFT_SCUBE_MINMAX: u16 = 1 << 3;
pub const SIFT_SCUBE_SPARSE_DIM: u16 = 1 << 4;
pub const SIFT_SCUBE_DIM_BINS: u16 = 1 << 5;
pub const SIFT_SCUBE_NULL_LEAVES: u16 = 1 << 6;
pub const SIFT_SCUBE_COLUMNS: u16 = 1 << 7;
pub const SIFT_SCUBE_DSET_FRAME: u16 = 1 << 8;
pub const SIFT_SCUBE_EXTERNAL_DSETS: u16 = 1 << 9;
pub const SIFT_SCUBE_EXTERNAL_GROUPS: u16 = 1 << 10;
pub const SIFT_SCUBE_EXTREMA_COUNTS: u16 = 1 << 11;
pub const SIFT_SCUBE_FLOAT_BITS: u16 = 1 << 12;
pub const SIFT_SCUBE_COMPACT: u16 = 1 << 13;
pub const SIFT_SCUBE_EXTREMA_TOP2: u16 = 1 << 14;
pub const SIFT_SCUBE_KNOWN: u16 = SIFT_SCUBE_LZ4
    | SIFT_SCUBE_HAS_DSETS
    | SIFT_SCUBE_HAS_ROLLUP
    | SIFT_SCUBE_MINMAX
    | SIFT_SCUBE_SPARSE_DIM
    | SIFT_SCUBE_DIM_BINS
    | SIFT_SCUBE_NULL_LEAVES
    | SIFT_SCUBE_COLUMNS
    | SIFT_SCUBE_DSET_FRAME
    | SIFT_SCUBE_EXTERNAL_DSETS
    | SIFT_SCUBE_EXTERNAL_GROUPS
    | SIFT_SCUBE_FLOAT_BITS
    | SIFT_SCUBE_EXTREMA_COUNTS
    | SIFT_SCUBE_COMPACT
    | SIFT_SCUBE_EXTREMA_TOP2;
pub const SIFT_SCUBE_LZ4_MIN: usize = 256;

#[inline]
pub const fn wire_zig(v: i64) -> u64 {
    ((v as u64) << 1) ^ ((v >> 63) as u64)
}

#[inline]
pub const fn wire_unzig(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

#[inline]
pub const fn wire_zig128(v: i128) -> u128 {
    ((v as u128) << 1) ^ ((v >> 127) as u128)
}

#[inline]
pub const fn wire_unzig128(v: u128) -> i128 {
    ((v >> 1) as i128) ^ -((v & 1) as i128)
}

#[inline]
pub const fn varint_len(mut v: u64) -> u32 {
    let mut n = 1u32;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

#[inline]
pub fn put_u8(out: &mut Vec<u8>, v: u8) {
    out.push(v);
}

#[inline]
pub fn put_var128(out: &mut Vec<u8>, mut v: u128) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
pub const fn ext_wire_mode(flags: u16) -> u8 {
    (if (flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 { SIFT_EXT_WIRE_COUNTS } else { 0 })
        | (if (flags & SIFT_SCUBE_EXTREMA_TOP2) != 0 { SIFT_EXT_WIRE_TOP2 } else { 0 })
}

#[inline]
pub const fn ext_pack_cnt(p: u32) -> u8 {
    (p >> 24) as u8
}

#[inline]
pub const fn ext_pack_delta(p: u32) -> u32 {
    p & (SIFT_EXT_TOP2_DELTA_MAX as u32)
}

#[inline]
pub const fn ext_pack_make(delta: u32, cnt: u8) -> u32 {
    if cnt == 0 || delta == 0 || delta > (SIFT_EXT_TOP2_DELTA_MAX as u32) { 0 } else { ((cnt as u32) << 24) | delta }
}

#[inline]
pub const fn ext_want_top2_bound(cnt: u64, cnt2: u64) -> bool {
    cnt > 0 && cnt <= SIFT_EXT_TOP2_MAX_CNT && cnt2 > 0
}

pub fn encode_time_compact(out: &mut Vec<u8>, has_time: bool, time_min: i64, time_max: i64, usecs_per_day: i64) {
    if !has_time {
        put_u8(out, 0);
        return;
    }
    if time_min % usecs_per_day == 0 && time_max % usecs_per_day == 0 && time_max >= time_min {
        let d0 = time_min / usecs_per_day;
        let d1 = time_max / usecs_per_day;
        put_u8(out, 1);
        put_var(out, wire_zig(d0));
        put_var(out, (d1 - d0) as u64);
        return;
    }
    put_u8(out, 2);
    out.extend_from_slice(&time_min.to_ne_bytes());
    out.extend_from_slice(&time_max.to_ne_bytes());
}

pub fn encode_time_counts(
    out: &mut Vec<u8>,
    has_time: bool,
    time_nn: u64,
    time_min: i64,
    time_max: i64,
    time_min_cnt: u64,
    time_max_cnt: u64,
) {
    if !has_time {
        return;
    }
    put_var(out, time_nn);
    if time_min != time_max {
        let tm = u8::from(time_min_cnt >= 2) | (u8::from(time_max_cnt >= 2) << 1);
        put_u8(out, tm);
        if (tm & 1) != 0 {
            put_var(out, time_min_cnt - 2);
        }
        if (tm & 2) != 0 {
            put_var(out, time_max_cnt - 2);
        }
    }
}
