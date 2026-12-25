//! Format 1 segment global-order core reader (`src/col/f1/seg/gorder.c` part 1:
//! slot selection, compact heap probe, chunk decoding, windowing, group tables).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::am_table_ffi::f1_gorder_dec::{
    sift_cgord_decode, sift_cgord_decode_addrs, sift_cgord_decode_compact, sift_cgord_decode_keys,
    sift_cgord_group_bounds,
};
use crate::am_table_ffi::f1_gorder_read::{sift_cgord_grp_span, sift_cgord_grp_unpack};
use crate::am_table_ffi::f1_gorder_seek::{SiftCGOrdDirC, SiftCGOrdGrpC};
use crate::am_table_ffi::f1_gquant::sift_gq_kmax;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::r3_f1_bm_ffi::align8;
use crate::r3_f1_bm_ffi::seg::gorder_ffi::{sift_rs_seg_gord_pos_head, sift_rs_seg_gord_seek_fill};
use crate::r3_f1_bm_ffi::seg::gorder_sub::{
    seg_gord_dirent_impl, seg_gord_gat_impl, seg_gord_leaf_impl,
};
use crate::r3_f1_bm_ffi::seg::probe::{
    probe_close_impl, probe_key_impl, probe_ok_impl, probe_open_impl,
};
use crate::r3_f1_bm_ffi::seg::seg_core::seg_read_impl;
use crate::r3_f1_bm_ffi::seg::{
    GOrdLeafC, SIFT_CGORD_COMPACT, SIFT_CGORD_POS, SIFT_CGORD_SEEK, SIFT_COL_PAD, SiftCGOrdBufC,
    SiftColSegmentC, cgord_anchor_bytes, cgord_anchors, cgord_chunk_rows, seg_corrupt,
};

#[inline]
pub(crate) unsafe fn gord_leaf(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<*mut GOrdLeafC, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_leaf_impl`.
    Ok(unsafe { seg_gord_leaf_impl(seg, col)? }.unwrap_or(ptr::null_mut()))
}

pub(super) const SIFT_CGORD_GRPENT: u64 = 24;
pub(super) const SIFT_CGORD_GRP_EAGER: u64 = 1_048_576;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_col_gorder_decoded: i64;
}

#[inline]
pub(crate) fn gord_decoded(_n: u32) {
    #[cfg(feature = "testing")]
    // SAFETY: PG testing counter.
    unsafe {
        sift_col_gorder_decoded += i64::from(_n);
    }
}

pub(crate) unsafe fn seg_gord_probe_ok_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: `g` is valid.
    let gr = unsafe { &mut *g };
    if gr.hdr.quant == 0 {
        return Ok(true);
    }
    if gr.probe == 0 {
        // SAFETY: checks whether compact block keys can be probed from heap.
        let ok = unsafe { probe_ok_impl(seg, g, col)? };
        gr.probe = if ok { 1 } else { -1 };
    }
    Ok(gr.probe > 0)
}

pub(crate) unsafe fn cseg_gorder_slot_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    grouped: bool,
) -> Result<c_int, SiftError> {
    // SAFETY: `seg` is valid and non-null per caller contract.
    let ncols = unsafe { (*(*seg).schema).ncols };
    if grouped {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
        let g = unsafe { gord_leaf(seg, ncols + col)? };
        if !g.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_probe_ok_impl`.
            return Ok(if unsafe { seg_gord_probe_ok_impl(seg, g, ncols + col)? } {
                ncols + col
            } else {
                -1
            });
        }
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
    let g = unsafe { gord_leaf(seg, col)? };
    if !g.is_null()
        // SAFETY: `g` is valid and non-null per caller contract.
        && (unsafe { (*g).hdr.gcol } >= 0) == grouped
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_probe_ok_impl`.
        && unsafe { seg_gord_probe_ok_impl(seg, g, col)? }
    {
        Ok(col)
    } else {
        Ok(-1)
    }
}

pub(crate) struct GOrdProbeGuard(*mut c_void);

impl GOrdProbeGuard {
    pub(crate) unsafe fn open(
        seg: *mut SiftColSegmentC,
        g: *mut GOrdLeafC,
        col: c_int,
    ) -> Result<Self, SiftError> {
        // SAFETY: `g` is valid and non-null per caller contract.
        let h = if unsafe { (*g).hdr.quant } != 0 && unsafe { seg_gord_probe_ok_impl(seg, g, col)? }
        {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `probe_open_impl`.
            unsafe { probe_open_impl(seg, g, col)? }
        } else {
            ptr::null_mut()
        };
        Ok(Self(h))
    }

    pub(crate) unsafe fn key(&self, addr: u64, out: &mut i64) -> Result<bool, SiftError> {
        if self.0.is_null() {
            return Ok(false);
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `probe_key_impl`.
        unsafe { probe_key_impl(self.0, addr, out) }
    }

    pub(crate) unsafe fn close(mut self) -> Result<(), SiftError> {
        let h = self.0;
        self.0 = ptr::null_mut();
        if !h.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `probe_close_impl`.
            unsafe { probe_close_impl(h)? };
        }
        Ok(())
    }
}

impl Drop for GOrdProbeGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `probe_close_impl`.
            let _ = unsafe { probe_close_impl(self.0) };
            self.0 = ptr::null_mut();
        }
    }
}

pub(crate) unsafe fn compact_probe(
    pr: &GOrdProbeGuard,
    buf: &SiftCGOrdBufC,
    i: u32,
    key: &mut i64,
) -> Result<bool, SiftError> {
    let idx = i as usize;
    let lo = buf.kmin[idx];
    let hi = if i == 0 { lo } else { sift_gq_kmax(lo, buf.sh) };
    *key = lo;
    if lo == hi {
        return Ok(true);
    }
    let mut k = 0i64;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key`.
    if !unsafe { pr.key(buf.addr[idx], &mut k)? } {
        return Ok(false);
    }
    *key = lo.max(hi.min(k));
    Ok(true)
}

