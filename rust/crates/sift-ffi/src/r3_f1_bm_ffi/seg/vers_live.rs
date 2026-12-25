//! Format 1 segment versions (`vers.c`), liveness audit/repair (`live.c`),
//! shared-keystore dict ref (`dict_ref.c`), dict block cache (`dictkeep.c`),
//! and testing span hooks (`test.c`).

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SIFT_COLS_STR;
use crate::am_table_ffi::f1_dict::{
    SiftCDictC, sift_cdict_plain_begin, sift_cdict_plain_bytes, sift_cdict_plain_valid,
};
use crate::am_table_ffi::host_helpers::{host_alloc, host_realloc};
use crate::flip2_f1::ver::sift_cver_decode;
use crate::flip7_core_root::col_dictcache_api::sift_cseg_dict_peek;
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_FORMAT_VERS, SIFT_SEC_DOCMAP, SIFT_SEG_VERS, VERS_MAGIC, VU_FROZEN, VU_VEC,
    VersHeaderC, VersUnitC,
};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::seg::{
    DICT_BLOCK, DICT_BLOCK_HEAD, DICT_BLOCK_RAW_MAX, DICT_LZ4_COST, DICT_READ_COST, DICT_ZSTD_COST,
    DictLookC, LOOK_KEEP, LookKeptC, SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD, SiftColSegmentC,
    SiftLiveAuditC, SiftLiveUnitC, ckeyed_get, seg_corrupt, seg_sec_ref, sift_colz_decompress,
    sift_r3_keystore_close, sift_r3_keystore_open_epoch, sift_r3_keystore_string,
    sift_r3_live_audit, sift_r3_live_corrupt_report, sift_r3_live_repair, sift_r3_seg_dict_look,
    sift_r3_seg_read,
};

const BOFF_WIN: u32 = 256;
const MAX_ALLOC_SIZE: u64 = 0x3FFF_FFFF;

/// C-ABI mirror of `SiftColVerSum` (20 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColVerSumC {
    pub any: bool,
    pub frozen_rows: bool,
    pub _pad: [u8; 2],
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
}

/* ---------- vers.c ---------- */

#[inline]
fn vers_tag(seg: &SiftColSegmentC) -> bool {
    seg.entry.format < SIFT_COL_FORMAT_VERS && seg.entry.reserved != 0
}

/// Direct pure C-ABI export for `sift_cseg_vers`.
///
/// # Safety
/// `seg` must be a valid `SiftColSegmentC` pointer.
pub unsafe extern "C" fn sift_cseg_vers(seg: *const SiftColSegmentC) -> bool {
    // SAFETY: caller guarantees valid `seg` and `seg.priv_ptr`.
    unsafe {
        let s = &*seg;
        vers_tag(s) || ((s.entry.flags & SIFT_SEG_VERS) != 0 && (*s.priv_ptr).vers_len > 0)
    }
}

