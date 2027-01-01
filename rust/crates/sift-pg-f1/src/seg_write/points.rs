use crate::abi::bm::{
    SIFT_BLOB_MEM, SIFT_CGORD_HDR, SIFT_CGORD_L_WHOLE, SIFT_CGORD_ROWS_FINE, SIFT_COL_FORMAT_PRESENCE,
    SIFT_CPOINT_DENSE_ROWS, SIFT_CPOINT_DENSE_SHARE, SIFT_CPOINT_EXACT, SIFT_CPOINT_MAGIC, SIFT_CPOINT_MODE_ORDER,
    SIFT_CPOINT_MODE_ROWS, SIFT_CPOINT_MODE_TIDS, SIFT_CPOINT_MODE_ZROWS, SIFT_CPOINT_PACKED, SIFT_CPOINT_PK_PAR,
    SIFT_CPOINT_RECLEN, SIFT_CPOINT_VERSION, SIFT_CPOINT_VERSION_ORD, SIFT_CPOINT_VERSION_ROWS, SiftSectionRefC,
    sift_r3_mcxt_current, sift_r3_si_init, sift_r3_sw_write,
};
use crate::c::{sift_host_buffile_close, sift_host_buffile_seek};
use crate::common::corrupt_err;
use crate::core::f1_limit;
use crate::core::spool::{EntrySet, source};
use crate::seg_write::dict::segw_dict_uncached;
use crate::seg_write::types::sift_colw_bytes;
use crate::seg_write::{
    CDICT_CODES_PCT, CDICT_LOOKUP_MIN, ColSegWriter, MirrorPrio, OrdBlock, PointAcc, segw_blob_mem, segw_elem_point,
    segw_gorder_grouped, segw_gorder_plain, segw_mirror, segw_set_rows, segw_sw_pad8, segw_write_mirrored, tid_code,
};
use crate::table::col::api::SIFT_COLT_NUMERIC;
use crate::table::col::dict_ser::sift_cdict_blocks_extra;
use crate::table::col::gorder::meta::{
    SiftCGOrdPayC, SiftCGOrdZonesC, sift_cgord_ends, sift_cgord_layout_pick, sift_cgord_leaf_text, sift_cgord_pay,
    sift_cgord_rows, sift_cgord_text_order,
};
use crate::table::col::gorder::read::{SiftCGOrdHdrC, sift_cgord_has_seek, sift_cgord_head};
use crate::table::col::gorder::{
    SiftBlobC, SiftCGOrdPlainC, SiftCgordBuildGroupedArgs, SiftRsCgordBuildArgs, SiftRsCgordBuildTextArgs,
    sift_cgord_build_grouped, sift_rs_cgord_build, sift_rs_cgord_build_text,
};
use crate::table::col::point::{
    SiftCPackParC, SiftCpointBuildArgs, SiftCpointBuildTidsArgs, sift_cpoint_build, sift_cpoint_build_tids,
};
use crate::table::host_helpers::host_free;
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::SiftErrBuf;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
const BLOB_COPY: usize = 65_536;
use crate::abi::consts::SEEK_SET;
#[inline]
pub(crate) fn blob_len(b: &SiftBlobC) -> u64 {
    (b.head.len as u64) + b.flen + (b.tail.len as u64)
}
pub(crate) unsafe fn blob_init(b: &mut SiftBlobC, cxt: &sift_abi::HostMemCtx, mem: usize) -> Result<(), SiftError> {
    unsafe {
        *b = FromZeros::new_zeroed();
        b.cxt = cxt.as_ptr();
        b.mem = mem.min(SIFT_BLOB_MEM);
        sift_r3_si_init(cxt, &mut b.head)?;
        sift_r3_si_init(cxt, &mut b.tail)?;
        Ok(())
    }
}
pub(crate) fn blob_free(b: &mut SiftBlobC) {
    unsafe {
        if !b.file.is_null() {
            sift_host_buffile_close(b.file);
        }
        host_free(b.head.data);
        host_free(b.tail.data);
        *b = FromZeros::new_zeroed();
    }
}
pub(crate) fn segw_put8(w: &ColSegWriter, data: &[u8]) -> Result<u64, SiftError> {
    unsafe { segw_sw_pad8(&mut *w.sw.as_ptr()) }?;
    let off = sift_colw_bytes(w);
    unsafe { sift_r3_sw_write(&mut *w.sw.as_ptr(), data) }?;
    Ok(off)
}
pub(crate) fn segw_rooted_ok(w: &ColSegWriter) -> bool {
    #[cfg(feature = "testing")]
    if SIFT_TEST_COL_POINT_UNROOTED.load(Ordering::Relaxed) {
        return false;
    }
    (w.anypoints || w.wantends || w.wantord) && w.setting >= SIFT_COL_FORMAT_PRESENCE as u8
}
fn gord_dense_ok(w: &ColSegWriter) -> bool {
    #[cfg(feature = "testing")]
    if SIFT_TEST_COL_GORDER_UNPACKED.load(Ordering::Relaxed) {
        return false;
    }
    w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 && sift_cgord_rows() == SIFT_CGORD_ROWS_FINE && segw_rooted_ok(w)
}
fn packed_ok() -> bool {
    #[cfg(feature = "testing")]
    {
        !SIFT_TEST_COL_POINT_UNPACKED.load(Ordering::Relaxed)
    }
    #[cfg(not(feature = "testing"))]
    {
        true
    }
}
fn gord_ends_ok(w: &ColSegWriter, a: &PointAcc, c: usize) -> bool {
    unsafe {
        let def = &w.schema.cols()[c];
        if !w.pagg.gorderauto
            || w.setting < SIFT_COL_FORMAT_PRESENCE as u8
            || a.n <= 2 * sift_cgord_ends()
            || sift_cgord_leaf_text(def)
        {
            return false;
        }
        #[cfg(feature = "testing")]
        {
            let choice = crate::table::col::gorder::meta::sift_test_col_gorder_choice.load(Ordering::Relaxed);
            if choice != 0 {
                return choice == 1;
            }
        }
        if !a.unordered {
            return false;
        }
        if w.pagg.gorder_only[c] {
            return true;
        }
        let nsb = w.nsb as usize;
        let nc = w.schema.ncols();
        let mut mn = vec![0i64; nsb];
        let mut mx = vec![0i64; nsb];
        let mut nv = vec![0u32; nsb];
        for u in 0..nsb {
            let z = w.zones[u * nc + c];
            mn[u] = z.min;
            mx[u] = z.max;
            nv[u] = z.nvals;
        }
        let zg = SiftCGOrdZonesC {
            min: mn.as_ptr(),
            max: mx.as_ptr(),
            nvals: nv.as_ptr(),
            nsb: w.nsb,
            rows: u64::from(a.n) + u64::from(a.nn),
        };
        let mut pay = SiftCGOrdPayC::default();
        sift_cgord_pay(&zg, &mut pay);
        !pay.complete
    }
}
fn order_head(ob: &OrdBlock) -> &[u8] {
    unsafe { opt_slice(ob.tab.head.data.cast(), ob.tab.head.len.max(0) as usize) }
}
fn order_header(ob: &OrdBlock) -> Option<SiftCGOrdHdrC> {
    sift_cgord_head(order_head(ob), blob_len(&ob.tab))
}
fn gord_plain_whole(ob: &OrdBlock) -> bool {
    ob.nch != 0 && order_header(ob).is_some_and(|h| h.vtotal == 0 && h.quant == 0 && h.gcol < 0 && h.strbytes == 0)
}
fn sets_from_arrays(
    cx: &sift_abi::HostMemCtx,
    maxrows: u32,
    a: &PointAcc,
    text: bool,
    vals: &mut EntrySet,
    nulls: &mut EntrySet,
) -> Result<(), SiftError> {
    *vals = EntrySet::new(!text, maxrows);
    *nulls = EntrySet::new(true, maxrows);
    for i in 0..(a.n as usize) {
        vals.add(cx, a.key[i], tid_code(a.tid[i]))?;
    }
    for i in 0..(a.nn as usize) {
        nulls.add(cx, 0, tid_code(a.ntid[i]))?;
    }
    Ok(())
}
fn build_order(w: &mut ColSegWriter, slot: usize, c: usize, grouped: bool) -> Result<(), SiftError> {
    unsafe {
        let dense = gord_dense_ok(w);
        let bmem = segw_blob_mem(w);
        let scxt = w.scxt.as_ptr();
        let maxrows = segw_set_rows(w);
        let plain = segw_gorder_plain(w, c);
        let uncached = !grouped && w.dict[c].is_some() && segw_dict_uncached(w, c, CDICT_CODES_PCT as i32);
        let policy = w.pol.map(|p| &p.as_ref()[c]);
        let a = &mut w.pt[c];
        blob_init(&mut a.ob[slot].tab, sift_pg_base::pg::context(scxt), bmem)?;
        if grouped {
            let (mut nv, mut nl) = (0u32, 0u32);
            for i in 0..(a.n as usize) {
                if a.gok[i] != 0 {
                    nv += 1;
                }
            }
            for i in 0..(a.nn as usize) {
                if a.ngok[i] != 0 {
                    nl += 1;
                }
            }
            a.ob[slot].nent = nv + nl;
            a.ob[slot].nvals = nv;
            if a.ob[slot].nent > 0 {
                let pl = SiftCGOrdPlainC {
                    key: a.key.data().map_or(ptr::null(), <[_]>::as_ptr),
                    tid: a.tid.data().map_or(ptr::null(), <[_]>::as_ptr),
                    nvals: a.n,
                    ntid: a.ntid.data().map_or(ptr::null(), <[_]>::as_ptr),
                    nnull: a.nn,
                };
                let col_type = (w.schema.cols()[c]).col_type;
                let layout = if col_type == SIFT_COLT_NUMERIC {
                    SIFT_CGORD_L_WHOLE
                } else {
                    sift_cgord_layout_pick(w.pagg.glayout[c], nv)
                };
                let use_plain = plain && gord_plain_whole(&a.ob[0]);
                sift_cgord_build_grouped(SiftCgordBuildGroupedArgs {
                    key: a.key.data().map_or(ptr::null(), <[_]>::as_ptr),
                    tid: a.tid.data().map_or(ptr::null(), <[_]>::as_ptr),
                    group: a.gk.data().map_or(ptr::null(), <[_]>::as_ptr),
                    ok: a.gok.data().map_or(ptr::null(), <[_]>::as_ptr),
                    n: a.n,
                    nvals: nv,
                    ntid: a.ntid.data().map_or(ptr::null(), <[_]>::as_ptr),
                    ngroup: a.ngk.data().map_or(ptr::null(), <[_]>::as_ptr),
                    nok: a.ngok.data().map_or(ptr::null(), <[_]>::as_ptr),
                    nn: a.nn,
                    nnull: nl,
                    gcol: w.pagg.gorder_group - 1,
                    dense,
                    layout,
                    plain: if use_plain { &pl } else { ptr::null() },
                    out: &mut a.ob[slot].tab,
                })?;
                let is_compact = order_header(&a.ob[slot]).is_some_and(|h| h.quant != 0);
                w.anycompact |= is_compact;
            }
        } else {
            let def = &w.schema.cols()[c];
            let text = sift_cgord_leaf_text(def);
            let (mut tv, mut tn) = (EntrySet::default(), EntrySet::default());
            let cx = w.scxt.as_ref();
            let (vals, nulls) = if a.spool {
                (&mut a.vals, &mut a.nulls)
            } else {
                sets_from_arrays(cx, maxrows, a, text, &mut tv, &mut tn)?;
                (&mut tv, &mut tn)
            };
            a.ob[slot].nent = a.n + a.nn;
            a.ob[slot].nvals = a.n;
            if text {
                let dict = w.dict[c].ok_or_else(|| SiftError::invariant("missing text dictionary"))?.as_ptr();
                let (order, rank) = sift_cgord_text_order(&*dict, w.pagg.gorder_coll[c]);
                w.anytextord = true;
                let tperm_base = w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 && !w.inexact;
                #[cfg(feature = "testing")]
                let tperm = tperm_base && !SIFT_TEST_COL_GORDER_STRINGS.load(Ordering::Relaxed);
                #[cfg(not(feature = "testing"))]
                let tperm = tperm_base;
                a.tperm = tperm;
                vals.seal(cx, Some(&rank))?;
                nulls.seal(cx, None)?;
                let build_text = |perm: bool, out: &mut SiftBlobC| -> Result<(), SiftError> {
                    let mut src = source(cx, vals, nulls)?;
                    sift_rs_cgord_build_text(
                        &mut src,
                        SiftRsCgordBuildTextArgs {
                            nvals: a.n,
                            nnull: a.nn,
                            d: dict,
                            collid: w.pagg.gorder_coll[c],
                            order: order.as_ptr(),
                            dense,
                            perm,
                            out,
                        },
                    )?;
                    drop(src);
                    Ok(())
                };
                build_text(false, &mut a.ob[slot].tab)?;
                if a.tperm && uncached {
                    a.tperm = false;
                }
                if a.tperm {
                    let min_lookup = f1_limit(c"dict_lookup_min", CDICT_LOOKUP_MIN) as u32;
                    let extra = if (*dict).n >= min_lookup { sift_cdict_blocks_extra(&*dict, policy).0 } else { 0 };
                    let mut codes: SiftBlobC = FromZeros::new_zeroed();
                    blob_init(&mut codes, sift_pg_base::pg::context(scxt), bmem)?;
                    build_text(true, &mut codes)?;
                    if (blob_len(&codes) + (extra as u64)) * 5 <= blob_len(&a.ob[slot].tab) * 4 {
                        blob_free(&mut a.ob[slot].tab);
                        a.ob[slot].tab = codes;
                    } else {
                        blob_free(&mut codes);
                        a.tperm = false;
                    }
                }

                w.anytextperm |= a.tperm;
            } else {
                let layout = if a.ends || def.col_type == SIFT_COLT_NUMERIC {
                    SIFT_CGORD_L_WHOLE
                } else {
                    sift_cgord_layout_pick(w.pagg.glayout[c], a.n)
                };
                vals.seal(cx, None)?;
                nulls.seal(cx, None)?;
                let mut src = source(cx, vals, nulls)?;
                sift_rs_cgord_build(
                    &mut src,
                    SiftRsCgordBuildArgs {
                        nvals: a.n,
                        nnull: a.nn,
                        dense,
                        ends: a.ends,
                        layout,
                        out: &mut a.ob[slot].tab,
                    },
                )?;
                drop(src);
                if let Some(h) = order_header(&a.ob[slot]) {
                    a.ob[slot].nent = h.entries;
                    a.ob[slot].nvals = h.values;
                    w.anyends |= h.vtotal != 0;
                    w.anycompact |= h.quant != 0;
                }
            }
            vals.clear();
            nulls.clear();
        }
        let has_seek = order_header(&a.ob[slot]).is_some_and(|h| sift_cgord_has_seek(order_head(&a.ob[slot]), &h));
        w.anyseek |= has_seek;
        let rows_per_ch = sift_cgord_rows();
        a.ob[slot].nch = a.ob[slot].nent.div_ceil(rows_per_ch);
        w.anyord |= a.ob[slot].nch > 0;
        w.anydense |= dense && a.ob[slot].nch > 0;
        Ok(())
    }
}
pub(crate) fn segw_drop_spool(a: &mut PointAcc) {
    a.vals.clear();
    a.nulls.clear();
}
pub(crate) fn segw_free_points(w: &mut ColSegWriter) {
    if w.pt.is_empty() {
        return;
    }
    let ncols = w.schema.ncols();
    for c in 0..ncols {
        let a = &mut w.pt[c];
        segw_drop_spool(a);
        blob_free(&mut a.ob[0].tab);
        blob_free(&mut a.ob[1].tab);
    }
}
pub(crate) fn segw_build_points(w: &mut ColSegWriter) -> Result<(), SiftError> {
    unsafe {
        if w.pt.is_empty() {
            return Ok(());
        }
        let mut mt = super::add::init_writer_sub_tracker(w, c"col_writer_order")?;
        let ncols = w.schema.ncols();
        let fine = sift_cgord_rows() == SIFT_CGORD_ROWS_FINE;
        for a in w.pt.as_slice() {
            w.wantord |= a.ord && !a.bad && (a.n + a.nn) > 0 && fine;
        }
        for c in 0..ncols {
            let a = &w.pt[c];
            let ends = a.ord && !a.bad && (a.n + a.nn) > 0 && segw_gorder_plain(w, c) && gord_ends_ok(w, a, c);
            w.pt[c].ends = ends;
            w.wantends |= ends;
        }
        for c in 0..ncols {
            let (has_ord, do_plain, do_grouped) = {
                let a = &w.pt[c];
                (a.ord && !a.bad && (a.n + a.nn) > 0, segw_gorder_plain(w, c), segw_gorder_grouped(w, c))
            };
            if has_ord {
                if do_plain {
                    build_order(w, 0, c, false)?;
                }
                if do_grouped {
                    let slot = usize::from(do_plain);
                    build_order(w, slot, c, true)?;
                }
                w.anydual |= w.pt[c].ob[1].nch > 0;
                crate::leaf::segment_callbacks::pg_mem_assert_within(&mut mt)?;
            }
            let is_elem = segw_elem_point(w, c);
            let a = &mut w.pt[c];
            if a.want && !a.bad && a.n > 0 {
                sift_r3_si_init(w.pcxt.as_ref(), &mut a.tab)?;
                a.exact = w.setting >= SIFT_COL_FORMAT_PRESENCE as u8;
                let use_packed = a.exact && packed_ok();
                if a.tids {
                    sift_cpoint_build_tids(SiftCpointBuildTidsArgs {
                        key: a.key.data().map_or(ptr::null(), <[_]>::as_ptr),
                        tid: a.tid.data().map_or(ptr::null(), <[_]>::as_ptr),
                        n: a.n,
                        exact: a.exact,
                        packed: use_packed,
                        par: &mut a.par,
                        out: (&raw mut a.tab).cast(),
                        nslots: &mut a.nslots,
                        nkeys: &mut a.nkeys,
                        words: &mut a.words,
                    })?;
                    w.anytids = true;
                } else {
                    let dense =
                        if is_elem { SIFT_CPOINT_DENSE_ROWS.max((w.rows as u32) / SIFT_CPOINT_DENSE_SHARE) } else { 0 };
                    sift_cpoint_build(SiftCpointBuildArgs {
                        key: a.key.data().map_or(ptr::null(), <[_]>::as_ptr),
                        row: a.row.data().map_or(ptr::null(), <[_]>::as_ptr),
                        n: a.n,
                        dense,
                        exact: a.exact,
                        packed: use_packed,
                        par: &mut a.par,
                        out: (&raw mut a.tab).cast(),
                        nslots: &mut a.nslots,
                        nkeys: &mut a.nkeys,
                        words: &mut a.words,
                        nrows: &mut a.n,
                    })?;
                    w.anytids |= a.nslots > 0 && is_elem;
                }
                w.anypoints |= a.nslots > 0;
                w.anypacked |= a.par.pbits > 0;
            }
            a.key.release();
            a.row.release();
            a.tid.release();
            a.ntid.release();
            a.gk.release();
            a.gok.release();
            a.ngk.release();
            a.ngok.release();
        }
        Ok(())
    }
}
unsafe fn blob_write(sw: &mut CStreamWriter, b: &SiftBlobC) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    if b.head.len > 0 {
        unsafe { sift_r3_sw_write(sw, crate::guard::opt_slice(b.head.data.cast(), b.head.len as usize)) }?;
    }
    if !b.file.is_null() {
        let st = unsafe { sift_host_buffile_seek(b.file, 0, 0, SEEK_SET, &mut eb) };
        if st != sift_abi::SiftStatus::Ok {
            return Err(corrupt_err("sift: could not rewind a spool file"));
        }
        let mut buf = vec![0u8; BLOB_COPY];
        let mut left = b.flen;
        while left > 0 {
            let n = (left as usize).min(BLOB_COPY);
            unsafe { sift_pg_base::c::buffile_read_exact(b.file, buf.as_mut_ptr(), n) }?;
            unsafe { sift_r3_sw_write(sw, &buf[..n]) }?;
            left -= n as u64;
        }
    }
    if b.tail.len > 0 {
        unsafe { sift_r3_sw_write(sw, crate::guard::opt_slice(b.tail.data.cast(), b.tail.len as usize)) }?;
    }
    Ok(())
}
pub(crate) fn segw_write_points(w: &mut ColSegWriter, sec: &SiftSectionRefC) -> Result<(), SiftError> {
    unsafe {
        if !w.anypoints && !w.anyord {
            return Ok(());
        }
        let ncols = w.schema.ncols();
        let block = sift_colw_bytes(w) - sec.off;
        let ver = if w.anyord {
            SIFT_CPOINT_VERSION_ORD
        } else if w.anytids {
            SIFT_CPOINT_VERSION
        } else {
            SIFT_CPOINT_VERSION_ROWS
        };
        let mut hdr = [SIFT_CPOINT_MAGIC, ver, 0u32, 0u32];
        let mut npacked = 0u32;
        for a in w.pt.as_slice() {
            if a.nslots > 0 {
                hdr[2] += 1;
            }
            if a.ob[0].nch > 0 {
                hdr[3] += 1;
            }
            if a.ob[1].nch > 0 {
                hdr[3] += 1;
            }
            if a.par.pbits > 0 {
                npacked += 1;
            }
        }
        let rooted = segw_rooted_ok(w);
        let mut at = if rooted {
            block
        } else {
            block
                + (size_of::<[u32; 4]>() as u64)
                + (u64::from(hdr[2] + hdr[3]) * SIFT_CPOINT_RECLEN)
                + (u64::from(npacked) * SIFT_CPOINT_PK_PAR)
        };
        let mut recs: Vec<u8> = Vec::new();
        let mut pars: Vec<u8> = Vec::new();
        for (c, a) in w.pt.as_slice().iter().enumerate() {
            if a.nslots == 0 {
                continue;
            }
            let is_elem = segw_elem_point(w, c);
            let mode = if a.tids {
                SIFT_CPOINT_MODE_TIDS
            } else if is_elem {
                SIFT_CPOINT_MODE_ZROWS
            } else {
                SIFT_CPOINT_MODE_ROWS
            } | if a.exact { SIFT_CPOINT_EXACT } else { 0 }
                | if a.par.pbits > 0 { SIFT_CPOINT_PACKED } else { 0 };
            let rec = [c as u32, a.nslots, a.n, a.nkeys, a.words, mode];
            for word in rec {
                recs.extend_from_slice(&word.to_ne_bytes());
            }
            recs.extend_from_slice(&at.to_ne_bytes());
            at += a.tab.len as u64;
        }
        for k in 0..(2 * ncols) {
            let o = &w.pt[k % ncols].ob[k / ncols];
            if o.nch == 0 {
                continue;
            }
            let blen = blob_len(&o.tab);
            let rec = [k as u32, o.nch, o.nent, o.nvals, (blen / 8) as u32, SIFT_CPOINT_MODE_ORDER];
            for word in rec {
                recs.extend_from_slice(&word.to_ne_bytes());
            }
            recs.extend_from_slice(&at.to_ne_bytes());
            at += blen;
        }
        for c in 0..ncols {
            let par = &w.pt[c].par;
            if par.pbits > 0 {
                let bytes =
                    crate::guard::opt_slice((par as *const SiftCPackParC).cast::<u8>(), SIFT_CPOINT_PK_PAR as usize);
                pars.extend_from_slice(bytes);
            }
        }
        let hdr_bytes = crate::guard::opt_slice(hdr.as_ptr().cast::<u8>(), size_of::<[u32; 4]>());
        if !rooted {
            segw_write_mirrored(w, MirrorPrio::Points, hdr_bytes)?;
            segw_write_mirrored(w, MirrorPrio::Points, &recs)?;
            segw_write_mirrored(w, MirrorPrio::Points, &pars)?;
        }
        for a in w.pt.as_slice() {
            if a.nslots > 0 && a.tab.len > 0 {
                sift_r3_sw_write(&mut *w.sw.as_ptr(), crate::guard::opt_slice(a.tab.data.cast(), a.tab.len as usize))?;
            }
        }
        for k in 0..(2 * ncols) {
            let o = &w.pt[k % ncols].ob[k / ncols];
            if o.nch > 0 {
                let tab = o.tab;
                let off = sift_colw_bytes(w);
                let head_hdr = crate::guard::opt_slice(o.tab.head.data.cast::<u8>(), SIFT_CGORD_HDR as usize);
                segw_mirror(w, MirrorPrio::Order, off, head_hdr);
                blob_write(&mut *w.sw.as_ptr(), &tab)?;
            }
        }
        if rooted {
            segw_write_mirrored(w, MirrorPrio::Points, &pars)?;
            segw_write_mirrored(w, MirrorPrio::Points, &recs)?;
            segw_write_mirrored(w, MirrorPrio::Points, hdr_bytes)?;
        }
        let mut foot = [0u8; 16];
        foot[0..8].copy_from_slice(&block.to_ne_bytes());
        foot[8..12].copy_from_slice(&SIFT_CPOINT_MAGIC.to_ne_bytes());
        foot[12..16].copy_from_slice(&ver.to_ne_bytes());
        segw_write_mirrored(w, MirrorPrio::Points, &foot)?;
        let _ = sift_r3_mcxt_current;
        Ok(())
    }
}

#[cfg(feature = "testing")]
pub use sift_pg_col::test::gucs::{
    SIFT_TEST_COL_DICT_UNPACKED, SIFT_TEST_COL_GORDER_STRINGS, SIFT_TEST_COL_GORDER_UNPACKED,
    SIFT_TEST_COL_POINT_UNPACKED, SIFT_TEST_COL_POINT_UNROOTED,
};
