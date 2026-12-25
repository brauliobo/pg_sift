//! Multiply-fold mixers of the hash tables and group keys (`src/core/hash.h`).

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

/// SplitMix64 output of state `x` (`sift_mix64`).
#[inline]
pub const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(SIFT_FIB64);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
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

const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ CRC32C_POLY;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Updates a raw (unfinalized, `0xFFFF_FFFF`-seeded) Castagnoli CRC-32C state over `data`.
#[inline]
pub const fn crc32c_update(mut state: u32, data: &[u8]) -> u32 {
    let mut i = 0;
    while i < data.len() {
        state = (state >> 8) ^ CRC32C_TABLE[((state as u8) ^ data[i]) as usize];
        i += 1;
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
