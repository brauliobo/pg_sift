use crate::abi::bm::{
    SIFT_COL_FORMAT_VERS, SIFT_SEC_DOCMAP, SIFT_SEG_VERS, VERS_MAGIC, VU_FROZEN, VU_VEC, VersHeaderC, VersUnitC,
};
use crate::common::host_out;
use crate::core::ver::sift_cver_decode;
use crate::host::sift_cseg_dict_peek;
use crate::lane::live_repair::{sift_rs_f1_live_audit, sift_rs_f1_live_repair};
use crate::seg::core::{change_leaf, leaf_state, seg_read_impl};
use crate::seg::segment::Segment;
use crate::seg::{
    DICT_BLOCK, DICT_BLOCK_HEAD, DICT_BLOCK_RAW_MAX, DICT_LZ4_COST, DICT_READ_COST, DICT_ZSTD_COST, DictLookC,
    LOOK_KEEP, LookKeptC, SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD, SiftColSegmentC, ckeyed_get, seg_corrupt,
    sift_colz_decompress, sift_r3_keystore_close, sift_r3_keystore_open_epoch, sift_r3_keystore_string,
    sift_r3_live_corrupt_report, sift_r3_seg_dict_look,
};
use crate::table::col::api::SIFT_COLS_STR;
use crate::table::col::dict::{SiftCDictC, sift_cdict_plain_begin, sift_cdict_plain_bytes, sift_cdict_plain_valid};
use crate::table::host_helpers::{host_alloc, host_realloc};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f1_store::live_audit::{CSiftLiveAudit, CSiftLiveUnit};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::McxtOps;
use sift_table_f1::mvcc::VerSum;
const BOFF_WIN: u32 = 256;
use crate::abi::consts::MAX_ALLOC_SIZE;
/* ---------- vers.c ---------- */
#[inline]
fn vers_tag(seg: Segment<'_>) -> bool {
    seg.entry.format < SIFT_COL_FORMAT_VERS && seg.entry.reserved != 0
}
pub(crate) fn has_versions(seg: Segment<'_>) -> bool {
    vers_tag(seg) || ((seg.entry.flags & SIFT_SEG_VERS) != 0 && seg.state().vers_len.get() > 0)
}
pub(crate) fn version_units<'s>(seg: Segment<'s>) -> Result<&'s [VersUnitC], SiftError> {
    let state = seg.state();
    if let Some(units) = state.vu.get() {
        return Ok(units);
    }
    if state.vers_len.get() == 0 {
        return Err(seg_corrupt("The segment has no version section."));
    }
    let at = seg.section(SIFT_SEC_DOCMAP).off + (state.vers_at.get() as u64);
    let dirsz = (seg.nsb as usize) * size_of::<VersUnitC>();
    let h: VersHeaderC = seg.read_one(at)?;
    if h.magic != VERS_MAGIC
        || h.version != 1
        || h.nsb != seg.nsb
        || (size_of::<VersHeaderC>() as u64) + (dirsz as u64) + h.blob_bytes > (state.vers_len.get() as u64)
    {
        return Err(seg_corrupt(format!(
            "The version section starts with 0x{:08x}, version {}, {} units, {} bytes of vectors.",
            h.magic, h.version, h.nsb, h.blob_bytes
        )));
    }
    let mut vu = vec![VersUnitC::default(); seg.nsb as usize];
    seg.read(at + (size_of::<VersHeaderC>() as u64), &mut vu)?;
    for (u, v) in vu.iter().enumerate() {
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
    let stored = seg.memory().alloc_slice(&vu)?;
    state.vblob_at.set(at + (size_of::<VersHeaderC>() as u64) + (dirsz as u64));
    state.vblob_len.set(h.blob_bytes);
    state.vmin.set(h.min_xid);
    state.vmax.set(h.max_xid);
    state.vu.set(Some(stored));
    Ok(stored)
}
pub(crate) fn version_range(seg: Segment<'_>) -> Result<(u32, u32), SiftError> {
    if vers_tag(seg) {
        return Ok((seg.entry.reserved, seg.entry.reserved));
    }
    let _ = version_units(seg)?;
    let state = seg.state();
    Ok((state.vmin.get(), state.vmax.get()))
}
pub(crate) fn version_summary(seg: Segment<'_>, u: u32) -> Result<VerSum, SiftError> {
    if vers_tag(seg) {
        let xid = seg.entry.reserved;
        let cmin_hi = seg.header().sum_dl as u32;
        return Ok(VerSum { any: true, frozen_rows: false, xmin_lo: xid, xmin_hi: xid, cmin_hi });
    }
    if !has_versions(seg) {
        return Ok(VerSum::default());
    }
    let vu = &version_units(seg)?[u as usize];
    let any = (vu.flags & VU_VEC) != 0;
    let frozen_rows = !any || (vu.flags & VU_FROZEN) != 0;
    Ok(VerSum { any, frozen_rows, xmin_lo: vu.xmin_lo, xmin_hi: vu.xmin_hi, cmin_hi: vu.cmin_hi })
}
pub(crate) fn version_unit(seg: Segment<'_>, u: u32, xmin: &mut [u32], cmin: &mut [u32]) -> Result<(), SiftError> {
    let sbref = &seg.units()[u as usize];
    let n = sbref.nrows as usize;
    if vers_tag(seg) {
        let cm = seg.header().sum_dl as u32;
        xmin[..n].fill(seg.entry.reserved);
        cmin[..n].fill(cm);
        return Ok(());
    }
    if has_versions(seg) {
        let vu = &version_units(seg)?[u as usize];
        if (vu.flags & VU_VEC) != 0 {
            let total = (vu.xlen as usize) + (vu.clen as usize);
            let mut buf = vec![0u8; total];
            seg.read(seg.state().vblob_at.get() + vu.off, &mut buf)?;
            // SAFETY: `buf` holds `vu.xlen + vu.clen` bytes, and `xmin`/`cmin` have room for `n` rows.
            let (ok_x, ok_c) = unsafe {
                (
                    sift_cver_decode(buf.as_ptr(), vu.xlen as usize, sbref.nrows, xmin.as_mut_ptr()),
                    sift_cver_decode(
                        buf.as_ptr().add(vu.xlen as usize),
                        vu.clen as usize,
                        sbref.nrows,
                        cmin.as_mut_ptr(),
                    ),
                )
            };
            if !ok_x || !ok_c {
                return Err(seg_corrupt(format!(
                    "The versions of unit {} (SB {}) do not decode as {} rows.",
                    u, sbref.id, sbref.nrows
                )));
            }
            return Ok(());
        }
    }
    xmin[..n].fill(0);
    cmin[..n].fill(0);
    Ok(())
}
/* ---------- live.c ---------- */
fn live_units(seg: Segment<'_>) -> Vec<CSiftLiveUnit> {
    let sb_lo = seg.header().sb_lo;
    seg.units()
        .iter()
        .map(|r| CSiftLiveUnit { sbidx: r.id.wrapping_sub(sb_lo), nrows: r.nrows, rank_base: r.rank_base })
        .collect()
}
pub(crate) fn live_audit(seg: Segment<'_>) -> Result<CSiftLiveAudit, SiftError> {
    let units = live_units(seg);
    sift_rs_f1_live_audit(&seg.state().live.get(), &units)
}
pub(crate) fn live_repair(seg: Segment<'_>) -> Result<CSiftLiveAudit, SiftError> {
    let units = live_units(seg);
    sift_rs_f1_live_repair(&seg.state().live.get(), &units)
}
pub(crate) fn live_verify(seg: Segment<'_>) -> Result<(), SiftError> {
    let a = live_audit(seg)?;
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
        Some(format!("The liveness header counts {} dead rows, the liveness bits {}.\0", a.ndead_header, a.cleared))
    } else {
        None
    };
    if let Some(m) = msg {
        // SAFETY: `seg` is an open segment, and `m` is NUL-terminated.
        unsafe { sift_r3_live_corrupt_report(seg.as_ptr(), m.as_ptr().cast())? };
    }
    Ok(())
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
        if head[1] == 0 || head[2] < 1 || head[2] > 32 || head[3] == 0 || (size_of::<[u32; 5]>() as u64) + nbytes > len
        {
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        }
        let mut packed = vec![0u8; (nbytes as usize) + size_of::<u64>()];
        seg_read_impl(seg, at + (size_of::<[u32; 5]>() as u64), nbytes as usize, packed.as_mut_ptr())?;
        let ks = host_out(ptr::null_mut(), |output, err| sift_r3_keystore_open_epoch(head[3], head[4], output, err))?;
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
                    return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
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
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        }
        if !all.is_empty() {
            sift_pg_base::guard::write_slice((&*d).bytes, all.as_ref());
        }
        if !sift_cdict_plain_valid(d) {
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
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
            let k = if b == l.boffw_last1 { BOFF_WIN.min((nblk as u32) + 1 - b) } else { 2 };
            if l.boffw.is_null() {
                l.boffw = host_alloc((&*l.seg).mcxt, (BOFF_WIN as usize) * size_of::<u32>(), 4, false).cast();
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
            return Err(seg_corrupt(format!("The dictionary of leaf {} is malformed.", l.col)));
        }
        let blen = (o[1] - o[0]) as usize;
        seg_read_impl(l.seg, l.blk_at + u64::from(o[0]), blen, l.blkz.as_mut_ptr())?;
        let rawlen = u32::from(l.blkz[2]) | (u32::from(l.blkz[3]) << 8);
        if (rawlen as usize) > DICT_BLOCK_RAW_MAX {
            return Err(seg_corrupt(format!("The dictionary of leaf {} is malformed.", l.col)));
        }
        let alg = l.blkz[0];
        if alg == 0 {
            if blen - DICT_BLOCK_HEAD != (rawlen as usize) {
                return Err(seg_corrupt(format!("The dictionary of leaf {} is malformed.", l.col)));
            }
            l.blkraw[..(rawlen as usize)]
                .copy_from_slice(&l.blkz[DICT_BLOCK_HEAD..DICT_BLOCK_HEAD + (rawlen as usize)]);
        } else if alg != SIFT_CC_ALG_ZSTD && alg != SIFT_CC_ALG_LZ4 {
            return Err(seg_corrupt(format!("The dictionary of leaf {} is malformed.", l.col)));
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
                return Err(seg_corrupt(format!("The dictionary of leaf {} is malformed.", l.col)));
            }
        }
        if l.fixed != 0 {
            if rawlen != cnt * l.fixed {
                return Err(seg_corrupt(format!("The dictionary of leaf {} is malformed.", l.col)));
            }
            for i in 0..=cnt {
                l.blkoff[i as usize] = (i * l.fixed) as u16;
            }
        } else {
            if rawlen < cnt {
                return Err(seg_corrupt(format!("The dictionary of leaf {} is malformed.", l.col)));
            }
            let mut pos = 0u32;
            for i in 0..cnt {
                l.blkoff[i as usize] = (cnt + pos) as u16;
                pos += u32::from(l.blkraw[i as usize]);
            }
            l.blkoff[cnt as usize] = (cnt + pos) as u16;
            if cnt + pos != rawlen {
                return Err(seg_corrupt(format!("The dictionary of leaf {} is malformed.", l.col)));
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
            sift_pg_col::test::gucs::SIFT_CSEG_DICT_BLOCKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        let seg_mcxt = (&*l.seg).mcxt;
        if l.kept.is_null() {
            l.kept = host_alloc(seg_mcxt, LOOK_KEEP * size_of::<LookKeptC>(), align_of::<LookKeptC>(), true).cast();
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
        let ncols = sc.ncols();
        if sc.cols()[col as usize].store != SIFT_COLS_STR {
            *out = false;
            return Ok(());
        }
        if leaf_state(seg, col).dict.is_null() {
            let dict = sift_cseg_dict_peek(seg.cast(), col).cast();
            change_leaf(seg, col, |leaf| leaf.dict = dict);
        }
        let mut ans = false;
        if leaf_state(seg, col).dict.is_null() {
            let mut look = ptr::null_mut();
            sift_r3_seg_dict_look(seg, col, &mut look)?;
            ans = look.as_ref().is_some_and(|lr| lr.blocked);
        }
        *out = ans;
        Ok(())
    }
}
