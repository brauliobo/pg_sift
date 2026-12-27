//! Format 1 segment verification of point directories, global orders, header mirror,
//! and superunits (`seg/verify.c` + `seg/verify_super.c` cutover).

use crate::seg::core::seg_read_impl;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::abi::bm::{
    MirrorHeaderC, MirrorRangeC, SEG_HDR_EXTENTS_OFF, SIFT_CGORD_HDR, SIFT_COL_FORMAT_EXACTSLOT,
    SIFT_CPOINT_TID_MAXOFF, SIFT_PAGE_PAYLOAD,
};
use crate::common::align8_u64;
use crate::core::mirror::{seg_mirror_sum, sift_rs_mirror_find, sift_rs_mirror_validate};
use crate::seg::gorder::sub::cseg_gorder_str_impl;
use crate::seg::gorder::sub::seg_gord_dir_read_impl;
use crate::seg::gorder::sub::seg_gord_dirent_impl;
use crate::seg::gorder::sub::seg_gord_gat_impl;
use crate::seg::gorder::sub::seg_gord_leaf_impl;
use crate::seg::gorder::sub::seg_gord_perm_impl;
use crate::seg::gorder::sub::seg_gord_strs_impl;
use crate::seg::{
    PointLeafC, SIFT_CGORD_CAP, SIFT_CGORD_DIRENT, SIFT_SB_SHIFT, SegPrivC, SiftColSegmentC,
    TidAccC, cgord_anchor_bytes, cgord_anchors, payload_bytes, seg_corrupt, seg_hdrlen,
    sift_r3_cseg_gorder_chunk, sift_r3_cseg_unit_of_sb, sift_r3_seg_gord_grp_read,
    sift_r3_seg_point_list_count, sift_r3_seg_point_list_read, sift_r3_seg_points_read,
    sift_r3_seg_read_stream, sift_r3_seg_tid_slot_read,
};
use crate::table::col::gorder::read::{
    SiftCGOrdGrpRunC, sift_cgord_groups_check, sift_cgord_groups_done,
};
use crate::table::col::gorder::seek::SiftCGOrdGrpC;
use crate::table::col::point::SiftCPackParC;
use crate::table::host_helpers::host_free;

const VERIFY_GROUPS: u32 = 1024;
use crate::consts::{SIFT_CPOINT_DENSE, SIFT_CPOINT_EMPTY, SIFT_CPOINT_LIST};

#[inline]
fn cpoint_pk_get(buf: &[u8], bit: u64, nbits: u8) -> u64 {
    if nbits == 0 {
        return 0;
    }
    let byte = (bit / 8) as usize;
    let sh = (bit & 7) as u32;
    let mut w = 0u64;
    for i in 0..8 {
        if byte + i < buf.len() {
            w |= u64::from(buf[byte + i]) << (i * 8);
        }
    }
    let mut v = w >> sh;
    if sh + u32::from(nbits) > 64 && byte + 8 < buf.len() {
        v |= u64::from(buf[byte + 8]) << (64 - sh);
    }
    if nbits == 64 {
        v
    } else {
        v & ((1u64 << nbits) - 1)
    }
}

#[inline]
fn cpoint_pk_tid(par: &SiftCPackParC, code: u64) -> u64 {
    let pmul = u64::from(par.pmul);
    ((par.pbase + code / pmul) << 16) | (code % pmul)
}

/* ---------- verify.c ---------- */

