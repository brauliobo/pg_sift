//! Format 1 segment verification of point directories, global orders, header mirror,
//! and superunits (`seg/verify.c` + `seg/verify_super.c` cutover).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_gorder_read::{
    SiftCGOrdGrpRunC, sift_cgord_groups_check, sift_cgord_groups_done,
};
use crate::am_table_ffi::f1_gorder_seek::SiftCGOrdGrpC;
use crate::am_table_ffi::f1_point::SiftCPackParC;
use crate::am_table_ffi::host_helpers::host_free;
use crate::c_host::sift_host_check_interrupts;
use crate::flip2_f1::mirror::{seg_mirror_sum, sift_rs_mirror_find, sift_rs_mirror_validate};
use crate::r3_f1_bm_ffi::abi::{
    MirrorHeaderC, MirrorRangeC, SEG_HDR_EXTENTS_OFF, SIFT_CGORD_HDR, SIFT_COL_FORMAT_EXACTSLOT,
    SIFT_CPOINT_TID_MAXOFF, SIFT_PAGE_PAYLOAD,
};
use crate::r3_f1_bm_ffi::align8_u64;
use crate::r3_f1_bm_ffi::seg::gorder_sub::{
    cseg_gorder_str_impl, seg_gord_dir_read_impl, seg_gord_dirent_impl, seg_gord_gat_impl,
    seg_gord_leaf_impl, seg_gord_perm_impl, seg_gord_strs_impl,
};
use crate::r3_f1_bm_ffi::seg::{
    PointLeafC, SIFT_CGORD_CAP, SIFT_CGORD_DIRENT, SIFT_SB_SHIFT, SegPrivC, SiftColSegmentC,
    TidAccC, cgord_anchor_bytes, cgord_anchors, payload_bytes, seg_corrupt, seg_hdrlen,
    sift_r3_cseg_gorder_chunk, sift_r3_cseg_unit_of_sb, sift_r3_seg_gord_grp_read,
    sift_r3_seg_point_list_count, sift_r3_seg_point_list_read, sift_r3_seg_points_read,
    sift_r3_seg_read, sift_r3_seg_read_stream, sift_r3_seg_tid_slot_read,
};

const VERIFY_GROUPS: u32 = 1024;
const SIFT_CPOINT_EMPTY: u64 = u64::MAX;
const SIFT_CPOINT_LIST: u32 = 1u32 << 31;
const SIFT_CPOINT_DENSE: u32 = 0x7FFF_FFFF;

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
    // SAFETY: loads global order leaf if present.
    let Some(g) = (unsafe { seg_gord_leaf_impl(seg, col)? }) else {
        return Ok(());
    };
    // SAFETY: `g` is valid.
    let gr = unsafe { &*g };
    let mut run = SiftCGOrdGrpRunC {
        vnext: 0,
        nnext: gr.hdr.values,
        prev: 0,
        started: false,
    };
    if gr.hdr.strbytes != 0 {
        // SAFETY: validates string header.
        let _ = unsafe { seg_gord_strs_impl(seg, g, col)? };
    }
    // SAFETY: reads directory and checks `gat`.
    unsafe {
        seg_gord_dir_read_impl(seg, g, col)?;
        let _ = seg_gord_gat_impl(seg, g, col)?;
    }
    // SAFETY: refreshes reference after `seg_gord_dir_read_impl` / `gat`.
    let gr = unsafe { &*g };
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

    let mut next = (SIFT_CGORD_HDR as u64) + u64::from(gr.hdr.chunks) * (SIFT_CGORD_DIRENT as u64);
    let vchunks = gr.hdr.values.div_ceil(gr.hdr.crows);
    let mut pf = 0i64;
    for c in 0..gr.hdr.chunks {
        // SAFETY: validates directory entry `c`.
        let d = unsafe { seg_gord_dirent_impl(seg, g, col, c)? };
        if u64::from(d.off) != next || (gr.hdr.gcol < 0 && c > 0 && c < vchunks && d.first < pf) {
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
    // SAFETY: zero-init group window array.
    let mut win: Vec<SiftCGOrdGrpC> = vec![unsafe { core::mem::zeroed() }; VERIFY_GROUPS as usize];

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
                crate::guard::host_try(|eb| {
                    // SAFETY: reads group window.
                    unsafe { sift_r3_seg_gord_grp_read(seg, g, col, wat, wn, win.as_mut_ptr(), eb) }
                })?;
                // SAFETY: `sift_cgord_groups_check` is a Rust FFI helper.
                if !unsafe { sift_cgord_groups_check(&gr.hdr, &mut run, win.as_ptr(), wn) } {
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
                crate::guard::host_try(|eb| {
                    // SAFETY: decodes chunk `have`.
                    unsafe {
                        sift_r3_cseg_gorder_chunk(
                            seg,
                            col,
                            have,
                            key.as_mut_ptr(),
                            addr.as_mut_ptr(),
                            &mut got,
                            eb,
                        )
                    }
                })?;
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
                // SAFETY: checks interrupts under `SIFT_HOST_TRY`.
                crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
            }
        }
    }
    // SAFETY: checks final group coverage.
    if gr.hdr.gcol >= 0 && !unsafe { sift_cgord_groups_done(&gr.hdr, &run) } {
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
            // SAFETY: verifies string `r` decodes cleanly.
            let _ = unsafe { cseg_gorder_str_impl(seg, col, r, &mut slen)? };
            if !seen.is_empty() {
                // SAFETY: reads code for rank `r`.
                let code = unsafe { seg_gord_perm_impl(seg, g, col, r)? } as usize;
                if (seen[code / 8] >> (code % 8)) & 1 != 0 {
                    return Err(seg_corrupt(format!(
                        "The global order of leaf {col} names the string {code} twice."
                    )));
                }
                seen[code / 8] |= 1u8 << (code % 8);
            }
            if r.is_multiple_of(4096) {
                // SAFETY: checks interrupts.
                crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
            }
        }
    }
    Ok(())
}

