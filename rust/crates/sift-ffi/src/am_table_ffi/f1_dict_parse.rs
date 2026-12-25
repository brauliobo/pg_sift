//! Format 1 string dictionary wire parser (`dict/parse.c`).

use core::ffi::c_void;
use core::ptr;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::format::SIFT_CC_ALG_ZSTD;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_codec::decode_strs;
use sift_col_api::format::SIFT_COL_DICT_MAX_ENTRY;

use crate::am_table_ffi::f1_dict::{
    DICT_MINCAP, SiftCDictC, sift_cdict_create, sift_cdict_plain_valid,
};
use crate::am_table_ffi::f1_dict_ser::{
    DICT_BLOCK, DICT_BLOCK_HEAD, DICT_BLOCK_RAW_MAX, DICT_BLOCKS, DICT_FLAGS, DICT_HASHED,
    DICT_HEAD, DICT_HEAD_LOOKUP, DICT_LOOKUP, DICT_LOOKUP_COUNT, DICT_PERM_PACKED, DICT_PLAIN,
    DICT_STRS, count_head, count_nb, hash_slots, perm_bits, perm_bytes, unpack_u32_bit,
};
use crate::am_table_ffi::host_helpers::{host_alloc, host_free, write_err};
use crate::c_host::{
    CAbiHost, sift_host_colz_available, sift_host_lz4_decompress, sift_host_zstd_decompress,
};

unsafe fn adopt_dict(
    mcxt: *mut HostMemCtx,
    n: u32,
    off: *mut u32,
    bytes: *mut u8,
    nbytes: usize,
) -> *mut SiftCDictC {
    if off.is_null() || bytes.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `off` has `n + 1` entries.
    if unsafe { *off } != 0 {
        return ptr::null_mut();
    }
    // SAFETY: `mcxt` is valid.
    let d_ptr = unsafe { sift_cdict_create(mcxt) };
    if d_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `d_ptr` was just created.
    let d = unsafe { &mut *d_ptr };
    // SAFETY: free placeholder allocations from `sift_cdict_create`.
    unsafe {
        host_free(d.off.cast());
        host_free(d.bytes.cast());
    }
    d.n = n;
    d.cap = n.max(DICT_MINCAP);
    d.off = off;
    // SAFETY: `n` is valid index in `off`.
    d.nbytes = unsafe { *off.add(n as usize) } as usize;
    d.bytescap = nbytes.max(256);
    d.bytes = bytes;
    // SAFETY: `d_ptr` has `off[0..=n]`.
    if d.nbytes != nbytes || !unsafe { sift_cdict_plain_valid(d_ptr) } {
        d.off = ptr::null_mut();
        d.bytes = ptr::null_mut();
        // SAFETY: `d_ptr` allocated in `mcxt`.
        unsafe { host_free(d_ptr.cast()) };
        return ptr::null_mut();
    }
    d_ptr
}