unsafe fn verify_gorder(
    seg: *mut SiftColSegmentC,
    col: c_int,
    total: u32,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let Some(g) = seg_gord_leaf_impl(seg, col)? else {
            return Ok(());
        };
        let gr = &*g;
        let mut run = SiftCGOrdGrpRunC {
            vnext: 0,
            nnext: gr.hdr.values,
            prev: 0,
            started: false,
        };
        if gr.hdr.strbytes != 0 {
            let _ = seg_gord_strs_impl(seg, g, col)?;
        }
        {
            seg_gord_dir_read_impl(seg, g, col)?;
            let _ = seg_gord_gat_impl(seg, g, col)?;
        }
        let gr = &*g;
        if gr.hdr.vtotal != 0 {
            if gr.hdr.vtotal > total || (gr.hdr.entries - gr.hdr.values) > total - gr.hdr.vtotal {
                return Err(seg_corrupt(format!(
                    "The ends of the global order of leaf {col} hold {} entries and {} values of {total} rows, {} with a value.",
                    gr.hdr.entries, gr.hdr.values, gr.hdr.vtotal
                )));
            }
        } else if if gr.hdr.gcol < 0 {
            gr.hdr.entries != total
        } else {
            gr.hdr.entries > total
        } {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} holds {} entries for {total} rows.",
                gr.hdr.entries
            )));
        }

        let mut next = SIFT_CGORD_HDR + u64::from(gr.hdr.chunks) * SIFT_CGORD_DIRENT;
        let vchunks = gr.hdr.values.div_ceil(gr.hdr.crows);
        let mut pf = 0i64;
        for c in 0..gr.hdr.chunks {
            let d = seg_gord_dirent_impl(seg, g, col, c)?;
            if u64::from(d.off) != next || (gr.hdr.gcol < 0 && c > 0 && c < vchunks && d.first < pf)
            {
                return Err(seg_corrupt(format!(
                    "The global order of leaf {col} has a malformed directory entry {c}."
                )));
            }
            pf = d.first;
            next = u64::from(d.off)
                + align8_u64(u64::from(d.klen))
                + align8_u64(u64::from(d.alen))
                + cgord_anchor_bytes(cgord_anchors(d.pad));
        }

        let mut key = vec![0i64; SIFT_CGORD_CAP];
        let mut addr = vec![0u64; SIFT_CGORD_CAP];
        let mut have = u32::MAX;
        let mut pk = 0i64;
        let mut pa = 0u64;
        let mut wat = 0u32;
        let mut wn = 0u32;
        let mut win: Vec<SiftCGOrdGrpC> = vec![core::mem::zeroed(); VERIFY_GROUPS as usize];

        let nranges = if gr.hdr.gcol < 0 {
            2
        } else {
            2 * gr.hdr.ngroups
        };
        for r in 0..nranges {
            let isnull = if gr.hdr.gcol < 0 { r == 1 } else { r % 2 == 1 };
            let (from, count) = if gr.hdr.gcol < 0 {
                if isnull {
                    (gr.hdr.values, gr.hdr.entries - gr.hdr.values)
                } else {
                    (0, gr.hdr.values)
                }
            } else {
                if r / 2 >= wat + wn {
                    wat = r / 2;
                    wn = VERIFY_GROUPS.min(gr.hdr.ngroups - wat);
                    sift_r3_seg_gord_grp_read(seg, g, col, wat, wn, win.as_mut_ptr())?;
                    if !sift_cgord_groups_check(&gr.hdr, &mut run, win.as_ptr(), wn) {
                        return Err(seg_corrupt(format!(
                            "The global order of leaf {col} has malformed groups."
                        )));
                    }
                }
                let grp = &win[(r / 2 - wat) as usize];
                if isnull {
                    (grp.nstart, grp.ncount)
                } else {
                    (grp.vstart, grp.vcount)
                }
            };
            for p in from..(from + count) {
                let chunk = p / gr.hdr.crows;
                if chunk != have {
                    have = chunk;
                    let mut got = 0u32;

                    sift_r3_cseg_gorder_chunk(
                        seg,
                        col,
                        have,
                        key.as_mut_ptr(),
                        addr.as_mut_ptr(),
                        &mut got,
                    )?;
                }
                let slot = (p % gr.hdr.crows) as usize;
                let k = key[slot];
                let a = addr[slot];
                if p != from
                    && if isnull {
                        a <= pa
                    } else {
                        k < pk || (k == pk && gr.hdr.quant == 0 && a <= pa)
                    }
                {
                    return Err(seg_corrupt(format!(
                        "The global order of leaf {col} is out of order at entry {p}."
                    )));
                }
                if !isnull && gr.hdr.vtotal != 0 && p == gr.hdr.head && p != from && k == pk {
                    return Err(seg_corrupt(format!(
                        "The ends of the global order of leaf {col} split the run of the key {pk}."
                    )));
                }
                pk = k;
                pa = a;
                if !isnull && gr.hdr.strbytes != 0 && (pk as u64) >= u64::from(gr.nstr) {
                    return Err(seg_corrupt(format!(
                        "The global order of leaf {col} has the rank {pk} of {} strings at entry {p}.",
                        gr.nstr
                    )));
                }
                if p.is_multiple_of(4096) {
                    crate::pg::error::check_interrupts()?;
                }
            }
        }
        if gr.hdr.gcol >= 0 && !sift_cgord_groups_done(&gr.hdr, &run) {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} has malformed groups."
            )));
        }
        if gr.hdr.strbytes != 0 {
            let mut seen = if gr.hdr.strperm {
                vec![0u8; (gr.nstr as usize) / 8 + 1]
            } else {
                Vec::new()
            };
            for r in 0..gr.nstr {
                let mut slen = 0u32;
                let _ = cseg_gorder_str_impl(seg, col, r, &mut slen)?;
                if !seen.is_empty() {
                    let code = seg_gord_perm_impl(seg, g, col, r)? as usize;
                    if (seen[code / 8] >> (code % 8)) & 1 != 0 {
                        return Err(seg_corrupt(format!(
                            "The global order of leaf {col} names the string {code} twice."
                        )));
                    }
                    seen[code / 8] |= 1u8 << (code % 8);
                }
                if r.is_multiple_of(4096) {
                    crate::pg::error::check_interrupts()?;
                }
            }
        }
        Ok(())
    }
}

