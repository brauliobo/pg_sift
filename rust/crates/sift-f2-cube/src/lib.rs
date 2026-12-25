#![forbid(unsafe_code)]

//! Format 2.5 Scope Summary Cube Engine (`sift-f2-cube`):
//!
//! - [`shape`]: `SiftScopeShape`, 128-measure `SiftMeasMask` accumulators,
//!   exact extrema multiplicity & top-2 runner-ups, and calendar bucketing.
//! - [`wire`]: `SiftScopeCubeAcc` / `SiftScopeCubeHeader` (standard + compact),
//!   section directory & `SCM6` trailer codecs with byte-identical `<= 32` wire
//!   encoding and 128-measure varint extension.
//! - [`map_meas`]: `SEC_SCOPE_MAP_MEAS` (`0x040A`) and `SEC_SCOPE_BASE_BINS`
//!   (`0x0411`, `pad == 0` for `< 32` measures, `pad == 2` for `>= 32`).
//! - [`dayblock`]: `SiftScopeDayTable`, `dayblock_widen`, `dayblock_sparse`,
//!   and month / multi-month key-packed DayBlocks.
//! - [`ring_io`]: Compile-time-safe `TopKSection::{Flat, KeyBlocked(TopKBlocks)}`
//!   where `TopKBlocks` intentionally does NOT implement `ByteSection`, preventing
//!   cross-fence `SecCursor` / `topk_append_blocks` reads (`rc18-2` / `820e929caa`).
//! - [`opt_stream`]: Unified `OptStream` v1 (`SDS1`/`SLG1`) + Format 2.5 v2
//!   (`SOD2`, `SEC_SCOPE_OPT_DIR`, 64 KiB sub-chunks, 4-slot LRU cache, `< 50%`
//!   dirty-key writer seeding matching `7db70655d5`).
//! - [`list_cube`]: Format 2.5 `SEC_SCOPE_LIST_CUBE` (`0x0425`, `SLC1` v1)
//!   builder, dictionary reader, and multi-source merger.
//! - [`ent_month`]: `SEC_SCOPE_ENTITY_MONTH` (`0x040F`, `EMN2`) with legacy &
//!   wide (`day_mask_len == 255`) day masks, 128-measure `SiftMeasMask` in
//!   hash-partitioned spill rows (`8cb9107053`), and dynamic `nmeas` `EmCursor`
//!   merge (`327dc1106d`).
//! - [`pool`]: RAII `BudgetPermit` tokens over `SharedPoolBudget`, `ScopePool`
//!   with 32 KiB pressure spill clamp (`8c114ffdc8`) & prefix drop before spill
//!   allocation (`319ff789df`).
//! - [`builder`] & [`assemble`]: Run-cut builder enabled during incremental
//!   refresh with `part_gen`-scoped L1 coalescing (`8c7cdfadf9`) and scope
//!   summary object assembly / refresh patching.

pub mod absorbed_alg;
pub mod assemble;
pub mod builder;
mod cube_acc;
pub mod dayblock;
mod dayblock_sparse;
pub mod ent_month;
mod ent_month_day;
mod extrema_wire;
pub mod heap_alg;
pub mod list_cube;
pub mod map_meas;
pub mod native_v3;
pub mod opt_frames;
pub mod opt_stream;
pub mod pairmap;
pub mod pool;
pub mod read_mask;
pub mod ring_io;
pub mod shape;
pub mod wire;
mod wire_cur;

pub use sift_f2_wire::meas_mask::{SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_MEAS_WORDS, SiftMeasMask};

pub(crate) mod le {
    pub(crate) use sift_abi::bytes::{i32_at, i64_at, u16_at, u32_at, u64_at};

    #[inline]
    pub(crate) fn f64_at(buf: &[u8], off: usize) -> f64 {
        f64::from_bits(u64_at(buf, off))
    }

    #[inline]
    pub(crate) fn check_len<'a>(
        bytes: &'a [u8],
        min: usize,
        what: &str,
    ) -> Result<&'a [u8], sift_host::SiftError> {
        bytes
            .get(..min)
            .ok_or_else(|| sift_host::SiftError::corrupt_data(format!("truncated {what}")))
    }
}

pub(crate) mod lz4 {
    use sift_host::{Host, SiftError};

    /// Attempts LZ4 compression via `host`; returns `Some(comp)` only if strictly smaller.
    pub(crate) fn try_compress(host: &dyn Host, src: &[u8]) -> Option<Vec<u8>> {
        if src.is_empty() {
            return None;
        }
        let bound = src.len() + (src.len() / 255) + 16;
        let mut dst = vec![0u8; bound];
        let clen = host.lz4_compress(src, &mut dst).ok()?;
        if clen > 0 && clen < src.len() {
            dst.truncate(clen);
            Some(dst)
        } else {
            None
        }
    }

    /// Decompresses `src` into exact-sized `dst`, enforcing the LZ4 255:1 expansion bound.
    pub(crate) fn decompress_exact(
        host: &dyn Host,
        src: &[u8],
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        if src.is_empty() || (dst.len() as u64) > (src.len() as u64).saturating_mul(255) {
            return Err(SiftError::CorruptData {
                msg: "LZ4 block violates 255:1 expansion bound".to_owned(),
                detail: String::new(),
            });
        }
        host.lz4_decompress(src, dst)
    }
}
