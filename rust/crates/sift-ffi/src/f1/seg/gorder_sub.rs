//! Format 1 global order head, string, group, and seekable-chunk readers
//! (`seg/gorder_head.c` + `seg/gorder_str.c` + `seg/gorder_group.c` + `seg/gorder_seek.c`).

use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::f1::abi::bm::{SIFT_CGORD_HDR, sift_r3_mcxt_create};
use crate::f1::common::{align8, align8_u64};
use crate::f1::seg::{
    DICT_PARSE_COST, DICT_READ_COST, DICT_ZSTD_COST, GOrdLeafC, GOrdPlainCacheC, SIFT_CGORD_CAP,
    SIFT_CGORD_COMPACT, SIFT_CGORD_DIR_EAGER, SIFT_CGORD_DIRENT, SIFT_CGORD_POS, SIFT_CGORD_SEEK,
    SIFT_CGORD_STR_BLK, SIFT_CGORD_STR_MAX, SIFT_CGORD_SUB, SIFT_COL_PAD, SegGOrdHeadC,
    SiftCGOrdBufC, SiftCStrPosC, SiftColSegmentC, cgord_anchor_bytes, cgord_anchors,
    cgord_chunk_rows, ckeyed_get, head_cached, seg_corrupt, sift_r3_cseg_dict,
    sift_r3_cseg_dict_get, sift_r3_cseg_gorder_slot, sift_r3_seg_gord_probe_ok,
    sift_r3_seg_points_read, sift_r3_seg_read, sift_r3_sr_point,
};
use crate::sys::root::col::dictcache_api::{
    sift_cseg_dict_nokeep, sift_cseg_dict_peek, sift_cseg_dict_spent, sift_cseg_gordh_find,
    sift_cseg_gordh_grew, sift_cseg_gordh_keep,
};
use crate::table::col::dict_order::sift_cdict_str;
use crate::table::col::gorder_dec::sift_cgord_decode;
use crate::table::col::gorder_read::{
    SiftCGOrdHdrC, SiftCGOrdSeekC, sift_cgord_dirent, sift_cgord_grp_bytes, sift_cgord_head,
    sift_cgord_perm_head, sift_cgord_pos_decode, sift_cgord_pos_open, sift_cgord_seek_decode,
    sift_cgord_seek_fence, sift_cgord_seek_get, sift_cgord_seek_open, sift_cgord_str_get,
    sift_cgord_str_head,
};
use crate::table::col::gorder_seek::SiftCGOrdDirC;
use crate::table::host_helpers::{host_alloc, host_free};

#[inline]
fn gord_decoded(n: u32) {
    #[cfg(feature = "testing")]
    // SAFETY: backend-local testing counter.
    unsafe {
        crate::f1::seg::sift_col_gorder_decoded += i64::from(n);
    }
    #[cfg(not(feature = "testing"))]
    let _ = n;
}

/* ---------- gorder_head.c ---------- */

pub(crate) unsafe fn seg_gord_present_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<bool, SiftError> {
    let mut pl = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: ensures point/order records are loaded.
        unsafe { sift_r3_seg_points_read(seg, &mut pl, eb) }
    })?;
    // SAFETY: `seg.priv_ptr` is valid.
    let go = unsafe { (*(*seg).priv_ptr).go };
    // SAFETY: `col < 2 * ncols` when `go` is non-null.
    Ok(!go.is_null() && unsafe { (*go.add(col as usize)).bytes } != 0)
}

