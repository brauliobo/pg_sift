//! Range-reading abstraction and shared binary helpers for `SLC1`, `SLPF`,
//! and `SLCD` list-cube sections.

use sift_host::{Host, SiftError};

use crate::le;
use crate::list_cube::{SIFT_SLC_KEY_LZ4, SLC_KEY_ENTRY_SIZE, SiftScopeListCubeKeyEntry};
use crate::lz4;

/// Random-access byte source for `SLC1` / `SLPF` / `SLCD` list-cube sections.
pub trait SlcRangeSource {
    fn len(&self) -> u64;

    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;
}

impl SlcRangeSource for &[u8] {
    #[inline]
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }

    #[inline]
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let start = usize::try_from(off).map_err(|_| SiftError::corrupt_data("SLC range offset overflow"))?;
        let end = start.checked_add(dst.len()).ok_or_else(|| SiftError::corrupt_data("SLC range end overflow"))?;
        let slice = self.get(start..end).ok_or_else(|| SiftError::corrupt_data("SLC range out of bounds"))?;
        dst.copy_from_slice(slice);
        Ok(())
    }
}

impl<T: SlcRangeSource + ?Sized> SlcRangeSource for &T {
    #[inline]
    fn len(&self) -> u64 {
        (**self).len()
    }

    #[inline]
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        (**self).read_at(off, dst)
    }
}

pub(crate) fn read_range_vec(source: &impl SlcRangeSource, off: u64, len: usize) -> Result<Vec<u8>, SiftError> {
    let mut buf = vec![0u8; len];
    if len > 0 {
        source.read_at(off, &mut buf)?;
    }
    Ok(buf)
}

pub(crate) fn open_trailer_hdr<const N: usize>(
    source: &impl SlcRangeSource,
    end_with_footer: u64,
) -> Result<(u64, u64, [u8; N]), SiftError> {
    if end_with_footer < (8 + N) as u64 {
        return Err(SiftError::corrupt_data("truncated SLC trailer"));
    }
    let sec_len = end_with_footer - 8;
    let mut off_buf = [0u8; 8];
    source.read_at(sec_len, &mut off_buf)?;
    let off = u64::from_le_bytes(off_buf);
    if off.checked_add(N as u64).is_none_or(|e| e > sec_len) {
        return Err(SiftError::corrupt_data("invalid SLC trailer offset"));
    }
    let mut hdr = [0u8; N];
    source.read_at(off, &mut hdr)?;
    Ok((off, sec_len, hdr))
}

pub(crate) fn kdir_end_off(kdir_off: u64, nkeys: u32, limit: u64) -> Result<u64, SiftError> {
    let end = kdir_off
        .checked_add(u64::from(nkeys) * SLC_KEY_ENTRY_SIZE as u64)
        .ok_or_else(|| SiftError::corrupt_data("SLC key dir overflow"))?;
    if end > limit {
        return Err(SiftError::corrupt_data("SLC offsets exceed section length"));
    }
    Ok(end)
}

pub(crate) fn read_decoded_vec<T>(
    source: &impl SlcRangeSource,
    off: u64,
    count: usize,
    stride: usize,
    decode: impl Fn(&[u8]) -> Result<T, SiftError>,
) -> Result<Vec<T>, SiftError> {
    let buf = read_range_vec(source, off, count * stride)?;
    (0..count).map(|i| decode(&buf[i * stride..(i + 1) * stride])).collect()
}

pub(crate) fn read_key_entry_at(
    source: &impl SlcRangeSource,
    kdir_off: u64,
    nkeys: u32,
    idx: u32,
) -> Result<SiftScopeListCubeKeyEntry, SiftError> {
    if idx >= nkeys {
        return Err(SiftError::corrupt_data("SLC key index out of range"));
    }
    let at = kdir_off
        .checked_add(u64::from(idx) * SLC_KEY_ENTRY_SIZE as u64)
        .ok_or_else(|| SiftError::corrupt_data("SLC key entry offset overflow"))?;
    let mut buf = [0u8; SLC_KEY_ENTRY_SIZE];
    source.read_at(at, &mut buf)?;
    SiftScopeListCubeKeyEntry::decode(&buf)
}

pub(crate) fn read_dict_from_source(
    source: &impl SlcRangeSource,
    dict_off: u64,
    nstrings: u32,
    dict_bytes: u64,
) -> Result<Vec<Vec<u8>>, SiftError> {
    let n = nstrings as usize;
    let offs_bytes = (n + 1).checked_mul(4).ok_or_else(|| SiftError::corrupt_data("SLC dictionary offset overflow"))?;
    let data_len =
        usize::try_from(dict_bytes).map_err(|_| SiftError::corrupt_data("SLC dictionary length overflow"))?;
    let total =
        offs_bytes.checked_add(data_len).ok_or_else(|| SiftError::corrupt_data("SLC dictionary size overflow"))?;
    let buf = read_range_vec(source, dict_off, total)?;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let s0 = le::u32_at(&buf, i * 4) as usize;
        let s1 = le::u32_at(&buf, (i + 1) * 4) as usize;
        if s0 > s1 || s1 > data_len {
            return Err(SiftError::corrupt_data("invalid SLC dictionary offset range"));
        }
        out.push(buf[offs_bytes + s0..offs_bytes + s1].to_vec());
    }
    Ok(out)
}

pub(crate) fn read_and_decompress_key_slice(
    source: &impl SlcRangeSource,
    payload_off: u64,
    limit: u64,
    ke: &SiftScopeListCubeKeyEntry,
    host: Option<&dyn Host>,
) -> Result<Vec<u8>, SiftError> {
    let start =
        payload_off.checked_add(ke.off).ok_or_else(|| SiftError::corrupt_data("SLC payload offset overflow"))?;
    let end =
        start.checked_add(u64::from(ke.comp_len)).ok_or_else(|| SiftError::corrupt_data("SLC payload end overflow"))?;
    if end > limit {
        return Err(SiftError::corrupt_data("SLC payload out of bounds"));
    }
    let comp = read_range_vec(source, start, ke.comp_len as usize)?;
    if (ke.flags & SIFT_SLC_KEY_LZ4) != 0 {
        let h = host.ok_or_else(|| {
            SiftError::unsupported("LZ4 SLC key requires Host decompression", "Pass a Host supporting LZ4.")
        })?;
        let mut raw = vec![0u8; ke.raw_len as usize];
        lz4::decompress_exact(h, &comp, &mut raw)?;
        Ok(raw)
    } else {
        Ok(comp)
    }
}

pub(crate) fn decode_pf_blob_members(raw: &[u8]) -> Result<(Vec<i64>, usize), SiftError> {
    if raw.len() < 4 {
        return Err(SiftError::corrupt_data("truncated SLPF member count"));
    }
    let nmembers = le::u32_at(raw, 0) as usize;
    let mem_end = 4usize
        .checked_add(nmembers.saturating_mul(8))
        .ok_or_else(|| SiftError::corrupt_data("SLPF member array overflow"))?;
    if mem_end > raw.len() {
        return Err(SiftError::corrupt_data("truncated SLPF members"));
    }
    let members = (0..nmembers).map(|i| le::i64_at(raw, 4 + i * 8)).collect();
    Ok((members, mem_end))
}