unsafe fn verify_packed(
    seg: *mut SiftColSegmentC,
    c: c_int,
    pl: &PointLeafC,
    total: u32,
) -> Result<u32, SiftError> {
    let par = &pl.pk;
    let width = u32::from(par.rbits) + u32::from(par.pbits);
    let chunk = 4096u32;
    let dir = (u64::from(par.nbuckets + 1) * 4 + 7) & !7u64;
    let mut starts = vec![0u32; (par.nbuckets as usize) + 1];
    let mut buf = vec![0u8; (usize::try_from(chunk).unwrap_or(4096) * (width as usize)) / 8 + 24];

    crate::guard::host_try(|eb| {
        // SAFETY: reads bucket directory.
        unsafe { sift_r3_seg_read(seg, pl.at, starts.len() * 4, starts.as_mut_ptr().cast(), eb) }
    })?;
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
    // SAFETY: `seg` is valid.
    let nsb = unsafe { (*seg).nsb };
    while e < pl.nslots {
        let m = chunk.min(pl.nslots - e);
        let first = u64::from(e) * u64::from(width) / 8;
        let last = (u64::from(e + m) * u64::from(width)).div_ceil(8);
        let span = (last - first) as usize;
        buf[..(span + 8)].fill(0);
        crate::guard::host_try(|eb| {
            // SAFETY: reads packed entries chunk.
            unsafe { sift_r3_seg_read(seg, pl.at + dir + first, span, buf.as_mut_ptr().cast(), eb) }
        })?;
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
                // SAFETY: `sift_r3_cseg_unit_of_sb` is pure.
                let u = unsafe { sift_r3_cseg_unit_of_sb(seg, sb) };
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
        // SAFETY: checks interrupts.
        crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
        e += chunk;
    }
    Ok(keys)
}