pub(crate) unsafe fn seg_gord_leaf_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<Option<*mut GOrdLeafC>, SiftError> {
    // SAFETY: checks whether block exists.
    if !unsafe { seg_gord_present_impl(seg, col)? } {
        return Ok(None);
    }
    // SAFETY: `pv.go` is non-null and `col < 2 * ncols`.
    let g = unsafe { (*(*seg).priv_ptr).go.add(col as usize) };
    // SAFETY: `g` is valid.
    let gr = unsafe { &mut *g };
    if !gr.dir.is_null() {
        return Ok(Some(g));
    }
    if head_cached() {
        // SAFETY: `sift_cseg_gordh_find` is a Rust FFI helper.
        let kept: *mut SegGOrdHeadC = unsafe { sift_cseg_gordh_find(seg.cast(), col) }.cast();
        if !kept.is_null() {
            // SAFETY: `kept` is valid cached header.
            unsafe {
                let kr = &*kept;
                gr.hdr = kr.hdr;
                gr.gat = kr.gat;
                gr.dir = kr.dir;
                gr.ents = kr.ents;
                gr.head = kept;
            }
            return Ok(Some(g));
        }
    }
    let mut cx = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates child MemoryContext under `seg.mcxt`.
        unsafe {
            sift_r3_mcxt_create(
                (*seg).mcxt,
                c"sift cache segment order head".as_ptr(),
                true,
                &mut cx,
                eb,
            )
        }
    })?;
    // SAFETY: allocates 32-byte header buffer in `cx`.
    let raw: *mut u8 = unsafe { host_alloc(cx, SIFT_CGORD_HDR as usize, 8, false) }.cast();
    // SAFETY: marks point read and reads 32-byte header.
    unsafe { sift_r3_sr_point(seg) };
    crate::guard::host_try(|eb| {
        // SAFETY: reads `SIFT_CGORD_HDR` bytes into `raw`.
        unsafe { sift_r3_seg_read(seg, gr.at, SIFT_CGORD_HDR as usize, raw.cast(), eb) }
    })?;
    // SAFETY: zero-init `SiftCGOrdHdrC` and parse header.
    let mut h: SiftCGOrdHdrC = unsafe { core::mem::zeroed() };
    // SAFETY: `seg.schema` is valid.
    let ncols = unsafe { (*(*seg).schema).ncols };
    // SAFETY: `sift_cgord_head` is a Rust FFI helper.
    if !unsafe { sift_cgord_head(raw, gr.bytes, &mut h) }
        || h.entries != gr.hdr.entries
        || h.values != gr.hdr.values
        || h.chunks != gr.hdr.chunks
        || (h.gcol >= 0 && h.gcol >= ncols)
    {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has a malformed header."
        )));
    }
    gr.hdr = h;
    gr.dir = raw;
    // SAFETY: allocates and populates `SegGOrdHeadC` in `cx`.
    unsafe {
        let hd: *mut SegGOrdHeadC = host_alloc(cx, size_of::<SegGOrdHeadC>(), 8, true).cast();
        *hd = SegGOrdHeadC {
            hdr: h,
            gat: 0,
            dir: raw,
            cx,
            ents: ptr::null_mut(),
        };
        gr.head = hd;
        if head_cached() {
            sift_cseg_gordh_keep(seg.cast(), col, cx, hd.cast());
        }
    }
    Ok(Some(g))
}

pub(crate) unsafe fn seg_gord_dir_read_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
) -> Result<(), SiftError> {
    // SAFETY: `g` and `g.head` are valid.
    let gr = unsafe { &mut *g };
    if !gr.ents.is_null() {
        return Ok(());
    }
    let len = (gr.hdr.chunks as usize) * SIFT_CGORD_DIRENT as usize;
    // SAFETY: `gr.head` is valid.
    let hd = unsafe { &mut *gr.head };
    if hd.ents.is_null() {
        // SAFETY: allocates chunk directory in `hd.cx`.
        hd.ents = unsafe { host_alloc(hd.cx, len.max(1), 8, false) }.cast();
        // SAFETY: marks point read.
        unsafe { sift_r3_sr_point(seg) };
        crate::guard::host_try(|eb| {
            // SAFETY: reads `len` directory bytes.
            unsafe {
                sift_r3_seg_read(
                    seg,
                    gr.at + (SIFT_CGORD_HDR as u64),
                    len,
                    hd.ents.cast(),
                    eb,
                )
            }
        })?;
        if head_cached() {
            // SAFETY: updates cache budget accounting.
            unsafe { sift_cseg_gordh_grew(seg.cast(), col, len) };
        }
    }
    gr.ents = hd.ents;
    Ok(())
}

