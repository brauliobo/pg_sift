use crate::abi::bm::{
    SIFT_COL_FORMAT_VERS, SIFT_SEC_DOCMAP, SIFT_SEG_VERS, VERS_MAGIC, VU_FROZEN, VU_VEC,
    VersHeaderC, VersUnitC,
};
use crate::common::host_out;
use crate::core::ver::sift_cver_decode;
use crate::host::sift_cseg_dict_peek;
use crate::seg::core::seg_read_impl;
use crate::seg::{
    DICT_BLOCK, DICT_BLOCK_HEAD, DICT_BLOCK_RAW_MAX, DICT_LZ4_COST, DICT_READ_COST, DICT_ZSTD_COST,
    DictLookC, LOOK_KEEP, LookKeptC, SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD, SiftColSegmentC,
    SiftLiveAuditC, SiftLiveUnitC, ckeyed_get, seg_corrupt, seg_sec_ref, sift_colz_decompress,
    sift_r3_keystore_close, sift_r3_keystore_open_epoch, sift_r3_keystore_string,
    sift_r3_live_audit, sift_r3_live_corrupt_report, sift_r3_live_repair, sift_r3_seg_dict_look,
};
use crate::table::col::api::SIFT_COLS_STR;
use crate::table::col::dict::{
    SiftCDictC, sift_cdict_plain_begin, sift_cdict_plain_bytes, sift_cdict_plain_valid,
};
use crate::table::host_helpers::{host_alloc, host_realloc};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
const BOFF_WIN: u32 = 256;
use crate::abi::consts::MAX_ALLOC_SIZE;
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
pub unsafe fn sift_cseg_vers(s: &SiftColSegmentC) -> bool {
    unsafe { vers_tag(s) || ((s.entry.flags & SIFT_SEG_VERS) != 0 && (&*s.priv_ptr).vers_len > 0) }
}
pub(crate) unsafe fn vers_units_impl(
    seg: *mut SiftColSegmentC,
) -> Result<*const VersUnitC, SiftError> {
    unsafe {
        let s = &mut *seg;
        let pv = &mut *s.priv_ptr;
        if !pv.vu.is_null() {
            return Ok(pv.vu);
        }
        if pv.vers_len == 0 {
            return Err(seg_corrupt("The segment has no version section."));
        }
        let doc_off = seg_sec_ref(s, SIFT_SEC_DOCMAP).off;
        let at = doc_off + (pv.vers_at as u64);
        let dirsz = (s.nsb as usize) * size_of::<VersUnitC>();
        let h: VersHeaderC = super::sets::seg_read_struct(seg, at)?;
        if h.magic != VERS_MAGIC
            || h.version != 1
            || h.nsb != s.nsb
            || (size_of::<VersHeaderC>() as u64) + (dirsz as u64) + h.blob_bytes
                > (pv.vers_len as u64)
        {
            return Err(seg_corrupt(format!(
                "The version section starts with 0x{:08x}, version {}, {} units, {} bytes of vectors.",
                h.magic, h.version, h.nsb, h.blob_bytes
            )));
        }
        let vu: *mut VersUnitC = host_alloc(s.mcxt, dirsz.max(1), 8, false).cast();
        seg_read_impl(
            seg,
            at + (size_of::<VersHeaderC>() as u64),
            dirsz,
            vu.cast(),
        )?;
        for (u, v) in opt_slice(vu, s.nsb as usize).iter().enumerate() {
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
}
pub unsafe fn sift_rs_cseg_ver_range(
    seg: *mut SiftColSegmentC,
    xmin_lo: *mut u32,
    xmin_hi: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let s = &*seg;
        if vers_tag(s) {
            *xmin_lo = s.entry.reserved;
            *xmin_hi = s.entry.reserved;
        } else {
            let _ = vers_units_impl(seg)?;
            let pv = &*s.priv_ptr;
            *xmin_lo = pv.vmin;
            *xmin_hi = pv.vmax;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_ver_sum(
    seg: *mut SiftColSegmentC,
    u: u32,
    sum: *mut SiftColVerSumC,
) -> Result<(), SiftError> {
    unsafe {
        let out = &mut *sum;
        *out = SiftColVerSumC::default();
        let s = &*seg;
        if vers_tag(s) {
            out.any = true;
            out.xmin_lo = s.entry.reserved;
            out.xmin_hi = s.entry.reserved;
            out.cmin_hi = (&*s.hdr).sum_dl as u32;
            return Ok(());
        }
        if !sift_cseg_vers(s) {
            return Ok(());
        }
        let vu_base = vers_units_impl(seg)?;
        let vu = &opt_slice(vu_base, s.nsb as usize)[u as usize];
        out.any = (vu.flags & VU_VEC) != 0;
        out.frozen_rows = (vu.flags & VU_VEC) == 0 || (vu.flags & VU_FROZEN) != 0;
        out.xmin_lo = vu.xmin_lo;
        out.xmin_hi = vu.xmin_hi;
        out.cmin_hi = vu.cmin_hi;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_ver_unit(
    seg: *mut SiftColSegmentC,
    u: u32,
    xmin: *mut u32,
    cmin: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let s = &*seg;
        let sbref = &opt_slice(s.sbdir, s.nsb as usize)[u as usize];
        let n = sbref.nrows;
        if vers_tag(s) {
            let cm = (&*s.hdr).sum_dl as u32;
            opt_slice_mut(xmin, n as usize).fill(s.entry.reserved);
            opt_slice_mut(cmin, n as usize).fill(cm);
            return Ok(());
        }
        if sift_cseg_vers(s) {
            let vu_base = vers_units_impl(seg)?;
            let vu = &opt_slice(vu_base, s.nsb as usize)[u as usize];
            if (vu.flags & VU_VEC) != 0 {
                let total = (vu.xlen as usize) + (vu.clen as usize);
                let mut buf = vec![0u8; total];
                let vblob_at = (&*s.priv_ptr).vblob_at;
                seg_read_impl(seg, vblob_at + vu.off, total, buf.as_mut_ptr())?;
                let ok_x = sift_cver_decode(buf.as_ptr(), vu.xlen as usize, n, xmin);
                let ok_c = sift_cver_decode(
                    buf.as_ptr().add(vu.xlen as usize),
                    vu.clen as usize,
                    n,
                    cmin,
                );
                if !ok_x || !ok_c {
                    return Err(seg_corrupt(format!(
                        "The versions of unit {} (SB {}) do not decode as {} rows.",
                        u, sbref.id, n
                    )));
                }
                return Ok(());
            }
        }
        sift_pg_base::zero::zero_slice(xmin, n as usize);
        sift_pg_base::zero::zero_slice(cmin, n as usize);
        Ok(())
    }
}
/* ---------- live.c ---------- */
fn seg_live_units(seg: &SiftColSegmentC) -> Vec<SiftLiveUnitC> {
    unsafe {
        let sb_lo = (&*seg.hdr).sb_lo;
        let mut out = Vec::with_capacity(seg.nsb as usize);
        for r in opt_slice(seg.sbdir, seg.nsb as usize) {
            out.push(SiftLiveUnitC {
                sbidx: r.id.wrapping_sub(sb_lo),
                nrows: r.nrows,
                rank_base: r.rank_base,
            });
        }
        out
    }
}
pub(crate) unsafe fn sift_rs_cseg_live_audit(
    seg: *mut SiftColSegmentC,
    a: &mut SiftLiveAuditC,
) -> Result<(), SiftError> {
    unsafe {
        let units = seg_live_units(&*seg);
        sift_r3_live_audit(seg, units.as_ptr(), units.len() as u32, a)
    }
}
pub(crate) unsafe fn sift_rs_cseg_live_repair(
    seg: *mut SiftColSegmentC,
    a: &mut SiftLiveAuditC,
) -> Result<(), SiftError> {
    unsafe {
        let units = seg_live_units(&*seg);
        sift_r3_live_repair(seg, units.as_ptr(), units.len() as u32, a)
    }
}
pub unsafe fn sift_rs_cseg_live_verify(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    unsafe {
        let mut a = SiftLiveAuditC::default();
        let units = seg_live_units(&*seg);
        sift_r3_live_audit(seg, units.as_ptr(), units.len() as u32, &mut a)?;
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
            sift_r3_live_corrupt_report(seg, m.as_ptr().cast())?;
        }
        Ok(())
    }
}
/* ---------- dict_ref.c ---------- */
pub unsafe fn sift_rs_seg_dict_ref_load(
    seg: *mut SiftColSegmentC,
    col: c_int,
    at: u64,
    len: u64,
    mcxt: *mut HostMemCtx,
    out: &mut *mut SiftCDictC,
) -> Result<(), SiftError> {
    unsafe {
        let mut head = [0u32; 5];
        seg_read_impl(seg, at, size_of::<[u32; 5]>(), head.as_mut_ptr().cast())?;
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
        seg_read_impl(
            seg,
            at + (size_of::<[u32; 5]>() as u64),
            nbytes as usize,
            packed.as_mut_ptr(),
        )?;
        let ks = host_out(ptr::null_mut(), |output, err| {
            sift_r3_keystore_open_epoch(head[3], head[4], output, err)
        })?;
        let d = sift_cdict_plain_begin(mcxt, head[1]);
        let d_off = opt_slice_mut((&*d).off, (head[1] as usize) + 1);
        let mut all: Vec<u8> = Vec::new();
        let read_res = (|| -> Result<(), SiftError> {
            for (i, slot) in d_off.iter_mut().enumerate().take(head[1] as usize) {
                let code = ckeyed_get(&packed, i * (head[2] as usize), head[2]);
                let mut slen = 0u32;
                let sptr = sift_pg_base::guard::result_out(ptr::null(), |output| {
                    sift_r3_keystore_string(ks, code, &mut slen, output)
                })?;
                if (all.len() as u64) + u64::from(slen) > MAX_ALLOC_SIZE as u64 {
                    return Err(seg_corrupt(format!(
                        "The dictionary of leaf {col} is malformed."
                    )));
                }
                *slot = all.len() as u32;
                if slen > 0 {
                    let s_u8: *const u8 = sptr.cast();
                    all.extend_from_slice(opt_slice(s_u8, slen as usize));
                }
            }
            Ok(())
        })();
        let close_res = sift_r3_keystore_close(ks);
        read_res?;
        close_res?;
        d_off[head[1] as usize] = all.len() as u32;
        if !sift_cdict_plain_bytes(d, mcxt, all.len() as u64) {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} is malformed."
            )));
        }
        if !all.is_empty() {
            sift_pg_base::guard::write_slice((&*d).bytes, all.as_ref());
        }
        if !sift_cdict_plain_valid(d) {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} is malformed."
            )));
        }
        *out = d;
        Ok(())
    }
}
/* ---------- dictkeep.c ---------- */
fn look_boff(l: &mut DictLookC, b: u32) -> Result<[u32; 2], SiftError> {
    unsafe {
        if l.boffw.is_null() || b < l.boffw_b0 || b + 1 >= l.boffw_b0 + l.boffw_n {
            let nblk = u64::from(l.n).div_ceil(DICT_BLOCK as u64);
            let k = if b == l.boffw_last1 {
                BOFF_WIN.min((nblk as u32) + 1 - b)
            } else {
                2
            };
            if l.boffw.is_null() {
                l.boffw = host_alloc(
                    (&*l.seg).mcxt,
                    (BOFF_WIN as usize) * size_of::<u32>(),
                    4,
                    false,
                )
                .cast();
            }
            seg_read_impl(
                l.seg,
                l.boff_at + u64::from(b) * (size_of::<u32>() as u64),
                (k as usize) * size_of::<u32>(),
                l.boffw.cast(),
            )?;
            l.boffw_b0 = b;
            l.boffw_n = k;
        }
        l.boffw_last1 = b + 1;
        let idx = (b - l.boffw_b0) as usize;
        let boff = opt_slice(l.boffw, l.boffw_n as usize);
        Ok([boff[idx], boff[idx + 1]])
    }
}
pub(crate) fn look_load_impl(l: &mut DictLookC, b: u32) -> Result<(), SiftError> {
    unsafe {
        let cnt = (DICT_BLOCK as u32).min(l.n - b * (DICT_BLOCK as u32));
        let o = look_boff(l, b)?;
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
        seg_read_impl(l.seg, l.blk_at + u64::from(o[0]), blen, l.blkz.as_mut_ptr())?;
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
            let ok = host_out(false, |output, err| {
                sift_colz_decompress(
                    alg,
                    c"dictionary block".as_ptr(),
                    l.blkz.as_ptr().add(DICT_BLOCK_HEAD),
                    blen - DICT_BLOCK_HEAD,
                    l.blkraw.as_mut_ptr(),
                    rawlen as usize,
                    output,
                    err,
                )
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
        if let Some(bcr) = l.bc.as_mut() {
            let cost = if alg == 0 {
                DICT_READ_COST
            } else if alg == SIFT_CC_ALG_LZ4 {
                DICT_LZ4_COST
            } else {
                DICT_ZSTD_COST
            };
            bcr.spent += cost;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_look_block(l: *mut DictLookC, b: u32) -> Result<(), SiftError> {
    unsafe {
        let l = &mut *l;
        let cnt = ((DICT_BLOCK as u32).min(l.n - b * (DICT_BLOCK as u32))) as usize;
        if !l.kept.is_null() {
            for k in sift_pg_base::guard::opt_slice(l.kept, LOOK_KEEP) {
                if k.b1 == b + 1 {
                    l.blkoff[..=cnt].copy_from_slice(&k.off[..=cnt]);
                    let rlen = usize::from(k.off[cnt]);
                    let src = crate::guard::opt_slice(k.raw, rlen);
                    l.blkraw[..rlen].copy_from_slice(src);
                    l.blkno = b;
                    return Ok(());
                }
            }
        }
        look_load_impl(l, b)?;
        if l.blkz[0] == 0 {
            return Ok(());
        }
        #[cfg(feature = "testing")]
        {
            sift_pg_col::test::gucs::SIFT_CSEG_DICT_BLOCKS
                .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        let seg_mcxt = (&*l.seg).mcxt;
        if l.kept.is_null() {
            l.kept = host_alloc(
                seg_mcxt,
                LOOK_KEEP * size_of::<LookKeptC>(),
                align_of::<LookKeptC>(),
                true,
            )
            .cast();
        }
        let slot = (l.kept_ring as usize) % LOOK_KEEP;
        l.kept_ring = l.kept_ring.wrapping_add(1);
        let k = &mut opt_slice_mut(l.kept, LOOK_KEEP)[slot];
        let need = usize::from(l.blkoff[cnt]);
        if (k.cap as usize) < need {
            k.raw = (if k.raw.is_null() {
                host_alloc(seg_mcxt, need.max(1), 1, false)
            } else {
                host_realloc(k.raw.cast(), need.max(1))
            })
            .cast();
            k.cap = need as u32;
        }
        k.off[..=cnt].copy_from_slice(&l.blkoff[..=cnt]);
        if need > 0 {
            sift_pg_base::guard::copy_opt(l.blkraw.as_ptr(), k.raw, need);
        }
        k.b1 = b + 1;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_dict_inplace(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &*seg;
        let sc = &*s.schema;
        let ncols = sc.ncols as usize;
        if opt_slice(sc.cols, ncols)[col as usize].store != SIFT_COLS_STR {
            *out = false;
            return Ok(());
        }
        let pv = &*s.priv_ptr;
        let dict_sl = opt_slice_mut(pv.dict, ncols);
        let c = col as usize;
        if dict_sl[c].is_null() {
            dict_sl[c] = sift_cseg_dict_peek(seg.cast(), col).cast();
        }
        let mut ans = false;
        if dict_sl[c].is_null() {
            let mut look = ptr::null_mut();
            sift_r3_seg_dict_look(seg, col, &mut look)?;
            ans = look.as_ref().is_some_and(|lr| lr.blocked);
        }
        *out = ans;
        Ok(())
    }
}
