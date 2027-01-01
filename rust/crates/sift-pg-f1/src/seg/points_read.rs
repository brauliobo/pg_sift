//! Reads the point and global-order directories from the DICT section of a segment.
use crate::abi::bm::{
    SIFT_CGORD_HDR, SIFT_CGORD_ROWS_FINE, SIFT_COL_FORMAT_DICTIDX, SIFT_COL_FORMAT_KEYED, SIFT_COL_FORMAT_PACKED,
    SIFT_COL_FORMAT_ROOT, SIFT_CPOINT_EXACT, SIFT_CPOINT_MAGIC, SIFT_CPOINT_MODE_ORDER, SIFT_CPOINT_MODE_ROWS,
    SIFT_CPOINT_MODE_TIDS, SIFT_CPOINT_MODE_ZROWS, SIFT_CPOINT_PACKED, SIFT_CPOINT_PK_PAR, SIFT_CPOINT_PK_RBITS,
    SIFT_CPOINT_RECLEN, SIFT_CPOINT_SEG_ROWS, SIFT_CPOINT_TID_MAXOFF, SIFT_CPOINT_VERSION, SIFT_CPOINT_VERSION_ORD,
    SIFT_CPOINT_VERSION_ROWS, SIFT_SEC_DICT, SIFT_SEG_KEYED,
};
use crate::common::align8_u64;
use crate::host::{sift_cseg_pts_find, sift_cseg_pts_keep};
use crate::seg::segment::Segment;
use crate::seg::{GOrdLeafC, PointLeafC, SIFT_CGORD_DIRENT, SIFT_CGORD_ROWS, head_cached, seg_corrupt};
use crate::table::col::gorder::read::SiftCGOrdHdrC;
use crate::table::col::point::{SiftCPackParC, sift_cpoint_pk_bytes};
use core::cell::RefCell;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgVec};
use sift_pg_base::zero::FromZeros;
#[derive(Debug)]
pub struct CachedPoints {
    dict_end: u64,
    point_bytes: u64,
    gorder_bytes: u64,
    pt: &'static [PointLeafC],
    go: &'static [GOrdLeafC<'static>],
}
#[inline]
fn point_version_ok(v: u32) -> bool {
    v == SIFT_CPOINT_VERSION_ROWS || v == SIFT_CPOINT_VERSION || v == SIFT_CPOINT_VERSION_ORD
}
#[inline]
fn seg_keyed(seg: Segment<'_>) -> bool {
    (seg.entry.flags & SIFT_SEG_KEYED) != 0 || seg.entry.format == SIFT_COL_FORMAT_KEYED
}
fn build_point_leaf(
    at: u64,
    rec: &[u32; 6],
    mode: u32,
    zrows: bool,
    exact: bool,
    packed: bool,
    pk: SiftCPackParC,
) -> PointLeafC {
    PointLeafC {
        at,
        nslots: rec[1],
        nkeys: rec[3],
        count: rec[2],
        words: rec[4],
        tids: mode == SIFT_CPOINT_MODE_TIDS,
        zrows,
        exact,
        packed,
        pk,
    }
}
fn order_leaves<'s>(seg: Segment<'s>, orders: &[GOrdLeafC<'_>]) -> Result<&'s [RefCell<GOrdLeafC<'s>>], SiftError> {
    let mut leaves = PgVec::with_capacity_in(seg.memory(), orders.len())?;
    for order in orders {
        leaves.push(RefCell::new(order.clone_empty()))?;
    }
    Ok(leaves.into_slice()?.leak())
}
fn cached_points(seg: Segment<'_>) -> Result<bool, SiftError> {
    if !head_cached() {
        return Ok(false);
    }
    // SAFETY: `seg` is an open segment; `sift_cseg_pts_find` returns a pinned `CachedPoints` or null.
    let cached = unsafe { sift_cseg_pts_find(seg.record()) };
    let Some(cached) = cached else {
        return Ok(false);
    };
    let state = seg.state();
    state.dict_end.set(cached.dict_end);
    state.point_bytes.set(cached.point_bytes);
    state.gorder_bytes.set(cached.gorder_bytes);
    state.pt.set(seg.memory().alloc_slice(cached.pt)?);
    state.go.set(order_leaves(seg, cached.go)?);
    state.pt_checked.set(true);
    Ok(true)
}
fn keep_points(seg: Segment<'_>, points: &[PointLeafC], orders: &[GOrdLeafC<'_>]) -> Result<(), SiftError> {
    if !head_cached() {
        return Ok(());
    }
    let state = seg.state();
    // SAFETY: `seg.mcxt` is the open segment's memory context; `kept` owns the cache entry.
    let cx: *mut HostMemCtx =
        unsafe { sift_pg_base::pg::mcxt::mcxt_create_small(seg.mcxt, c"sift cache segment points")? };
    // SAFETY: `cx` is a fresh context handed to `sift_cseg_pts_keep`, which owns all slices in it.
    let kept: McxtRef<'static> = unsafe { McxtRef::from_raw(cx) };
    let mut go = PgVec::with_capacity_in(kept, orders.len())?;
    for order in orders {
        go.push(order.clone_empty())?;
    }
    let cached = kept.alloc(CachedPoints {
        dict_end: state.dict_end.get(),
        point_bytes: state.point_bytes.get(),
        gorder_bytes: state.gorder_bytes.get(),
        pt: kept.alloc_slice(points)?,
        go: go.into_slice()?.leak(),
    })?;
    // SAFETY: `cached` lives in `cx`, and `sift_cseg_pts_keep` takes ownership of `cx`.
    unsafe { sift_cseg_pts_keep(seg.record(), cx, cached) };
    Ok(())
}
pub(crate) fn point_leaves<'s>(seg: Segment<'s>) -> Result<&'s [PointLeafC], SiftError> {
    let state = seg.state();
    if state.pt_checked.get() {
        return Ok(state.pt.get());
    }
    let (sec, ncols) = (seg.section(SIFT_SEC_DICT), seg.columns().len());
    let none = || {
        state.pt_checked.set(true);
        state.dict_end.set(sec.len);
        Ok(state.pt.get())
    };
    if seg.entry.format < SIFT_COL_FORMAT_DICTIDX || sec.len < 32 {
        return none();
    }
    if cached_points(seg)? {
        return Ok(state.pt.get());
    }
    let rooted = seg.entry.format >= SIFT_COL_FORMAT_ROOT;
    let foot: [u64; 2] = seg.read_one(sec.off + sec.len - 16)?;
    let tail0 = foot[1] as u32;
    let tail1 = (foot[1] >> 32) as u32;
    if tail0 != SIFT_CPOINT_MAGIC || !point_version_ok(tail1) {
        if rooted || (foot[0].is_multiple_of(8) && foot[0] + 16 <= sec.len - 16) {
            let off = if rooted { sec.len - 32 } else { foot[0] };
            let hdr: [u32; 4] = seg.read_one(sec.off + off)?;
            if hdr[0] == SIFT_CPOINT_MAGIC && point_version_ok(hdr[1]) {
                return Err(seg_corrupt(format!(
                    "The footer of the point directories of the DICT section has the magic 0x{tail0:08x}, version {tail1}."
                )));
            }
        }
        return none();
    }
    let hat = if rooted { sec.len - 32 } else { foot[0] };
    if !foot[0].is_multiple_of(8) || if rooted { sec.len < 32 || foot[0] > hat } else { foot[0] + 16 > sec.len - 16 } {
        return Err(seg_corrupt(format!("The point directories of the DICT section start at {}.", foot[0])));
    }
    let hdr: [u32; 4] = seg.read_one(sec.off + hat)?;
    let max_ord = if hdr[1] == SIFT_CPOINT_VERSION_ORD { 2 * (ncols as u32) } else { 0 };
    let (nrecs, reclen) = (u64::from(hdr[2]) + u64::from(hdr[3]), SIFT_CPOINT_RECLEN);
    let recs_bytes = nrecs * reclen;
    if hdr[0] != SIFT_CPOINT_MAGIC
        || hdr[1] != tail1
        || hdr[2] > (ncols as u32)
        || hdr[3] > max_ord
        || if rooted { recs_bytes > hat - foot[0] } else { foot[0] + 16 + recs_bytes > sec.len - 16 }
    {
        return Err(seg_corrupt(format!(
            "The point directories of the DICT section have the header 0x{:08x}, version {}, {} leaves.",
            hdr[0], hdr[1], hdr[2]
        )));
    }
    let rat = if rooted { hat - recs_bytes } else { hat + 16 };
    let mut points = vec![PointLeafC::default(); ncols];
    let mut orders = Vec::new();
    orders.resize_with(if hdr[3] > 0 { 2 * ncols } else { 0 }, GOrdLeafC::default);
    let mut recs = vec![0u8; recs_bytes as usize];
    if !recs.is_empty() {
        seg.read(sec.off + rat, &mut recs)?;
    }
    let (mut npk, reclen_usize) = (0u64, SIFT_CPOINT_RECLEN as usize);
    for i in 0..(hdr[2] as usize) {
        let base = i * reclen_usize;
        let w5 = u32::from_ne_bytes([recs[base + 20], recs[base + 21], recs[base + 22], recs[base + 23]]);
        if (w5 & SIFT_CPOINT_PACKED) != 0 {
            npk += 1;
        }
    }
    let pk_par_sz = SIFT_CPOINT_PK_PAR;
    let par = if rooted { rat.wrapping_sub(npk * pk_par_sz) } else { rat + recs_bytes };
    let first = if rooted { foot[0] } else { par + npk * pk_par_sz };
    let end = if rooted { par } else { sec.len - 16 };
    let mut pars: Vec<SiftCPackParC> = Vec::new();
    if npk > 0 {
        if if rooted { npk * pk_par_sz > rat - foot[0] } else { first > end } {
            return Err(seg_corrupt(
                "The packed point directories of the DICT section have no room for their parameters.",
            ));
        }
        pars.resize(npk as usize, FromZeros::new_zeroed());
        seg.read(sec.off + par, &mut pars)?;
    }
    let (mut next, mut prev) = (first, -1i64);
    let (mut ipk, crows_std, crows_fine) = (0usize, SIFT_CGORD_ROWS, SIFT_CGORD_ROWS_FINE);
    let seg_rows_lim = SIFT_CPOINT_SEG_ROWS as u32;
    let tid_maxoff = SIFT_CPOINT_TID_MAXOFF as u32;
    for i in 0..(nrecs as usize) {
        let base = i * reclen_usize;
        let mut rec = [0u32; 6];
        for (j, slot) in rec.iter_mut().enumerate() {
            let o = base + j * 4;
            *slot = u32::from_ne_bytes([recs[o], recs[o + 1], recs[o + 2], recs[o + 3]]);
        }
        let at = u64::from_ne_bytes([
            recs[base + 24],
            recs[base + 25],
            recs[base + 26],
            recs[base + 27],
            recs[base + 28],
            recs[base + 29],
            recs[base + 30],
            recs[base + 31],
        ]);
        if i >= (hdr[2] as usize) {
            if i == (hdr[2] as usize) {
                prev = -1;
            }
            let sz = u64::from(rec[4]) * 8;
            let c_std = rec[2].div_ceil(crows_std);
            let c_fine = rec[2].div_ceil(crows_fine);
            if rec[0] >= (2 * ncols as u32)
                || i64::from(rec[0]) <= prev
                || rec[5] != SIFT_CPOINT_MODE_ORDER
                || rec[1] == 0
                || rec[2] == 0
                || rec[2] >= seg_rows_lim
                || rec[3] > rec[2]
                || (rec[1] != c_std && rec[1] != c_fine)
                || sz < SIFT_CGORD_HDR + u64::from(rec[1]) * SIFT_CGORD_DIRENT
                || at != next
                || sz > end - next
            {
                return Err(seg_corrupt(format!(
                    "The global order {} of the DICT section is malformed.",
                    i - (hdr[2] as usize)
                )));
            }
            let mut gl = GOrdLeafC::default();
            gl.at = sec.off + at;
            gl.bytes = sz;
            gl.hdr = SiftCGOrdHdrC {
                entries: rec[2],
                values: rec[3],
                chunks: rec[1],
                crows: if rec[1] == c_std { crows_std } else { crows_fine },
                ngroups: 0,
                gcol: -1,
                collid: 0,
                strbytes: 0,
                head: 0,
                vtotal: 0,
                quant: 0,
                strperm: false,
                gbits: 0,
                sbits: 0,
            };
            orders[rec[0] as usize] = gl;
            prev = i64::from(rec[0]);
            next += sz;
            continue;
        }
        let packed = (rec[5] & SIFT_CPOINT_PACKED) != 0;
        let sz = if packed { u64::from(rec[4]) * 4 } else { align8_u64(u64::from(rec[1]) * 8 + u64::from(rec[4]) * 4) };
        let mode = rec[5] & !(SIFT_CPOINT_EXACT | SIFT_CPOINT_PACKED);
        let exact = (rec[5] & SIFT_CPOINT_EXACT) != 0;
        if packed {
            let pk = pars[ipk];
            ipk += 1;
            // SAFETY: `pk` is a valid `SiftCPackParC` reference.
            let expected_sz = unsafe { sift_cpoint_pk_bytes(&pk, rec[1]) };
            let bad_pk = rec[0] >= (ncols as u32)
                || i64::from(rec[0]) <= prev
                || (mode != SIFT_CPOINT_MODE_ROWS && mode != SIFT_CPOINT_MODE_TIDS)
                || !exact
                || seg.entry.format < SIFT_COL_FORMAT_PACKED
                || rec[1] != rec[2]
                || rec[3] == 0
                || rec[3] > rec[2]
                || rec[2] >= seg_rows_lim
                || pk.dense > 1
                || pk.zero0 != 0
                || pk.zero1 != 0
                || pk.nbuckets == 0
                || pk.pbits == 0
                || pk.pbits > 48
                || pk.rbits > (SIFT_CPOINT_PK_RBITS as u8)
                || if pk.dense != 0 {
                    pk.rbits >= (SIFT_CPOINT_PK_RBITS as u8)
                } else {
                    pk.rbits != (SIFT_CPOINT_PK_RBITS as u8) || (pk.nbuckets & (pk.nbuckets - 1)) != 0 || pk.kmin != 0
                }
                || if mode == SIFT_CPOINT_MODE_ROWS {
                    pk.pbase != 0 || pk.pmul != 1 || pk.pbits > 31
                } else {
                    pk.pmul == 0 || pk.pmul > tid_maxoff
                }
                || at != next
                || sz != expected_sz
                || sz > end - next;
            if bad_pk {
                return Err(seg_corrupt(format!("The packed point directory {i} of the DICT section is malformed.")));
            }
            if mode == SIFT_CPOINT_MODE_TIDS && (hdr[1] == SIFT_CPOINT_VERSION_ROWS || seg_keyed(seg)) {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {} lists heap addresses, which this segment cannot; REINDEX the index.",
                    rec[0]
                )));
            }
            points[rec[0] as usize] = build_point_leaf(sec.off + at, &rec, mode, false, true, true, pk);
            prev = i64::from(rec[0]);
            next += sz;
            continue;
        }
        let max_mode = if hdr[1] == SIFT_CPOINT_VERSION || hdr[1] == SIFT_CPOINT_VERSION_ORD {
            SIFT_CPOINT_MODE_ZROWS
        } else {
            SIFT_CPOINT_MODE_ROWS
        };
        let max_words = if mode == SIFT_CPOINT_MODE_TIDS || mode == SIFT_CPOINT_MODE_ZROWS {
            3 * u64::from(rec[2])
        } else {
            u64::from(rec[2]) + u64::from(rec[3])
        };
        if rec[0] >= (ncols as u32)
            || i64::from(rec[0]) <= prev
            || mode > max_mode
            || rec[1] < 16
            || (!exact && (rec[1] & (rec[1] - 1)) != 0)
            || rec[3] == 0
            || rec[3] > rec[1]
            || rec[2] < rec[3]
            || rec[2] >= seg_rows_lim
            || u64::from(rec[4]) > max_words
            || at != next
            || sz > end - next
        {
            return Err(seg_corrupt(format!("The point directory {i} of the DICT section is malformed.")));
        }
        if mode == SIFT_CPOINT_MODE_TIDS && seg_keyed(seg) {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {} lists heap addresses, which a key-cut segment cannot; REINDEX the index.",
                rec[0]
            )));
        }
        points[rec[0] as usize] = build_point_leaf(
            sec.off + at,
            &rec,
            mode,
            mode == SIFT_CPOINT_MODE_ZROWS,
            exact,
            false,
            FromZeros::new_zeroed(),
        );
        prev = i64::from(rec[0]);
        next += sz;
    }
    if next != end {
        return Err(seg_corrupt(format!("The point directories of the DICT section end at {next} of {end}.")));
    }
    state.dict_end.set(foot[0]);
    state.gorder_bytes.set(orders.iter().map(|order| order.bytes).sum());
    state.point_bytes.set(end - first - state.gorder_bytes.get());
    state.pt.set(seg.memory().alloc_slice(&points)?);
    state.go.set(order_leaves(seg, &orders)?);
    state.pt_checked.set(true);
    keep_points(seg, &points, &orders)?;
    Ok(state.pt.get())
}
pub(crate) fn point_bytes(seg: Segment<'_>) -> Result<u64, SiftError> {
    let _ = point_leaves(seg)?;
    Ok(seg.state().point_bytes.get())
}
pub(crate) fn gorder_bytes(seg: Segment<'_>) -> Result<u64, SiftError> {
    let _ = point_leaves(seg)?;
    Ok(seg.state().gorder_bytes.get())
}
