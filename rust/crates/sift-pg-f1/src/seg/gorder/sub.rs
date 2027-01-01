//! Global order leaf headers, directories, strings, and plain-order seek helpers.
use crate::abi::bm::SIFT_CGORD_HDR;
use crate::common::{align8, align8_u64};
use crate::host::{
    sift_cseg_dict_nokeep, sift_cseg_dict_peek, sift_cseg_dict_spent, sift_cseg_gordh_find, sift_cseg_gordh_grew,
    sift_cseg_gordh_keep,
};
use crate::seg::dict::cseg_dict;
use crate::seg::dict_exports::dict_get;
use crate::seg::gorder::core::{gord_probe_ok, gorder_slot};
use crate::seg::points_read::point_leaves;
use crate::seg::segment::Segment;
use crate::seg::{
    DICT_PARSE_COST, DICT_READ_COST, DICT_ZSTD_COST, GOrdLeafC, SIFT_CGORD_CAP, SIFT_CGORD_COMPACT,
    SIFT_CGORD_DIR_EAGER, SIFT_CGORD_DIRENT, SIFT_CGORD_POS, SIFT_CGORD_SEEK, SIFT_CGORD_STR_BLK, SIFT_CGORD_STR_MAX,
    SIFT_CGORD_SUB, SIFT_COL_PAD, SegGOrdHeadC, SiftCGOrdBufC, SiftCStrPosC, cgord_anchor_bytes, cgord_anchors,
    cgord_chunk_rows, ckeyed_get, head_cached, seg_corrupt, sift_r3_sr_point,
};
use crate::table::col::dict_order::sift_cdict_str;
use crate::table::col::gorder::dec::{SiftCgordDecodeArgs, sift_cgord_decode};
use crate::table::col::gorder::read::{
    SiftCGOrdHdrC, SiftCGOrdSeekC, sift_cgord_dirent, sift_cgord_grp_bytes, sift_cgord_head, sift_cgord_perm_head,
    sift_cgord_pos_decode, sift_cgord_pos_open, sift_cgord_seek_decode, sift_cgord_seek_fence, sift_cgord_seek_get,
    sift_cgord_seek_open, sift_cgord_str_get, sift_cgord_str_head,
};
use crate::table::col::gorder::seek::SiftCGOrdDirC;
use core::cell::{Cell, RefCell, RefMut};
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[inline]
fn gord_decoded(n: u32) {
    #[cfg(feature = "testing")]
    unsafe {
        crate::seg::sift_col_gorder_decoded += i64::from(n)
    };
    #[cfg(not(feature = "testing"))]
    let _ = n;
}
/* ---------- gorder_head.c ---------- */
pub(crate) fn gord_present(seg: Segment<'_>, col: c_int) -> Result<bool, SiftError> {
    point_leaves(seg)?;
    Ok(seg.state().go.get().get(col as usize).is_some_and(|order| order.borrow().bytes != 0))
}
pub(crate) fn gord_leaf<'s>(seg: Segment<'s>, col: c_int) -> Result<Option<&'s RefCell<GOrdLeafC<'s>>>, SiftError> {
    if !gord_present(seg, col)? {
        return Ok(None);
    }
    let g = &seg.state().go.get()[col as usize];
    let gr = &mut g.borrow_mut();
    if gr.has_dir() {
        return Ok(Some(g));
    }
    if head_cached() {
        // SAFETY: `seg` is an open segment.
        if let Some(kept) = unsafe { sift_cseg_gordh_find(seg.record(), col) } {
            let kr = kept.get();
            gr.hdr = kr.hdr;
            gr.gat = kr.gat;
            gr.mark_dir();
            if !kr.ents.is_null() {
                let len = (kr.hdr.chunks as usize) * SIFT_CGORD_DIRENT as usize;
                // SAFETY: `kr.ents` holds `len` bytes in the pinned cache context.
                gr.set_ents(unsafe { opt_slice(kr.ents, len) });
            }
            gr.set_head(Some(kept));
            return Ok(Some(g));
        }
    }
    // SAFETY: `seg.mcxt` is live; `cx` owns `raw` and `hd`.
    let cx = unsafe { sift_pg_base::pg::mcxt::mcxt_create_small(seg.mcxt, c"sift cache segment order head")? };
    let memory = unsafe { McxtRef::from_raw(cx) };
    let raw = memory.alloc_zeroed_slice::<u8>(SIFT_CGORD_HDR as usize)?;
    unsafe { sift_r3_sr_point(seg) };
    seg.read(gr.at, raw)?;
    let ncols = seg.columns().len() as c_int;
    let h = sift_cgord_head(raw, gr.bytes)
        .filter(|h| {
            h.entries == gr.hdr.entries
                && h.values == gr.hdr.values
                && h.chunks == gr.hdr.chunks
                && (h.gcol < 0 || h.gcol < ncols)
        })
        .ok_or_else(|| seg_corrupt(format!("The global order of leaf {col} has a malformed header.")))?;
    let hd = memory.alloc(SegGOrdHeadC { hdr: h, gat: 0, dir: raw.as_mut_ptr(), cx, ents: ptr::null_mut() })?;
    gr.hdr = h;
    gr.mark_dir();
    let hd = Cell::from_mut(hd);
    gr.set_head(Some(hd));
    if head_cached() {
        // SAFETY: the cache pins the complete head in its own context.
        unsafe { sift_cseg_gordh_keep(seg.record(), col, cx, hd) };
    }
    Ok(Some(g))
}
pub(crate) fn gord_dir_read<'s>(seg: Segment<'s>, gr: &mut GOrdLeafC<'s>, col: c_int) -> Result<(), SiftError> {
    if !gr.ents().is_empty() {
        return Ok(());
    }
    let len = (gr.hdr.chunks as usize) * SIFT_CGORD_DIRENT as usize;
    let Some(head_cell) = gr.head() else {
        return Err(seg_corrupt(format!("The global order of leaf {col} has no header.")));
    };
    // SAFETY: `head_cell` was initialized by `gord_leaf` and lives for `'s`.
    let ents: &'s [u8] = unsafe {
        let mut hd = head_cell.get();
        if hd.ents.is_null() {
            let entries = McxtRef::from_raw(hd.cx).alloc_zeroed_slice::<u8>(len)?;
            sift_r3_sr_point(seg);
            seg.read(gr.at + SIFT_CGORD_HDR, entries)?;
            hd.ents = entries.as_mut_ptr();
            head_cell.set(hd);
            if head_cached() {
                sift_cseg_gordh_grew(seg.record(), col, len);
            }
        }
        opt_slice(hd.ents, len)
    };
    gr.set_ents(ents);
    Ok(())
}
pub(crate) fn gord_dirent<'s>(
    seg: Segment<'s>,
    gr: &mut GOrdLeafC<'s>,
    col: c_int,
    c: u32,
) -> Result<SiftCGOrdDirC, SiftError> {
    if c >= gr.hdr.chunks {
        return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed directory entry {c}.")));
    }
    let mut one = [0u8; SIFT_CGORD_DIRENT as usize];
    let entry =
        if !gr.ents().is_empty() || (gr.hdr.chunks as usize) * (SIFT_CGORD_DIRENT as usize) <= SIFT_CGORD_DIR_EAGER {
            gord_dir_read(seg, gr, col)?;
            gr.dirent_bytes(c, SIFT_CGORD_DIRENT as usize)
        } else {
            // SAFETY: the segment remains open for the directory read.
            unsafe { sift_r3_sr_point(seg) };
            seg.read(gr.at + SIFT_CGORD_HDR + u64::from(c) * SIFT_CGORD_DIRENT, &mut one)?;
            Some(one.as_slice())
        };
    entry
        .and_then(|bytes| sift_cgord_dirent(bytes, &gr.hdr, gr.bytes, c))
        .ok_or_else(|| seg_corrupt(format!("The global order of leaf {col} has a malformed directory entry {c}.")))
}
pub(crate) fn gord_gat<'s>(seg: Segment<'s>, gr: &mut GOrdLeafC<'s>, col: c_int) -> Result<u64, SiftError> {
    if gr.gat == 0 {
        let mut gat = SIFT_CGORD_HDR;
        if gr.hdr.chunks > 0 {
            let last = gord_dirent(seg, gr, col, gr.hdr.chunks - 1)?;
            gat = u64::from(last.off)
                + align8_u64(u64::from(last.klen))
                + align8_u64(u64::from(last.alen))
                + cgord_anchor_bytes(cgord_anchors(last.pad));
        }
        let tail = if gr.hdr.strbytes != 0 { u64::from(gr.hdr.strbytes) } else { sift_cgord_grp_bytes(&gr.hdr) };
        if gat + tail != gr.bytes {
            return Err(seg_corrupt(format!("The global order of leaf {col} ends at {gat} of {}.", gr.bytes)));
        }
        gr.gat = gat;
        if let Some(head_cell) = gr.head() {
            // SAFETY: `head_cell` was initialized by `gord_leaf`.
            let mut head = head_cell.get();
            head.gat = gat;
            head_cell.set(head);
        }
    }
    Ok(gr.gat)
}
/* ---------- gorder_str.c ---------- */
pub(crate) fn gord_strs<'s>(seg: Segment<'s>, gr: &mut GOrdLeafC<'s>, col: c_int) -> Result<u64, SiftError> {
    let sec = gr.at + gr.bytes - u64::from(gr.hdr.strbytes);
    if gr.sbno == 0 && gr.nstr == 0 {
        let mut head = [0u8; 16];
        seg.read(sec, &mut head)?;
        let malformed = || seg_corrupt(format!("The strings of the global order of leaf {col} are malformed."));
        if gr.hdr.strperm {
            (gr.nstr, gr.pbits) = sift_cgord_perm_head(&head, &gr.hdr).ok_or_else(malformed)?;
        } else {
            gr.nstr = sift_cgord_str_head(&head, &gr.hdr).ok_or_else(malformed)?;
        }
        gr.sbno = u32::MAX;
    }
    Ok(sec)
}
pub(crate) fn gord_perm<'s>(seg: Segment<'s>, gr: &mut GOrdLeafC<'s>, col: c_int, r: u32) -> Result<u32, SiftError> {
    let base = gord_strs(seg, gr, col)?;
    let pbits = gr.pbits;
    let bit = u64::from(r) * u64::from(pbits);
    let nb = ((bit & 7) + u64::from(pbits)).div_ceil(8) as usize;
    let mut buf = [0u8; 8];
    seg.read(base + 16 + bit / 8, &mut buf[..nb])?;
    Ok(ckeyed_get(&buf[..nb], (bit & 7) as usize, pbits))
}
pub(crate) fn leaf_str<'a, 's>(
    seg: Segment<'s>,
    gr: &'a mut GOrdLeafC<'s>,
    col: c_int,
    r: u32,
) -> Result<&'a [u8], SiftError> {
    if gr.hdr.strbytes == 0 {
        return Err(seg_corrupt(format!("The global order of leaf {col} has no strings.")));
    }
    let sec = gord_strs(seg, gr, col)?;
    if r >= gr.nstr {
        return Err(seg_corrupt(format!("The global order of leaf {col} has no string {r}.")));
    }
    let mut len_out = 0u32;
    if gr.hdr.strperm {
        let code = gord_perm(seg, gr, col, r)?;
        if code >= gr.nstr {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} names the code {code} of {} strings.",
                gr.nstr
            )));
        }
        // SAFETY: `seg` is an open segment; dictionary stays pinned in segment memory for `'s`.
        unsafe {
            if gr.sdict().is_none() {
                let d = sift_cseg_dict_peek(seg.record(), col);
                gr.set_sdict(d);
            }
            if gr.sdict().is_none()
                && sift_cseg_dict_spent(seg.record(), col, 0) >= u64::from(gr.nstr) * DICT_PARSE_COST
                && !sift_cseg_dict_nokeep(seg.record(), col)
            {
                gr.set_sdict(cseg_dict(seg, col)?);
            }
            if let Some(sdict) = gr.sdict() {
                let p = sift_cdict_str(sdict.as_ptr(), code, &mut len_out);
                return Ok(sift_pg_base::guard::opt_slice(p.cast(), len_out as usize));
            }
        }
        let (sblk, _, _) = gr.ensure_sblk_pos(seg.memory(), SIFT_CGORD_STR_MAX)?;
        // SAFETY: `seg` is an open segment.
        unsafe {
            sift_cseg_dict_spent(seg.record(), col, DICT_ZSTD_COST + DICT_READ_COST);
        }
        return dict_get(seg, col, code, &mut sblk[..SIFT_CGORD_STR_MAX]);
    }
    let b = r / SIFT_CGORD_STR_BLK;
    let blk_cap = (SIFT_CGORD_STR_BLK as usize) * (SIFT_CGORD_STR_MAX + 8);
    if gr.sbno != b {
        let off: [u32; 2] = seg.read_one(sec + 16 + u64::from(b) * 4)?;
        if off[0] > off[1] || off[1] > gr.hdr.strbytes || ((off[1] - off[0]) as usize) > blk_cap {
            return Err(seg_corrupt(format!(
                "The strings of the global order of leaf {col} have a malformed block {b}."
            )));
        }
        let blen = (off[1] - off[0]) as usize;
        let (sblk, _, _) = gr.ensure_sblk_pos(seg.memory(), blk_cap + SIFT_CGORD_STR_MAX)?;
        seg.read(sec + u64::from(off[0]), &mut sblk[..blen])?;
        gr.sbno = b;
        gr.sblen = blen as u32;
        gr.spos = SiftCStrPosC::default();
    }
    let (sblk, spos, sblen) = gr.ensure_sblk_pos(seg.memory(), blk_cap + SIFT_CGORD_STR_MAX)?;
    let (blk, str_out) = sblk.split_at_mut(blk_cap);
    let len = (&mut *str_out)
        .try_into()
        .ok()
        .and_then(|out| sift_cgord_str_get(&blk[..sblen as usize], spos, r % SIFT_CGORD_STR_BLK, out))
        .ok_or_else(|| {
            seg_corrupt(format!("The strings of the global order of leaf {col} have a malformed block {b}."))
        })?;
    Ok(&str_out[..len as usize])
}
/* ---------- gorder_group.c ---------- */
pub(crate) fn gorder_has(seg: Segment<'_>, col: c_int) -> Result<bool, SiftError> {
    if gord_present(seg, col)? {
        return Ok(true);
    }
    let ncols = seg.columns().len() as c_int;
    gord_present(seg, ncols + col)
}
pub(crate) fn gorder_group_view(seg: Segment<'_>, col: c_int, gcol: c_int) -> Result<c_int, SiftError> {
    let slot = gorder_slot(seg, col, true)?;
    if slot < 0 {
        return Ok(-1);
    }
    let Some(g) = gord_leaf(seg, slot)? else {
        return Ok(-1);
    };
    let gr = &mut g.borrow_mut();
    if gr.hdr.gcol != gcol || gr.hdr.vtotal != 0 {
        return Ok(-1);
    }
    Ok(if gord_probe_ok(seg, gr, slot)? { slot } else { -1 })
}
/* ---------- gorder_seek.c ---------- */
pub(crate) fn seek_load(
    seg: Segment<'_>,
    g: &GOrdLeafC<'_>,
    col: c_int,
    c: u32,
    d: &SiftCGOrdDirC,
    s: &mut SiftCGOrdSeekC,
    point: bool,
) -> Result<Vec<u8>, SiftError> {
    let kl = align8(d.klen as usize);
    let al = align8(d.alen as usize);
    let mut raw = vec![0u8; kl + al + SIFT_COL_PAD];
    let m = cgord_chunk_rows(&g.hdr, c);
    if point {
        // SAFETY: `seg` is an open segment.
        unsafe { sift_r3_sr_point(seg) };
    }
    seg.read(g.at + u64::from(d.off), &mut raw[..kl + al])?;
    let keys = &raw[..d.klen as usize];
    let addrs = &raw[kl..kl + d.alen as usize];
    let ok = if d.pad & SIFT_CGORD_POS != 0 {
        sift_cgord_pos_open(s, keys, addrs, m)
    } else {
        sift_cgord_seek_open(s, keys, addrs, d.pad, m, d.first)
    };
    if !ok {
        return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed chunk {c}.")));
    }
    Ok(raw)
}
pub(crate) fn plain_leaf<'s>(seg: Segment<'s>, col: c_int) -> Result<RefMut<'s, GOrdLeafC<'s>>, SiftError> {
    let ncols = seg.columns().len() as c_int;
    let pg = if col >= ncols { gord_leaf(seg, col - ncols)? } else { None };
    let Some(pg) = pg else {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has positions in a plain order that is not there."
        )));
    };
    let pgr = pg.borrow_mut();
    if pgr.hdr.gcol >= 0 || pgr.hdr.vtotal != 0 || pgr.hdr.strbytes != 0 {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has positions in a plain order that is not there."
        )));
    }
    Ok(pgr)
}
fn plain_load<'s>(
    seg: Segment<'s>,
    d: &SiftCGOrdDirC,
    hdr: &SiftCGOrdHdrC,
    leaf_at: u64,
    pcol: c_int,
    c: u32,
    leaf: &mut GOrdLeafC<'s>,
) -> Result<(), SiftError> {
    let m = cgord_chunk_rows(hdr, c);
    let kl = align8(d.klen as usize);
    let al = align8(d.alen as usize);
    if (d.pad & SIFT_CGORD_COMPACT) != 0 {
        return Err(seg_corrupt(format!("The global order of leaf {pcol} has a compact chunk {c} under positions.")));
    }
    let mut bytes = seg.memory().zeroed_slice::<u8>(kl + al + SIFT_COL_PAD)?;
    seg.read(leaf_at + u64::from(d.off), &mut bytes[..kl + al])?;
    let kb = &bytes[..d.klen as usize];
    let ab = &bytes[kl..kl + d.alen as usize];
    let pc = leaf.pcache_or_init(seg.memory())?;
    pc.c = u32::MAX;
    pc.seek = (d.pad & SIFT_CGORD_SEEK) != 0;
    let ok = if pc.seek {
        sift_cgord_seek_open(&mut pc.s, kb, ab, d.pad, m, d.first)
    } else {
        // SAFETY: both input lanes have the padding allocated above and both outputs hold m entries.
        unsafe {
            sift_cgord_decode(SiftCgordDecodeArgs {
                kb,
                ab,
                pad: d.pad,
                first: d.first,
                key: &mut pc.key[..m as usize],
                addr: &mut pc.addr[..m as usize],
            })
        }
    };
    if !ok {
        return Err(seg_corrupt(format!("The global order of leaf {pcol} has a malformed chunk {c}.")));
    }
    if !pc.seek {
        gord_decoded(m);
    }
    pc.c = c;
    let retained = pc.seek.then_some(bytes);
    leaf.retain_seek_bytes(retained);
    Ok(())
}
pub(crate) fn plain_get<'s>(
    seg: Segment<'s>,
    pgr: &mut GOrdLeafC<'s>,
    pcol: c_int,
    p: u64,
) -> Result<(i64, u64), SiftError> {
    if p >= u64::from(pgr.hdr.entries) {
        return Err(seg_corrupt(format!(
            "The global order of leaf {pcol} has the position {p} of {} entries.",
            pgr.hdr.entries
        )));
    }
    let hdr = pgr.hdr;
    let leaf_at = pgr.at;
    let crows = u64::from(hdr.crows);
    let c = (p / crows) as u32;
    let pe = (p - u64::from(c) * crows) as u32;
    if pgr.pcache_or_init(seg.memory())?.c != c {
        let d = gord_dirent(seg, pgr, pcol, c)?;
        plain_load(seg, &d, &hdr, leaf_at, pcol, c, pgr)?;
    }
    let pc = pgr.pcache_or_init(seg.memory())?;
    if pc.seek {
        // SAFETY: plain_load initialized the seek state and retained its buffer on the leaf.
        let pair = unsafe { sift_cgord_seek_get(&pc.s, pe) }
            .ok_or_else(|| seg_corrupt(format!("The global order of leaf {pcol} has a malformed chunk {c}.")))?;
        gord_decoded(1);
        return Ok(pair);
    }
    Ok((pc.key[pe as usize], pc.addr[pe as usize]))
}
pub(crate) unsafe fn pos_resolve(
    seg: Segment<'_>,
    col: c_int,
    s: &SiftCGOrdSeekC,
    e0: u32,
    e1: u32,
    key: &mut [i64],
    addr: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        let mut pg = plain_leaf(seg, col)?;
        let pcol = col - seg.columns().len() as c_int;
        let mut pos = [0i64; SIFT_CGORD_CAP];
        for b in (e0 / SIFT_CGORD_SUB as u32)..e1.div_ceil(SIFT_CGORD_SUB as u32) {
            sift_cgord_pos_decode(s, b, &mut pos);
        }
        for i in e0..e1 {
            let (k, a) = plain_get(seg, &mut pg, pcol, pos[i as usize] as u64)?;
            key[i as usize] = k;
            addr[i as usize] = a;
        }
        Ok(())
    }
}
pub(crate) fn seek_fence(
    seg: Segment<'_>,
    col: c_int,
    s: &SiftCGOrdSeekC,
    lo: u32,
    hi: u32,
    key: i64,
    after: bool,
) -> Result<u32, SiftError> {
    if !s.ab.is_null() {
        return Ok(sift_cgord_seek_fence(s, lo, hi, key, after));
    }
    let mut pg = plain_leaf(seg, col)?;
    let pcol = col - seg.columns().len() as c_int;
    Ok(sift_host::sort::try_partition_point_usize(lo as usize, hi as usize, |mid| {
        let (k, _) = plain_get(seg, &mut pg, pcol, s.fence[mid] as u64)?;
        Ok(if after { k <= key } else { k < key })
    })? as u32)
}
#[inline]
pub(crate) fn window_set(g: &GOrdLeafC<'_>, c: u32, m: u32, e0: u32, e1: u32, buf: &mut SiftCGOrdBufC) {
    buf.at = c * g.hdr.crows;
    buf.rows = m;
    buf.compact = false;
    buf.kmin_ok = false;
    buf.afrom = e0;
    buf.kfrom = e0;
    buf.cm = e1;
    buf.kn = e1 - e0;
    buf.an = e1 - e0;
}
pub(crate) fn seek_window(
    g: &GOrdLeafC<'_>,
    col: c_int,
    c: u32,
    s: &SiftCGOrdSeekC,
    b0: u32,
    b1: u32,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    let e1 = (b1 * SIFT_CGORD_SUB as u32).min(s.m);
    for b in b0..b1 {
        if !unsafe { sift_cgord_seek_decode(s, b, &mut buf.key, &mut buf.addr) } {
            return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed chunk {c}.")));
        }
    }
    gord_decoded(e1 - b0 * SIFT_CGORD_SUB as u32);
    window_set(g, c, s.m, b0 * SIFT_CGORD_SUB as u32, e1, buf);
    Ok(())
}