pub(crate) unsafe fn vers_units_impl(
    seg: *mut SiftColSegmentC,
) -> Result<*const VersUnitC, SiftError> {
    // SAFETY: caller guarantees valid `seg` and `seg.priv_ptr`.
    let s = unsafe { &mut *seg };
    // SAFETY: `s.priv_ptr` is valid.
    let pv = unsafe { &mut *s.priv_ptr };
    if !pv.vu.is_null() {
        return Ok(pv.vu);
    }
    if pv.vers_len == 0 {
        return Err(seg_corrupt("The segment has no version section."));
    }
    // SAFETY: `s.hdr` is valid.
    let doc_off = unsafe { seg_sec_ref(s, SIFT_SEC_DOCMAP).off };
    let at = doc_off + (pv.vers_at as u64);
    let dirsz = (s.nsb as usize) * size_of::<VersUnitC>();
    // SAFETY: reads 32-byte `VersHeaderC` via `SIFT_HOST_TRY`.
    let h: VersHeaderC = unsafe { super::sets::seg_read_struct(seg, at)? };
    if h.magic != VERS_MAGIC
        || h.version != 1
        || h.nsb != s.nsb
        || (size_of::<VersHeaderC>() as u64) + (dirsz as u64) + h.blob_bytes > (pv.vers_len as u64)
    {
        return Err(seg_corrupt(format!(
            "The version section starts with 0x{:08x}, version {}, {} units, {} bytes of vectors.",
            h.magic, h.version, h.nsb, h.blob_bytes
        )));
    }
    // SAFETY: allocates unit directory in `s.mcxt` and reads it.
    let vu: *mut VersUnitC = unsafe { host_alloc(s.mcxt, dirsz.max(1), 8, false) }.cast();
    crate::guard::host_try(|eb| {
        // SAFETY: reads `dirsz` bytes into `vu`.
        unsafe {
            sift_r3_seg_read(
                seg,
                at + (size_of::<VersHeaderC>() as u64),
                dirsz,
                vu.cast(),
                eb,
            )
        }
    })?;
    for u in 0..s.nsb {
        // SAFETY: `u < s.nsb`.
        let v = unsafe { &*vu.add(u as usize) };
        if (v.flags & !(VU_VEC | VU_FROZEN)) != 0
            || ((v.flags & VU_VEC) == 0 && (v.xlen != 0 || v.clen != 0))
            || v.off > h.blob_bytes
            || u64::from(v.xlen) + u64::from(v.clen) > h.blob_bytes - v.off
        {
            return Err(seg_corrupt(format!(
                "The versions of unit {} (flags {}, {} + {} bytes at {}) lie outside the section.",
                u, v.flags, v.xlen, v.clen, v.off
            )));
        }
    }
    pv.vblob_at = at + (size_of::<VersHeaderC>() as u64) + (dirsz as u64);
    pv.vblob_len = h.blob_bytes;
    pv.vmin = h.min_xid;
    pv.vmax = h.max_xid;
    pv.vu = vu;
    Ok(vu)
}

