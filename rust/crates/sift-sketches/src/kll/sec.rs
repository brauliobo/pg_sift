//! `SEC_KLL` (`KLS1`) section builder, validator, and binary-search reader.

use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_host::SiftError;

use super::{
    KLL_SEC_ENTRY_LEN, KLL_SEC_HDR_LEN, KLL_SEC_MAGIC, KLL_SEC_MAX_ENTRIES, KLL_SEC_VERSION, Kll,
    align8, corrupt, crc32c_with_hole, invalid_param,
};

/// Input descriptor for [`sec_build`].
#[derive(Copy, Clone, Debug)]
pub struct KllSecInput<'a> {
    pub col: u16,
    pub granule: u32,
    pub sketch: &'a Kll,
}

/// Lookup result returned by [`sec_find`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct KllSecEntry<'a> {
    pub blob: &'a [u8],
    pub n: u64,
}

/// Builds a `SEC_KLL` (`KLS1`) section from entries sorted strictly ascending by `(col, granule)`
/// (exact parity with `sift_kll_sec_build`).
pub fn sec_build(entries: &[KllSecInput<'_>]) -> Result<Vec<u8>, SiftError> {
    let n = entries.len();
    if n == 0 || n > KLL_SEC_MAX_ENTRIES {
        return Err(invalid_param(
            "SEC_KLL entry count must be between 1 and 4096",
        ));
    }
    let mut prev_key: Option<u64> = None;
    let dir_len = KLL_SEC_HDR_LEN + n * KLL_SEC_ENTRY_LEN;
    let mut total = dir_len;
    for entry in entries {
        let key = (u64::from(entry.col) << 32) | u64::from(entry.granule);
        if let Some(prev) = prev_key
            && key <= prev
        {
            return Err(invalid_param(
                "SEC_KLL entries must be strictly ascending by (col, granule)",
            ));
        }
        prev_key = Some(key);
        total = total
            .checked_add(align8(entry.sketch.wire_size()))
            .ok_or_else(|| invalid_param("SEC_KLL total size overflow"))?;
    }
    let total_u32 =
        u32::try_from(total).map_err(|_| invalid_param("SEC_KLL total size exceeds u32::MAX"))?;

    let mut sec = vec![0u8; total];
    sec[0..4].copy_from_slice(&KLL_SEC_MAGIC.to_le_bytes());
    sec[4..6].copy_from_slice(&KLL_SEC_VERSION.to_le_bytes());
    sec[6..8].copy_from_slice(&(n as u16).to_le_bytes());
    sec[8..12].copy_from_slice(&total_u32.to_le_bytes());

    let mut pos = dir_len;
    for (i, entry) in entries.iter().enumerate() {
        let bl = entry.sketch.encode_into(&mut sec[pos..])?;
        let ent_off = KLL_SEC_HDR_LEN + i * KLL_SEC_ENTRY_LEN;
        sec[ent_off..ent_off + 2].copy_from_slice(&entry.col.to_le_bytes());
        // [ent_off + 2 .. ent_off + 4] stays 0
        sec[ent_off + 4..ent_off + 8].copy_from_slice(&entry.granule.to_le_bytes());
        sec[ent_off + 8..ent_off + 12].copy_from_slice(&(pos as u32).to_le_bytes());
        sec[ent_off + 12..ent_off + 16].copy_from_slice(&(bl as u32).to_le_bytes());
        sec[ent_off + 16..ent_off + 24].copy_from_slice(&entry.sketch.count().to_le_bytes());
        pos += align8(bl);
    }

    let crc = crc32c_with_hole(&sec[..dir_len], KLL_SEC_HDR_LEN, 12);
    sec[12..16].copy_from_slice(&crc.to_le_bytes());
    Ok(sec)
}

/// Strictly validates a `SEC_KLL` (`KLS1`) section (exact parity with `sift_kll_sec_check`).
pub fn sec_check(sec: &[u8]) -> Result<(), SiftError> {
    if sec.len() < KLL_SEC_HDR_LEN {
        return Err(corrupt("SEC_KLL shorter than 16-byte header"));
    }
    let magic = u32_at(sec, 0);
    let version = u16_at(sec, 4);
    let ne = usize::from(u16_at(sec, 6));
    let total_len = u32_at(sec, 8) as usize;
    let stored_crc = u32_at(sec, 12);

    if magic != KLL_SEC_MAGIC || version != KLL_SEC_VERSION || total_len != sec.len() {
        return Err(corrupt("SEC_KLL header magic, version, or length mismatch"));
    }
    if ne == 0 || ne > KLL_SEC_MAX_ENTRIES {
        return Err(corrupt("SEC_KLL entry count out of range"));
    }
    let dir = KLL_SEC_HDR_LEN + ne * KLL_SEC_ENTRY_LEN;
    if sec.len() < dir {
        return Err(corrupt("SEC_KLL truncated inside directory"));
    }
    if stored_crc != crc32c_with_hole(&sec[..dir], KLL_SEC_HDR_LEN, 12) {
        return Err(corrupt("SEC_KLL header/directory CRC32C mismatch"));
    }

    let mut expect = dir;
    let mut prev_key: Option<u64> = None;
    for i in 0..ne {
        let e_off = KLL_SEC_HDR_LEN + i * KLL_SEC_ENTRY_LEN;
        let col = u16_at(sec, e_off);
        let pad = u16_at(sec, e_off + 2);
        let granule = u32_at(sec, e_off + 4);
        let off = u32_at(sec, e_off + 8) as usize;
        let bl = u32_at(sec, e_off + 12) as usize;
        let entry_n = u64_at(sec, e_off + 16);

        let key = (u64::from(col) << 32) | u64::from(granule);
        if let Some(prev) = prev_key
            && key <= prev
        {
            return Err(corrupt("SEC_KLL directory entries not strictly ascending"));
        }
        prev_key = Some(key);

        if pad != 0 || off != expect || off > sec.len() || bl > sec.len() - off {
            return Err(corrupt("SEC_KLL directory entry offset/length invalid"));
        }
        let blob = &sec[off..off + bl];
        Kll::check_blob(blob)?;
        let blob_n = u64_at(blob, 8);
        if blob_n != entry_n {
            return Err(corrupt("SEC_KLL entry count n disagrees with KLL1 payload"));
        }
        let padded_end = off + align8(bl);
        if padded_end > sec.len() {
            return Err(corrupt("SEC_KLL payload padding extends past section end"));
        }
        if sec[off + bl..padded_end].iter().any(|&b| b != 0) {
            return Err(corrupt("SEC_KLL payload alignment padding must be zero"));
        }
        expect = padded_end;
    }

    if expect != sec.len() {
        return Err(corrupt("SEC_KLL has trailing unreferenced bytes"));
    }
    Ok(())
}

/// Binary-searches a `SEC_KLL` section for `(col, granule)` (exact parity with `sift_kll_sec_find`,
/// with safe bounds checks).
pub fn sec_find(sec: &[u8], col: u16, granule: u32) -> Result<Option<KllSecEntry<'_>>, SiftError> {
    if sec.len() < KLL_SEC_HDR_LEN {
        return Err(corrupt("SEC_KLL shorter than 16-byte header"));
    }
    let ne = usize::from(u16_at(sec, 6));
    let dir = KLL_SEC_HDR_LEN + ne * KLL_SEC_ENTRY_LEN;
    if ne > KLL_SEC_MAX_ENTRIES || sec.len() < dir {
        return Err(corrupt("SEC_KLL directory out of bounds"));
    }
    let want = (u64::from(col) << 32) | u64::from(granule);
    let mut lo = 0usize;
    let mut hi = ne;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let e_off = KLL_SEC_HDR_LEN + mid * KLL_SEC_ENTRY_LEN;
        let e_col = u16_at(sec, e_off);
        let e_gran = u32_at(sec, e_off + 4);
        let key = (u64::from(e_col) << 32) | u64::from(e_gran);
        if key == want {
            let off = u32_at(sec, e_off + 8) as usize;
            let bl = u32_at(sec, e_off + 12) as usize;
            let n = u64_at(sec, e_off + 16);
            if off > sec.len() || bl > sec.len() - off {
                return Err(corrupt("SEC_KLL matched entry slice out of bounds"));
            }
            return Ok(Some(KllSecEntry {
                blob: &sec[off..off + bl],
                n,
            }));
        }
        if key < want {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(None)
}
