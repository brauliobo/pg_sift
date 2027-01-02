//! Multiply-fold mixers of the hash tables and group keys (`src/core/cpu.h`).

pub const SIFT_FIB64: u64 = 0x9E37_79B9_7F4A_7C15;
pub const SIFT_FOLD64: u64 = 0xD6E8_FEB8_6659_FD93;
pub const SIFT_FMIX64_A: u64 = 0xFF51_AFD7_ED55_8CCD;
pub const SIFT_FMIX64_B: u64 = 0xC4CE_B9FE_1A85_EC53;
pub const SIFT_XXP64_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
pub const SIFT_XXP64_3: u64 = 0x1656_67B1_9E37_79F9;
pub const SIFT_XXP64_5: u64 = 0x27D4_EB2F_1656_67C5;

/// `sift_fold64`: the next state of a hash that folds values one by one.
#[inline]
pub const fn fold64(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(SIFT_FOLD64)
}

/// MurmurHash3 64-bit finalizer (`sift_fmix64`).
#[inline]
pub const fn fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(SIFT_FMIX64_A);
    x ^= x >> 33;
    x = x.wrapping_mul(SIFT_FMIX64_B);
    x ^ (x >> 33)
}

/// MurmurHash3 32-bit finalizer.
#[inline]
pub const fn fmix32(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

/// SplitMix64 finalizer without the golden-ratio offset.
#[inline]
pub const fn splitmix64_mix(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// SplitMix64 output of state `x` (`sift_mix64`).
#[inline]
pub const fn splitmix64(x: u64) -> u64 {
    splitmix64_mix(x.wrapping_add(SIFT_FIB64))
}

/// Advances a SplitMix64 PRNG state and returns the next output.
#[inline]
pub const fn splitmix64_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(SIFT_FIB64);
    splitmix64_mix(*state)
}

/// 64-bit FNV-1a offset basis.
pub const FNV1A_64_INIT: u64 = 0xCBF2_9CE4_8422_2325;
/// 64-bit FNV-1a prime.
pub const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01B3;

/// Feeds `data` into a 64-bit FNV-1a hash state `h`.
#[inline]
pub fn fnv1a_64_update(mut h: u64, data: &[u8]) -> u64 {
    for &b in data {
        h = (h ^ u64::from(b)).wrapping_mul(FNV1A_64_PRIME);
    }
    h
}

/// 64-bit FNV-1a hash of `data`.
#[inline]
pub fn fnv1a_64(data: &[u8]) -> u64 {
    fnv1a_64_update(FNV1A_64_INIT, data)
}

/// Distinct-u64 mixer matching `sift_du64_mix` in `src/agg/accumulator.h`.
#[inline]
pub const fn du64_mix(mut x: u64) -> u64 {
    x ^= x >> 32;
    x = x.wrapping_mul(SIFT_FOLD64);
    x ^= x >> 32;
    x = x.wrapping_mul(SIFT_FOLD64);
    x ^ (x >> 32)
}

/// Distinct `(gid, val)` pair hash matching `sift_du64_pair_hash`.
#[inline]
pub const fn du64_pair_hash(val: u64, gid: u32) -> u64 {
    du64_mix(val ^ ((gid as u64).wrapping_add(1).wrapping_mul(SIFT_FIB64)))
}

/// Order-dependent combine of `v` into `h` with the golden-ratio offset.
#[inline]
pub const fn hash_combine64(h: u64, v: u64) -> u64 {
    h ^ v.wrapping_add(SIFT_FIB64).wrapping_add(h << 6).wrapping_add(h >> 2)
}

/// The bit of the heap block of a tuple id in a 64-bit bloom filter.
#[inline]
pub const fn tid_block_bit(tid: u64) -> u64 {
    1 << ((tid >> 16).wrapping_mul(SIFT_FIB64) >> 58)
}

const TERM_K1: u64 = 0x9E37_79B1_85EB_CA87;

#[inline]
const fn term_mix_lane(h: u64, w: u64) -> u64 {
    h.wrapping_add(w.wrapping_mul(SIFT_XXP64_2)).rotate_left(31).wrapping_mul(TERM_K1)
}

#[inline]
fn term_load_tail(p: &[u8]) -> u64 {
    let n = p.len();
    if n >= 4 {
        let lo = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
        let hi = u32::from_le_bytes([p[n - 4], p[n - 3], p[n - 2], p[n - 1]]);
        u64::from(lo) | (u64::from(hi) << (8 * (n - 4)))
    } else {
        u64::from(p[0]) | (u64::from(p[n / 2]) << (8 * (n / 2))) | (u64::from(p[n - 1]) << (8 * (n - 1)))
    }
}

/// Stable 64-bit term/chunk hash matching `sift_term_hash64` (`src/bm25/analyze/analyze.c`).
#[inline]
pub fn term_hash64(data: &[u8]) -> u64 {
    let mut h = SIFT_XXP64_5 ^ (data.len() as u64).wrapping_mul(TERM_K1);
    let chunks = data.chunks_exact(8);
    let rem = chunks.remainder();
    for c in chunks {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = term_mix_lane(h, w);
    }
    if !rem.is_empty() {
        h = term_mix_lane(h, term_load_tail(rem));
    }
    fmix64(h)
}

/// Stable 32-bit term/chunk hash (high 32 bits of [`term_hash64`]), matching `sift_term_hash`.
#[inline]
pub fn term_hash(data: &[u8]) -> u32 {
    (term_hash64(data) >> 32) as u32
}

/// Fast non-cryptographic word-folding hasher (`FxHash`).
#[derive(Clone, Debug, Default)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl core::hash::Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let w =
                u64::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]);
            self.add(w);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.add(u64::from(w));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let w = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.add(u64::from(w));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add(i as u64);
    }
}

/// [`core::hash::BuildHasherDefault`] specialization for [`FxHasher`].
pub type FxBuildHasher = core::hash::BuildHasherDefault<FxHasher>;