unsafe fn verify_packed(
    seg: *mut SiftColSegmentC,
    c: c_int,
    pl: &PointLeafC,
    total: u32,
) -> Result<u32, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let par = &pl.pk;
        let width = u32::from(par.rbits) + u32::from(par.pbits);
        let chunk = 4096u32;
        let dir = (u64::from(par.nbuckets + 1) * 4 + 7) & !7u64;
        let mut starts = vec![0u32; (par.nbuckets as usize) + 1];
        let mut buf =
            vec![0u8; (usize::try_from(chunk).unwrap_or(4096) * (width as usize)) / 8 + 24];

        seg_read_impl(seg, pl.at, starts.len() * 4, starts.as_mut_ptr().cast())?;
        if starts[0] != 0 || starts[par.nbuckets as usize] != pl.nslots {
            return Err(seg_corrupt(format!(
                "The packed point directory of leaf {c} starts at entry {} and ends at {} of {}.",
                starts[0], starts[par.nbuckets as usize], pl.nslots
            )));
        }
        for i in 0..(par.nbuckets as usize) {
            if starts[i] > starts[i + 1] {
                return Err(seg_corrupt(format!(
                    "The packed point directory of leaf {c} has the bucket {i} from entry {} to {}.",
                    starts[i],
                    starts[i + 1]
                )));
            }
        }

        let mut keys = 0u32;
        let mut prem = 0u64;
        let mut pcode = 0u64;
        let mut b = 0usize;
        let mut e = 0u32;
        let nsb = (*seg).nsb;
        while e < pl.nslots {
            let m = chunk.min(pl.nslots - e);
            let first = u64::from(e) * u64::from(width) / 8;
            let last = (u64::from(e + m) * u64::from(width)).div_ceil(8);
            let span = (last - first) as usize;
            buf[..(span + 8)].fill(0);
            seg_read_impl(seg, pl.at + dir + first, span, buf.as_mut_ptr())?;
            for j in 0..m {
                let ej = e + j;
                let bit_at = u64::from(ej) * u64::from(width) - first * 8;
                let rem = cpoint_pk_get(&buf, bit_at, par.rbits);
                let code = cpoint_pk_get(&buf, bit_at + u64::from(par.rbits), par.pbits);
                while starts[b + 1] <= ej {
                    b += 1;
                }
                if ej != starts[b] && (rem < prem || (rem == prem && code <= pcode)) {
                    return Err(seg_corrupt(format!(
                        "The packed point directory of leaf {c} has entry {ej} out of order."
                    )));
                }
                if ej == starts[b] || rem != prem {
                    keys += 1;
                }
                prem = rem;
                pcode = code;
                if pl.tids {
                    let key = cpoint_pk_tid(par, code);
                    let blk = key >> 16;
                    let sb = (blk as u32) >> SIFT_SB_SHIFT;
                    let u = sift_r3_cseg_unit_of_sb(seg, sb);
                    if blk > u64::from(u32::MAX)
                        || u >= nsb
                        || (key & 0xFFFF) == 0
                        || (key & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF
                    {
                        return Err(seg_corrupt(format!(
                            "The packed point directory of leaf {c} lists the address {key:x}, which is in no unit of the segment."
                        )));
                    }
                } else if code >= u64::from(total) {
                    return Err(seg_corrupt(format!(
                        "The packed point directory of leaf {c} lists row {code} of {total}."
                    )));
                }
            }
            crate::pg::error::check_interrupts()?;
            e += chunk;
        }
        Ok(keys)
    }
}