unsafe fn parse_blocks(
    mcxt: *mut HostMemCtx,
    p: &[u8],
    form_raw: u32,
    used: *mut usize,
    err: *mut SiftErrBuf,
) -> *mut SiftCDictC {
    let hashed = (form_raw & DICT_HASHED) != 0;
    let packed = (form_raw & DICT_PERM_PACKED) != 0;
    let form = form_raw & !DICT_FLAGS;
    if p.len() < DICT_HEAD_LOOKUP {
        return ptr::null_mut();
    }
    let n = u32::from_le_bytes([p[4], p[5], p[6], p[7]]);
    let fixed = u32::from_le_bytes([p[8], p[9], p[10], p[11]]);
    let nbytes = u32::from_le_bytes([p[12], p[13], p[14], p[15]]);
    if n == 0
        || (fixed as usize) > SIFT_COL_DICT_MAX_ENTRY
        || (fixed != 0 && u64::from(n) * u64::from(fixed) != u64::from(nbytes))
    {
        return ptr::null_mut();
    }
    let nblk = n.div_ceil(DICT_BLOCK as u32) as usize;
    let blk0 = (DICT_HEAD_LOOKUP as u64) + ((nblk as u64) + 1) * 4;
    if blk0 > p.len() as u64 {
        return ptr::null_mut();
    }
    let mut boff = Vec::with_capacity(nblk + 1);
    for i in 0..=nblk {
        let o = DICT_HEAD_LOOKUP + i * 4;
        boff.push(u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]));
    }
    let mut total = blk0 + u64::from(boff[nblk]);
    if packed && form != DICT_LOOKUP && form != DICT_LOOKUP_COUNT {
        return ptr::null_mut();
    }
    if form == DICT_LOOKUP || form == DICT_LOOKUP_COUNT {
        total = total.div_ceil(4) * 4 + perm_bytes(n, if packed { perm_bits(n) } else { 0 });
    }
    let perm_end = total;
    if form == DICT_LOOKUP_COUNT {
        if total + count_head(n) > p.len() as u64 {
            return ptr::null_mut();
        }
        let last_off = (total + 8 * u64::from(count_nb(n)) + 4) as usize;
        let last = u32::from_le_bytes([
            p[last_off],
            p[last_off + 1],
            p[last_off + 2],
            p[last_off + 3],
        ]);
        total += count_head(n) + u64::from(last);
    }
    if hashed {
        if form == DICT_BLOCKS {
            total = total.div_ceil(4) * 4;
        }
        total += u64::from(hash_slots(n)) * 4;
    }
    if boff[0] != 0 || blk0 + u64::from(boff[nblk]) > p.len() as u64 || total > p.len() as u64 {
        return ptr::null_mut();
    }
    for b in 0..nblk {
        if boff[b + 1] < boff[b]
            || (boff[b + 1] - boff[b]) < DICT_BLOCK_HEAD as u32
            || boff[b + 1] > boff[nblk]
        {
            return ptr::null_mut();
        }
    }

    // SAFETY: allocates `off` and `bytes` in `mcxt`.
    let off =
        unsafe { host_alloc(mcxt, (n.max(DICT_MINCAP) as usize + 1) * 4, 4, false) }.cast::<u32>();
    // SAFETY: allocates `bytes` in `mcxt`.
    let bytes = unsafe { host_alloc(mcxt, (nbytes as usize).max(256), 1, false) }.cast::<u8>();
    if off.is_null() || bytes.is_null() {
        // SAFETY: cleanup on allocation failure.
        unsafe {
            host_free(off.cast());
            host_free(bytes.cast());
        }
        return ptr::null_mut();
    }
    let mut raw = vec![0u8; DICT_BLOCK_RAW_MAX];
    let mut pos = 0usize;
    let mut ok = true;

    for b in 0..nblk {
        if !ok {
            break;
        }
        let lo = b * DICT_BLOCK;
        let cnt = DICT_BLOCK.min(n as usize - lo);
        let h_off = (blk0 as usize) + (boff[b] as usize);
        let clen = (boff[b + 1] - boff[b]) as usize - DICT_BLOCK_HEAD;
        let alg = p[h_off];
        let rawlen = usize::from(p[h_off + 2]) | (usize::from(p[h_off + 3]) << 8);
        let src_comp = &p[h_off + DICT_BLOCK_HEAD..h_off + DICT_BLOCK_HEAD + clen];
        let src_slice: &[u8];
        if rawlen > DICT_BLOCK_RAW_MAX {
            ok = false;
            src_slice = &[];
        } else if alg == 0 {
            ok = clen == rawlen;
            src_slice = src_comp;
        } else if alg == SIFT_CC_ALG_ZSTD || alg == SIFT_CC_ALG_LZ4 {
            // SAFETY: pure availability probe.
            if !unsafe { sift_host_colz_available(alg) } {
                let msg = if alg == SIFT_CC_ALG_ZSTD {
                    "dictionary block requires zstd compression"
                } else {
                    "dictionary block requires LZ4 compression"
                };
                // SAFETY: `err` is null or writable; frees temporary allocations.
                unsafe {
                    host_free(off.cast());
                    host_free(bytes.cast());
                    write_err(
                        err,
                        SiftStatus::ErrUnsupported,
                        msg,
                        "",
                        "Rebuild pg_sift with liblz4/libzstd support.",
                    );
                }
                return ptr::null_mut();
            }
            let mut de_eb = SiftErrBuf::zeroed();
            let st = if alg == SIFT_CC_ALG_ZSTD {
                // SAFETY: disjoint buffers.
                unsafe {
                    sift_host_zstd_decompress(
                        src_comp.as_ptr(),
                        clen,
                        raw.as_mut_ptr(),
                        rawlen,
                        &mut de_eb,
                    )
                }
            } else {
                // SAFETY: disjoint buffers.
                unsafe {
                    sift_host_lz4_decompress(
                        src_comp.as_ptr(),
                        clen,
                        raw.as_mut_ptr(),
                        rawlen,
                        &mut de_eb,
                    )
                }
            };
            ok = st.is_ok();
            src_slice = &raw[..rawlen];
        } else {
            ok = false;
            src_slice = &[];
        }

        if ok {
            let (payload, sum) = if fixed != 0 {
                if rawlen != cnt * (fixed as usize) {
                    ok = false;
                    (&[][..], 0usize)
                } else {
                    for i in 0..cnt {
                        // SAFETY: `lo + i < n`.
                        unsafe { *off.add(lo + i) = (pos + i * (fixed as usize)) as u32 };
                    }
                    (src_slice, rawlen)
                }
            } else if rawlen < cnt {
                ok = false;
                (&[][..], 0usize)
            } else {
                let mut sum = 0usize;
                for (i, &l) in src_slice[..cnt].iter().enumerate() {
                    // SAFETY: `lo + i < n`.
                    unsafe { *off.add(lo + i) = (pos + sum) as u32 };
                    sum += usize::from(l);
                }
                if sum != rawlen - cnt {
                    ok = false;
                }
                (&src_slice[cnt..cnt + sum.min(rawlen - cnt)], sum)
            };
            if ok && pos + sum <= nbytes as usize {
                if sum > 0 {
                    // SAFETY: `pos + sum <= nbytes`.
                    unsafe { ptr::copy_nonoverlapping(payload.as_ptr(), bytes.add(pos), sum) };
                }
                pos += sum;
            } else {
                ok = false;
            }
        }
    }

    let d_ptr = if ok && pos == nbytes as usize {
        // SAFETY: `n` is valid index in `off`.
        unsafe { *off.add(n as usize) = pos as u32 };
        // SAFETY: transfers ownership of `off` and `bytes`.
        unsafe { adopt_dict(mcxt, n, off, bytes, nbytes as usize) }
    } else {
        ptr::null_mut()
    };
    if d_ptr.is_null() {
        // SAFETY: `off` and `bytes` not adopted.
        unsafe {
            host_free(off.cast());
            host_free(bytes.cast());
        }
        return ptr::null_mut();
    }
    // SAFETY: `d_ptr` is valid.
    let d = unsafe { &mut *d_ptr };
    d.blocked = true;
    if form == DICT_BLOCKS {
        if !used.is_null() {
            // SAFETY: `used` is writable.
            unsafe { *used = total as usize };
        }
        return d_ptr;
    }
    d.stored_order = true;
    // SAFETY: allocates `n` u32s in `mcxt`.
    d.sorted = unsafe { host_alloc(mcxt, (n as usize) * 4, 4, false) }.cast::<u32>();
    if d.sorted.is_null() {
        return ptr::null_mut();
    }
    if packed {
        let bits = perm_bits(n);
        let bperm = perm_bytes(n, bits) as usize;
        let start = (perm_end as usize) - bperm;
        let perm_slice = &p[start..start + bperm];
        for i in 0..(n as usize) {
            let code = unpack_u32_bit(perm_slice, (i as u64) * u64::from(bits), bits);
            if code >= n {
                return ptr::null_mut();
            }
            // SAFETY: `i < n`.
            unsafe { *d.sorted.add(i) = code };
        }
    } else {
        let bperm = (n as usize) * 4;
        let start = (perm_end as usize) - bperm;
        for i in 0..(n as usize) {
            let o = start + i * 4;
            let code = u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]);
            if code >= n {
                return ptr::null_mut();
            }
            // SAFETY: `i < n`.
            unsafe { *d.sorted.add(i) = code };
        }
    }
    if !used.is_null() {
        // SAFETY: `used` is writable.
        unsafe { *used = total as usize };
    }
    d_ptr
}