/// FFI entrypoint for `sift_cseg_ver_range`.
///
/// # Safety
/// `seg`, `xmin_lo`, `xmin_hi`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_ver_range(
    seg: *mut SiftColSegmentC,
    xmin_lo: *mut u32,
    xmin_hi: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let s = unsafe { &*seg };
        if vers_tag(s) {
            // SAFETY: `xmin_lo` and `xmin_hi` are valid.
            unsafe {
                *xmin_lo = s.entry.reserved;
                *xmin_hi = s.entry.reserved;
            }
        } else {
            // SAFETY: loads version header/units.
            let _ = unsafe { vers_units_impl(seg) }?;
            // SAFETY: `s.priv_ptr`, `xmin_lo`, `xmin_hi` are valid.
            unsafe {
                *xmin_lo = (*s.priv_ptr).vmin;
                *xmin_hi = (*s.priv_ptr).vmax;
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_ver_sum`.
///
/// # Safety
/// `seg`, `sum`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_ver_sum(
    seg: *mut SiftColSegmentC,
    u: u32,
    sum: *mut SiftColVerSumC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `sum` and `seg` are valid.
        let out = unsafe { &mut *sum };
        *out = SiftColVerSumC::default();
        // SAFETY: `seg` is valid.
        let s = unsafe { &*seg };
        if vers_tag(s) {
            out.any = true;
            out.xmin_lo = s.entry.reserved;
            out.xmin_hi = s.entry.reserved;
            // SAFETY: `s.hdr` is valid.
            out.cmin_hi = unsafe { (*s.hdr).sum_dl as u32 };
            return Ok(());
        }
        // SAFETY: `seg` is valid.
        if !unsafe { sift_cseg_vers(seg) } {
            return Ok(());
        }
        // SAFETY: `u < s.nsb`.
        let vu_base = unsafe { vers_units_impl(seg) }?;
        // SAFETY: `u < s.nsb`.
        let vu = unsafe { &*vu_base.add(u as usize) };
        out.any = (vu.flags & VU_VEC) != 0;
        out.frozen_rows = (vu.flags & VU_VEC) == 0 || (vu.flags & VU_FROZEN) != 0;
        out.xmin_lo = vu.xmin_lo;
        out.xmin_hi = vu.xmin_hi;
        out.cmin_hi = vu.cmin_hi;
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_ver_unit`.
///
/// # Safety
/// `seg`, `xmin`, `cmin`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_ver_unit(
    seg: *mut SiftColSegmentC,
    u: u32,
    xmin: *mut u32,
    cmin: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `seg.sbdir[u]` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
        let sbref = unsafe { &*s.sbdir.add(u as usize) };
        let n = sbref.nrows;
        if vers_tag(s) {
            // SAFETY: `s.hdr`, `xmin`, and `cmin` cover `n` entries.
            let cm = unsafe { (*s.hdr).sum_dl as u32 };
            for i in 0..(n as usize) {
                // SAFETY: `i < n`.
                unsafe {
                    *xmin.add(i) = s.entry.reserved;
                    *cmin.add(i) = cm;
                }
            }
            return Ok(());
        }
        // SAFETY: `seg` is valid.
        if unsafe { sift_cseg_vers(seg) } {
            // SAFETY: loads version units.
            let vu_base = unsafe { vers_units_impl(seg) }?;
            // SAFETY: `u < s.nsb`.
            let vu = unsafe { &*vu_base.add(u as usize) };
            if (vu.flags & VU_VEC) != 0 {
                let total = (vu.xlen as usize) + (vu.clen as usize);
                let mut buf = vec![0u8; total];
                // SAFETY: reads version vector bytes from stream.
                let vblob_at = unsafe { (*s.priv_ptr).vblob_at };
                crate::guard::host_try(|eb| {
                    // SAFETY: `buf` has `total` writable bytes.
                    unsafe {
                        sift_r3_seg_read(seg, vblob_at + vu.off, total, buf.as_mut_ptr().cast(), eb)
                    }
                })?;
                // SAFETY: `sift_cver_decode` is a Rust FFI helper.
                let ok_x = unsafe { sift_cver_decode(buf.as_ptr(), vu.xlen as usize, n, xmin) };
                // SAFETY: `vu.xlen + vu.clen == buf.len()`.
                let ok_c = unsafe {
                    sift_cver_decode(
                        buf.as_ptr().add(vu.xlen as usize),
                        vu.clen as usize,
                        n,
                        cmin,
                    )
                };
                if !ok_x || !ok_c {
                    return Err(seg_corrupt(format!(
                        "The versions of unit {} (SB {}) do not decode as {} rows.",
                        u, sbref.id, n
                    )));
                }
                return Ok(());
            }
        }
        // SAFETY: zeroes `n` entries in `xmin` and `cmin`.
        unsafe {
            ptr::write_bytes(xmin, 0, n as usize);
            ptr::write_bytes(cmin, 0, n as usize);
        }
        Ok(())
    })
}

/* ---------- live.c ---------- */

unsafe fn seg_live_units(seg: &SiftColSegmentC) -> Vec<SiftLiveUnitC> {
    // SAFETY: `seg.hdr` and `seg.sbdir` cover `seg.nsb`.
    let sb_lo = unsafe { (*seg.hdr).sb_lo };
    let mut out = Vec::with_capacity(seg.nsb as usize);
    for u in 0..(seg.nsb as usize) {
        // SAFETY: `u < seg.nsb`.
        let r = unsafe { &*seg.sbdir.add(u) };
        out.push(SiftLiveUnitC {
            sbidx: r.id.wrapping_sub(sb_lo),
            nrows: r.nrows,
            rank_base: r.rank_base,
        });
    }
    out
}