/// # Safety
/// `seg` and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_verify_points(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut pl = ptr::null();
        sift_r3_seg_points_read(seg, &mut pl)?;
        let s = &*seg;
        let ncols = (*s.schema).ncols as usize;
        let total = if s.nsb > 0 {
            let last = &*s.sbdir.add((s.nsb - 1) as usize);
            (last.rank_base as u32) + last.nrows
        } else {
            0
        };
        let mut win = [0u64; 1024];
        let mut rows = [0u32; 1024];
        if !pl.is_null() {
            for c in 0..ncols {
                let p = &*pl.add(c);
                if p.nslots == 0 {
                    continue;
                }
                if p.packed {
                    if verify_packed(seg, c as c_int, p, total)? != p.nkeys {
                        return Err(seg_corrupt(format!(
                            "The packed point directory of leaf {c} has a different number of distinct keys than its record {}.",
                            p.nkeys
                        )));
                    }
                    continue;
                }
                if p.exact && s.entry.format < SIFT_COL_FORMAT_EXACTSLOT {
                    return Err(seg_corrupt(format!(
                        "The point directory of leaf {c} has an exact slot count in a segment of column format 1.{}.",
                        s.entry.format
                    )));
                }
                (*pl.cast_mut().add(c)).ndense = 0;
                let lists = p.at + u64::from(p.nslots) * 8;
                let mut listed = 0u64;
                let mut words = 0u64;
                let mut keys = 0u32;
                let mut pos = 0u32;
                while pos < p.nslots {
                    let m = (win.len() as u32).min(p.nslots - pos);

                    seg_read_impl(
                        seg,
                        p.at + u64::from(pos) * 8,
                        (m as usize) * 8,
                        win.as_mut_ptr().cast(),
                    )?;
                    for &slot in win.iter().take(m as usize) {
                        if slot == SIFT_CPOINT_EMPTY {
                            continue;
                        }
                        keys += 1;
                        let payload = slot as u32;
                        let mut cnt = 1u32;
                        if p.tids {
                            let mut a: TidAccC = core::mem::zeroed();
                            a.seg = seg;
                            a.col = c as c_int;
                            a.pl = p;
                            sift_r3_seg_tid_slot_read(&mut a, slot)?;
                            for i in 1..(a.n as usize) {
                                if *a.t.add(i) <= *a.t.add(i - 1) {
                                    host_free(a.t);
                                    return Err(seg_corrupt(format!(
                                        "The point directory of leaf {c} lists an address twice or out of order."
                                    )));
                                }
                            }
                            cnt = a.n;
                            words += u64::from(a.words);
                            host_free(a.t);
                        } else if (payload & SIFT_CPOINT_LIST as u32) != 0 && p.zrows {
                            let mut nw = 0u32;
                            let mut list_ptr = ptr::null_mut();

                            sift_r3_seg_point_list_read(
                                seg,
                                c as c_int,
                                p,
                                payload & !SIFT_CPOINT_LIST as u32,
                                u64::from(total - 1),
                                u32::MAX,
                                &mut cnt,
                                &mut nw,
                                &mut list_ptr,
                            )?;
                            host_free(list_ptr);
                            words += u64::from(nw);
                        } else if (payload & SIFT_CPOINT_LIST as u32) != 0 {
                            let off = payload & !SIFT_CPOINT_LIST as u32;
                            sift_r3_seg_point_list_count(seg, c as c_int, p, off, &mut cnt)?;
                            words += 1 + u64::from(cnt);
                            let mut prev = 0u32;
                            let mut i = 0u32;
                            while i < cnt {
                                let got = (rows.len() as u32).min(cnt - i);

                                seg_read_impl(
                                    seg,
                                    lists + u64::from(off + 1 + i) * 4,
                                    (got as usize) * 4,
                                    rows.as_mut_ptr().cast(),
                                )?;
                                for (k, &rv) in rows.iter().enumerate().take(got as usize) {
                                    if rv >= total || (i + (k as u32) > 0 && rv <= prev) {
                                        return Err(seg_corrupt(format!(
                                            "The point directory of leaf {c} lists row {rv} of {total} out of order."
                                        )));
                                    }
                                    prev = rv;
                                }
                                i += got;
                            }
                        } else if payload == SIFT_CPOINT_DENSE as u32 {
                            cnt = 1;
                            (*pl.cast_mut().add(c)).ndense += 1;
                        } else if payload >= total {
                            return Err(seg_corrupt(format!(
                                "The point directory of leaf {c} lists row {payload} of {total}."
                            )));
                        }
                        listed += u64::from(cnt);
                    }
                    crate::pg::error::check_interrupts()?;
                    pos += win.len() as u32;
                }
                if keys != p.nkeys || listed != u64::from(p.count) || words != u64::from(p.words) {
                    return Err(seg_corrupt(format!(
                        "The point directory of leaf {c} lists {keys} keys, {listed} rows and {words} words, its record {}, {} and {}.",
                        p.nkeys, p.count, p.words
                    )));
                }
            }
        }
        for c in 0..(2 * ncols) {
            verify_gorder(seg, c as c_int, total)?;
        }
        Ok(())
    }
}

