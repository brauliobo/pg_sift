//! Global order leaf headers, directories, strings, and plain-order seek helpers.
use crate::abi::bm::SIFT_CGORD_HDR;
use crate::common::{align8, align8_u64};
use crate::host::{
    sift_cseg_dict_nokeep, sift_cseg_dict_peek, sift_cseg_dict_spent, sift_cseg_gordh_find, sift_cseg_gordh_grew,
    sift_cseg_gordh_keep,
};
use crate::leaf::helpers::create_context;
use crate::seg::dict::cseg_dict;
use crate::seg::dict_exports::dict_get;
use crate::seg::gorder::core::{gord_probe_ok, gorder_slot};
use crate::seg::points_read::point_leaves;
use crate::seg::segment::Segment;
use crate::seg::{
    DICT_PARSE_COST, DICT_READ_COST, DICT_ZSTD_COST, GOrdLeafC, GOrdPlainCacheC, SIFT_CGORD_CAP, SIFT_CGORD_COMPACT,
    SIFT_CGORD_DIR_EAGER, SIFT_CGORD_DIRENT, SIFT_CGORD_POS, SIFT_CGORD_SEEK, SIFT_CGORD_STR_BLK, SIFT_CGORD_STR_MAX,
    SIFT_CGORD_SUB, SIFT_COL_PAD, SegGOrdHeadC, SiftCGOrdBufC, SiftCStrPosC, cgord_anchor_bytes, cgord_anchors,
    cgord_chunk_rows, ckeyed_get, head_cached, seg_corrupt, sift_r3_sr_point,
};
use crate::table::col::dict_order::sift_cdict_str;
use crate::table::col::gorder::dec::{SiftCgordDecodeArgs, sift_cgord_decode};
use crate::table::col::gorder::read::{
    SiftCGOrdHdrC, SiftCGOrdSeekC, SiftCgordSeekOpenArgs, sift_cgord_dirent, sift_cgord_grp_bytes, sift_cgord_head,
    sift_cgord_perm_head, sift_cgord_pos_decode, sift_cgord_pos_open, sift_cgord_seek_decode, sift_cgord_seek_fence,
    sift_cgord_seek_get, sift_cgord_seek_open, sift_cgord_str_get, sift_cgord_str_head,
};
use crate::table::col::gorder::seek::SiftCGOrdDirC;
use crate::table::host_helpers::host_free;
use core::cell::{RefCell, RefMut};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::{McxtOps, McxtRef, palloc_aligned_in_checked};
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
pub(crate) fn gord_leaf(seg: Segment<'_>, col: c_int) -> Result<Option<&RefCell<GOrdLeafC>>, SiftError> {
    if !gord_present(seg, col)? {
        return Ok(None);
    }
    let g = &seg.state().go.get()[col as usize];
    let gr = &mut g.borrow_mut();
    if !gr.dir.is_null() {
        return Ok(Some(g));
    }
    if head_cached() {
        // SAFETY: `seg` is an open segment.
        let kept: *mut SegGOrdHeadC =
            unsafe { sift_cseg_gordh_find(core::ptr::from_ref(seg.record()).cast_mut().cast(), col).cast() };
        if let Some(kr) = unsafe { kept.as_ref() } {
            gr.hdr = kr.hdr;
            gr.gat = kr.gat;
            gr.dir = kr.dir;
            gr.ents = kr.ents;
            gr.head = kept;
            return Ok(Some(g));
        }
    }
    // SAFETY: `seg.mcxt` is live; `cx` owns `raw` and `hd`.
    let cx = unsafe { create_context(seg.mcxt, c"sift cache segment order head", true)? };
    let memory = unsafe { McxtRef::from_raw(cx) };
    let raw = memory.alloc_zeroed_slice::<u8>(SIFT_CGORD_HDR as usize)?;
    unsafe { sift_r3_sr_point(seg) };
    seg.read(gr.at, raw)?;
    let mut h = SiftCGOrdHdrC::default();
    let ncols = seg.columns().len() as c_int;
    if !unsafe { sift_cgord_head(raw.as_ptr(), gr.bytes, &mut h) }
        || h.entries != gr.hdr.entries
        || h.values != gr.hdr.values
        || h.chunks != gr.hdr.chunks
        || (h.gcol >= 0 && h.gcol >= ncols)
    {
        return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed header.")));
    }
    let hd = memory.alloc(SegGOrdHeadC { hdr: h, gat: 0, dir: raw.as_mut_ptr(), cx, ents: ptr::null_mut() })?;
    gr.hdr = h;
    gr.dir = hd.dir;
    gr.head = hd;
    if head_cached() {
        // SAFETY: the cache pins the complete head in its own context.
        unsafe { sift_cseg_gordh_keep(core::ptr::from_ref(seg.record()).cast_mut().cast(), col, cx, gr.head.cast()) };
    }
    Ok(Some(g))
}
pub(crate) unsafe fn gord_dir_read(seg: Segment<'_>, gr: &mut GOrdLeafC, col: c_int) -> Result<(), SiftError> {
    if !gr.ents.is_null() {
        return Ok(());
    }
    let len = (gr.hdr.chunks as usize) * SIFT_CGORD_DIRENT as usize;
    // SAFETY: `gr.head` was initialized by `gord_leaf`.
    unsafe {
        let hd = &mut *gr.head;
        if hd.ents.is_null() {
            let entries = McxtRef::from_raw(hd.cx).alloc_zeroed_slice::<u8>(len)?;
            sift_r3_sr_point(seg);
            seg.read(gr.at + SIFT_CGORD_HDR, entries)?;
            hd.ents = entries.as_mut_ptr();
            if head_cached() {
                sift_cseg_gordh_grew(core::ptr::from_ref(seg.record()).cast_mut().cast(), col, len);
            }
        }
        gr.ents = hd.ents;
    }
    Ok(())
}
pub(crate) unsafe fn gord_dirent(
    seg: Segment<'_>,
    gr: &mut GOrdLeafC,
    col: c_int,
    c: u32,
) -> Result<SiftCGOrdDirC, SiftError> {
    if c >= gr.hdr.chunks {
        return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed directory entry {c}.")));
    }
    let mut one = [0u8; SIFT_CGORD_DIRENT as usize];
    // SAFETY: `gr.ents` holds `gr.hdr.chunks * SIFT_CGORD_DIRENT` bytes after `gord_dir_read`.
    unsafe {
        let ent_ptr =
            if !gr.ents.is_null() || (gr.hdr.chunks as usize) * (SIFT_CGORD_DIRENT as usize) <= SIFT_CGORD_DIR_EAGER {
                gord_dir_read(seg, gr, col)?;
                gr.ents.add((c as usize) * SIFT_CGORD_DIRENT as usize) as *const u8
            } else {
                sift_r3_sr_point(seg);
                seg.read(gr.at + SIFT_CGORD_HDR + u64::from(c) * SIFT_CGORD_DIRENT, &mut one)?;
                one.as_ptr()
            };
        let mut d = SiftCGOrdDirC::default();
        if !sift_cgord_dirent(ent_ptr, &gr.hdr, gr.bytes, c, &mut d) {
            return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed directory entry {c}.")));
        }
        Ok(d)
    }
}
pub(crate) unsafe fn gord_gat(seg: Segment<'_>, gr: &mut GOrdLeafC, col: c_int) -> Result<u64, SiftError> {
    if gr.gat == 0 {
        let mut gat = SIFT_CGORD_HDR;
        if gr.hdr.chunks > 0 {
            let last = unsafe { gord_dirent(seg, gr, col, gr.hdr.chunks - 1)? };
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
        // SAFETY: `gr.head` was initialized by `gord_leaf`.
        unsafe { (&mut *gr.head).gat = gat };
    }
    Ok(gr.gat)
}
/* ---------- gorder_str.c ---------- */
pub(crate) fn gord_strs(seg: Segment<'_>, gr: &mut GOrdLeafC, col: c_int) -> Result<u64, SiftError> {
    let sec = gr.at + gr.bytes - u64::from(gr.hdr.strbytes);
    if gr.sbno == 0 && gr.nstr == 0 {
        let mut head = [0u8; 16];
        seg.read(sec, &mut head)?;
        let mut nblk = 0u32;
        // SAFETY: `head` has 16 bytes.
        let ok = unsafe {
            if gr.hdr.strperm {
                sift_cgord_perm_head(head.as_ptr(), &gr.hdr, &mut gr.nstr, &mut gr.pbits)
            } else {
                sift_cgord_str_head(head.as_ptr(), &gr.hdr, &mut gr.nstr, &mut nblk)
            }
        };
        if !ok {
            return Err(seg_corrupt(format!("The strings of the global order of leaf {col} are malformed.")));
        }
        gr.sbno = u32::MAX;
    }
    Ok(sec)
}
pub(crate) fn gord_perm(seg: Segment<'_>, gr: &mut GOrdLeafC, col: c_int, r: u32) -> Result<u32, SiftError> {
    let base = gord_strs(seg, gr, col)?;
    let pbits = gr.pbits;
    let bit = u64::from(r) * u64::from(pbits);
    let nb = ((bit & 7) + u64::from(pbits)).div_ceil(8) as usize;
    let mut buf = [0u8; 8];
    seg.read(base + 16 + bit / 8, &mut buf[..nb])?;
    Ok(ckeyed_get(&buf[..nb], (bit & 7) as usize, pbits))
}
pub(crate) fn leaf_str<'a>(seg: Segment<'_>, gr: &'a mut GOrdLeafC, col: c_int, r: u32) -> Result<&'a [u8], SiftError> {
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
        // SAFETY: `seg` is an open segment; `sblk` lives in `seg.mcxt`.
        unsafe {
            if gr.sdict.is_null() {
                gr.sdict = sift_cseg_dict_peek(core::ptr::from_ref(seg.record()).cast_mut().cast(), col).cast();
            }
            if gr.sdict.is_null()
                && sift_cseg_dict_spent(core::ptr::from_ref(seg.record()).cast_mut().cast(), col, 0)
                    >= u64::from(gr.nstr) * DICT_PARSE_COST
                && !sift_cseg_dict_nokeep(core::ptr::from_ref(seg.record()).cast_mut().cast(), col)
            {
                gr.sdict = cseg_dict(seg, col)?.map_or(ptr::null_mut(), core::cell::Cell::as_ptr);
            }
            if !gr.sdict.is_null() {
                let p = sift_cdict_str(gr.sdict, code, &mut len_out);
                return Ok(sift_pg_base::guard::opt_slice(p.cast(), len_out as usize));
            }
            if gr.sblk.is_null() {
                gr.sblk = seg.memory().alloc_zeroed_slice::<u8>(SIFT_CGORD_STR_MAX)?.as_mut_ptr();
            }
            sift_cseg_dict_spent(
                core::ptr::from_ref(seg.record()).cast_mut().cast(),
                col,
                DICT_ZSTD_COST + DICT_READ_COST,
            );
            return dict_get(seg, col, code, opt_slice_mut(gr.sblk, SIFT_CGORD_STR_MAX));
        }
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
        // SAFETY: `seg.mcxt` is live; `gr.sblk` holds `blk_cap + SIFT_CGORD_STR_MAX` bytes.
        unsafe {
            if gr.sblk.is_null() {
                gr.sblk = seg.memory().alloc_zeroed_slice::<u8>(blk_cap + SIFT_CGORD_STR_MAX)?.as_mut_ptr();
            }
            let blen = (off[1] - off[0]) as usize;
            seg.read(sec + u64::from(off[0]), opt_slice_mut(gr.sblk, blen))?;
            gr.sbno = b;
            gr.sblen = blen as u32;
            gr.spos = SiftCStrPosC::default();
        }
    }
    // SAFETY: `gr.sblk` holds `blk_cap + SIFT_CGORD_STR_MAX` bytes.
    unsafe {
        let str_out = gr.sblk.add(blk_cap).cast::<c_char>();
        if !sift_cgord_str_get(
            gr.sblk,
            gr.sblen,
            &mut gr.spos as *mut SiftCStrPosC,
            r % SIFT_CGORD_STR_BLK,
            str_out,
            &mut len_out,
        ) {
            return Err(seg_corrupt(format!(
                "The strings of the global order of leaf {col} have a malformed block {b}."
            )));
        }
        Ok(sift_pg_base::guard::opt_slice(str_out.cast(), len_out as usize))
    }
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
    g: &GOrdLeafC,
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
    // SAFETY: `raw` holds `kl + al + SIFT_COL_PAD` bytes.
    let ok = unsafe {
        if (d.pad & SIFT_CGORD_POS) != 0 {
            sift_cgord_pos_open(s, raw.as_ptr(), d.klen, raw.as_ptr().add(kl), d.alen, m)
        } else {
            sift_cgord_seek_open(SiftCgordSeekOpenArgs {
                s,
                kb: raw.as_ptr(),
                klen: d.klen,
                ab: raw.as_ptr().add(kl),
                alen: d.alen,
                pad: d.pad,
                m,
                first: d.first,
            })
        }
    };
    if !ok {
        return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed chunk {c}.")));
    }
    Ok(raw)
}
pub(crate) fn plain_leaf(seg: Segment<'_>, col: c_int) -> Result<RefMut<'_, GOrdLeafC>, SiftError> {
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
unsafe fn plain_load(
    seg: Segment<'_>,
    pgr: &mut GOrdLeafC,
    pcol: c_int,
    c: u32,
    pc: &mut GOrdPlainCacheC,
) -> Result<(), SiftError> {
    unsafe {
        let d = gord_dirent(seg, pgr, pcol, c)?;
        let m = cgord_chunk_rows(&pgr.hdr, c);
        let kl = align8(d.klen as usize);
        let al = align8(d.alen as usize);
        if (d.pad & SIFT_CGORD_COMPACT) != 0 {
            return Err(seg_corrupt(format!(
                "The global order of leaf {pcol} has a compact chunk {c} under positions."
            )));
        }
        let mut bytes = seg.memory().zeroed_slice::<u8>(kl + al + SIFT_COL_PAD)?;
        seg.read(pgr.at + u64::from(d.off), &mut bytes[..kl + al])?;
        let raw = bytes.leak().as_mut_ptr();
        if !pc.raw.is_null() {
            host_free(pc.raw);
        }
        pc.raw = raw;
        pc.c = c;
        pc.from = 0;
        pc.n = 0;
        pc.seek = (d.pad & SIFT_CGORD_SEEK) != 0;
        let ok = if pc.seek {
            sift_cgord_seek_open(SiftCgordSeekOpenArgs {
                s: &mut pc.s,
                kb: raw,
                klen: d.klen,
                ab: raw.add(kl),
                alen: d.alen,
                pad: d.pad,
                m,
                first: d.first,
            })
        } else {
            sift_cgord_decode(SiftCgordDecodeArgs {
                kb: raw,
                klen: d.klen,
                ab: raw.add(kl),
                alen: d.alen,
                pad: d.pad,
                m,
                first: d.first,
                w: m,
                key: pc.key.as_mut_ptr(),
                addr: pc.addr.as_mut_ptr(),
            })
        };
        if !ok {
            return Err(seg_corrupt(format!("The global order of leaf {pcol} has a malformed chunk {c}.")));
        }
        if !pc.seek {
            pc.n = m;
            gord_decoded(m);
        }
        Ok(())
    }
}
pub(crate) unsafe fn plain_get(
    seg: Segment<'_>,
    pgr: &mut GOrdLeafC,
    pcol: c_int,
    p: u64,
) -> Result<(i64, u64), SiftError> {
    unsafe {
        if p >= u64::from(pgr.hdr.entries) {
            return Err(seg_corrupt(format!(
                "The global order of leaf {pcol} has the position {p} of {} entries.",
                pgr.hdr.entries
            )));
        }
        if pgr.pcache.is_null() {
            pgr.pcache = palloc_aligned_in_checked(seg.mcxt, size_of::<GOrdPlainCacheC>(), 8, true)?.cast();
            (&mut *pgr.pcache).c = u32::MAX;
        }
        let pc = &mut *pgr.pcache;
        let crows = u64::from(pgr.hdr.crows);
        let c = (p / crows) as u32;
        let pe = (p - u64::from(c) * crows) as u32;
        if pc.c != c {
            plain_load(seg, pgr, pcol, c, pc)?;
        }
        if pc.seek {
            let (mut k, mut a) = (0i64, 0u64);
            if !sift_cgord_seek_get(&pc.s, pe, &mut k, &mut a) {
                return Err(seg_corrupt(format!("The global order of leaf {pcol} has a malformed chunk {c}.")));
            }
            gord_decoded(1);
            return Ok((k, a));
        }
        Ok((pc.key[pe as usize], pc.addr[pe as usize]))
    }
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
            sift_cgord_pos_decode(s, b, pos.as_mut_ptr());
        }
        for i in e0..e1 {
            let (k, a) = plain_get(seg, &mut pg, pcol, pos[i as usize] as u64)?;
            key[i as usize] = k;
            addr[i as usize] = a;
        }
        Ok(())
    }
}
pub(crate) unsafe fn seek_fence(
    seg: Segment<'_>,
    col: c_int,
    s: &SiftCGOrdSeekC,
    lo: u32,
    hi: u32,
    key: i64,
    after: bool,
) -> Result<u32, SiftError> {
    unsafe {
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
}
#[inline]
pub(crate) fn window_set(g: &GOrdLeafC, c: u32, m: u32, e0: u32, e1: u32, buf: &mut SiftCGOrdBufC) {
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
    g: &GOrdLeafC,
    col: c_int,
    c: u32,
    s: &SiftCGOrdSeekC,
    b0: u32,
    b1: u32,
    buf: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    let e1 = (b1 * SIFT_CGORD_SUB as u32).min(s.m);
    for b in b0..b1 {
        if !unsafe { sift_cgord_seek_decode(s, b, buf.key.as_mut_ptr(), buf.addr.as_mut_ptr()) } {
            return Err(seg_corrupt(format!("The global order of leaf {col} has a malformed chunk {c}.")));
        }
    }
    gord_decoded(e1 - b0 * SIFT_CGORD_SUB as u32);
    window_set(g, c, s.m, b0 * SIFT_CGORD_SUB as u32, e1, buf);
    Ok(())
}