/// FFI entrypoint for `sift_cseg_live_audit`.
///
/// # Safety
/// `seg`, `a`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_live_audit(
    seg: *mut SiftColSegmentC,
    a: *mut SiftLiveAuditC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let units = unsafe { seg_live_units(&*seg) };
        crate::guard::host_try(|eb| {
            // SAFETY: invokes `sift_live_audit` under `SIFT_HOST_TRY`.
            unsafe { sift_r3_live_audit(seg, units.as_ptr(), units.len() as u32, a, eb) }
        })
    })
}

/// FFI entrypoint for `sift_cseg_live_repair`.
///
/// # Safety
/// `seg`, `a`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_live_repair(
    seg: *mut SiftColSegmentC,
    a: *mut SiftLiveAuditC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let units = unsafe { seg_live_units(&*seg) };
        crate::guard::host_try(|eb| {
            // SAFETY: invokes `sift_live_repair` under `SIFT_HOST_TRY`.
            unsafe { sift_r3_live_repair(seg, units.as_ptr(), units.len() as u32, a, eb) }
        })
    })
}

/// FFI entrypoint for `sift_cseg_live_verify`.
///
/// # Safety
/// `seg` and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_live_verify(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut a = SiftLiveAuditC::default();
        // SAFETY: `seg` is valid.
        let units = unsafe { seg_live_units(&*seg) };
        crate::guard::host_try(|eb| {
            // SAFETY: invokes `sift_live_audit` under `SIFT_HOST_TRY`.
            unsafe { sift_r3_live_audit(seg, units.as_ptr(), units.len() as u32, &mut a, eb) }
        })?;
        let msg = if a.pages_damaged > 0 {
            Some(format!(
                "{} liveness pages, the first block {}, have a header or a special space (type, flags, reserved, generation) that is not that of a liveness page of the segment.\0",
                a.pages_damaged, a.first_damaged
            ))
        } else if a.units_lost > 0 {
            Some(format!(
                "{} units have a cleared liveness bit and no dirty bit: a scan reads their rows as live.\0",
                a.units_lost
            ))
        } else if a.ndead_header != a.cleared {
            Some(format!(
                "The liveness header counts {} dead rows, the liveness bits {}.\0",
                a.ndead_header, a.cleared
            ))
        } else {
            None
        };
        if let Some(m) = msg {
            crate::guard::host_try(|eb| {
                // SAFETY: raises `LIVE_CORRUPT` via `SIFT_HOST_TRY` so exact hint/detail is preserved.
                unsafe { sift_r3_live_corrupt_report(seg, m.as_ptr().cast(), eb) }
            })?;
        }
        Ok(())
    })
}

/* ---------- dict_ref.c ---------- */