pub(crate) unsafe fn seg_gord_dirent_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
) -> Result<SiftCGOrdDirC, SiftError> {
    // SAFETY: `g` is valid.
    let gr = unsafe { &mut *g };
    if c >= gr.hdr.chunks {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has a malformed directory entry {c}."
        )));
    }
    let mut one = [0u8; SIFT_CGORD_DIRENT as usize];
    let ent_ptr = if !gr.ents.is_null()
        || (gr.hdr.chunks as usize) * (SIFT_CGORD_DIRENT as usize) <= SIFT_CGORD_DIR_EAGER
    {
        // SAFETY: loads directory eagerly.
        unsafe { seg_gord_dir_read_impl(seg, g, col)? };
        // SAFETY: `c < gr.hdr.chunks`.
        unsafe { gr.ents.add((c as usize) * SIFT_CGORD_DIRENT as usize) as *const u8 }
    } else {
        // SAFETY: reads single directory entry.
        unsafe { sift_r3_sr_point(seg) };
        crate::guard::host_try(|eb| {
            // SAFETY: reads `SIFT_CGORD_DIRENT` bytes into `one`.
            unsafe {
                sift_r3_seg_read(
                    seg,
                    gr.at + (SIFT_CGORD_HDR as u64) + u64::from(c) * (SIFT_CGORD_DIRENT as u64),
                    SIFT_CGORD_DIRENT as usize,
                    one.as_mut_ptr().cast(),
                    eb,
                )
            }
        })?;
        one.as_ptr()
    };
    // SAFETY: zero-init `SiftCGOrdDirC` and decode entry.
    let mut d: SiftCGOrdDirC = unsafe { core::mem::zeroed() };
    // SAFETY: `sift_cgord_dirent` is a Rust FFI helper.
    if !unsafe { sift_cgord_dirent(ent_ptr, &gr.hdr, gr.bytes, c, &mut d) } {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has a malformed directory entry {c}."
        )));
    }
    Ok(d)
}

pub(crate) unsafe fn seg_gord_gat_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
) -> Result<u64, SiftError> {
    // SAFETY: `g` is valid.
    let gr = unsafe { &mut *g };
    if gr.gat == 0 {
        let mut gat = SIFT_CGORD_HDR;
        if gr.hdr.chunks > 0 {
            // SAFETY: reads last chunk directory entry.
            let last = unsafe { seg_gord_dirent_impl(seg, g, col, gr.hdr.chunks - 1)? };
            gat = u64::from(last.off)
                + align8_u64(u64::from(last.klen))
                + align8_u64(u64::from(last.alen))
                + cgord_anchor_bytes(cgord_anchors(last.pad));
        }
        let tail = if gr.hdr.strbytes != 0 {
            u64::from(gr.hdr.strbytes)
        } else {
            // SAFETY: `sift_cgord_grp_bytes` is a Rust FFI helper.
            unsafe { sift_cgord_grp_bytes(&gr.hdr) }
        };
        if gat + tail != gr.bytes {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} ends at {gat} of {}.",
                gr.bytes
            )));
        }
        gr.gat = gat;
        // SAFETY: `gr.head` is valid.
        unsafe { (*gr.head).gat = gat };
    }
    Ok(gr.gat)
}

/* ---------- gorder_str.c ---------- */

pub(crate) unsafe fn seg_gord_strs_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
) -> Result<u64, SiftError> {
    // SAFETY: `g` is valid.
    let gr = unsafe { &mut *g };
    let sec = gr.at + gr.bytes - u64::from(gr.hdr.strbytes);
    if gr.sbno == 0 && gr.nstr == 0 {
        let mut head = [0u8; 16];
        crate::guard::host_try(|eb| {
            // SAFETY: reads 16-byte string section header.
            unsafe { sift_r3_seg_read(seg, sec, 16, head.as_mut_ptr().cast(), eb) }
        })?;
        let mut nblk = 0u32;
        // SAFETY: validates string section header.
        let ok = if gr.hdr.strperm {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_perm_head`.
            unsafe { sift_cgord_perm_head(head.as_ptr(), &gr.hdr, &mut gr.nstr, &mut gr.pbits) }
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_str_head`.
            unsafe { sift_cgord_str_head(head.as_ptr(), &gr.hdr, &mut gr.nstr, &mut nblk) }
        };
        if !ok {
            return Err(seg_corrupt(format!(
                "The strings of the global order of leaf {col} are malformed."
            )));
        }
        gr.sbno = u32::MAX;
    }
    Ok(sec)
}