/* ---------- mirror helpers in verify.c ---------- */

#[inline]
fn mirror_hdr(pv: &SegPrivC) -> MirrorHeaderC {
    let mut h = MirrorHeaderC::default();
    // SAFETY: `pv.mirror` is non-null and starts with `MirrorHeaderC`.
    unsafe {
        ptr::copy_nonoverlapping(
            pv.mirror,
            (&raw mut h).cast::<u8>(),
            size_of::<MirrorHeaderC>(),
        );
    }
    h
}

#[inline]
fn mirror_rng(pv: &SegPrivC, i: u32) -> MirrorRangeC {
    let mut r = MirrorRangeC::default();
    // SAFETY: `i < nranges`.
    unsafe {
        ptr::copy_nonoverlapping(
            pv.mirror
                .add(size_of::<MirrorHeaderC>() + (i as usize) * size_of::<MirrorRangeC>()),
            (&raw mut r).cast::<u8>(),
            size_of::<MirrorRangeC>(),
        );
    }
    r
}

fn mirror_check_sum(seg: &SiftColSegmentC, pv: &SegPrivC) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let h = mirror_hdr(pv);
        let got = seg_mirror_sum(
            pv.mirror.add(size_of::<MirrorHeaderC>()).cast(),
            (h.len as usize) - size_of::<MirrorHeaderC>(),
        );
        if h.sum != got {
            return Err(super::segment_damage(
                seg,
                format!(
                    "The mirror in the header page ({} bytes, {} ranges) is damaged.",
                    h.len, h.nranges
                ),
            ));
        }
        Ok(())
    }
}

