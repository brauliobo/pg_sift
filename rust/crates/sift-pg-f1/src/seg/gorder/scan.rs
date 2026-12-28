use crate::abi::bm::sift_r3_mcxt_current;
use crate::common::align8;
use crate::seg::core::seg_read_impl;
use crate::seg::gorder::core::{
    GOrdProbeGuard, compact_load, compact_probe, cseg_gorder_range_impl, gord_decoded,
    gord_fill_impl, gord_leaf, seg_gord_probe_ok_impl,
};
use crate::seg::gorder::exports::{
    SiftRsSegGordPlainAddrsArgs, SiftRsSegGordSeekBeforeArgs, SiftRsSegGordSeekSeekArgs,
    sift_rs_cseg_gorder_strrank, sift_rs_seg_gord_plain_addrs, sift_rs_seg_gord_seek_before,
    sift_rs_seg_gord_seek_seek,
};
use crate::seg::gorder::sub::{seg_gord_dir_read_impl, seg_gord_dirent_impl};
use crate::seg::{
    GOrdLeafC, SIFT_CGORD_COMPACT, SIFT_CGORD_DIRENT, SIFT_CGORD_POS, SIFT_CGORD_SEEK,
    SIFT_COL_PAD, SiftCGOrdBufC, SiftColSegmentC, cgord_chunk_rows, seg_corrupt,
};
use crate::table::col::gorder::dec::sift_cgord_decode_keys;
use crate::table::col::gquant::sift_gq_kmax;
use crate::table::host_helpers::host_alloc;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
#[inline]
fn seg_gord_dir_first(g: &GOrdLeafC, c: u32) -> i64 {
    unsafe {
        ptr::read_unaligned(
            g.ents
                .add((c as usize) * SIFT_CGORD_DIRENT as usize)
                .cast::<i64>(),
        )
    }
}
unsafe fn gord_chunk_memo(
    seg: *mut SiftColSegmentC,
    col: c_int,
    c: u32,
    memo: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    unsafe {
        let g = gord_leaf(seg, col)?;
        let at = c * (*g).hdr.crows;
        if memo.at != at || (!memo.compact && (memo.afrom != 0 || memo.an < memo.rows)) {
            gord_fill_impl(seg, col, at, u32::MAX, false, memo)?;
        }
        Ok(memo.cm)
    }
}
unsafe fn gord_keys(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    memo: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    unsafe {
        let gr = &*g;
        let at = c * gr.hdr.crows;
        let m = cgord_chunk_rows(&gr.hdr, c);
        if memo.at != at || memo.compact || memo.kfrom != 0 || memo.kn < m {
            let d = seg_gord_dirent_impl(seg, g, col, c)?;
            let klen8 = align8(d.klen as usize);
            let mut raw = vec![0u8; klen8 + SIFT_COL_PAD];
            seg_read_impl(seg, gr.at + u64::from(d.off), klen8, raw.as_mut_ptr())?;
            sift_cgord_decode_keys(
                (*seg).mcxt,
                raw.as_ptr(),
                d.klen,
                m,
                m,
                memo.key.as_mut_ptr(),
            );
            gord_decoded(m);
            memo.at = at;
            memo.rows = m;
            memo.cm = m;
            memo.afrom = 0;
            memo.an = 0;
            memo.compact = false;
            memo.kfrom = 0;
            memo.kn = m;
        }
        Ok(memo.cm)
    }
}
fn compact_bounds(buf: &SiftCGOrdBufC, from: u32, to: u32, key: i64, after: bool) -> (u32, u32) {
    let (mut lo, mut hi) = (from, to);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let kmax = if mid == 0 {
            buf.kmin[0]
        } else {
            sift_gq_kmax(buf.kmin[mid as usize], buf.sh)
        };
        if if after { kmax <= key } else { kmax < key } {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let i0 = lo;
    hi = to;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let kmin = buf.kmin[mid as usize];
        if if after { kmin <= key } else { kmin < key } {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    (i0, lo)
}
struct CompactSeekArgs<'a0> {
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    from: u32,
    to: u32,
    key: i64,
    after: bool,
    memo: &'a0 mut SiftCGOrdBufC,
}
unsafe fn compact_seek(
    CompactSeekArgs {
        seg,
        g,
        col,
        c,
        from,
        to,
        key,
        after,
        memo,
    }: CompactSeekArgs<'_>,
) -> Result<u32, SiftError> {
    unsafe {
        let gr = &*g;
        let at = c * gr.hdr.crows;
        let d = seg_gord_dirent_impl(seg, g, col, c)?;
        if memo.at != at || !memo.compact || !memo.kmin_ok {
            compact_load(seg, gr, col, c, &d, true, memo)?;
        }
        let (mut lo, mut hi) = compact_bounds(memo, from - at, to - at, key, after);
        let pr = GOrdProbeGuard::open(seg, g, col)?;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (mut j, mut k) = (mid, 0i64);
            while j < hi && !compact_probe(&pr, memo, j, &mut k)? {
                j += 1;
            }
            if j < hi && if after { k <= key } else { k < key } {
                lo = j + 1;
            } else {
                hi = mid;
            }
        }
        pr.close()?;
        Ok((at + lo).max(from).min(to))
    }
}
pub(crate) unsafe fn seg_gord_seek_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    vs: u32,
    ve: u32,
    key: i64,
    after: bool,
    memo: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    unsafe {
        let g = gord_leaf(seg, col)?;
        if g.is_null() {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} is not there."
            )));
        }
        if vs >= ve {
            return Ok(ve);
        }
        let crows = (*g).hdr.crows;
        let c0 = vs / crows;
        let mut lo = c0 + 1;
        let mut hi = (ve - 1) / crows + 1;
        seg_gord_dir_read_impl(seg, g, col)?;
        let gr = &*g;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let f = seg_gord_dir_first(gr, mid);
            if if after { f <= key } else { f < key } {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo -= 1;
        let d = seg_gord_dirent_impl(seg, g, col, lo)?;
        let from = vs.max(lo * crows);
        let to_lim = ve.min((lo + 1) * crows);
        if (d.pad & SIFT_CGORD_COMPACT) != 0 {
            return compact_seek(CompactSeekArgs {
                seg,
                g,
                col,
                c: lo,
                from,
                to: to_lim,
                key,
                after,
                memo,
            });
        }
        if (d.pad & (SIFT_CGORD_SEEK | SIFT_CGORD_POS)) != 0 {
            let mut out_pos = 0u32;
            sift_rs_seg_gord_seek_seek(SiftRsSegGordSeekSeekArgs {
                seg,
                g,
                col,
                c: lo,
                dr: &d,
                from,
                to: to_lim,
                key,
                after,
                memo,
                out: &mut out_pos,
            })?;
            return Ok(out_pos);
        }
        let m = gord_keys(seg, g, col, lo, memo)?;
        let to = ve.min(lo * crows + m);
        for i in from..to {
            let k = memo.key[(i - lo * crows) as usize];
            if if after { k > key } else { k >= key } {
                return Ok(i);
            }
        }
        Ok(to)
    }
}
struct GorderSpanArgs<'a0, 'a1, 'a2> {
    seg: *mut SiftColSegmentC,
    col: c_int,
    is_str: bool,
    group: bool,
    lo: i64,
    hi: i64,
    a: &'a0 mut u32,
    b: &'a1 mut u32,
    memo: &'a2 mut SiftCGOrdBufC,
}
unsafe fn gorder_span(
    GorderSpanArgs {
        seg,
        col,
        is_str,
        group,
        lo,
        hi,
        a,
        b,
        memo,
    }: GorderSpanArgs<'_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let g = gord_leaf(seg, col)?;
        if group {
            if g.is_null() || (*g).hdr.gcol < 0 || is_str || (*g).hdr.vtotal != 0 {
                return Ok(false);
            }
            let (mut ns, mut ne) = (0u32, 0u32);
            cseg_gorder_range_impl(seg, col, lo, a, b, &mut ns, &mut ne)?;
            return Ok(ns == ne);
        }
        if g.is_null()
            || (*g).hdr.gcol >= 0
            || ((*g).hdr.strbytes != 0) != is_str
            || (*g).hdr.vtotal != 0
            || !seg_gord_probe_ok_impl(seg, g, col)?
        {
            return Ok(false);
        }
        if lo > hi {
            *a = 0;
            *b = 0;
        } else {
            let vals = (*g).hdr.values;
            *a = seg_gord_seek_impl(seg, col, 0, vals, lo, false, memo)?;
            *b = seg_gord_seek_impl(seg, col, *a, vals, hi, true, memo)?;
        }
        Ok(true)
    }
}
pub(crate) unsafe fn seg_gord_addrs_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    a: u32,
    b: u32,
    memo: &mut SiftCGOrdBufC,
    t: *mut u64,
    n: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        if a >= b {
            return Ok(());
        }
        let g = gord_leaf(seg, col)?;
        let crows = (*g).hdr.crows;
        for c in (a / crows)..=((b - 1) / crows) {
            let d = seg_gord_dirent_impl(seg, g, col, c)?;
            let from = a.max(c * crows);
            let to = b.min((c + 1) * crows);
            let mut plain_ok = false;
            sift_rs_seg_gord_plain_addrs(SiftRsSegGordPlainAddrsArgs {
                seg,
                g,
                col,
                c,
                dr: &d,
                buf: memo,
                from: from - c * crows,
                to: to - c * crows,
                out: &mut plain_ok,
            })?;
            if !plain_ok {
                let _ = gord_chunk_memo(seg, col, c, memo)?;
            }
            for i in from..to {
                let idx = *n as usize;
                *t.add(idx) = memo.addr[(i - c * crows) as usize];
                *n += 1;
            }
        }
        Ok(())
    }
}
unsafe fn gord_chunk_keys(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    memo: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    unsafe {
        let d = seg_gord_dirent_impl(seg, g, col, c)?;
        let at = c * (*g).hdr.crows;
        if (d.pad & SIFT_CGORD_COMPACT) != 0 {
            if memo.at != at || !memo.compact || !memo.kmin_ok {
                compact_load(seg, &*g, col, c, &d, true, memo)?;
            }
        } else {
            let _ = gord_keys(seg, g, col, c, memo)?;
        }
        Ok(())
    }
}
/* ---------- FFI entrypoints ---------- */
#[derive(Debug)]
pub struct SiftRsSegGordSeekArgs<'a0, 'a1> {
    pub seg: *mut SiftColSegmentC,
    pub col: c_int,
    pub vs: u32,
    pub ve: u32,
    pub key: i64,
    pub after: bool,
    pub memo: &'a0 mut SiftCGOrdBufC,
    pub out: &'a1 mut u32,
}
pub unsafe fn sift_rs_seg_gord_seek(
    SiftRsSegGordSeekArgs {
        seg,
        col,
        vs,
        ve,
        key,
        after,
        memo,
        out,
    }: SiftRsSegGordSeekArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let p = seg_gord_seek_impl(seg, col, vs, ve, key, after, &mut *memo)?;
        *out = p;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsCsegGorderSeekArgs<'a0> {
    pub seg: *mut SiftColSegmentC,
    pub col: c_int,
    pub vs: u32,
    pub ve: u32,
    pub key: i64,
    pub after: bool,
    pub keep: *mut SiftCGOrdBufC,
    pub out: &'a0 mut u32,
}
pub unsafe fn sift_rs_cseg_gorder_seek(
    SiftRsCsegGorderSeekArgs {
        seg,
        col,
        vs,
        ve,
        key,
        after,
        keep,
        out,
    }: SiftRsCsegGorderSeekArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = if !keep.is_null() {
            seg_gord_seek_impl(seg, col, vs, ve, key, after, &mut *keep)?
        } else {
            let mut memo: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
            memo.at = u32::MAX;
            seg_gord_seek_impl(seg, col, vs, ve, key, after, &mut memo)?
        };
        *out = p;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsCsegGorderStrkeysArgs<'a0, 'a1, 'a2> {
    pub seg: *mut SiftColSegmentC,
    pub col: c_int,
    pub collid: u32,
    pub lo: *const c_char,
    pub lolen: u32,
    pub lo_excl: bool,
    pub hi: *const c_char,
    pub hilen: u32,
    pub hi_excl: bool,
    pub klo: &'a0 mut i64,
    pub khi: &'a1 mut i64,
    pub out: &'a2 mut bool,
}
pub unsafe fn sift_rs_cseg_gorder_strkeys(
    SiftRsCsegGorderStrkeysArgs {
        seg,
        col,
        collid,
        lo,
        lolen,
        lo_excl,
        hi,
        hilen,
        hi_excl,
        klo,
        khi,
        out,
    }: SiftRsCsegGorderStrkeysArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = gord_leaf(seg, col)?;
        if g.is_null() || (*g).hdr.strbytes == 0 || (*g).hdr.collid != collid {
            *out = false;
            return Ok(());
        }
        let rlo = if lo.is_null() {
            0i64
        } else {
            let r = sift_pg_base::guard::result_out(0u32, |output| {
                sift_rs_cseg_gorder_strrank(seg, col, lo, lolen, lo_excl, output)
            })?;
            i64::from(r)
        };
        let rhi = if hi.is_null() {
            i64::MAX
        } else {
            let r = sift_pg_base::guard::result_out(0u32, |output| {
                sift_rs_cseg_gorder_strrank(seg, col, hi, hilen, !hi_excl, output)
            })?;
            i64::from(r) - 1
        };
        *klo = rlo;
        *khi = rhi;
        *out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_gorder_count(
    seg: *mut SiftColSegmentC,
    col: c_int,
    is_str: bool,
    group: bool,
    lo: i64,
    hi: i64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut memo: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
        memo.at = u32::MAX;
        let (mut a, mut b) = (0u32, 0u32);
        let ok = gorder_span(GorderSpanArgs {
            seg,
            col,
            is_str,
            group,
            lo,
            hi,
            a: &mut a,
            b: &mut b,
            memo: &mut memo,
        })?;
        *out = if ok { b - a } else { u32::MAX };
        Ok(())
    }
}
pub unsafe fn sift_rs_seg_gord_addrs(
    seg: *mut SiftColSegmentC,
    col: c_int,
    a: u32,
    b: u32,
    memo: &mut SiftCGOrdBufC,
    t: *mut u64,
    n: *mut u32,
) -> Result<(), SiftError> {
    unsafe { seg_gord_addrs_impl(seg, col, a, b, &mut *memo, t, n) }
}
#[derive(Debug)]
pub struct SiftRsCsegGorderTidsArgs {
    pub seg: *mut SiftColSegmentC,
    pub col: c_int,
    pub is_str: bool,
    pub lo: i64,
    pub hi: i64,
    pub limit: u32,
    pub tids: *mut *mut u64,
    pub ntids: *mut u32,
    pub out: *mut bool,
}
pub unsafe fn sift_rs_cseg_gorder_tids(
    SiftRsCsegGorderTidsArgs {
        seg,
        col,
        is_str,
        lo,
        hi,
        limit,
        tids,
        ntids,
        out,
    }: SiftRsCsegGorderTidsArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut memo: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
        memo.at = u32::MAX;
        let (mut a, mut b) = (0u32, 0u32);
        if !gorder_span(GorderSpanArgs {
            seg,
            col,
            is_str,
            group: false,
            lo,
            hi,
            a: &mut a,
            b: &mut b,
            memo: &mut memo,
        })? || b - a > limit
        {
            *out = false;
            return Ok(());
        }
        let cx = sift_r3_mcxt_current();
        let t: *mut u64 =
            host_alloc(cx, ((b - a) as usize).max(1) * size_of::<u64>(), 8, false).cast();
        let mut n = 0u32;
        seg_gord_addrs_impl(seg, col, a, b, &mut memo, t, &mut n)?;
        if n > 1 {
            core::slice::from_raw_parts_mut(t, n as usize).sort_unstable();
        }
        *tids = t;
        *ntids = n;
        *out = true;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsCsegGorderTidsKeysArgs {
    pub seg: *mut SiftColSegmentC,
    pub col: c_int,
    pub keys: *const i64,
    pub nkeys: u32,
    pub limit: u32,
    pub tids: *mut *mut u64,
    pub ntids: *mut u32,
    pub out: *mut bool,
}
pub unsafe fn sift_rs_cseg_gorder_tids_keys(
    SiftRsCsegGorderTidsKeysArgs {
        seg,
        col,
        keys,
        nkeys,
        limit,
        tids,
        ntids,
        out,
    }: SiftRsCsegGorderTidsKeysArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut memo: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
        memo.at = u32::MAX;
        let mut acc: Vec<u64> = Vec::with_capacity(limit.min(nkeys.max(16)) as usize);
        for &key in sift_pg_base::guard::opt_slice(keys, nkeys as usize) {
            let mut a = 0u32;
            let mut b = 0u32;
            if !gorder_span(GorderSpanArgs {
                seg,
                col,
                is_str: false,
                group: false,
                lo: key,
                hi: key,
                a: &mut a,
                b: &mut b,
                memo: &mut memo,
            })? || b - a > limit - (acc.len() as u32)
            {
                *out = false;
                return Ok(());
            }
            let start = acc.len();
            acc.resize(start + ((b - a) as usize), 0);
            let mut n = 0u32;
            seg_gord_addrs_impl(seg, col, a, b, &mut memo, acc[start..].as_mut_ptr(), &mut n)?;
            acc.truncate(start + (n as usize));
        }
        if acc.len() > 1 {
            acc.sort_unstable();
        }
        crate::seg::points::copy_slice_to_host_out(&acc, 8, tids, ntids, out);
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsCsegGorderEachArgs<'a0> {
    pub seg: *mut SiftColSegmentC,
    pub col: c_int,
    pub is_str: bool,
    pub group: bool,
    pub lo: i64,
    pub hi: i64,
    pub limit: u32,
    pub fn_ptr: *const c_void,
    pub arg: *mut c_void,
    pub out: &'a0 mut bool,
}
pub unsafe fn sift_rs_cseg_gorder_each(
    SiftRsCsegGorderEachArgs {
        seg,
        col,
        is_str,
        group,
        lo,
        hi,
        limit,
        fn_ptr,
        arg,
        out,
    }: SiftRsCsegGorderEachArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut memo: Box<SiftCGOrdBufC> = Box::new(FromZeros::new_zeroed());
        memo.at = u32::MAX;
        let (mut a, mut b) = (0u32, 0u32);
        if !gorder_span(GorderSpanArgs {
            seg,
            col,
            is_str,
            group,
            lo,
            hi,
            a: &mut a,
            b: &mut b,
            memo: &mut memo,
        })? || b - a > limit
        {
            *out = false;
            return Ok(());
        }
        if a < b {
            let crows = (*gord_leaf(seg, col)?).hdr.crows;
            for c in (a / crows)..=((b - 1) / crows) {
                let from = a.max(c * crows);
                let to = b.min((c + 1) * crows);
                let _ = gord_chunk_memo(seg, col, c, &mut memo)?;
                for i in from..to {
                    let tid = memo.addr[(i - c * crows) as usize];
                    crate::leaf::pg::call_tid_cb(fn_ptr.cast_mut(), arg, tid)?;
                }
            }
        }
        *out = true;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsCsegGorderBeforeArgs<'a0, 'a1, 'a2> {
    pub seg: *mut SiftColSegmentC,
    pub col: c_int,
    pub vs: u32,
    pub ve: u32,
    pub v: i64,
    pub desc: bool,
    pub clo: &'a0 mut u32,
    pub chi: &'a1 mut u32,
    pub memo: *mut SiftCGOrdBufC,
    pub out: &'a2 mut bool,
}
pub unsafe fn sift_rs_cseg_gorder_before(
    SiftRsCsegGorderBeforeArgs {
        seg,
        col,
        vs,
        ve,
        v,
        desc,
        clo,
        chi,
        memo,
        out,
    }: SiftRsCsegGorderBeforeArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = gord_leaf(seg, col)?;
        if g.is_null()
            || (*g).hdr.gcol >= 0
            || (*g).hdr.strbytes != 0
            || (*g).hdr.vtotal != 0
            || ve > (*g).hdr.values
            || !seg_gord_probe_ok_impl(seg, g, col)?
        {
            *out = false;
            return Ok(());
        }
        *clo = 0;
        *chi = 0;
        if vs >= ve {
            *out = true;
            return Ok(());
        }
        let gr = &*g;
        let crows = gr.hdr.crows;
        let mut lo = vs / crows + 1;
        let mut hi = (ve - 1) / crows + 1;
        seg_gord_dir_read_impl(seg, g, col)?;
        let cs = if !desc {
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if seg_gord_dir_first(gr, mid) < v {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let cs = lo - 1;
            if seg_gord_dirent_impl(seg, g, col, cs)?.first >= v {
                *out = true;
                return Ok(());
            }
            cs
        } else {
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if seg_gord_dir_first(gr, mid) <= v {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let cs = lo - 1;
            if seg_gord_dirent_impl(seg, g, col, cs)?.first > v {
                *clo = ve - vs;
                *chi = ve - vs;
                *out = true;
                return Ok(());
            }
            cs
        };
        let base = cs * crows;
        let d = seg_gord_dirent_impl(seg, g, col, cs)?;
        let mr = &mut *memo;
        let (pc, pp) = if (d.pad & SIFT_CGORD_SEEK) != 0 {
            let mv = cgord_chunk_rows(&gr.hdr, cs).min(gr.hdr.values - base);
            let mut sp = 0u32;
            sift_rs_seg_gord_seek_before(SiftRsSegGordSeekBeforeArgs {
                seg,
                g,
                col,
                c: cs,
                mv,
                v,
                desc,
                memo: mr,
                out: &mut sp,
            })?;
            let p = base + sp;
            (p, p)
        } else {
            gord_chunk_keys(seg, g, col, cs, mr)?;
            let m = mr.rows.min(gr.hdr.values - base);
            if !mr.compact {
                let (mut l, mut h) = (0u32, m);
                while l < h {
                    let mid = l + (h - l) / 2;
                    let km = mr.key[mid as usize];
                    if if desc { km <= v } else { km < v } {
                        l = mid + 1;
                    } else {
                        h = mid;
                    }
                }
                (base + l, base + l)
            } else if !desc {
                let (i0, i1) = compact_bounds(mr, 0, m, v, false);
                (base + i0, base + i1)
            } else {
                let (i0, i1) = compact_bounds(mr, 0, m, v, true);
                (base + i1, base + i0)
            }
        };
        if !desc {
            *clo = pc.max(vs).min(ve) - vs;
            *chi = pp.max(vs).min(ve) - vs;
        } else {
            *clo = ve - pc.max(vs).min(ve);
            *chi = ve - pp.max(vs).min(ve);
        }
        *out = true;
        Ok(())
    }
}