pub(crate) unsafe fn seg_gord_perm_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    r: u32,
) -> Result<u32, SiftError> {
    // SAFETY: loads string header and reads packed code.
    let base = unsafe { seg_gord_strs_impl(seg, g, col)? };
    // SAFETY: `g` is valid.
    let pbits = unsafe { (*g).pbits };
    let bit = u64::from(r) * u64::from(pbits);
    let nb = ((bit & 7) + u64::from(pbits)).div_ceil(8) as usize;
    let mut buf = [0u8; 8];
    crate::guard::host_try(|eb| {
        // SAFETY: reads `nb <= 8` bytes into `buf`.
        unsafe { sift_r3_seg_read(seg, base + 16 + bit / 8, nb, buf.as_mut_ptr().cast(), eb) }
    })?;
    Ok(ckeyed_get(&buf[..nb], (bit & 7) as usize, pbits))
}

pub(crate) unsafe fn cseg_gorder_str_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    r: u32,
    len_out: &mut u32,
) -> Result<*const c_char, SiftError> {
    // SAFETY: loads global order header.
    let Some(g) = (unsafe { seg_gord_leaf_impl(seg, col)? }) else {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has no strings."
        )));
    };
    // SAFETY: `g` is valid.
    let gr = unsafe { &mut *g };
    if gr.hdr.strbytes == 0 {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has no strings."
        )));
    }
    // SAFETY: loads string header.
    let sec = unsafe { seg_gord_strs_impl(seg, g, col)? };
    if r >= gr.nstr {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has no string {r}."
        )));
    }
    if gr.hdr.strperm {
        // SAFETY: reads dictionary code for rank `r`.
        let code = unsafe { seg_gord_perm_impl(seg, g, col, r)? };
        if code >= gr.nstr {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} names the code {code} of {} strings.",
                gr.nstr
            )));
        }
        if gr.sdict.is_null() {
            // SAFETY: checks parsed dictionary cache.
            gr.sdict = unsafe { sift_cseg_dict_peek(seg.cast(), col) }.cast();
        }
        if gr.sdict.is_null()
            // SAFETY: `sift_cseg_dict_spent` and `sift_cseg_dict_nokeep` are Rust FFI helpers.
            && unsafe { sift_cseg_dict_spent(seg.cast(), col, 0) }
                >= u64::from(gr.nstr) * DICT_PARSE_COST
            // SAFETY: checks nokeep flag.
            && !unsafe { sift_cseg_dict_nokeep(seg.cast(), col) }
        {
            crate::guard::host_try(|eb| {
                // SAFETY: parses dictionary via `sift_cseg_dict`.
                unsafe { sift_r3_cseg_dict(seg, col, &mut gr.sdict, eb) }
            })?;
        }
        if !gr.sdict.is_null() {
            // SAFETY: `sift_cdict_str` is a Rust FFI helper.
            return Ok(unsafe { sift_cdict_str(gr.sdict, code, len_out) });
        }
        if gr.sblk.is_null() {
            // SAFETY: allocates scratch string buffer in `seg.mcxt`.
            gr.sblk = unsafe { host_alloc((*seg).mcxt, SIFT_CGORD_STR_MAX, 1, false) }.cast();
        }
        // SAFETY: accounts dictionary block read cost.
        unsafe { sift_cseg_dict_spent(seg.cast(), col, DICT_ZSTD_COST + DICT_READ_COST) };
        let mut out_ptr = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: reads string in place via `sift_cseg_dict_get`.
            unsafe {
                sift_r3_cseg_dict_get(seg, col, code, len_out, gr.sblk.cast(), &mut out_ptr, eb)
            }
        })?;
        return Ok(out_ptr);
    }
    let b = r / SIFT_CGORD_STR_BLK;
    let blk_cap = (SIFT_CGORD_STR_BLK as usize) * (SIFT_CGORD_STR_MAX + 8);
    if gr.sbno != b {
        let mut off = [0u32; 2];
        crate::guard::host_try(|eb| {
            // SAFETY: reads block offsets `[b, b + 1]`.
            unsafe {
                sift_r3_seg_read(
                    seg,
                    sec + 16 + u64::from(b) * 4,
                    8,
                    off.as_mut_ptr().cast(),
                    eb,
                )
            }
        })?;
        if off[0] > off[1] || off[1] > gr.hdr.strbytes || ((off[1] - off[0]) as usize) > blk_cap {
            return Err(seg_corrupt(format!(
                "The strings of the global order of leaf {col} have a malformed block {b}."
            )));
        }
        if gr.sblk.is_null() {
            // SAFETY: allocates block + decoded string buffer in `seg.mcxt`.
            gr.sblk =
                unsafe { host_alloc((*seg).mcxt, blk_cap + SIFT_CGORD_STR_MAX, 1, false) }.cast();
        }
        let blen = (off[1] - off[0]) as usize;
        crate::guard::host_try(|eb| {
            // SAFETY: reads block bytes into `gr.sblk`.
            unsafe { sift_r3_seg_read(seg, sec + u64::from(off[0]), blen, gr.sblk.cast(), eb) }
        })?;
        gr.sbno = b;
        gr.sblen = blen as u32;
        gr.spos = SiftCStrPosC::default();
    }
    // SAFETY: decoded string output slot starts at `gr.sblk + blk_cap`.
    let str_out = unsafe { gr.sblk.add(blk_cap).cast::<c_char>() };
    // SAFETY: `sift_cgord_str_get` is a Rust FFI helper.
    if !unsafe {
        sift_cgord_str_get(
            gr.sblk,
            gr.sblen,
            (&mut gr.spos as *mut SiftCStrPosC).cast(),
            r % SIFT_CGORD_STR_BLK,
            str_out,
            len_out,
        )
    } {
        return Err(seg_corrupt(format!(
            "The strings of the global order of leaf {col} have a malformed block {b}."
        )));
    }
    Ok(str_out)
}