pub(super) unsafe fn compact_key(
    pr: &GOrdProbeGuard,
    buf: &mut SiftCGOrdBufC,
    i: u32,
) -> Result<i64, SiftError> {
    let idx = i as usize;
    if ((buf.exact[idx / 64] >> (idx % 64)) & 1) == 0 {
        let mut k = 0i64;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_probe`.
        if !unsafe { compact_probe(pr, buf, i, &mut k)? } {
            k = if i == 0 {
                buf.kmin[0]
            } else {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_key`.
                let prev = unsafe { compact_key(pr, buf, i - 1)? };
                buf.kmin[idx].max(prev)
            };
        }
        buf.key[idx] = k;
        buf.exact[idx / 64] |= 1u64 << (idx % 64);
    }
    Ok(buf.key[idx])
}

pub(crate) unsafe fn compact_load(
    seg: *mut SiftColSegmentC,
    g: &GOrdLeafC,
    col: c_int,
    c: u32,
    d: &SiftCGOrdDirC,
    keys: bool,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    let m = cgord_chunk_rows(&g.hdr, c);
    let nan = cgord_anchors(d.pad);
    let klen8 = align8(d.klen as usize);
    let front = klen8 + align8(d.alen as usize);
    let anc = cgord_anchor_bytes(nan) as usize;
    let mut raw = vec![0u8; front + anc + SIFT_COL_PAD];
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
    unsafe { seg_read_impl(seg, g.at + u64::from(d.off), front + anc, raw.as_mut_ptr())? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_decode_compact`, `null_mut`.
    let ok = unsafe {
        sift_cgord_decode_compact(
            (*seg).mcxt,
            raw.as_ptr(),
            d.klen,
            raw.as_ptr().add(klen8),
            d.alen,
            d.pad,
            m,
            d.first,
            m,
            if keys {
                buf.kmin.as_mut_ptr()
            } else {
                ptr::null_mut()
            },
            &mut buf.sh,
            buf.addr.as_mut_ptr(),
        )
    };
    buf.exact.fill(0);
    let bounds_ok = !keys
        || nan == 0
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_group_bounds`.
        || unsafe {
            sift_cgord_group_bounds(
                buf.kmin.as_mut_ptr(),
                buf.key.as_mut_ptr(),
                buf.exact.as_mut_ptr(),
                m,
                d.first,
                raw.as_ptr().add(front),
                nan,
            )
        };
    if !ok || !bounds_ok {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has a malformed chunk {c}."
        )));
    }
    buf.at = c * g.hdr.crows;
    buf.rows = m;
    buf.cm = m;
    buf.afrom = 0;
    buf.an = m;
    buf.compact = true;
    buf.kmin_ok = keys;
    buf.kfrom = 0;
    buf.kn = 0;
    Ok(())
}