/// FFI entrypoint for `sift_cseg_verify_points`.
///
/// # Safety
/// `seg` and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_verify_points(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut pl = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: reads point directory records.
            unsafe { sift_r3_seg_points_read(seg, &mut pl, eb) }
        })?;
        // SAFETY: `seg` and `seg.schema` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*s.schema).ncols as usize };
        let total = if s.nsb > 0 {
            // SAFETY: `s.nsb - 1 < s.nsb`.
            let last = unsafe { &*s.sbdir.add((s.nsb - 1) as usize) };
            (last.rank_base as u32) + last.nrows
        } else {
            0
        };
        let mut win = [0u64; 1024];
        let mut rows = [0u32; 1024];
        if !pl.is_null() {
            for c in 0..ncols {
                // SAFETY: `c < ncols`.
                let p = unsafe { &*pl.add(c) };
                if p.nslots == 0 {
                    continue;
                }
                if p.packed {
                    // SAFETY: verifies packed table.
                    if unsafe { verify_packed(seg, c as c_int, p, total)? } != p.nkeys {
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
                // SAFETY: resets `ndense` counter on mutable point leaf record.
                unsafe { (*pl.cast_mut().add(c)).ndense = 0 };
                let lists = p.at + u64::from(p.nslots) * 8;
                let mut listed = 0u64;
                let mut words = 0u64;
                let mut keys = 0u32;
                let mut pos = 0u32;
                while pos < p.nslots {
                    let m = (win.len() as u32).min(p.nslots - pos);
                    crate::guard::host_try(|eb| {
                        // SAFETY: reads slot window.
                        unsafe {
                            sift_r3_seg_read(
                                seg,
                                p.at + u64::from(pos) * 8,
                                (m as usize) * 8,
                                win.as_mut_ptr().cast(),
                                eb,
                            )
                        }
                    })?;
                    for &slot in win.iter().take(m as usize) {
                        if slot == SIFT_CPOINT_EMPTY {
                            continue;
                        }
                        keys += 1;
                        let payload = slot as u32;
                        let mut cnt = 1u32;
                        if p.tids {
                            // SAFETY: zero-init `TidAccC`.
                            let mut a: TidAccC = unsafe { core::mem::zeroed() };
                            a.seg = seg;
                            a.col = c as c_int;
                            a.pl = p;
                            crate::guard::host_try(|eb| {
                                // SAFETY: reads slot TIDs via `seg_tid_slot_read`.
                                unsafe { sift_r3_seg_tid_slot_read(&mut a, slot, eb) }
                            })?;
                            for i in 1..(a.n as usize) {
                                // SAFETY: `a.t` has `a.n` entries.
                                if unsafe { *a.t.add(i) <= *a.t.add(i - 1) } {
                                    // SAFETY: frees `a.t`.
                                    unsafe { host_free(a.t.cast()) };
                                    return Err(seg_corrupt(format!(
                                        "The point directory of leaf {c} lists an address twice or out of order."
                                    )));
                                }
                            }
                            cnt = a.n;
                            words += u64::from(a.words);
                            // SAFETY: frees `a.t`.
                            unsafe { host_free(a.t.cast()) };
                        } else if (payload & SIFT_CPOINT_LIST) != 0 && p.zrows {
                            let mut nw = 0u32;
                            let mut list_ptr = ptr::null_mut();
                            crate::guard::host_try(|eb| {
                                // SAFETY: reads compressed row list.
                                unsafe {
                                    sift_r3_seg_point_list_read(
                                        seg,
                                        c as c_int,
                                        p,
                                        payload & !SIFT_CPOINT_LIST,
                                        u64::from(total - 1),
                                        u32::MAX,
                                        &mut cnt,
                                        &mut nw,
                                        &mut list_ptr,
                                        eb,
                                    )
                                }
                            })?;
                            // SAFETY: frees `list_ptr`.
                            unsafe { host_free(list_ptr.cast()) };
                            words += u64::from(nw);
                        } else if (payload & SIFT_CPOINT_LIST) != 0 {
                            let off = payload & !SIFT_CPOINT_LIST;
                            crate::guard::host_try(|eb| {
                                // SAFETY: reads row list count.
                                unsafe {
                                    sift_r3_seg_point_list_count(
                                        seg, c as c_int, p, off, &mut cnt, eb,
                                    )
                                }
                            })?;
                            words += 1 + u64::from(cnt);
                            let mut prev = 0u32;
                            let mut i = 0u32;
                            while i < cnt {
                                let got = (rows.len() as u32).min(cnt - i);
                                crate::guard::host_try(|eb| {
                                    // SAFETY: reads `got` row ids.
                                    unsafe {
                                        sift_r3_seg_read(
                                            seg,
                                            lists + u64::from(off + 1 + i) * 4,
                                            (got as usize) * 4,
                                            rows.as_mut_ptr().cast(),
                                            eb,
                                        )
                                    }
                                })?;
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
                        } else if payload == SIFT_CPOINT_DENSE {
                            cnt = 1;
                            // SAFETY: increments `ndense` counter.
                            unsafe { (*pl.cast_mut().add(c)).ndense += 1 };
                        } else if payload >= total {
                            return Err(seg_corrupt(format!(
                                "The point directory of leaf {c} lists row {payload} of {total}."
                            )));
                        }
                        listed += u64::from(cnt);
                    }
                    // SAFETY: checks interrupts.
                    crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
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
            // SAFETY: verifies global order slot `c`.
            unsafe { verify_gorder(seg, c as c_int, total)? };
        }
        Ok(())
    })
}

/* ---------- mirror helpers in verify.c ---------- */

#[inline]
unsafe fn mirror_hdr(pv: &SegPrivC) -> MirrorHeaderC {
    let mut h = MirrorHeaderC::default();
    // SAFETY: `pv.mirror` is non-null and starts with `MirrorHeaderC`.
    unsafe {
        ptr::copy_nonoverlapping(
            pv.mirror,
            (&mut h as *mut MirrorHeaderC).cast::<u8>(),
            size_of::<MirrorHeaderC>(),
        );
    }
    h
}

#[inline]
unsafe fn mirror_rng(pv: &SegPrivC, i: u32) -> MirrorRangeC {
    let mut r = MirrorRangeC::default();
    // SAFETY: `i < nranges`.
    unsafe {
        ptr::copy_nonoverlapping(
            pv.mirror
                .add(size_of::<MirrorHeaderC>() + (i as usize) * size_of::<MirrorRangeC>()),
            (&mut r as *mut MirrorRangeC).cast::<u8>(),
            size_of::<MirrorRangeC>(),
        );
    }
    r
}

unsafe fn mirror_check_sum(pv: &SegPrivC) -> Result<(), SiftError> {
    // SAFETY: `pv.mirror` is non-null.
    let h = unsafe { mirror_hdr(pv) };
    // SAFETY: `seg_mirror_sum` is a Rust FFI helper.
    let got = unsafe {
        seg_mirror_sum(
            pv.mirror.add(size_of::<MirrorHeaderC>()).cast(),
            (h.len as usize) - size_of::<MirrorHeaderC>(),
        )
    };
    if h.sum != got {
        return Err(seg_corrupt(format!(
            "The mirror in the header page ({} bytes, {} ranges) is damaged.",
            h.len, h.nranges
        )));
    }
    Ok(())
}

/// FFI entrypoint for `seg_mirror_attach`.
///
/// # Safety
/// `seg` and `err` must be valid pointers.
pub unsafe fn sift_rs_seg_mirror_attach(
    seg: *mut SiftColSegmentC,
    used: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg`, `seg.hdr`, `seg.priv_ptr` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
        let pv = unsafe { &mut *s.priv_ptr };
        // SAFETY: `s.hdr` is valid and properly aligned per caller contract.
        let hlen = seg_hdrlen(unsafe { &*s.hdr });
        // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
        let blk = unsafe { s.hdr.cast::<u8>().add(hlen) };
        let room = used.saturating_sub(hlen);
        let mut h = MirrorHeaderC::default();
        let mut bad_idx = 0u32;
        // SAFETY: `sift_rs_mirror_validate` is a Rust FFI helper.
        let rc = unsafe {
            sift_rs_mirror_validate(
                blk,
                room,
                payload_bytes(s.sr.npages),
                (&mut h as *mut MirrorHeaderC).cast(),
                &mut bad_idx,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        if rc == -1 {
            return Err(seg_corrupt(format!(
                "The mirror in the header page ({} bytes, {} ranges) is damaged.",
                h.len, h.nranges
            )));
        }
        if rc == -2 {
            return Err(seg_corrupt(format!(
                "Range {bad_idx} of the mirror in the header page lies outside the stream or the block."
            )));
        }
        pv.mirror = blk;
        Ok(())
    })
}

/// FFI entrypoint for `seg_mirror_copy`.
///
/// # Safety
/// `seg`, `dst`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_seg_mirror_copy(
    seg: *const SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `seg.priv_ptr` are valid.
        let pv = unsafe { &mut *(*seg).priv_ptr };
        let mut at = 0usize;
        // SAFETY: `sift_rs_mirror_find` is a Rust FFI helper.
        if pv.mirror.is_null() || !unsafe { sift_rs_mirror_find(pv.mirror, off, len, &mut at) } {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        if !pv.mirror_sound {
            // SAFETY: verifies mirror checksum once.
            unsafe { mirror_check_sum(pv)? };
            pv.mirror_sound = true;
            if !pv.head.is_null() {
                // SAFETY: `pv.head` is valid.
                unsafe { (*pv.head).mirror_sound = true };
            }
        }
        // SAFETY: `pv.mirror + at` and `dst` cover `len` bytes.
        unsafe {
            ptr::copy_nonoverlapping(pv.mirror.add(at), dst.cast::<u8>(), len);
            *out = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_verify_mirror`.
///
/// # Safety
/// `seg` and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_verify_mirror(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `seg.priv_ptr` are valid.
        let pv = unsafe { &*(*seg).priv_ptr };
        if pv.mirror.is_null() {
            return Ok(());
        }
        // SAFETY: verifies checksum.
        unsafe { mirror_check_sum(pv)? };
        // SAFETY: `pv.mirror` is valid.
        let nranges = unsafe { mirror_hdr(pv).nranges };
        let mut buf: Vec<u8> = Vec::new();
        for i in 0..nranges {
            // SAFETY: `i < nranges`.
            let r = unsafe { mirror_rng(pv, i) };
            let rlen = r.len as usize;
            if buf.len() < rlen {
                buf.resize(rlen, 0);
            }
            crate::guard::host_try(|eb| {
                // SAFETY: reads range directly from stream bypassing mirror.
                unsafe { sift_r3_seg_read_stream(seg, r.off, rlen, buf.as_mut_ptr().cast(), eb) }
            })?;
            // SAFETY: compares mirror slice against stream slice.
            let mir_slice =
                unsafe { core::slice::from_raw_parts(pv.mirror.add(r.at as usize), rlen) };
            if &buf[..rlen] != mir_slice {
                return Err(seg_corrupt(format!(
                    "The mirror of the header page differs from the stream at {} ({} bytes).",
                    r.off, r.len
                )));
            }
        }
        Ok(())
    })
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_mirror_range(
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