/* ---------- gorder_group.c ---------- */

pub(crate) unsafe fn cseg_gorder_has_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: checks plain slot first.
    if unsafe { seg_gord_present_impl(seg, col)? } {
        return Ok(true);
    }
    // SAFETY: checks grouped slot `ncols + col`.
    let ncols = unsafe { (*(*seg).schema).ncols };
    // SAFETY: `seg` is valid.
    unsafe { seg_gord_present_impl(seg, ncols + col) }
}

pub(crate) unsafe fn gorder_group_view(
    seg: *mut SiftColSegmentC,
    col: c_int,
    gcol: c_int,
) -> Result<c_int, SiftError> {
    let mut slot = -1;
    crate::guard::host_try(|eb| {
        // SAFETY: calls `sift_cseg_gorder_slot`.
        unsafe { sift_r3_cseg_gorder_slot(seg, col, true, &mut slot, eb) }
    })?;
    if slot < 0 {
        return Ok(-1);
    }
    // SAFETY: loads order leaf header.
    let Some(g) = (unsafe { seg_gord_leaf_impl(seg, slot)? }) else {
        return Ok(-1);
    };
    // SAFETY: `g` is valid.
    let gr = unsafe { &*g };
    if gr.hdr.gcol != gcol || gr.hdr.vtotal != 0 {
        return Ok(-1);
    }
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: checks heap probe availability for compact blocks.
        unsafe { sift_r3_seg_gord_probe_ok(seg, g, slot, &mut ok, eb) }
    })?;
    Ok(if ok { slot } else { -1 })
}

/* ---------- gorder_seek.c ---------- */

pub(crate) unsafe fn seek_load(
    seg: *mut SiftColSegmentC,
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
        // SAFETY: marks point read.
        unsafe { sift_r3_sr_point(seg) };
    }
    crate::guard::host_try(|eb| {
        // SAFETY: reads chunk bytes.
        unsafe {
            sift_r3_seg_read(
                seg,
                g.at + u64::from(d.off),
                kl + al,
                raw.as_mut_ptr().cast(),
                eb,
            )
        }
    })?;
    // SAFETY: opens positional or seekable chunk.
    let ok = if (d.pad & SIFT_CGORD_POS) != 0 {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_pos_open`.
        unsafe { sift_cgord_pos_open(s, raw.as_ptr(), d.klen, raw.as_ptr().add(kl), d.alen, m) }
    } else {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_seek_open`.
        unsafe {
            sift_cgord_seek_open(
                s,
                raw.as_ptr(),
                d.klen,
                raw.as_ptr().add(kl),
                d.alen,
                d.pad,
                m,
                d.first,
            )
        }
    };
    if !ok {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has a malformed chunk {c}."
        )));
    }
    Ok(raw)
}

