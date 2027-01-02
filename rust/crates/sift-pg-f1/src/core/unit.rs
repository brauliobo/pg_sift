use crate::core::unit_view::UnitView;
use crate::core::{
    COLK_MAGIC, COLK_TABFIRST, COLU_MAGIC, MAX_BLOCK_NUMBER, MAX_HEAP_TUPLES_PER_PAGE, SIFT_COL_UNIT_MAX_ROWS,
    SIFT_COLENC_ISTR, SIFT_COLENC_STRS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SiftCKeyedWalkC, SiftCUnitViewC,
};
use crate::table::col::api::SiftColDef;
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::{SIFT_COLK_SCALAR, SIFT_COLS_STR, SIFT_COLS_VAR};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::chunk::Chunk;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
pub(crate) const UNIT_HEAD: usize = 16 + SIFT_PAGEMASK_WORDS * 8;
pub(crate) const SIFT_CKEYED_BATCH: u32 = 64;
pub(crate) fn keyed_corrupt_err() -> SiftError {
    SiftError::corrupt_data("invalid column unit: the TID directory of a key-cut unit does not decode")
}
pub(crate) fn page_sparse_len_inner(v: &SiftCUnitViewC, p: u32) -> u32 {
    if v.keyed {
        return 0;
    }
    let np = v.npages as usize;
    let (mo, r0, r1) = unsafe {
        let rs = opt_slice(v.rowstart, np + 1);
        (opt_slice(v.maxoff, np)[p as usize], rs[p as usize], rs[p as usize + 1])
    };
    if u32::from(mo) == r1 - r0 { 0 } else { u32::from(mo).div_ceil(8) }
}
pub(crate) fn page_sparse_off(v: &SiftCUnitViewC, p: u32) -> u32 {
    let mut off = 0u32;
    for q in 0..p {
        off += page_sparse_len_inner(v, q);
    }
    off
}
pub(crate) fn page_offsets_plain(v: &SiftCUnitViewC, p: u32, bitmap: Option<&[u8]>, offs: &mut [u16]) {
    let mo = unsafe { opt_slice(v.maxoff, v.npages as usize)[p as usize] };
    let mut n = 0usize;
    for o in 1..=u32::from(mo) {
        let keep = match bitmap {
            None => true,
            Some(bm) => ((bm[((o - 1) / 8) as usize] >> ((o - 1) % 8)) & 1) != 0,
        };
        if keep {
            offs[n] = o as u16;
            n += 1;
        }
    }
}
pub(crate) fn sparse_valid(bm: &[u8], mo: u32, cnt: u32) -> bool {
    let nb = mo.div_ceil(8) as usize;
    if bm.len() < nb {
        return false;
    }
    let pop: u32 = bm[..nb].iter().map(|b| b.count_ones()).sum();
    let last_byte = bm[((mo - 1) / 8) as usize];
    let last_bit = (last_byte >> ((mo - 1) % 8)) & 1;
    let tail_zero = mo.is_multiple_of(8) || (last_byte >> (mo % 8)) == 0;
    pop == cnt && last_bit != 0 && tail_zero
}
pub(crate) fn chunk_fits_leaf(def: &SiftColDef, c: &Chunk<'_>) -> bool {
    let is_str = def.store == SIFT_COLS_STR && def.kind == SIFT_COLK_SCALAR;
    (c.enc == SIFT_COLENC_STRS) == (def.store == SIFT_COLS_VAR) && (c.enc != SIFT_COLENC_ISTR || is_str)
}
pub(crate) fn get_packed(p: &[u8], n: u32, bits: u32, out: &mut [u32]) -> bool {
    let need = ((u64::from(n) * u64::from(bits)).div_ceil(8)) as usize;
    if need > p.len() || out.len() < (n as usize) {
        return false;
    }
    if bits == 0 {
        out[..n as usize].fill(0);
        return true;
    }
    let mask = if bits == 32 { u64::from(u32::MAX) } else { (1u64 << bits) - 1 };
    let mut bitpos = 0u64;
    for slot in &mut out[..n as usize] {
        let at = (bitpos >> 3) as usize;
        let shift = (bitpos & 7) as u32;
        let w = if at + 8 <= p.len() {
            let b = &p[at..at + 8];
            u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
        } else {
            let mut acc = 0u64;
            for (k, &byte) in p[at..].iter().enumerate() {
                acc |= u64::from(byte) << (8 * k);
            }
            acc
        };
        *slot = ((w >> shift) & mask) as u32;
        bitpos += u64::from(bits);
    }
    true
}
pub(crate) fn keyed_dir_bytes(nrows: u32, np: u32, bw: [u32; 3]) -> u64 {
    24 + (u64::from(np.saturating_sub(1)) * u64::from(bw[0])).div_ceil(8)
        + (u64::from(np) * u64::from(bw[1])).div_ceil(8)
        + (u64::from(nrows) * u64::from(bw[2])).div_ceil(8)
}
fn plain_dir_end(rec: &[u8], np: u32, ncols: i32) -> u64 {
    let mut pos = (UNIT_HEAD as u64) + u64::from(np + 1) * 4 + u64::from(np) * 2;
    if pos > (rec.len() as u64) {
        return pos;
    }
    let rs_base = UNIT_HEAD;
    let mo_base = UNIT_HEAD + ((np + 1) as usize) * 4;
    for p in 0..(np as usize) {
        let r0 = u32::from_le_bytes([
            rec[rs_base + 4 * p],
            rec[rs_base + 4 * p + 1],
            rec[rs_base + 4 * p + 2],
            rec[rs_base + 4 * p + 3],
        ]);
        let r1 = u32::from_le_bytes([
            rec[rs_base + 4 * (p + 1)],
            rec[rs_base + 4 * (p + 1) + 1],
            rec[rs_base + 4 * (p + 1) + 2],
            rec[rs_base + 4 * (p + 1) + 3],
        ]);
        let mo = u32::from(u16::from_le_bytes([rec[mo_base + 2 * p], rec[mo_base + 2 * p + 1]]));
        if r1 <= r0 || mo < (r1 - r0) || mo > MAX_HEAP_TUPLES_PER_PAGE {
            return 0;
        }
        let cnt = r1 - r0;
        pos += if mo == cnt { 0 } else { u64::from(mo + 7) / 8 };
    }
    ((pos + 3) & !3u64) + 8 * (ncols.max(0) as u64)
}
pub unsafe extern "C" fn sift_cunit_head_need(rec: *const u8, avail: u32, len: u32, ncols: c_int) -> u32 {
    if rec.is_null() || avail < 24 || ((rec as usize) & 7) != 0 {
        return 0;
    }
    let raw = unsafe { crate::guard::opt_slice(rec, avail as usize) };
    let mut head = [0u32; 6];
    for (i, h) in head.iter_mut().enumerate() {
        *h = u32::from_le_bytes([raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]]);
    }
    if head[0] == COLU_MAGIC {
        if (avail as usize) < UNIT_HEAD || (head[2] as usize) > SIFT_SB_PAGES {
            return 0;
        }
        let need = plain_dir_end(raw, head[2], ncols);
        return if need > u64::from(avail) && need <= u64::from(len) { need as u32 } else { 0 };
    }
    if head[0] != COLK_MAGIC {
        return 0;
    }
    let bw = [head[3] & 0xFF, (head[3] >> 8) & 0xFF, (head[3] >> 16) & 0xFF];
    if head[1] > SIFT_COL_UNIT_MAX_ROWS || head[2] > head[1] || bw[0] > 32 || bw[1] > 32 || bw[2] > 16 {
        return 0;
    }
    let need = if (head[3] & COLK_TABFIRST) != 0 {
        24 + 8 * (ncols.max(0) as u64)
    } else {
        ((keyed_dir_bytes(head[1], head[2], bw) + 3) & !3u64) + 8 * (ncols.max(0) as u64)
    };
    if need > u64::from(avail) && need <= u64::from(len) { need as u32 } else { 0 }
}
/// # Safety
/// The current host context must remain live for the decoded directory's lifetime.
fn directory_array<'a, T: FromZeros>(count: usize) -> Option<&'a mut [T]> {
    let count = count.max(1);
    unsafe {
        let raw =
            crate::table::host_helpers::host_alloc(ptr::null_mut(), count * size_of::<T>(), align_of::<T>(), true);
        (!raw.is_null()).then(|| opt_slice_mut(raw.cast(), count))
    }
}

