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
    h ^ v
        .wrapping_add(SIFT_FIB64)
        .wrapping_add(h << 6)
        .wrapping_add(h >> 2)
}

const CRC32C_POLY: u32 = 0x82F6_3B78;

const fn crc32c_step(c: u32) -> u32 {
    if (c & 1) != 0 {
        (c >> 1) ^ CRC32C_POLY
    } else {
        c >> 1
    }
}

const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    loop {
        if i == 256 {
            break;
        }
        let c = i as u32;
        let c = crc32c_step(crc32c_step(crc32c_step(crc32c_step(c))));
        table[i] = crc32c_step(crc32c_step(crc32c_step(crc32c_step(c))));
        i += 1;
    }
    table
};

/// Updates a raw (unfinalized, `0xFFFF_FFFF`-seeded) Castagnoli CRC-32C state over `data`.
#[inline]
pub const fn crc32c_update(mut state: u32, mut data: &[u8]) -> u32 {
    while let Some((&b, rest)) = data.split_first() {
        state = (state >> 8) ^ CRC32C_TABLE[((state as u8) ^ b) as usize];
        data = rest;
    }
    state
}

/// Continues a finalized Castagnoli CRC-32C checksum over `data`
/// (`crc32c_extend(0, data) == crc32c(data)`).
#[inline]
pub const fn crc32c_extend(crc: u32, data: &[u8]) -> u32 {
    !crc32c_update(!crc, data)
}

/// Computes PostgreSQL-compatible Castagnoli CRC-32C (`INIT_CRC32C`/`COMP_CRC32C`/`FIN_CRC32C`).
#[inline]
pub const fn crc32c(data: &[u8]) -> u32 {
    !crc32c_update(!0u32, data)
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
            let w = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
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