unsafe fn alloc_dict_arrays(
    mcxt: *mut HostMemCtx,
    n: u32,
    nbytes: usize,
) -> Option<(*mut u32, *mut u8)> {
    // SAFETY: allocates `off` and `bytes` in `mcxt`.
    let off =
        unsafe { host_alloc(mcxt, (n.max(DICT_MINCAP) as usize + 1) * 4, 4, false) }.cast::<u32>();
    // SAFETY: allocates `bytes` in `mcxt`.
    let bytes = unsafe { host_alloc(mcxt, nbytes.max(256), 1, false) }.cast::<u8>();
    if off.is_null() || bytes.is_null() {
        // SAFETY: cleanup on OOM.
        unsafe {
            host_free(off.cast());
            host_free(bytes.cast());
        }
        return None;
    }
    Some((off, bytes))
}

/// Non-longjmping Rust backing for `sift_cdict_parse` (`src/col/f1/enc/enc.h`).
///
/// # Safety
/// `mcxt` must be null or valid; `data` must be readable for `len` bytes; `used`
/// and `err` must be null or valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdict_parse(
    mcxt: *mut HostMemCtx,
    data: *const c_void,
    len: usize,
    used: *mut usize,
    err: *mut SiftErrBuf,
) -> *mut SiftCDictC {
    if data.is_null() || len < DICT_HEAD {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `data` is readable for `len` bytes.
    let p = unsafe { core::slice::from_raw_parts(data.cast::<u8>(), len) };
    let form_raw = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
    let n = u32::from_le_bytes([p[4], p[5], p[6], p[7]]);
    let base_form = form_raw & !DICT_FLAGS;
    if matches!(base_form, DICT_LOOKUP | DICT_LOOKUP_COUNT | DICT_BLOCKS) {
        // SAFETY: `p` and `mcxt` are valid.
        return unsafe { parse_blocks(mcxt, p, form_raw, used, err) };
    }
    let body = &p[DICT_HEAD..];
    if form_raw == DICT_STRS {
        let Ok((offs_v, bytes_v)) = decode_strs(body, n, &CAbiHost) else {
            return ptr::null_mut();
        };
        let n_us = n as usize;
        if offs_v.len() < n_us + 1 {
            return ptr::null_mut();
        }
        let nbytes = offs_v[n_us] as usize;
        // SAFETY: `mcxt` is valid.
        let Some((off, bytes)) = (unsafe { alloc_dict_arrays(mcxt, n, nbytes) }) else {
            return ptr::null_mut();
        };
        // SAFETY: destination buffers have sufficient capacity.
        unsafe {
            ptr::copy_nonoverlapping(offs_v.as_ptr(), off, n_us + 1);
            if nbytes > 0 {
                ptr::copy_nonoverlapping(bytes_v.as_ptr(), bytes, nbytes.min(bytes_v.len()));
            }
        }
        if !used.is_null() {
            // SAFETY: `used` is writable.
            unsafe { *used = len };
        }
        // SAFETY: adopts `off` and `bytes`.
        return unsafe { adopt_dict(mcxt, n, off, bytes, nbytes) };
    }
    if form_raw != DICT_PLAIN || body.len() / 4 < (n as usize) + 1 {
        return ptr::null_mut();
    }
    let off_bytes_len = 4 * ((n as usize) + 1);
    let nbytes_off = 4 * (n as usize);
    let nbytes = u32::from_le_bytes([
        body[nbytes_off],
        body[nbytes_off + 1],
        body[nbytes_off + 2],
        body[nbytes_off + 3],
    ]) as usize;
    if body.len() - off_bytes_len < nbytes {
        return ptr::null_mut();
    }
    // SAFETY: `mcxt` is valid.
    let Some((off, bytes)) = (unsafe { alloc_dict_arrays(mcxt, n, nbytes) }) else {
        return ptr::null_mut();
    };
    // SAFETY: source slices lie within `body`, destinations sized above.
    unsafe {
        ptr::copy_nonoverlapping(body.as_ptr(), off.cast::<u8>(), off_bytes_len);
        if nbytes > 0 {
            ptr::copy_nonoverlapping(body.as_ptr().add(off_bytes_len), bytes, nbytes);
        }
    }
    if !used.is_null() {
        // SAFETY: `used` is writable.
        unsafe { *used = DICT_HEAD + off_bytes_len + nbytes };
    }
    // SAFETY: adopts `off` and `bytes`.
    unsafe { adopt_dict(mcxt, n, off, bytes, nbytes) }
}
