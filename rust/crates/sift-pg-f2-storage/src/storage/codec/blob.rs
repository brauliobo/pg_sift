use crate::c::CAbiHost;
use crate::codec_policy::SiftCcPolicy;
use crate::f2::storage::abi::PG_MAX_ALLOC_SIZE;
use crate::f2::storage::codec::core::export_vec_buf;
use crate::f2::storage::common::corrupt_data;
#[cfg(feature = "host-pg")]
use crate::host::{
    sift_colz_available, sift_colz_bound, sift_colz_compress_zdict, sift_colz_decompress_zdict,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::{
    CC_MAXROWS, CC_STRS_MAGIC, CC_UPGRADE_HINT, CC_VERSION, CcPolicy, CcScan, decode_bits,
    decode_strs, encode_bits, encode_strs, strs_total_bytes,
};
use sift_host::SiftError;
const CC_ALG_ZSTD: c_int = 2;
const CC_ALG_ZSTD_DICT: u32 = 3;
const CC_STRS_HDR_WORD: u32 = (CC_STRS_MAGIC as u32) | ((CC_VERSION as u32) << 8);
#[inline]
fn colz_zstd_available() -> bool {
    #[cfg(feature = "host-pg")]
    {
        sift_colz_available(CC_ALG_ZSTD)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = CC_ALG_ZSTD;
        false
    }
}
#[inline]
unsafe fn colz_compress_zdict_buf(
    cdict: *const sift_abi::handles::ZstdCDict,
    src: &[u8],
) -> Option<Vec<u8>> {
    #[cfg(feature = "host-pg")]
    {
        let total = src.len();
        let cap = sift_colz_bound(CC_ALG_ZSTD, total);
        let mut zbuf = vec![0u8; cap.max(1)];
        let zlen = unsafe {
            sift_colz_compress_zdict(
                cdict,
                src.as_ptr().cast(),
                total,
                zbuf.as_mut_ptr().cast(),
                cap,
            )
        };
        if zlen == 0 || (zlen as u64) >= (total as u64) * 95 / 100 {
            return None;
        }
        zbuf.truncate(zlen);
        Some(zbuf)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (cdict, src);
        None
    }
}
#[inline]
unsafe fn colz_decompress_zdict_buf(
    ddict: *const sift_abi::handles::ZstdDDict,
    src: &[u8],
    dst: &mut [u8],
) -> bool {
    #[cfg(feature = "host-pg")]
    {
        if ddict.is_null() {
            return false;
        }
        unsafe {
            sift_colz_decompress_zdict(
                ddict,
                src.as_ptr().cast(),
                src.len(),
                dst.as_mut_ptr().cast(),
                dst.len(),
            )
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (ddict, src, dst);
        false
    }
}
/// C-ABI mirror of `SiftCcScan` in `src/col/hll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCcScan {
    pub seen: bool,
    pub lz4: bool,
    pub raw: f64,
    pub z: f64,
    pub l: f64,
}
#[inline]
const fn rup8(x: usize) -> usize {
    (x + 7) & !7
}
pub use sift_abi::align::pad8;
#[inline]
fn read_u32_le(b: &[u8], off: usize) -> Result<u32, SiftError> {
    if off + 4 > b.len() {
        return Err(corrupt_data("invalid column chunk: bad string list header"));
    }
    Ok(u32::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
    ]))
}
#[derive(Debug)]
pub struct SiftRsCcEncodeStrsArgs {
    pub off: *const u32,
    pub bytes: *const c_char,
    pub n: u32,
    pub pol: *const SiftCcPolicy,
    pub scan: *mut CSiftCcScan,
    pub cdict: *const sift_abi::handles::ZstdCDict,
    pub used_dict_out: *mut bool,
    pub out_ptr: *mut *mut u8,
    pub out_len: *mut usize,
    pub out_cap: *mut usize,
}
pub unsafe fn sift_rs_cc_encode_strs(
    SiftRsCcEncodeStrsArgs {
        off,
        bytes,
        n,
        pol,
        scan,
        cdict,
        used_dict_out,
        out_ptr,
        out_len,
        out_cap,
    }: SiftRsCcEncodeStrsArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(used_dict_out, false);
        let policy = if pol.is_null() {
            CcPolicy::auto()
        } else {
            CcPolicy::from(*pol)
        };
        let offsets: Vec<u32> = if n == 0 {
            vec![0u32]
        } else {
            (sift_pg_base::guard::opt_slice(off, n as usize + 1)).to_vec()
        };
        let base_off = offsets[0] as usize;
        let end_off = offsets[n as usize] as usize;
        let total = end_off.saturating_sub(base_off);
        let byte_slice: &[u8] = crate::guard::opt_slice(bytes.cast::<u8>(), end_off);
        if !cdict.is_null() {
            if total == 0 {
                export_vec_buf(Vec::new(), out_ptr, out_len, out_cap);
                return Ok(());
            }
            let src = &byte_slice[base_off..end_off];
            let Some(zbuf) = colz_compress_zdict_buf(cdict, src) else {
                export_vec_buf(Vec::new(), out_ptr, out_len, out_cap);
                return Ok(());
            };
            let (zlen, mut out) = (zbuf.len(), Vec::new());
            encode_strs(&mut out, &offsets, byte_slice, &policy, None, &CAbiHost)?;
            let ll = read_u32_le(&out, 8)? as usize;
            out.truncate(16 + ll);
            out.extend_from_slice(&CC_ALG_ZSTD_DICT.to_le_bytes());
            out.extend_from_slice(&(zlen as u32).to_le_bytes());
            out.extend_from_slice(&zbuf);
            pad8(&mut out);
            sift_pg_base::guard::write_opt(used_dict_out, true);
            export_vec_buf(out, out_ptr, out_len, out_cap);
            return Ok(());
        }
        let (mut out, mut sc) = (Vec::new(), CcScan::default());
        let sc_opt = if scan.is_null() { None } else { Some(&mut sc) };
        encode_strs(&mut out, &offsets, byte_slice, &policy, sc_opt, &CAbiHost)?;
        if !scan.is_null() {
            ptr::write(
                scan,
                CSiftCcScan {
                    seen: sc.seen,
                    lz4: sc.lz4,
                    raw: sc.raw,
                    z: sc.z,
                    l: sc.l,
                },
            );
        }
        export_vec_buf(out, out_ptr, out_len, out_cap);
        Ok(())
    }
}
pub unsafe fn sift_rs_cc_strs_bytes(
    blob: *const u8,
    len: usize,
    n: u32,
    total_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    if blob.is_null() || ((blob as usize) & 7) != 0 {
        return Err(corrupt_data("invalid column chunk: bad string list header"));
    }
    let raw = unsafe { sift_pg_base::guard::opt_slice(blob, len) };
    let total = strs_total_bytes(raw, n)?;
    if u64::from(total) + 1 > PG_MAX_ALLOC_SIZE as u64 {
        return Err(corrupt_data("invalid column chunk: bad string list sizes"));
    }
    *total_out = total;
    Ok(())
}
pub unsafe fn sift_rs_cc_decode_strs_into(
    blob: *const u8,
    len: usize,
    n: u32,
    ddict: *const sift_abi::handles::ZstdDDict,
    off: *mut u32,
    bytes: *mut c_char,
    cap: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if blob.is_null() || ((blob as usize) & 7) != 0 || len < 24 || (len & 7) != 0 {
            return Err(corrupt_data("invalid column chunk: bad string list header"));
        }
        let raw = sift_pg_base::guard::opt_slice(blob, len);
        if read_u32_le(raw, 0)? != CC_STRS_HDR_WORD {
            return Err(corrupt_data("invalid column chunk: bad string list header"));
        }
        let declared_n = read_u32_le(raw, 4)?;
        let ll = read_u32_le(raw, 8)? as usize;
        let total = read_u32_le(raw, 12)?;
        if declared_n != n
            || n > CC_MAXROWS
            || (ll & 7) != 0
            || ll.checked_add(24).is_none_or(|x| x > len)
            || u64::from(total) + 1 > PG_MAX_ALLOC_SIZE as u64
        {
            return Err(corrupt_data("invalid column chunk: bad string list sizes"));
        }
        if (total as usize) + 1 > cap {
            return Err(corrupt_data(
                "invalid column chunk: string list exceeds its output buffer",
            ));
        }
        let pos = 16 + ll;
        let form = read_u32_le(raw, pos)?;
        let clen = read_u32_le(raw, pos + 4)? as usize;
        let data_pos = pos + 8;
        if data_pos.checked_add(rup8(clen)) != Some(len) {
            return Err(corrupt_data(
                "invalid column chunk: string list length does not match",
            ));
        }
        let (dec_off, dec_bytes) = if form == CC_ALG_ZSTD_DICT {
            if !colz_zstd_available() {
                return Err(SiftError::unsupported(
                    "string list uses zstd dictionary compression, which this build does not provide",
                    CC_UPGRADE_HINT,
                ));
            }
            let mut raw_bytes = vec![0u8; total as usize];
            if total > 0 {
                let ok = colz_decompress_zdict_buf(
                    ddict,
                    &raw[data_pos..data_pos + clen],
                    &mut raw_bytes,
                );
                if !ok {
                    return Err(corrupt_data(
                        "invalid column chunk: string bytes of a part dictionary are damaged or the part has none",
                    ));
                }
            } else if ddict.is_null() {
                return Err(corrupt_data(
                    "invalid column chunk: string bytes of a part dictionary are damaged or the part has none",
                ));
            }
            let mut synthetic = Vec::with_capacity(data_pos + rup8(total as usize));
            synthetic.extend_from_slice(&raw[..pos]);
            synthetic.extend_from_slice(&0u32.to_le_bytes());
            synthetic.extend_from_slice(&total.to_le_bytes());
            synthetic.extend_from_slice(&raw_bytes);
            pad8(&mut synthetic);
            decode_strs(&synthetic, n, &CAbiHost)?
        } else {
            decode_strs(raw, n, &CAbiHost)?
        };
        (sift_pg_base::guard::opt_slice_mut(off, n as usize + 1)).copy_from_slice(&dec_off);
        let dst_bytes = sift_pg_base::guard::opt_slice_mut(bytes.cast::<u8>(), total as usize + 1);
        dst_bytes[..total as usize].copy_from_slice(&dec_bytes);
        dst_bytes[total as usize] = 0;
        Ok(())
    }
}
pub unsafe fn sift_rs_cc_encode_bits(
    words: *const u64,
    nbits: u32,
    pol: *const SiftCcPolicy,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nw = (nbits as usize).div_ceil(64);
        let word_slice = crate::guard::opt_slice(words, nw);
        let policy = if pol.is_null() {
            CcPolicy::auto()
        } else {
            CcPolicy::from(*pol)
        };
        let mut out = Vec::new();
        let _ = encode_bits(&mut out, word_slice, nbits, &policy, &CAbiHost)?;
        export_vec_buf(out, out_ptr, out_len, out_cap);
        Ok(())
    }
}
pub unsafe fn sift_rs_cc_decode_bits(
    blob: *const u8,
    len: usize,
    nbits: u32,
    words: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            if blob.is_null() || ((blob as usize) & 7) != 0 {
                return Err(corrupt_data("invalid column chunk: bad bit vector header"));
            }
            let raw = sift_pg_base::guard::opt_slice(blob, len);
            let nw = (nbits as usize).div_ceil(64);
            let dst = if nw == 0 {
                &mut [][..]
            } else {
                sift_pg_base::guard::opt_slice_mut(words, nw)
            };
            decode_bits(raw, nbits, dst, &CAbiHost)
        })
    }
}