/// FFI entrypoint for `seg_dict_ref_load`.
///
/// # Safety
/// `seg`, `mcxt`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_seg_dict_ref_load(
    seg: *mut SiftColSegmentC,
    col: c_int,
    at: u64,
    len: u64,
    mcxt: *mut HostMemCtx,
    out: *mut *mut SiftCDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut head = [0u32; 5];
        crate::guard::host_try(|eb| {
            // SAFETY: reads 20-byte `DICT_REF` header.
            unsafe {
                sift_r3_seg_read(seg, at, size_of::<[u32; 5]>(), head.as_mut_ptr().cast(), eb)
            }
        })?;
        let nbytes = sift_f1_store::dict::perm_bytes(head[1], head[2]) as u64;
        if head[1] == 0
            || head[2] < 1
            || head[2] > 32
            || head[3] == 0
            || (size_of::<[u32; 5]>() as u64) + nbytes > len
        {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} is malformed."
            )));
        }
        let mut packed = vec![0u8; (nbytes as usize) + size_of::<u64>()];
        crate::guard::host_try(|eb| {
            // SAFETY: reads `nbytes` of packed store codes.
            unsafe {
                sift_r3_seg_read(
                    seg,
                    at + (size_of::<[u32; 5]>() as u64),
                    nbytes as usize,
                    packed.as_mut_ptr().cast(),
                    eb,
                )
            }
        })?;

        let mut ks = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: opens keystore epoch under `SIFT_HOST_TRY`.
            unsafe { sift_r3_keystore_open_epoch(head[3], head[4], &mut ks, eb) }
        })?;

        // SAFETY: allocates plain dictionary in `mcxt`.
        let d = unsafe { sift_cdict_plain_begin(mcxt, head[1]) };
        let mut all: Vec<u8> = Vec::new();
        let read_res = (|| -> Result<(), SiftError> {
            for i in 0..head[1] {
                let code = ckeyed_get(&packed, (i as usize) * (head[2] as usize), head[2]);
                let mut slen = 0u32;
                let mut sptr = ptr::null();
                crate::guard::host_try(|eb| {
                    // SAFETY: looks up string in keystore under `SIFT_HOST_TRY`.
                    unsafe { sift_r3_keystore_string(ks, code, &mut slen, &mut sptr, eb) }
                })?;
                if (all.len() as u64) + u64::from(slen) > MAX_ALLOC_SIZE {
                    return Err(seg_corrupt(format!(
                        "The dictionary of leaf {col} is malformed."
                    )));
                }
                // SAFETY: `(*d).off` has `head[1] + 1` entries.
                unsafe { *(*d).off.add(i as usize) = all.len() as u32 };
                if slen > 0 {
                    // SAFETY: `sptr` is readable for `slen` bytes.
                    let slice =
                        unsafe { core::slice::from_raw_parts(sptr.cast::<u8>(), slen as usize) };
                    all.extend_from_slice(slice);
                }
            }
            Ok(())
        })();
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: always closes keystore even on error.
        let close_st = unsafe { sift_r3_keystore_close(ks, &mut eb2) };
        read_res?;
        check_host_st(close_st, &eb2)?;

        // SAFETY: finalizes plain dictionary offsets and bytes.
        unsafe { *(*d).off.add(head[1] as usize) = all.len() as u32 };
        // SAFETY: `sift_cdict_plain_bytes` allocates byte buffer in `mcxt`.
        if !unsafe { sift_cdict_plain_bytes(d, mcxt, all.len() as u64) } {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} is malformed."
            )));
        }
        if !all.is_empty() {
            // SAFETY: `(*d).bytes` has `all.len()` writable bytes.
            unsafe { ptr::copy_nonoverlapping(all.as_ptr(), (*d).bytes.cast::<u8>(), all.len()) };
        }
        // SAFETY: validates plain dictionary.
        if !unsafe { sift_cdict_plain_valid(d) } {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} is malformed."
            )));
        }
        // SAFETY: `out` is valid.
        unsafe { *out = d };
        Ok(())
    })
}

/* ---------- dictkeep.c ---------- */

unsafe fn look_boff(l: &mut DictLookC, b: u32) -> Result<[u32; 2], SiftError> {
    if l.boffw.is_null() || b < l.boffw_b0 || b + 1 >= l.boffw_b0 + l.boffw_n {
        let nblk = u64::from(l.n).div_ceil(DICT_BLOCK as u64);
        let k = if b == l.boffw_last1 {
            BOFF_WIN.min((nblk as u32) + 1 - b)
        } else {
            2
        };
        if l.boffw.is_null() {
            // SAFETY: allocates block-offset window in `l.seg.mcxt`.
            l.boffw = unsafe {
                host_alloc(
                    (*l.seg).mcxt,
                    (BOFF_WIN as usize) * size_of::<u32>(),
                    4,
                    false,
                )
            }
            .cast();
        }
        crate::guard::host_try(|eb| {
            // SAFETY: reads `k` offsets into `l.boffw`.
            unsafe {
                sift_r3_seg_read(
                    l.seg,
                    l.boff_at + u64::from(b) * (size_of::<u32>() as u64),
                    (k as usize) * size_of::<u32>(),
                    l.boffw.cast(),
                    eb,
                )
            }
        })?;
        l.boffw_b0 = b;
        l.boffw_n = k;
    }
    l.boffw_last1 = b + 1;
    let idx = (b - l.boffw_b0) as usize;
    // SAFETY: `idx + 1 < l.boffw_n`.
    Ok(unsafe { [*l.boffw.add(idx), *l.boffw.add(idx + 1)] })
}

