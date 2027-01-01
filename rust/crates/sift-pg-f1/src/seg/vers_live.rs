use crate::abi::bm::{
    SIFT_COL_FORMAT_VERS, SIFT_SEC_DOCMAP, SIFT_SEG_VERS, VERS_MAGIC, VU_FROZEN, VU_VEC, VersHeaderC, VersUnitC,
};
use crate::abi::consts::MAX_ALLOC_SIZE;
use crate::common::host_out;
use crate::core::ver::sift_cver_decode;
use crate::lane::live_repair::{sift_rs_f1_live_audit, sift_rs_f1_live_repair};
use crate::seg::dict::{borrow_lookup, plain_dict};
use crate::seg::dict_exports::{DictPeekResult, dict_peek_or_look};
use crate::seg::segment::Segment;
use crate::seg::{
    BOFF_WIN, DICT_BLOCK, DICT_BLOCK_HEAD, DICT_LZ4_COST, DICT_READ_COST, DICT_ZSTD_COST, DictLookC, KeptBlock,
    LOOK_KEEP, SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD, ckeyed_get, seg_corrupt, sift_r3_keystore_close,
    sift_r3_keystore_string,
};
use crate::table::col::dict::SiftCDictC;
use core::ffi::c_int;
use core::mem::{ManuallyDrop, size_of};
use core::ptr;
use sift_f1_store::live_audit::{CSiftLiveAudit, CSiftLiveUnit};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_table_f1::mvcc::VerSum;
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
    sift_rs_f1_live_audit(&seg.live_pages(), &units)
}
pub(crate) fn live_repair(seg: Segment<'_>) -> Result<CSiftLiveAudit, SiftError> {
    let units = live_units(seg);
    sift_rs_f1_live_repair(&seg.live_pages(), &units)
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
        unsafe {
            crate::leaf::pg::damage_index(core::ptr::from_ref(seg.record()).cast_mut().cast(), m.as_ptr().cast())?
        };
    }
    Ok(())
}
/* ---------- dict_ref.c ---------- */
pub(crate) fn dict_ref_load<'cx>(
    seg: Segment<'_>,
    col: c_int,
    at: u64,
    len: u64,
    mcxt: McxtRef<'cx>,
) -> Result<&'cx mut SiftCDictC, SiftError> {
    let head: [u32; 5] = seg.read_one(at)?;
    let nbytes = sift_f1_store::dict::perm_bytes(head[1], head[2]) as u64;
    if head[1] == 0 || head[2] < 1 || head[2] > 32 || head[3] == 0 || (size_of::<[u32; 5]>() as u64) + nbytes > len {
        return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
    }
    let mut packed = vec![0u8; (nbytes as usize) + size_of::<u64>()];
    seg.read(at + (size_of::<[u32; 5]>() as u64), &mut packed[..nbytes as usize])?;
    plain_dict(mcxt, col, head[1], |d_off| {
        // SAFETY: the header identifies the keystore epoch and d_off covers all keys and the end offset.
        unsafe {
            let ks = host_out(ptr::null_mut(), |output, err| {
                crate::ks::run::sift_rs_ks_open_epoch(
                    head[3],
                    crate::abi::consts::ACCESS_SHARE_LOCK,
                    u64::from(head[4]),
                    output,
                    err,
                )
            })?;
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
                        all.extend_from_slice(opt_slice(sptr.cast::<u8>(), slen as usize));
                    }
                }
                Ok(())
            })();
            let close_res = sift_r3_keystore_close(ks);
            read_res?;
            close_res?;
            d_off[head[1] as usize] = all.len() as u32;
            Ok((all.len() as u64, move |data: &mut [u8]| {
                data.copy_from_slice(&all);
                Ok(())
            }))
        }
    })
}
fn look_boff<'s>(seg: Segment<'s>, l: &mut DictLookC<'s>, b: u32) -> Result<[u32; 2], SiftError> {
    let offsets = match &mut l.boffw {
        Some(window) => window,
        None => l.boffw.insert(seg.memory().alloc([0; BOFF_WIN])?),
    };
    if b < l.boffw_b0 || b + 1 >= l.boffw_b0 + l.boffw_n {
        let nblk = l.n.div_ceil(DICT_BLOCK as u32);
        let k = if b == l.boffw_last1 { (BOFF_WIN as u32).min(nblk + 1 - b) } else { 2 };
        seg.read(l.boff_at + u64::from(b) * 4, &mut offsets[..k as usize])?;
        l.boffw_b0 = b;
        l.boffw_n = k;
    }
    l.boffw_last1 = b + 1;
    let idx = (b - l.boffw_b0) as usize;
    Ok([offsets[idx], offsets[idx + 1]])
}
pub(crate) fn look_load_impl(l: &mut DictLookC<'_>, b: u32) -> Result<(), SiftError> {
    let seg = Segment::for_lookup(l);
    let cnt = (DICT_BLOCK as u32).min(l.n - b * (DICT_BLOCK as u32));
    let [start, end] = look_boff(seg, l, b)?;
    let malformed = || seg_corrupt(format!("The dictionary of leaf {} is malformed.", l.col));
    let blen = end.checked_sub(start).ok_or_else(malformed)? as usize;
    if !(DICT_BLOCK_HEAD..=l.blkz.len()).contains(&blen) || u64::from(end) > l.blk_len {
        return Err(malformed());
    }
    let block = &mut l.blkz[..blen];
    seg.read(l.blk_at + u64::from(start), block)?;
    let (header, stored) = block.split_at(DICT_BLOCK_HEAD);
    let rawlen = usize::from(u16::from_le_bytes([header[2], header[3]]));
    let raw = l.blkraw.get_mut(..rawlen).ok_or_else(malformed)?;
    let alg = header[0];
    match alg {
        0 if stored.len() == rawlen => raw.copy_from_slice(stored),
        SIFT_CC_ALG_ZSTD | SIFT_CC_ALG_LZ4 => {
            use crate::col::compress::{sift_colz_available, sift_colz_decompress};
            if !sift_colz_available(c_int::from(alg)) {
                return Err(SiftError::unsupported(format!("codec {alg} unavailable for dictionary block"), ""));
            }
            let ok = unsafe {
                sift_colz_decompress(
                    c_int::from(alg),
                    stored.as_ptr().cast(),
                    stored.len(),
                    raw.as_mut_ptr().cast(),
                    raw.len(),
                )
            };
            if !ok {
                return Err(malformed());
            }
        }
        _ => return Err(malformed()),
    }
    let count = cnt as usize;
    let offsets = &mut l.blkoff[..=count];
    if l.fixed != 0 {
        if rawlen != count * l.fixed as usize {
            return Err(malformed());
        }
        for (i, off) in offsets.iter_mut().enumerate() {
            *off = (i * l.fixed as usize) as u16;
        }
    } else {
        let lengths = raw.get(..count).ok_or_else(malformed)?;
        let mut pos = count;
        for (off, &len) in offsets.iter_mut().zip(lengths) {
            *off = pos as u16;
            pos += usize::from(len);
        }
        if pos != rawlen {
            return Err(malformed());
        }
        offsets[count] = pos as u16;
    }
    l.blkno = b;
    l.loads += 1;
    if let Some(bc) = l.bc {
        let cost = if alg == 0 {
            DICT_READ_COST
        } else if alg == SIFT_CC_ALG_LZ4 {
            DICT_LZ4_COST
        } else {
            DICT_ZSTD_COST
        };
        bc.spent.set(bc.spent.get() + cost);
    }
    Ok(())
}
pub(crate) fn look_block(l: &mut DictLookC<'_>, b: u32) -> Result<(), SiftError> {
    let cnt = DICT_BLOCK.min(l.n as usize - b as usize * DICT_BLOCK);
    if let Some(k) = l.kept.as_ref().and_then(|slots| slots.iter().flatten().find(|k| k.block == b)) {
        l.blkoff[..=cnt].copy_from_slice(&k.off[..=cnt]);
        let len = usize::from(k.off[cnt]);
        l.blkraw[..len].copy_from_slice(&k.bytes[..len]);
        l.blkno = b;
        return Ok(());
    }
    look_load_impl(l, b)?;
    if l.blkz[0] == 0 {
        return Ok(());
    }
    #[cfg(feature = "testing")]
    sift_pg_col::test::gucs::SIFT_CSEG_DICT_BLOCKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let memory = Segment::for_lookup(l).memory();
    let slots = match &mut l.kept {
        Some(slots) => slots,
        None => l.kept.insert(memory.alloc([const { None }; LOOK_KEEP])?),
    };
    let slot = &mut slots[l.kept_ring as usize % LOOK_KEEP];
    let need = usize::from(l.blkoff[cnt]);
    let bytes = match slot.take() {
        Some(k) if k.bytes.len() >= need => k.bytes,
        old => {
            drop(old.map(|k| ManuallyDrop::into_inner(k.bytes)));
            ManuallyDrop::new(memory.zeroed_slice(need)?)
        }
    };
    let k = slot.insert(KeptBlock { block: b, off: l.blkoff, bytes });
    k.bytes[..need].copy_from_slice(&l.blkraw[..need]);
    l.kept_ring = l.kept_ring.wrapping_add(1);
    Ok(())
}
pub(crate) fn dict_inplace(seg: Segment<'_>, col: c_int) -> Result<bool, SiftError> {
    Ok(matches!(dict_peek_or_look(seg, col)?, DictPeekResult::Look(Some(look)) if borrow_lookup(look).blocked))
}