pub(super) unsafe fn compact_resolve(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    buf: &mut SiftCGOrdBufC,
    i: u32,
) -> Result<(), SiftError> {
    let idx = i as usize;
    if ((buf.exact[idx / 64] >> (idx % 64)) & 1) == 0 {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `open`.
        let pr = unsafe { GOrdProbeGuard::open(seg, g, col)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_key`.
        let _ = unsafe { compact_key(&pr, buf, i)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `close`.
        unsafe { pr.close()? };
    }
    buf.kfrom = i;
    buf.kn = 1;
    Ok(())
}

pub(super) unsafe fn compact_all(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    d: &SiftCGOrdDirC,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_load`.
    unsafe { compact_load(seg, &*g, col, c, d, true, buf)? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `open`.
    let pr = unsafe { GOrdProbeGuard::open(seg, g, col)? };
    for i in 0..buf.rows {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_key`.
        let _ = unsafe { compact_key(&pr, buf, i)? };
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `close`.
    unsafe { pr.close()? };
    buf.kfrom = 0;
    buf.kn = buf.rows;
    Ok(())
}

pub(crate) unsafe fn cseg_gorder_head_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    c: u32,
    w: u32,
    key: *mut i64,
    addr: *mut u64,
) -> Result<u32, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
    let g = unsafe { gord_leaf(seg, col)? };
    // SAFETY: `g` is valid and non-null per caller contract.
    if g.is_null() || c >= unsafe { (*g).hdr.chunks } {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has no chunk {c}."
        )));
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dirent_impl`.
    let d = unsafe { seg_gord_dirent_impl(seg, g, col, c)? };
    // SAFETY: `g` is valid and non-null per caller contract.
    let m = cgord_chunk_rows(unsafe { &(*g).hdr }, c);
    if (d.pad & SIFT_CGORD_COMPACT) != 0 {
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut all: Box<SiftCGOrdBufC> = Box::new(unsafe { core::mem::zeroed() });
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_all`.
        unsafe { compact_all(seg, g, col, c, &d, &mut all)? };
        let take = w.min(m) as usize;
        // SAFETY: Source and destination buffers are valid, non-overlapping, and sized for the copy.
        unsafe {
            ptr::copy_nonoverlapping(all.key.as_ptr(), key, take);
            ptr::copy_nonoverlapping(all.addr.as_ptr(), addr, take);
        }
        return Ok(take as u32);
    }
    if (d.pad & SIFT_CGORD_POS) != 0 {
        let mut out_n = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_seg_gord_pos_head`.
            unsafe { sift_rs_seg_gord_pos_head(seg, g, col, c, &d, w, key, addr, &mut out_n, eb) }
        })?;
        return Ok(out_n);
    }
    let klen8 = align8(d.klen as usize);
    let alen8 = align8(d.alen as usize);
    let mut buf = vec![0u8; klen8 + alen8 + SIFT_COL_PAD];
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
    unsafe {
        seg_read_impl(
            seg,
            (*g).at + u64::from(d.off),
            klen8 + alen8,
            buf.as_mut_ptr(),
        )?
    };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_decode`.
    let ok = unsafe {
        sift_cgord_decode(
            (*seg).mcxt,
            buf.as_ptr(),
            d.klen,
            buf.as_ptr().add(klen8),
            d.alen,
            d.pad,
            m,
            d.first,
            w,
            key,
            addr,
        )
    };
    if !ok {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has a malformed chunk {c}."
        )));
    }
    let take = w.min(m);
    gord_decoded(take);
    Ok(take)
}

pub(super) unsafe fn gord_window(
    seg: *mut SiftColSegmentC,
    g: &GOrdLeafC,
    col: c_int,
    c: u32,
    d: &SiftCGOrdDirC,
    p: u32,
    w: u32,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    let at = c * g.hdr.crows;
    let m = cgord_chunk_rows(&g.hdr, c);
    let i0 = p - at;
    let len = w.max(1);
    let e = if buf.desc { i0 + 1 } else { m.min(i0 + len) };
    let mut a0 = if buf.desc { e.saturating_sub(len) } else { i0 };
    let same = buf.at == at && !buf.compact && buf.rows == m;
    let klen8 = align8(d.klen as usize);
    let alen8 = align8(d.alen as usize);
    let mut raw = vec![0u8; klen8 + alen8 + SIFT_COL_PAD];
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
    unsafe {
        seg_read_impl(
            seg,
            g.at + u64::from(d.off),
            klen8 + alen8,
            raw.as_mut_ptr(),
        )?
    };
    if !same || buf.cm < e {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_decode_keys`.
        unsafe {
            sift_cgord_decode_keys(
                (*seg).mcxt,
                raw.as_ptr(),
                d.klen,
                m,
                e,
                buf.key.as_mut_ptr(),
            );
        }
        gord_decoded(e);
        buf.cm = e;
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_decode_addrs`.
    let ok = unsafe {
        sift_cgord_decode_addrs(
            (*seg).mcxt,
            raw.as_ptr().add(klen8),
            d.alen,
            d.pad,
            m,
            buf.key.as_ptr(),
            &mut a0,
            e,
            buf.addr.as_mut_ptr(),
        )
    };
    if !ok {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has a malformed chunk {c}."
        )));
    }
    buf.at = at;
    buf.rows = m;
    buf.afrom = a0;
    buf.an = e - a0;
    buf.compact = false;
    buf.kfrom = 0;
    buf.kn = buf.cm;
    Ok(())
}

pub(crate) unsafe fn gord_fill_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    p: u32,
    w: u32,
    keys: bool,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
    let g = unsafe { gord_leaf(seg, col)? };
    if g.is_null() {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} is not there."
        )));
    }
    // SAFETY: `g` is valid and non-null per caller contract.
    let crows = unsafe { (*g).hdr.crows };
    let c = p / crows;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dirent_impl`.
    let d = unsafe { seg_gord_dirent_impl(seg, g, col, c)? };
    if (d.pad & SIFT_CGORD_COMPACT) != 0 {
        if buf.at != c * crows || !buf.compact || (keys && !buf.kmin_ok) {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_load`.
            unsafe { compact_load(seg, &*g, col, c, &d, keys, buf)? };
        }
        if keys && (p - buf.at).wrapping_sub(buf.kfrom) >= buf.kn {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_resolve`.
            unsafe { compact_resolve(seg, g, col, buf, p - buf.at)? };
        }
        return Ok(());
    }
    if (d.pad & (SIFT_CGORD_SEEK | SIFT_CGORD_POS)) != 0 {
        return crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_seg_gord_seek_fill`.
            unsafe { sift_rs_seg_gord_seek_fill(seg, g, col, c, &d, p, w, buf, eb) }
        });
    }
    if w == u32::MAX {
        buf.at = c * crows;
        // SAFETY: `g` is valid and non-null per caller contract.
        buf.rows = cgord_chunk_rows(unsafe { &(*g).hdr }, c);
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_gorder_head_impl`.
        buf.cm = unsafe {
            cseg_gorder_head_impl(
                seg,
                col,
                c,
                u32::MAX,
                buf.key.as_mut_ptr(),
                buf.addr.as_mut_ptr(),
            )?
        };
        buf.afrom = 0;
        buf.an = buf.cm;
        buf.compact = false;
        buf.kfrom = 0;
        buf.kn = buf.cm;
        return Ok(());
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_window`.
    unsafe { gord_window(seg, &*g, col, c, &d, p, w, buf) }
}

pub(crate) unsafe fn seg_gord_grp_read_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    i: u32,
    n: u32,
    out: *mut SiftCGOrdGrpC,
) -> Result<(), SiftError> {
    // SAFETY: `g` is valid and properly aligned per caller contract.
    let gr = unsafe { &mut *g };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_gat_impl`.
    let at = gr.at + unsafe { seg_gord_gat_impl(seg, g, col)? };
    if gr.hdr.gbits == 0 {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
        return unsafe {
            seg_read_impl(
                seg,
                at + u64::from(i) * SIFT_CGORD_GRPENT,
                (n as usize) * (SIFT_CGORD_GRPENT as usize),
                out.cast(),
            )
        };
    }
    if !gr.gfirst_ok {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
        unsafe { seg_read_impl(seg, at, 8, (&mut gr.gfirst as *mut i64).cast())? };
        gr.gfirst_ok = true;
    }
    let mut off = 0u64;
    let mut len = 0u32;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_grp_span`.
    unsafe { sift_cgord_grp_span(&gr.hdr, i, n, &mut off, &mut len) };
    let mut win = vec![0u8; len as usize];
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
    unsafe { seg_read_impl(seg, at + off, len as usize, win.as_mut_ptr())? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_grp_unpack`.
    unsafe { sift_cgord_grp_unpack(&gr.hdr, gr.gfirst, i, n, win.as_ptr(), out) };
    Ok(())
}

pub(super) unsafe fn gord_group_table(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
    let g = unsafe { gord_leaf(seg, col)? };
    if g.is_null() {
        return Ok(());
    }
    // SAFETY: `g` is valid and properly aligned per caller contract.
    let gr = unsafe { &mut *g };
    if gr.hdr.gcol < 0 || !gr.grps.is_null() || gr.hdr.ngroups == 0 || gr.hdr.gbits != 0 {
        return Ok(());
    }
    let bytes = (gr.hdr.ngroups as usize) * size_of::<SiftCGOrdGrpC>();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
    let dst: *mut SiftCGOrdGrpC = unsafe { host_alloc((*seg).mcxt, bytes, 8, false) }.cast();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_grp_read_impl`.
    unsafe { seg_gord_grp_read_impl(seg, g, col, 0, gr.hdr.ngroups, dst)? };
    gr.grps = dst.cast();
    Ok(())
}

pub(crate) unsafe fn cseg_gorder_range_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    group: i64,
    vs: *mut u32,
    ve: *mut u32,
    ns: *mut u32,
    ne: *mut u32,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
    let g = unsafe { gord_leaf(seg, col)? };
    if g.is_null() {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} is not there."
        )));
    }
    // SAFETY: `g` is valid and properly aligned per caller contract.
    let gr = unsafe { &mut *g };
    if gr.hdr.gcol < 0 {
        // SAFETY: `vs` is valid and within bounds per caller contract.
        unsafe {
            *vs = 0;
            *ve = gr.hdr.values;
            *ns = gr.hdr.values;
            *ne = gr.hdr.entries;
        }
        return Ok(());
    }
    let mut lo = 0u32;
    let mut hi = gr.hdr.ngroups;
    if gr.grps.is_null() {
        gr.gprobes += 1;
        if gr.gprobes > 1 && u64::from(gr.hdr.ngroups) * SIFT_CGORD_GRPENT <= SIFT_CGORD_GRP_EAGER {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_group_table`.
            unsafe { gord_group_table(seg, col)? };
        }
    }
    let grps = gr.grps.cast::<SiftCGOrdGrpC>();
    if !grps.is_null() {
        let start = i64::from(gr.ghint) + 1;
        let stop = i64::from(gr.ghint) - 1;
        let mut c = start;
        while c >= stop {
            // SAFETY: `grps.add` is valid and within bounds per caller contract.
            if c >= 0 && (c as u32) < hi && unsafe { (*grps.add(c as usize)).group } == group {
                lo = c as u32;
                hi = lo;
                break;
            }
            c -= 1;
        }
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut e = SiftCGOrdGrpC::default();
        if !grps.is_null() {
            // SAFETY: `grps.add` is valid and within bounds per caller contract.
            e = unsafe { *grps.add(mid as usize) };
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_grp_read_impl`.
            unsafe { seg_gord_grp_read_impl(seg, g, col, mid, 1, &mut e)? };
        }
        if e.group < group {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo < gr.hdr.ngroups {
        let mut e = SiftCGOrdGrpC::default();
        if !grps.is_null() {
            // SAFETY: `grps.add` is valid and within bounds per caller contract.
            e = unsafe { *grps.add(lo as usize) };
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_grp_read_impl`.
            unsafe { seg_gord_grp_read_impl(seg, g, col, lo, 1, &mut e)? };
        }
        if e.group == group {
            if u64::from(e.vstart) + u64::from(e.vcount) > u64::from(gr.hdr.values)
                || e.nstart < gr.hdr.values
                || u64::from(e.nstart) + u64::from(e.ncount) > u64::from(gr.hdr.entries)
            {
                return Err(seg_corrupt(format!(
                    "The global order of leaf {col} has a malformed group."
                )));
            }
            gr.ghint = lo;
            // SAFETY: `vs` is valid and within bounds per caller contract.
            unsafe {
                *vs = e.vstart;
                *ve = e.vstart + e.vcount;
                *ns = e.nstart;
                *ne = e.nstart + e.ncount;
            }
            return Ok(());
        }
    }
    // SAFETY: `vs` is valid and within bounds per caller contract.
    unsafe {
        *vs = 0;
        *ve = 0;
        *ns = 0;
        *ne = 0;
    }
    Ok(())
}

pub(crate) unsafe fn cseg_gorder_group_at_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    gi: u32,
    group: *mut i64,
    vs: *mut u32,
    ve: *mut u32,
    ns: *mut u32,
    ne: *mut u32,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
    let g = unsafe { gord_leaf(seg, col)? };
    // SAFETY: `g` is valid and non-null per caller contract.
    if g.is_null() || unsafe { (*g).hdr.gcol } < 0 || gi >= unsafe { (*g).hdr.ngroups } {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has no group {gi}."
        )));
    }
    // SAFETY: `g` is valid and properly aligned per caller contract.
    let gr = unsafe { &mut *g };
    if u64::from(gr.hdr.ngroups) * SIFT_CGORD_GRPENT <= SIFT_CGORD_GRP_EAGER {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_group_table`.
        unsafe { gord_group_table(seg, col)? };
    }
    let mut e = SiftCGOrdGrpC::default();
    if !gr.grps.is_null() {
        // SAFETY: `gr.grps.cast` is valid and within bounds per caller contract.
        e = unsafe { *gr.grps.cast::<SiftCGOrdGrpC>().add(gi as usize) };
    } else {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_grp_read_impl`.
        unsafe { seg_gord_grp_read_impl(seg, g, col, gi, 1, &mut e)? };
    }
    if u64::from(e.vstart) + u64::from(e.vcount) > u64::from(gr.hdr.values)
        || e.nstart < gr.hdr.values
        || u64::from(e.nstart) + u64::from(e.ncount) > u64::from(gr.hdr.entries)
    {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has a malformed group."
        )));
    }
    // SAFETY: `group` is valid and within bounds per caller contract.
    unsafe {
        *group = e.group;
        *vs = e.vstart;
        *ve = e.vstart + e.vcount;
        *ns = e.nstart;
        *ne = e.nstart + e.ncount;
    }
    Ok(())
}

pub use super::gorder_core_ffi::*;