pub(crate) unsafe fn look_load_impl(l: &mut DictLookC, b: u32) -> Result<(), SiftError> {
    let cnt = (DICT_BLOCK as u32).min(l.n - b * (DICT_BLOCK as u32));
    // SAFETY: `l` is valid.
    let o = unsafe { look_boff(l, b) }?;
    if o[1] < o[0]
        || (o[1] - o[0]) < (DICT_BLOCK_HEAD as u32)
        || ((o[1] - o[0]) as usize) > l.blkz.len()
        || u64::from(o[1]) > l.blk_len
    {
        return Err(seg_corrupt(format!(
            "The dictionary of leaf {} is malformed.",
            l.col
        )));
    }
    let blen = (o[1] - o[0]) as usize;
    crate::guard::host_try(|eb| {
        // SAFETY: reads compressed block into `l.blkz`.
        unsafe {
            sift_r3_seg_read(
                l.seg,
                l.blk_at + u64::from(o[0]),
                blen,
                l.blkz.as_mut_ptr().cast(),
                eb,
            )
        }
    })?;
    let rawlen = u32::from(l.blkz[2]) | (u32::from(l.blkz[3]) << 8);
    if (rawlen as usize) > DICT_BLOCK_RAW_MAX {
        return Err(seg_corrupt(format!(
            "The dictionary of leaf {} is malformed.",
            l.col
        )));
    }
    let alg = l.blkz[0];
    if alg == 0 {
        if blen - DICT_BLOCK_HEAD != (rawlen as usize) {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {} is malformed.",
                l.col
            )));
        }
        l.blkraw[..(rawlen as usize)]
            .copy_from_slice(&l.blkz[DICT_BLOCK_HEAD..DICT_BLOCK_HEAD + (rawlen as usize)]);
    } else if alg != SIFT_CC_ALG_ZSTD && alg != SIFT_CC_ALG_LZ4 {
        return Err(seg_corrupt(format!(
            "The dictionary of leaf {} is malformed.",
            l.col
        )));
    } else {
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: checks codec availability and decompresses under `SIFT_HOST_TRY`.
            unsafe {
                sift_colz_decompress(
                    alg,
                    c"dictionary block".as_ptr(),
                    l.blkz.as_ptr().add(DICT_BLOCK_HEAD),
                    blen - DICT_BLOCK_HEAD,
                    l.blkraw.as_mut_ptr(),
                    rawlen as usize,
                    &mut ok,
                    eb,
                )
            }
        })?;
        if !ok {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {} is malformed.",
                l.col
            )));
        }
    }
    if l.fixed != 0 {
        if rawlen != cnt * l.fixed {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {} is malformed.",
                l.col
            )));
        }
        for i in 0..=cnt {
            l.blkoff[i as usize] = (i * l.fixed) as u16;
        }
    } else {
        if rawlen < cnt {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {} is malformed.",
                l.col
            )));
        }
        let mut pos = 0u32;
        for i in 0..cnt {
            l.blkoff[i as usize] = (cnt + pos) as u16;
            pos += u32::from(l.blkraw[i as usize]);
        }
        l.blkoff[cnt as usize] = (cnt + pos) as u16;
        if cnt + pos != rawlen {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {} is malformed.",
                l.col
            )));
        }
    }
    l.blkno = b;
    l.loads += 1;
    if !l.bc.is_null() {
        let cost = if alg == 0 {
            DICT_READ_COST
        } else if alg == SIFT_CC_ALG_LZ4 {
            DICT_LZ4_COST
        } else {
            DICT_ZSTD_COST
        };
        // SAFETY: `l.bc` is valid.
        unsafe { (*l.bc).spent += cost };
    }
    Ok(())
}