pub(crate) fn keyed_decode(v: &mut SiftCUnitViewC, avail: u32) -> bool {
    unsafe {
        let (nrows, np) = (v.nrows, v.npages);
        let bw = [v.kwidths & 0xFF, (v.kwidths >> 8) & 0xFF, (v.kwidths >> 16) & 0xFF];
        let at0 = if v.kbody_at != 0 { v.kbody_at as usize } else { 24 };
        if at0 > (avail as usize) || v.rec.is_null() {
            return false;
        }
        let mut p = crate::guard::opt_slice(v.rec.add(at0), (avail as usize) - at0);
        let mut delta = vec![0u32; (np as usize).max(1)];
        let mut cnt = vec![0u32; (np as usize).max(1)];
        let ndelta = np.saturating_sub(1);
        if !get_packed(p, ndelta, bw[0], &mut delta) {
            return false;
        }
        if np > 0 {
            delta[(np - 1) as usize] = 0;
        }
        let dbytes = ((u64::from(ndelta) * u64::from(bw[0])).div_ceil(8)) as usize;
        p = &p[dbytes..];
        if !get_packed(p, np, bw[1], &mut cnt) {
            return false;
        }
        let cbytes = ((u64::from(np) * u64::from(bw[1])).div_ceil(8)) as usize;
        let obytes = ((u64::from(nrows) * u64::from(bw[2])).div_ceil(8)) as usize;
        if obytes > p.len() - cbytes {
            return false;
        }
        p = &p[cbytes..];
        v.koff_bits = p.as_ptr();
        v.koff_left = p.len() as u64;
        let Some(blocks) = directory_array::<u32>(np as usize) else { return false };
        let Some(rowstart) = directory_array::<u32>(np as usize + 1) else { return false };
        let (mut blk, mut rows) = (u64::from(v.kblk0), 0u64);
        rowstart[0] = 0;
        for q in 0..(np as usize) {
            blocks[q] = blk as u32;
            rows += u64::from(cnt[q]) + 1;
            rowstart[q + 1] = rows as u32;
            blk += u64::from(delta[q]) + 1;
        }
        if rows != u64::from(nrows) || (np > 0 && blk > u64::from(MAX_BLOCK_NUMBER)) {
            return false;
        }
        if np > 0 && blocks[(np - 1) as usize] != v.kblk1 {
            return false;
        }
        let Some(koff) = directory_array::<u16>(nrows as usize) else { return false };
        let Some(kdone) = directory_array::<bool>(np as usize) else { return false };
        v.rowstart = rowstart.as_mut_ptr();
        v.blocks = blocks.as_mut_ptr();
        v.koff = koff.as_mut_ptr();
        v.kdone = kdone.as_mut_ptr();
        true
    }
}
/// Reads the packed directory of a unit that was opened by its head.
fn keyed_body(v: &mut SiftCUnitViewC) -> Result<(), SiftError> {
    if v.kbody_at == 0 || v.kbody_here {
        return Ok(());
    }
    #[cfg(feature = "host-pg")]
    if !v.fill_seg.is_null() {
        let (seg, len) = (v.fill_seg.cast(), v.kbody_end.saturating_sub(v.kbody_at));
        crate::seg::core::cseg_unit_fill(
            unsafe { crate::seg::segment::Segment::from_ref(&*seg) },
            v.fill_u,
            v.kbody_at,
            len,
        )?;
        v.kbody_here = true;
        return Ok(());
    }
    Err(SiftError::invariant("sift_col: the directory of a key-cut unit is not read"))
}
pub(crate) fn keyed_load_inner(vr: &mut SiftCUnitViewC) -> Result<(), SiftError> {
    if !vr.keyed || !vr.blocks.is_null() {
        return Ok(());
    }
    keyed_body(vr)?;
    if !keyed_decode(vr, vr.len) {
        return Err(keyed_corrupt_err());
    }
    Ok(())
}
fn fill_page_koff(off: &[u32], koff: &mut [u16]) -> Result<(), SiftError> {
    for (i, (&o, dst)) in off.iter().zip(koff.iter_mut()).enumerate() {
        if o >= MAX_HEAP_TUPLES_PER_PAGE || (i > 0 && o <= off[i - 1]) {
            return Err(keyed_corrupt_err());
        }
        *dst = (o + 1) as u16;
    }
    Ok(())
}