/// # Safety
/// `seg` and `err` must be valid pointers.
pub unsafe fn sift_rs_seg_mirror_attach(
    seg: *mut SiftColSegmentC,
    used: usize,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let pv = &mut *s.priv_ptr;
        let hlen = seg_hdrlen(&*s.hdr);
        let blk = s.hdr.cast::<u8>().add(hlen);
        let room = used.saturating_sub(hlen);
        let mut h = MirrorHeaderC::default();
        let mut bad_idx = 0u32;
        let rc = sift_rs_mirror_validate(
            blk,
            room,
            payload_bytes(s.sr.npages),
            &mut h as *mut MirrorHeaderC,
            &mut bad_idx,
        );
        if rc == 0 {
            return Ok(());
        }
        if rc == -1 {
            return Err(super::segment_damage(
                s,
                format!(
                    "The mirror in the header page ({} bytes, {} ranges) is damaged.",
                    h.len, h.nranges
                ),
            ));
        }
        if rc == -2 {
            return Err(super::segment_damage(
                s,
                format!(
                    "Range {bad_idx} of the mirror in the header page lies outside the stream or the block."
                ),
            ));
        }
        pv.mirror = blk;
        Ok(())
    }
}

/// # Safety
/// `seg`, `dst`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_seg_mirror_copy(
    seg: *const SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut c_void,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pv = &mut *(*seg).priv_ptr;
        let mut at = 0usize;
        if pv.mirror.is_null() || !sift_rs_mirror_find(pv.mirror, off, len, &mut at) {
            *out = false;
            return Ok(());
        }
        if !pv.mirror_sound {
            mirror_check_sum(&*seg, pv)?;
            pv.mirror_sound = true;
            if !pv.head.is_null() {
                (*pv.head).mirror_sound = true;
            }
        }

        ptr::copy_nonoverlapping(pv.mirror.add(at), dst.cast::<u8>(), len);
        *out = true;

        Ok(())
    }
}

/// # Safety
/// `seg` and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_verify_mirror(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pv = &*(*seg).priv_ptr;
        if pv.mirror.is_null() {
            return Ok(());
        }
        mirror_check_sum(&*seg, pv)?;
        let nranges = mirror_hdr(pv).nranges;
        let mut buf: Vec<u8> = Vec::new();
        for i in 0..nranges {
            let r = mirror_rng(pv, i);
            let rlen = r.len as usize;
            if buf.len() < rlen {
                buf.resize(rlen, 0);
            }
            sift_r3_seg_read_stream(seg, r.off, rlen, buf.as_mut_ptr().cast())?;
            let mir_slice = core::slice::from_raw_parts(pv.mirror.add(r.at as usize), rlen);
            if &buf[..rlen] != mir_slice {
                return Err(super::segment_damage(
                    &*seg,
                    format!(
                        "The mirror of the header page differs from the stream at {} ({} bytes).",
                        r.off, r.len
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// Direct pure C-ABI export for `sift_cseg_mirror_for`.
///
/// # Safety
/// `seg` and `len` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_mirror_for(
    seg: *const SiftColSegmentC,
    nextents: u32,
    len: *mut u32,
) -> *const c_void {
    // SAFETY: `seg`, `seg.priv_ptr`, and `len` are valid.
    unsafe {
        *len = 0;
        let pv = &*(*seg).priv_ptr;
        if pv.mirror.is_null() {
            return ptr::null();
        }
        let mlen = mirror_hdr(pv).len as u32;
        if SEG_HDR_EXTENTS_OFF + (nextents as usize) * 8 + (mlen as usize) > SIFT_PAGE_PAYLOAD {
            return ptr::null();
        }
        *len = mlen;
        pv.mirror.cast()
    }
}

#[cfg(feature = "testing")]
/// Direct pure C-ABI export for `sift_cseg_mirror_range`.
///
/// # Safety
/// `seg`, `off`, `len`, and `block` must be valid pointers.
pub unsafe fn sift_cseg_mirror_range(
    seg: *const SiftColSegmentC,
    i: u32,
    off: *mut u64,
    len: *mut u32,
    block: *mut u32,
) -> bool {
    // SAFETY: `seg`, `seg.priv_ptr`, `off`, `len`, `block` are valid.
    unsafe {
        let pv = &*(*seg).priv_ptr;
        if pv.mirror.is_null() {
            return false;
        }
        let h = mirror_hdr(pv);
        if i >= h.nranges {
            return false;
        }
        let r = mirror_rng(pv, i);
        *off = r.off;
        *len = r.len;
        *block = h.len as u32;
        true
    }
}