/// FFI entrypoint for `sift_cseg_look_block`.
///
/// # Safety
/// `l` and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_look_block(
    l: *mut DictLookC,
    b: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller guarantees valid `l`.
        let l = unsafe { &mut *l };
        let cnt = ((DICT_BLOCK as u32).min(l.n - b * (DICT_BLOCK as u32))) as usize;
        if !l.kept.is_null() {
            for i in 0..LOOK_KEEP {
                // SAFETY: `l.kept` has `LOOK_KEEP` entries.
                let k = unsafe { &*l.kept.add(i) };
                if k.b1 == b + 1 {
                    l.blkoff[..=cnt].copy_from_slice(&k.off[..=cnt]);
                    let rlen = usize::from(k.off[cnt]);
                    // SAFETY: `k.raw` has at least `rlen` bytes.
                    let src = unsafe { core::slice::from_raw_parts(k.raw, rlen) };
                    l.blkraw[..rlen].copy_from_slice(src);
                    l.blkno = b;
                    return Ok(());
                }
            }
        }
        // SAFETY: `l` is valid.
        unsafe { look_load_impl(l, b) }?;
        if l.blkz[0] == 0 {
            return Ok(());
        }
        #[cfg(feature = "testing")]
        // SAFETY: testing counter updated single-threaded per backend.
        unsafe {
            crate::r3_f1_bm_ffi::seg::sift_cseg_dict_blocks += 1;
        }
        if l.kept.is_null() {
            // SAFETY: allocates `LOOK_KEEP` ring slots in `l.seg.mcxt`.
            l.kept = unsafe {
                host_alloc(
                    (*l.seg).mcxt,
                    LOOK_KEEP * size_of::<LookKeptC>(),
                    align_of::<LookKeptC>(),
                    true,
                )
            }
            .cast();
        }
        let slot = (l.kept_ring as usize) % LOOK_KEEP;
        l.kept_ring = l.kept_ring.wrapping_add(1);
        // SAFETY: `slot < LOOK_KEEP`.
        let k = unsafe { &mut *l.kept.add(slot) };
        let need = usize::from(l.blkoff[cnt]);
        if (k.cap as usize) < need {
            // SAFETY: allocates or grows `k.raw` in `l.seg.mcxt`.
            k.raw = unsafe {
                if k.raw.is_null() {
                    host_alloc((*l.seg).mcxt, need.max(1), 1, false)
                } else {
                    host_realloc(k.raw.cast(), need.max(1))
                }
            }
            .cast();
            k.cap = need as u32;
        }
        k.off[..=cnt].copy_from_slice(&l.blkoff[..=cnt]);
        if need > 0 {
            // SAFETY: `k.raw` has `need` writable bytes.
            unsafe { ptr::copy_nonoverlapping(l.blkraw.as_ptr(), k.raw, need) };
        }
        k.b1 = b + 1;
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_inplace`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_dict_inplace(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg`, `seg.schema`, and `seg.priv_ptr` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
        let pv = unsafe { &*s.priv_ptr };
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        if unsafe { (*(*s.schema).cols.add(col as usize)).store } != SIFT_COLS_STR {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `pv.dict` covers `ncols`.
        let dslot = unsafe { pv.dict.add(col as usize) };
        // SAFETY: `dslot` is valid.
        if unsafe { (*dslot).is_null() } {
            // SAFETY: `sift_cseg_dict_peek` is a Rust FFI helper.
            unsafe { *dslot = sift_cseg_dict_peek(seg.cast(), col).cast() };
        }
        let mut ans = false;
        // SAFETY: `dslot` is valid.
        if unsafe { (*dslot).is_null() } {
            let mut look = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: calls `seg_dict_look` under `SIFT_HOST_TRY`.
                unsafe { sift_r3_seg_dict_look(seg, col, &mut look, eb) }
            })?;
            // SAFETY: `look` is null or valid `DictLookC`.
            ans = !look.is_null() && unsafe { (*look).blocked };
        }
        // SAFETY: `out` is valid.
        unsafe { *out = ans };
        Ok(())
    })
}