pub(crate) unsafe fn plain_leaf(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<*mut GOrdLeafC, SiftError> {
    // SAFETY: `seg.schema` is valid.
    let ncols = unsafe { (*(*seg).schema).ncols };
    let pg = if col >= ncols {
        // SAFETY: loads plain leaf header.
        unsafe { seg_gord_leaf_impl(seg, col - ncols)? }
    } else {
        None
    };
    let Some(pg) = pg else {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has positions in a plain order that is not there."
        )));
    };
    // SAFETY: `pg` is valid.
    let pgr = unsafe { &*pg };
    if pgr.hdr.gcol >= 0 || pgr.hdr.vtotal != 0 || pgr.hdr.strbytes != 0 {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} has positions in a plain order that is not there."
        )));
    }
    Ok(pg)
}

unsafe fn plain_load(
    seg: *mut SiftColSegmentC,
    pg: *mut GOrdLeafC,
    pcol: c_int,
    c: u32,
    pc: &mut GOrdPlainCacheC,
) -> Result<(), SiftError> {
    // SAFETY: reads directory entry `c`.
    let d = unsafe { seg_gord_dirent_impl(seg, pg, pcol, c)? };
    // SAFETY: `pg` is valid.
    let pgr = unsafe { &*pg };
    let m = cgord_chunk_rows(&pgr.hdr, c);
    let kl = align8(d.klen as usize);
    let al = align8(d.alen as usize);
    if (d.pad & SIFT_CGORD_COMPACT) != 0 {
        return Err(seg_corrupt(format!(
            "The global order of leaf {pcol} has a compact chunk {c} under positions."
        )));
    }
    // SAFETY: allocates raw chunk buffer in `seg.mcxt`.
    let raw: *mut u8 = unsafe { host_alloc((*seg).mcxt, kl + al + SIFT_COL_PAD, 8, false) }.cast();
    crate::guard::host_try(|eb| {
        // SAFETY: reads chunk bytes.
        unsafe { sift_r3_seg_read(seg, pgr.at + u64::from(d.off), kl + al, raw.cast(), eb) }
    })?;
    if !pc.raw.is_null() {
        // SAFETY: frees previous cached raw buffer.
        unsafe { host_free(pc.raw.cast()) };
    }
    pc.raw = raw;
    pc.c = c;
    pc.from = 0;
    pc.n = 0;
    pc.seek = (d.pad & SIFT_CGORD_SEEK) != 0;
    // SAFETY: opens seekable chunk or decodes plain chunk.
    let ok = if pc.seek {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_seek_open`.
        unsafe {
            sift_cgord_seek_open(
                &mut pc.s,
                raw,
                d.klen,
                raw.add(kl),
                d.alen,
                d.pad,
                m,
                d.first,
            )
        }
    } else {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_decode`.
        unsafe {
            sift_cgord_decode(
                (*seg).mcxt,
                raw,
                d.klen,
                raw.add(kl),
                d.alen,
                d.pad,
                m,
                d.first,
                m,
                pc.key.as_mut_ptr(),
                pc.addr.as_mut_ptr(),
            )
        }
    };
    if !ok {
        return Err(seg_corrupt(format!(
            "The global order of leaf {pcol} has a malformed chunk {c}."
        )));
    }
    if !pc.seek {
        pc.n = m;
        gord_decoded(m);
    }
    Ok(())
}

