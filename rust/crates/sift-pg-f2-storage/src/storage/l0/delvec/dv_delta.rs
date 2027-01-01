use crate::f2::storage::common::{corrupt_err, raw_slice, raw_slice_mut, scope_alloc, scope_free};
use crate::f2::storage::l0::delvec::{
    CChainStamp, CDv, CDvGran, CDvGranuleEntry, CDvHeaderData, CDvOps, CDvXmaxEntry, SIFT_DV_ALL_DEAD, SIFT_DV_ARRAY16,
    SIFT_DV_BITMAP, SIFT_DV_BITMAP_BYTES, SIFT_DV_DELTA_MAX_MARKS, SIFT_DV_DELTA_SETTLED, SIFT_DV_FLAG_DELTA_TAIL,
    SIFT_DV_FLAG_RLE_XMAX, SIFT_DV_FLAG_SINGLE_XMAX, SIFT_DV_MAGIC, SIFT_DVG_KIND_MASK, SIFT_DVG_RLE_XMAX,
    SIFT_DVG_SINGLE_XMAX, SIFT_GRANULE_ROWS, SIFT_PAGE_PAYLOAD, dv_entries_off, dv_hdr_ver_ok, fxid_follows,
    fxid_is_valid, sift_r3_dv_ops_fxid, sift_r3_dv_read_page_lsn_try, xid_is_valid,
};
use core::ffi::{CStr, c_char};
use core::mem::offset_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::bytes::{u16_at, u32_at};
use sift_f2_l0::delvec_algo::{
    DvDecodeErr, dv_decode_delta_chunk_hdr, dv_decode_delta_chunk_rows, dv_decode_granule_rows, dv_decode_granule_xmax,
    dv_gran_merge_union,
};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use std::collections::HashMap;
const ERR_BAD_FLAGS: &CStr = c"a granule of the deletion vector has flags that no form of the vector has";
const ERR_BAD_FORM: &CStr =
    c"a granule of the deletion vector keeps its deleters in a form the vector does not say it has";
const ERR_BAD_ORDER: &CStr = c"the deletion vector lists a granule out of order";
const ERR_TOO_MANY: &CStr = c"a granule of the deletion vector has too many dead rows";
const ERR_ALL_DEAD_CNT: &CStr = c"a granule is all dead with a count that is not its rows";
const ERR_BM_EXTRA: &CStr = c"the bitmap of a granule has extra or out of range dead rows";
const ERR_BM_COUNT: &CStr = c"the bitmap of a granule holds another count of dead rows than its entry";
const ERR_BAD_KIND: &CStr = c"a granule of the deletion vector has a kind or a payload that is not in the vector";
const ERR_BAD_ROW: &CStr = c"a granule lists a dead row out of order or out of range";
const ERR_PAL_OOB: &CStr = c"the palette of deleters of a granule lies outside the vector";
const ERR_PAL_SIZE: &CStr =
    c"the palette of deleters of a granule has a size that is not one or lies outside the vector";
const ERR_PAL_IDX: &CStr = c"a dead row names a deleter past the palette of its granule";
const ERR_XMAX_OOB: &CStr = c"the deleters of a granule lie outside the vector";
const ERR_TAIL_CUT: &CStr = c"a chunk of the delta tail is cut off";
const ERR_TAIL_PAD: &CStr = c"a chunk of the delta tail has non-zero padding";
const ERR_TAIL_BAD: &CStr =
    c"a chunk of the delta tail has no magic, no rows, a granule that is not in the part or flags that are not its";