pub(crate) fn keyed_page_offsets_inner<'u>(view: &'u UnitView<'u>, p: u32) -> Result<&'u [u16], SiftError> {
    let vr = &view.raw;
    if p >= vr.npages {
        return Err(keyed_corrupt_err());
    }
    unsafe {
        let np = vr.npages as usize;
        let rs = opt_slice(vr.rowstart, np + 1);
        let (r0, r1) = (rs[p as usize], rs[p as usize + 1]);
        if r1 < r0 || r1 > vr.nrows {
            return Err(keyed_corrupt_err());
        }
        let (r0_u, r1_u) = (r0 as usize, r1 as usize);
        let kdone = opt_slice_mut(vr.kdone, np);
        let koffs = opt_slice_mut(vr.koff, vr.nrows as usize);
        if kdone[p as usize] {
            return Ok(&koffs[r0_u..r1_u]);
        }
        let first = r0 & !7u32;
        let bits = (vr.kwidths >> 16) & 0xFF;
        let byte_off = ((u64::from(first) * u64::from(bits)) / 8) as usize;
        if r1 - r0 > MAX_HEAP_TUPLES_PER_PAGE || (byte_off as u64) > vr.koff_left {
            return Err(keyed_corrupt_err());
        }
        let kbits = opt_slice(vr.koff_bits, vr.koff_left as usize);
        let mut off = [0u32; (MAX_HEAP_TUPLES_PER_PAGE as usize) + 8];
        if !get_packed(&kbits[byte_off..], r1 - first, bits, &mut off) {
            return Err(keyed_corrupt_err());
        }
        let start = (r0 - first) as usize;
        fill_page_koff(&off[start..start + (r1_u - r0_u)], &mut koffs[r0_u..r1_u])?;
        kdone[p as usize] = true;
        Ok(&koffs[r0_u..r1_u])
    }
}
#[cfg(feature = "host-pg")]
pub(crate) fn page_offsets_all_inner(view: &UnitView<'_>) -> Result<(), SiftError> {
    let vr = &view.raw;
    unsafe {
        if !vr.keyed {
            return Ok(());
        }
        let (nrows, npages) = (vr.nrows as usize, vr.npages as usize);
        let bits = (vr.kwidths >> 16) & 0xFF;
        let mut off = vec![0u32; nrows.max(1)];
        let kbits = opt_slice(vr.koff_bits, vr.koff_left as usize);
        if !get_packed(kbits, vr.nrows, bits, &mut off) {
            return Err(keyed_corrupt_err());
        }
        let kdone = opt_slice_mut(vr.kdone, npages);
        let rs = opt_slice(vr.rowstart, npages + 1);
        let koffs = opt_slice_mut(vr.koff, nrows);

        for p in 0..npages {
            if kdone[p] {
                continue;
            }
            let r0 = rs[p] as usize;
            let r1 = rs[p + 1] as usize;
            if r1 < r0 || r1 > nrows {
                return Err(keyed_corrupt_err());
            }
            fill_page_koff(&off[r0..r1], &mut koffs[r0..r1])?;
            kdone[p] = true;
        }
        Ok(())
    }
}
pub extern "C" fn sift_rs_cunit_keyed_load(v: Option<&mut SiftCUnitViewC>, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    unsafe {
        let err = err.map_or(ptr::null_mut(), core::ptr::from_mut);
        crate::guard::run_ffi(err, || match v {
            Some(v) => keyed_load_inner(v),
            None => Ok(()),
        })
    }
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_cunit_page_offsets(
    view: &UnitView<'_>,
    p: u32,
    offs: &mut [u16; MAX_HEAP_TUPLES_PER_PAGE as usize],
) -> Result<(), SiftError> {
    let vr = &view.raw;
    if p >= vr.npages {
        return Err(SiftError::corrupt_data(format!("sift_col: page index {p} is outside the unit")));
    }
    unsafe {
        if vr.keyed {
            let ko = keyed_page_offsets_inner(view, p)?;
            offs[..ko.len()].copy_from_slice(ko);
        } else {
            let sl = page_sparse_len_inner(vr, p);
            let bm = if sl > 0 {
                let soff = page_sparse_off(vr, p) as usize;
                Some(crate::guard::opt_slice(vr.sparse.add(soff), sl as usize))
            } else {
                None
            };
            page_offsets_plain(vr, p, bm, offs);
        }
        Ok(())
    }
}
pub(crate) fn keyed_walk_begin(view: &mut UnitView<'_>) -> Result<SiftCKeyedWalkC, SiftError> {
    let vr = &mut view.raw;
    unsafe {
        keyed_body(vr)?;
        let np = vr.npages;
        let bw = [vr.kwidths & 0xFF, (vr.kwidths >> 8) & 0xFF, (vr.kwidths >> 16) & 0xFF];
        let at = if vr.kbody_at != 0 { u64::from(vr.kbody_at) } else { 24 };
        let dbytes = (u64::from(np.saturating_sub(1)) * u64::from(bw[0])).div_ceil(8);
        let cbytes = (u64::from(np) * u64::from(bw[1])).div_ceil(8);
        let obytes = (u64::from(vr.nrows) * u64::from(bw[2])).div_ceil(8);
        if at + dbytes + cbytes + obytes > u64::from(vr.len) {
            return Err(keyed_corrupt_err());
        }
        let rec = opt_slice(vr.rec, vr.len as usize);
        let (at_u, db_u, cb_u) = (at as usize, dbytes as usize, cbytes as usize);
        let dp = rec[at_u..].as_ptr();
        let cp = rec[at_u + db_u..].as_ptr();
        let op = rec[at_u + db_u + cb_u..].as_ptr();
        let dleft = u64::from(vr.len) - at;
        let cleft = dleft - dbytes;
        let oleft = cleft - cbytes;
        Ok(SiftCKeyedWalkC {
            dp,
            cp,
            op,
            dleft,
            cleft,
            oleft,
            bwd: bw[0],
            bwc: bw[1],
            bwo: bw[2],
            dbit: 0,
            cbit: 0,
            q: 0,
            np,
            nrows: vr.nrows,
            row: 0,
            blk: vr.kblk0,
            last: vr.kblk1,
        })
    }
}
pub extern "C" fn sift_rs_cunit_keyed_walk_begin(
    v: Option<&SiftCUnitViewC>,
    w: Option<&mut SiftCKeyedWalkC>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    unsafe {
        let err = err.map_or(ptr::null_mut(), core::ptr::from_mut);
        crate::guard::run_ffi(err, || {
            let (Some(v), Some(w)) = (v, w) else {
                return Ok(());
            };
            let mut view = *v;
            *w = keyed_walk_begin(UnitView::from_raw_mut(&mut view))?;
            Ok(())
        })
    }
}
pub(crate) fn keyed_get(p: &[u8], bitpos: u64, bits: u32) -> u32 {
    if bits == 0 {
        return 0;
    }
    let tail = &p[(bitpos >> 3) as usize..];
    let mut word = [0u8; 8];
    let take = tail.len().min(word.len());
    word[..take].copy_from_slice(&tail[..take]);
    ((u64::from_le_bytes(word) >> (bitpos & 7)) & ((1u64 << bits) - 1)) as u32
}
pub(crate) fn keyed_walk_batch(
    wr: &mut SiftCKeyedWalkC,
    blk_sl: &mut [u32],
    row_sl: &mut [u32],
    cnt_sl: &mut [u32],
) -> Result<u32, SiftError> {
    let n = SIFT_CKEYED_BATCH.min(wr.np - wr.q);
    let (deltas, counts) = unsafe { (opt_slice(wr.dp, wr.dleft as usize), opt_slice(wr.cp, wr.cleft as usize)) };
    let (mut dbit, mut cbit, mut b) = (wr.dbit, wr.cbit, u64::from(wr.blk));
    let mut r = u64::from(wr.row);
    for i in 0..n {
        if wr.q + i > 0 {
            let x = keyed_get(deltas, dbit, wr.bwd);
            dbit += u64::from(wr.bwd);
            b += u64::from(x) + 1;
        }
        let c = u64::from(keyed_get(counts, cbit, wr.bwc)) + 1;
        cbit += u64::from(wr.bwc);
        if c > u64::from(MAX_HEAP_TUPLES_PER_PAGE) {
            return Err(keyed_corrupt_err());
        }
        blk_sl[i as usize] = b as u32;
        row_sl[i as usize] = r as u32;
        cnt_sl[i as usize] = c as u32;
        r += c;
    }
    if b >= u64::from(MAX_BLOCK_NUMBER) || r > u64::from(wr.nrows) {
        return Err(keyed_corrupt_err());
    }
    wr.dbit = dbit;
    wr.cbit = cbit;
    wr.blk = b as u32;
    wr.row = r as u32;
    wr.q += n;
    Ok(n)
}
pub(crate) fn keyed_walk_end(wr: &SiftCKeyedWalkC) -> Result<(), SiftError> {
    if wr.q != wr.np || wr.row != wr.nrows || (wr.np > 0 && wr.blk != wr.last) {
        return Err(keyed_corrupt_err());
    }
    Ok(())
}
pub extern "C" fn sift_rs_cunit_keyed_walk_batch(
    w: Option<&mut SiftCKeyedWalkC>,
    blk_out: Option<&mut u32>,
    row_out: Option<&mut u32>,
    cnt_out: Option<&mut u32>,
    n_out: Option<&mut u32>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    unsafe {
        let err = err.map_or(ptr::null_mut(), core::ptr::from_mut);
        crate::guard::run_ffi(err, || {
            let (Some(wr), Some(blk_out), Some(row_out), Some(cnt_out), Some(n_out)) =
                (w, blk_out, row_out, cnt_out, n_out)
            else {
                return Ok(());
            };
            let n = SIFT_CKEYED_BATCH.min(wr.np - wr.q);
            let blk_sl = opt_slice_mut(core::ptr::from_mut(blk_out), n as usize);
            let row_sl = opt_slice_mut(core::ptr::from_mut(row_out), n as usize);
            let cnt_sl = opt_slice_mut(core::ptr::from_mut(cnt_out), n as usize);
            *n_out = keyed_walk_batch(wr, blk_sl, row_sl, cnt_sl)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_cunit_keyed_walk_end(
    w: Option<&SiftCKeyedWalkC>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    unsafe {
        let err = err.map_or(ptr::null_mut(), core::ptr::from_mut);
        crate::guard::run_ffi(err, || match w {
            Some(w) => keyed_walk_end(w),
            None => Ok(()),
        })
    }
}