pub(crate) unsafe fn plain_get(
    seg: *mut SiftColSegmentC,
    pg: *mut GOrdLeafC,
    pcol: c_int,
    p: u64,
) -> Result<(i64, u64), SiftError> {
    // SAFETY: `pg` is valid.
    let pgr = unsafe { &mut *pg };
    if p >= u64::from(pgr.hdr.entries) {
        return Err(seg_corrupt(format!(
            "The global order of leaf {pcol} has the position {p} of {} entries.",
            pgr.hdr.entries
        )));
    }
    if pgr.pcache.is_null() {
        // SAFETY: allocates `GOrdPlainCacheC` in `seg.mcxt`.
        pgr.pcache =
            unsafe { host_alloc((*seg).mcxt, size_of::<GOrdPlainCacheC>(), 8, true) }.cast();
        // SAFETY: `pgr.pcache` is valid.
        unsafe { (*pgr.pcache).c = u32::MAX };
    }
    // SAFETY: `pgr.pcache` is valid.
    let pc = unsafe { &mut *pgr.pcache };
    let crows = u64::from(pgr.hdr.crows);
    let c = (p / crows) as u32;
    let pe = (p - u64::from(c) * crows) as u32;
    if pc.c != c {
        // SAFETY: loads chunk `c` into `pc`.
        unsafe { plain_load(seg, pg, pcol, c, pc)? };
    }
    if pc.seek {
        let mut k = 0i64;
        let mut a = 0u64;
        // SAFETY: decodes single entry from seekable chunk.
        if !unsafe { sift_cgord_seek_get(&pc.s, pe, &mut k, &mut a) } {
            return Err(seg_corrupt(format!(
                "The global order of leaf {pcol} has a malformed chunk {c}."
            )));
        }
        gord_decoded(1);
        return Ok((k, a));
    }
    Ok((pc.key[pe as usize], pc.addr[pe as usize]))
}

pub(crate) unsafe fn pos_resolve(
    seg: *mut SiftColSegmentC,
    col: c_int,
    s: &SiftCGOrdSeekC,
    e0: u32,
    e1: u32,
    key: *mut i64,
    addr: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: opens backing plain leaf.
    let pg = unsafe { plain_leaf(seg, col)? };
    // SAFETY: `seg.schema` is valid.
    let pcol = col - unsafe { (*(*seg).schema).ncols };
    let mut pos = [0i64; SIFT_CGORD_CAP];
    let mut b = e0 / SIFT_CGORD_SUB as u32;
    while b * (SIFT_CGORD_SUB as u32) < e1 {
        // SAFETY: decodes sub-block `b` of positions.
        unsafe { sift_cgord_pos_decode(s, b, pos.as_mut_ptr()) };
        b += 1;
    }
    for i in e0..e1 {
        // SAFETY: resolves entry `pos[i]` from plain order.
        let (k, a) = unsafe { plain_get(seg, pg, pcol, pos[i as usize] as u64)? };
        // SAFETY: `key` and `addr` have `SIFT_CGORD_CAP` slots.
        unsafe {
            *key.add(i as usize) = k;
            *addr.add(i as usize) = a;
        }
    }
    Ok(())
}

pub(crate) unsafe fn seek_fence(
    seg: *mut SiftColSegmentC,
    col: c_int,
    s: &SiftCGOrdSeekC,
    mut lo: u32,
    mut hi: u32,
    key: i64,
    after: bool,
) -> Result<u32, SiftError> {
    if !s.ab.is_null() {
        // SAFETY: `sift_cgord_seek_fence` is a Rust FFI helper.
        return Ok(unsafe { sift_cgord_seek_fence(s, lo, hi, key, after) });
    }
    // SAFETY: opens backing plain leaf.
    let pg = unsafe { plain_leaf(seg, col)? };
    // SAFETY: `seg.schema` is valid.
    let pcol = col - unsafe { (*(*seg).schema).ncols };
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads key of fence position `s.fence[mid]`.
        let (k, _) = unsafe { plain_get(seg, pg, pcol, s.fence[mid as usize] as u64)? };
        let go_right = if after { k <= key } else { k < key };
        if go_right {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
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

pub(crate) unsafe fn seek_window(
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
        // SAFETY: `sift_cgord_seek_decode` is a Rust FFI helper.
        if !unsafe { sift_cgord_seek_decode(s, b, buf.key.as_mut_ptr(), buf.addr.as_mut_ptr()) } {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} has a malformed chunk {c}."
            )));
        }
    }
    gord_decoded(e1 - b0 * SIFT_CGORD_SUB as u32);
    window_set(g, c, s.m, b0 * SIFT_CGORD_SUB as u32, e1, buf);
    Ok(())
}