const ERR_TAIL_SETTLED: &CStr = c"a chunk of the delta tail lies outside the vector or is settled and has a deleter";
const ERR_TAIL_ROW: &CStr = c"a chunk of the delta tail lists a row out of order or out of range";
pub(super) const ERR_PACKED_ROWS: &CStr = c"the packed deletion vector has invalid base granule row counts";
#[inline]
fn err_cstr(e: DvDecodeErr) -> *const c_char {
    match e {
        DvDecodeErr::AllDeadCnt => ERR_ALL_DEAD_CNT.as_ptr(),
        DvDecodeErr::BmExtra => ERR_BM_EXTRA.as_ptr(),
        DvDecodeErr::BmCount => ERR_BM_COUNT.as_ptr(),
        DvDecodeErr::BadKind => ERR_BAD_KIND.as_ptr(),
        DvDecodeErr::BadRow => ERR_BAD_ROW.as_ptr(),
        DvDecodeErr::PalOob => ERR_PAL_OOB.as_ptr(),
        DvDecodeErr::PalSize => ERR_PAL_SIZE.as_ptr(),
        DvDecodeErr::PalIdx => ERR_PAL_IDX.as_ptr(),
        DvDecodeErr::XmaxOob => ERR_XMAX_OOB.as_ptr(),
        DvDecodeErr::TailCut => ERR_TAIL_CUT.as_ptr(),
        DvDecodeErr::TailPad => ERR_TAIL_PAD.as_ptr(),
        DvDecodeErr::TailBad => ERR_TAIL_BAD.as_ptr(),
        DvDecodeErr::TailRow => ERR_TAIL_ROW.as_ptr(),
    }
}
#[derive(Copy, Clone)]
struct DeltaRow {
    row: u16,
    seq: u32,
    x: CDvXmaxEntry,
}
struct DeltaBucket {
    gid: u32,
    grows: u16,
    rows: Vec<DeltaRow>,
    xid_max: u64,
}
pub(crate) fn dvd_gran_union_impl(g: &mut CDvGran, t: &CDvGran) -> Result<(), SiftError> {
    unsafe {
        let ga = g.ndead.max(0) as usize;
        let ta = t.ndead.max(0) as usize;
        let cap = (ga + ta).max(1);
        let nr = scope_alloc(cap * 2, false)?.cast::<u16>();
        let nx = scope_alloc(cap * core::mem::size_of::<CDvXmaxEntry>(), false)?.cast::<CDvXmaxEntry>();
        let (gr, gx_raw, tr, tx_raw, out_r, out_x_raw) = (
            raw_slice(g.rows, ga),
            raw_slice(g.xmax, ga),
            raw_slice(t.rows, ta),
            raw_slice(t.xmax, ta),
            raw_slice_mut(nr, cap),
            raw_slice_mut(nx, cap),
        );
        let gx: Vec<(u32, u32)> = gx_raw.iter().map(|e| (e.xmax, e.cmax)).collect();
        let tx: Vec<(u32, u32)> = tx_raw.iter().map(|e| (e.xmax, e.cmax)).collect();
        let mut ox = vec![(0u32, 0u32); cap];
        let k = dv_gran_merge_union(gr, &gx, tr, &tx, out_r, &mut ox);
        for (dst, &(xmax, cmax)) in out_x_raw.iter_mut().take(k).zip(ox.iter()) {
            *dst = CDvXmaxEntry { xmax, cmax };
        }
        scope_free(g.rows);
        scope_free(g.xmax);
        g.rows = nr;
        g.xmax = nx;
        g.ndead = k as i32;
        if fxid_is_valid(t.xid_max) && (!fxid_is_valid(g.xid_max) || fxid_follows(t.xid_max, g.xid_max)) {
            g.xid_max = t.xid_max;
        }
        Ok(())
    }
}
fn gran_new(b: &DeltaBucket) -> Result<CDvGran, SiftError> {
    let n = b.rows.len();
    let rows = scope_alloc(n.max(1) * 2, false)?.cast::<u16>();
    let xmax = scope_alloc(n.max(1) * core::mem::size_of::<CDvXmaxEntry>(), false)?.cast::<CDvXmaxEntry>();
    let (r_s, x_s) = unsafe { (raw_slice_mut(rows, n), raw_slice_mut(xmax, n)) };
    for (i, dr) in b.rows.iter().enumerate() {
        r_s[i] = dr.row;
        x_s[i] = dr.x;
    }
    Ok(CDvGran {
        granule_id: b.gid,
        granule_rows: b.grows,
        _pad0: 0,
        ndead: n as i32,
        _pad1: 0,
        rows,
        xmax,
        xid_max: b.xid_max,
    })
}
fn decode_granule(
    g: &mut CDvGran,
    e: &CDvGranuleEntry,
    prev: Option<&CDvGranuleEntry>,
    h: &CDvHeaderData,
    buf: &[u8],
    granule_rows: &[u16],
) -> Result<*const c_char, SiftError> {
    unsafe {
        let kind = e.kind & SIFT_DVG_KIND_MASK;
        let single = (e.kind & SIFT_DVG_SINGLE_XMAX) != 0;
        let rle = (e.kind & SIFT_DVG_RLE_XMAX) != 0;
        if (e.kind & !(SIFT_DVG_KIND_MASK | SIFT_DVG_SINGLE_XMAX | SIFT_DVG_RLE_XMAX)) != 0 || (single && rle) {
            return Ok(ERR_BAD_FLAGS.as_ptr());
        }
        if (single && ((h.flags & SIFT_DV_FLAG_SINGLE_XMAX) == 0 || e.xmax_off == 0))
            || (rle && ((h.flags & SIFT_DV_FLAG_RLE_XMAX) == 0 || e.xmax_off == 0))
        {
            return Ok(ERR_BAD_FORM.as_ptr());
        }
        if e.granule_id >= h.ngranules || prev.is_some_and(|p| e.granule_id <= p.granule_id) || e.ndead == 0 {
            return Ok(ERR_BAD_ORDER.as_ptr());
        }
        g.granule_id = e.granule_id;
        let nr = granule_rows[e.granule_id as usize] as u32;
        if nr > (SIFT_GRANULE_ROWS as u32) || (e.ndead as u32) > nr {
            return Ok(ERR_TOO_MANY.as_ptr());
        }
        let nd = e.ndead as usize;
        g.granule_rows = nr as u16;
        g.ndead = i32::from(e.ndead);
        g.xid_max = e.xid_max;
        g.rows = scope_alloc(nd * 2, false)?.cast();
        g.xmax = scope_alloc(nd * core::mem::size_of::<CDvXmaxEntry>(), true)?.cast();
        let (out_r, out_x_raw) = (raw_slice_mut(g.rows, nd), raw_slice_mut(g.xmax, nd));
        if let Err(err) = dv_decode_granule_rows(buf, kind as u8, e.payload_off, nd, nr, out_r) {
            return Ok(err_cstr(err));
        }
        if e.xmax_off == 0 {
            return Ok(ptr::null());
        }
        let mut ox = vec![(0u32, 0u32); nd];
        if let Err(err) = dv_decode_granule_xmax(buf, e.xmax_off, single, rle, nd, &mut ox) {
            return Ok(err_cstr(err));
        }
        for (dst, &(xmax, cmax)) in out_x_raw.iter_mut().zip(ox.iter()) {
            *dst = CDvXmaxEntry { xmax, cmax };
        }
        Ok(ptr::null())
    }
}
pub(crate) fn dvd_read_granule_impl(
    g: &mut CDvGran,
    e: &CDvGranuleEntry,
    prev: Option<&CDvGranuleEntry>,
    h: &CDvHeaderData,
    buf: &[u8],
    granule_rows: &[u16],
) -> Result<*const c_char, SiftError> {
    unsafe {
        *g = FromZeros::new_zeroed();
        let why = decode_granule(g, e, prev, h, buf, granule_rows)?;
        if !why.is_null() && !g.rows.is_null() {
            scope_free(g.rows);
            scope_free(g.xmax);
        }
        Ok(why)
    }
}
pub(super) unsafe fn dvd_read_tail_impl(
    dv: &mut CDv,
    mut tail: &[u8],
    granule_rows: &[u16],
    ops: &CDvOps,
) -> Result<*const c_char, SiftError> {
    unsafe {
        let mut buckets: HashMap<u32, DeltaBucket> = HashMap::new();
        let mut seq = 0u32;
        while !tail.is_empty() {
            let c = match dv_decode_delta_chunk_hdr(tail) {
                Ok(c) => c,
                Err(e) => return Ok(err_cstr(e)),
            };
            if c.nmarks == 0
                || c.nmarks as usize > SIFT_DV_DELTA_MAX_MARKS
                || c.granule_id as usize >= granule_rows.len()
                || c.chunk_flags & !SIFT_DV_DELTA_SETTLED != 0
            {
                return Ok(ERR_TAIL_BAD.as_ptr());
            }
            if c.total_bytes as usize > tail.len()
                || (c.chunk_flags & SIFT_DV_DELTA_SETTLED != 0 && (c.xmax != 0 || c.cmax != 0))
            {
                return Ok(ERR_TAIL_SETTLED.as_ptr());
            }
            let grows = granule_rows[c.granule_id as usize];
            let (chunk, rest) = tail.split_at(c.total_bytes as usize);
            tail = rest;
            let rows = match dv_decode_delta_chunk_rows(&chunk[c.hdr_bytes..], c.nmarks as usize, grows) {
                Ok(r) => r,
                Err(e) => return Ok(err_cstr(e)),
            };
            let x = CDvXmaxEntry { xmax: c.xmax, cmax: c.cmax };
            let fx = if xid_is_valid(x.xmax) {
                let mut out_fx = 0u64;
                sift_r3_dv_ops_fxid(ops, x.xmax, &mut out_fx)?;
                out_fx
            } else {
                0
            };
            let b = buckets.entry(c.granule_id).or_insert_with(|| DeltaBucket {
                gid: c.granule_id,
                grows,
                rows: Vec::with_capacity(16),
                xid_max: 0,
            });
            for &row in &rows {
                b.rows.push(DeltaRow { row, seq, x });
            }
            seq += 1;
            if fxid_is_valid(fx) && (!fxid_is_valid(b.xid_max) || fxid_follows(fx, b.xid_max)) {
                b.xid_max = fx;
            }
        }
        if !buckets.is_empty() {
            let mut blist: Vec<DeltaBucket> = buckets.into_values().collect();
            sift_host::sort::sort_unstable_by_key(&mut blist[..], |b| b.gid);
            for b in &mut blist {
                sift_host::sort::sort_unstable_by(&mut b.rows[..], &mut |x, y| {
                    x.row.cmp(&y.row).then_with(|| x.seq.cmp(&y.seq))
                });
                b.rows.dedup_by_key(|r| r.row);
            }
            let out_cap = (dv.ndirty as usize + blist.len()).max(1);
            let out = scope_alloc(out_cap * core::mem::size_of::<CDvGran>(), false)?.cast::<CDvGran>();
            let (mut a, mut k) = (0usize, 0usize);
            let dnd = dv.ndirty as usize;
            for b in &blist {
                for j in a..dnd {
                    if (*dv.gran.add(j)).granule_id >= b.gid {
                        break;
                    }
                    *out.add(k) = *dv.gran.add(j);
                    a = j + 1;
                    k += 1;
                }
                if a < dnd && (*dv.gran.add(a)).granule_id == b.gid {
                    let t = gran_new(b)?;
                    dvd_gran_union_impl(&mut *dv.gran.add(a), &t)?;
                    scope_free(t.rows);
                    scope_free(t.xmax);
                    *out.add(k) = *dv.gran.add(a);
                    a += 1;
                    k += 1;
                } else {
                    *out.add(k) = gran_new(b)?;
                    k += 1;
                }
            }
            for j in a..dnd {
                *out.add(k) = *dv.gran.add(j);
                k += 1;
            }
            scope_free(dv.gran);
            dv.gran = out;
            dv.ndirty = k as i32;
        }
        Ok(ptr::null())
    }
}
fn bare_span_rows(g: u32, grow: u32, nrows: u64) -> u16 {
    let at = (g as u64) * (grow as u64);
    if grow == 0 || grow > (SIFT_GRANULE_ROWS as u32) || at >= nrows { 0 } else { (grow as u64).min(nrows - at) as u16 }
}
fn bare_need(bytes: &[u8], kind: u16, ndead: u16, off: usize) -> u32 {
    if ndead == 0 || u32::from(ndead) > SIFT_GRANULE_ROWS as u32 {
        return 0;
    }
    match kind {
        SIFT_DV_ALL_DEAD => ndead.into(),
        SIFT_DV_ARRAY16 => {
            let end = off + usize::from(ndead) * 2;
            bytes.get(end - 2..end).map_or(0, |b| u32::from(u16::from_ne_bytes([b[0], b[1]])) + 1)
        }
        SIFT_DV_BITMAP => bytes
            .get(off..off + SIFT_DV_BITMAP_BYTES)
            .and_then(|bm| bm.iter().enumerate().rev().find(|(_, b)| **b != 0))
            .map_or(0, |(i, b)| (i as u32 + 1) * 8 - b.leading_zeros()),
        _ => 0,
    }
}
pub(super) fn bare_rows(h: &CDvHeaderData, bytes: &[u8], grow: u32, nrows: u64, grows: &mut [u16]) -> bool {
    let ng = grows.len();
    if h.ndirty_granules > h.ngranules {
        return false;
    }
    let Ok(off) = dv_entries_off(h, bytes) else { return false };
    let size = size_of::<CDvGranuleEntry>();
    let Some(entries) = bytes.get(off..off + h.ndirty_granules as usize * size) else { return false };
    let needs = || {
        let mut previous = None;
        entries.chunks_exact(size).map(move |chunk| {
            let id = u32_at(chunk, offset_of!(CDvGranuleEntry, granule_id)) as usize;
            let kind = u16_at(chunk, offset_of!(CDvGranuleEntry, kind)) & SIFT_DVG_KIND_MASK;
            let ordered = previous.replace(id).is_none_or(|prev| prev < id);
            let need = if id < ng && ordered {
                let ndead = u16_at(chunk, offset_of!(CDvGranuleEntry, ndead));
                let payload = u32_at(chunk, offset_of!(CDvGranuleEntry, payload_off)) as usize;
                bare_need(bytes, kind, ndead, payload)
            } else {
                0
            };
            (id, need, kind == SIFT_DV_ALL_DEAD)
        })
    };
    let (mut sum, mut ok_stride) = (0u64, true);
    for (g, grow_slot) in grows.iter_mut().enumerate().take(ng) {
        let r = bare_span_rows(g as u32, grow, nrows);
        *grow_slot = r;
        if r == 0 {
            ok_stride = false;
            break;
        }
        sum += r as u64;
    }
    if ok_stride
        && sum == nrows
        && needs().all(|(id, need, all)| {
            need == 0 || (need <= u32::from(grows[id]) && (!all || need == u32::from(grows[id])))
        })
    {
        return true;
    }
    if !(1..=SIFT_GRANULE_ROWS as u32).contains(&grow) || nrows < ng as u64 || nrows > ng as u64 * grow as u64 {
        return false;
    }
    let mut room = vec![1u8; ng];
    grows.fill(1);
    let mut sum = ng as u64;
    for (id, need, all) in needs() {
        if need == 0 || need > grow {
            return false;
        }
        if all {
            room[id] = 0;
        }
        if need > grows[id] as u32 {
            sum += (need - grows[id] as u32) as u64;
            grows[id] = need as u16;
        }
        if sum > nrows {
            return false;
        }
    }
    for g in 0..ng {
        if sum >= nrows {
            break;
        }
        if room[g] != 0 {
            let add = (nrows - sum).min((grow - grows[g] as u32) as u64) as u16;
            grows[g] += add;
            sum += add as u64;
        }
    }
    sum == nrows
}
pub(super) fn dv_head_page(
    rel: &HostRel,
    blk: u32,
    gen_id: u64,
    page: &mut [u8; SIFT_PAGE_PAYLOAD],
    lsn_out: &mut u64,
) -> Result<CDvHeaderData, SiftError> {
    unsafe {
        let mut used = 0u32;
        sift_r3_dv_read_page_lsn_try(rel, blk, gen_id, page.as_mut_ptr(), &mut used, lsn_out)?;
        let mut h = CDvHeaderData::default();
        let hsz = core::mem::size_of::<CDvHeaderData>();
        sift_pg_base::guard::copy_opt(page.as_ptr(), (&raw mut h).cast(), hsz);
        if h.magic != SIFT_DV_MAGIC
            || !dv_hdr_ver_ok(&h)
            || ((h.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0
                && ((h.pad as usize) < hsz || h.pad > h.stream_len || (h.pad & 3) != 0))
        {
            return Err(corrupt_err(format!(
                "Block {blk}: the deletion vector has the wrong magic or a tail outside its stream."
            )));
        }
        Ok(h)
    }
}
pub(crate) fn dv_stamp_impl(rel: &HostRel, dv_blk: u32) -> Result<CChainStamp, SiftError> {
    let mut page = [0u8; SIFT_PAGE_PAYLOAD];
    let mut lsn = 0u64;
    let h = dv_head_page(rel, dv_blk, 0, &mut page, &mut lsn)?;
    Ok(CChainStamp { lsn, count: h.ndead_total, pages: h.stream_len, _pad: 0, max_xid: h.xid_max })
}
