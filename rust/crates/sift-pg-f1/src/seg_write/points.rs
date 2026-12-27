//! Point directories and global order arrays for Format 1 segment writer (`seg_write/points.c` cutover).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::abi::bm::{
    SIFT_BLOB_MEM, SIFT_CGORD_HDR, SIFT_CGORD_L_WHOLE, SIFT_CGORD_ROWS_FINE,
    SIFT_COL_FORMAT_PRESENCE, SIFT_CPOINT_DENSE_ROWS, SIFT_CPOINT_DENSE_SHARE, SIFT_CPOINT_EXACT,
    SIFT_CPOINT_MAGIC, SIFT_CPOINT_MODE_ORDER, SIFT_CPOINT_MODE_ROWS, SIFT_CPOINT_MODE_TIDS,
    SIFT_CPOINT_MODE_ZROWS, SIFT_CPOINT_PACKED, SIFT_CPOINT_PK_PAR, SIFT_CPOINT_RECLEN,
    SIFT_CPOINT_VERSION, SIFT_CPOINT_VERSION_ORD, SIFT_CPOINT_VERSION_ROWS, SiftSectionRefC,
    sift_r3_mcxt_current, sift_r3_mcxt_switch, sift_r3_si_init, sift_r3_sw_write, sift_sw_tell,
};
use crate::c_host::{sift_host_buffile_close, sift_host_buffile_seek};
use crate::common::corrupt_err;
use crate::core::f1_limit;
use crate::core::spool::{
    SiftEntSetC, SiftEntSrcC, sift_eset_free, sift_eset_init, sift_esrc_close, sift_esrc_open,
    sift_esrc_read, sift_rs_eset_seal,
};
use crate::seg_write::dict::segw_dict_uncached;
use crate::seg_write::{
    CDICT_CODES_PCT, CDICT_LOOKUP_MIN, ColSegWriter, MirrorPrio, OrdBlock, PointAcc, eset_add,
    segw_blob_mem, segw_elem_point, segw_gorder_grouped, segw_gorder_plain, segw_mirror,
    segw_set_rows, segw_sw_pad8, segw_write_mirrored, tid_code,
};
use crate::table::col::api::SIFT_COLT_NUMERIC;
use crate::table::col::dict_ser::sift_cdict_blocks_extra;
use crate::table::col::gorder::{
    SiftBlobC, SiftCGOrdPlainC, sift_cgord_build_grouped, sift_rs_cgord_build,
    sift_rs_cgord_build_text,
};
use crate::table::col::gorder_meta::{
    SiftCGOrdPayC, SiftCGOrdZonesC, sift_cgord_ends, sift_cgord_layout_pick, sift_cgord_leaf_text,
    sift_cgord_pay, sift_cgord_rows, sift_cgord_text_order, sift_cgord_text_ranks,
};
use crate::table::col::gorder_read::{SiftCGOrdHdrC, sift_cgord_has_seek, sift_cgord_head};
use crate::table::col::point::{SiftCPackParC, sift_cpoint_build, sift_cpoint_build_tids};
use crate::table::host_helpers::host_free;

#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_point_unpacked: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_point_unrooted: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_gorder_unpacked: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_gorder_strings: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_dict_unpacked: AtomicBool = AtomicBool::new(false);

const BLOB_COPY: usize = 65_536;
use crate::abi::consts::SEEK_SET;

#[inline]
pub(crate) fn blob_len(b: &SiftBlobC) -> u64 {
    (b.head.len as u64) + b.flen + (b.tail.len as u64)
}

pub(crate) unsafe fn blob_init(
    b: &mut SiftBlobC,
    cxt: *mut sift_abi::HostMemCtx,
    mem: usize,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *b = core::mem::zeroed();
        b.cxt = cxt;
        b.mem = mem.min(SIFT_BLOB_MEM);
        sift_r3_si_init(cxt, &mut b.head)?;
        sift_r3_si_init(cxt, &mut b.tail)?;
        Ok(())
    }
}

pub(crate) fn blob_free(b: &mut SiftBlobC) {
    // SAFETY: closes optional BufFile and frees PG-allocated StringInfo buffers.
    unsafe {
        if !b.file.is_null() {
            sift_host_buffile_close(b.file);
        }
        host_free(b.head.data);
        host_free(b.tail.data);
        *b = core::mem::zeroed();
    }
}

pub(crate) unsafe fn eset_seal(s: &mut SiftEntSetC, map: *const i64) {
    // SAFETY: switches into `s.cxt`, seals the set, restores previous context.
    unsafe {
        let old = sift_r3_mcxt_switch(s.cxt);
        sift_rs_eset_seal(s, map);
        sift_r3_mcxt_switch(old);
    }
}

pub(crate) fn segw_put8(w: &ColSegWriter, data: &[u8]) -> Result<u64, SiftError> {
    // SAFETY: pads and writes to `w.sw`.
    unsafe { segw_sw_pad8(w.sw) }?;
    // SAFETY: `w.sw` is valid.
    let off = unsafe { sift_sw_tell(w.sw) };
    unsafe { sift_r3_sw_write(w.sw, data.as_ptr().cast(), data.len()) }?;
    Ok(off)
}

pub(crate) fn segw_rooted_ok(w: &ColSegWriter) -> bool {
    #[cfg(feature = "testing")]
    if sift_test_col_point_unrooted.load(Ordering::Relaxed) {
        return false;
    }
    (w.anypoints || w.wantends || w.wantord) && w.setting >= SIFT_COL_FORMAT_PRESENCE as u8
}

fn gord_dense_ok(w: &ColSegWriter) -> bool {
    #[cfg(feature = "testing")]
    if sift_test_col_gorder_unpacked.load(Ordering::Relaxed) {
        return false;
    }
    w.setting >= SIFT_COL_FORMAT_PRESENCE as u8
        && sift_cgord_rows() == SIFT_CGORD_ROWS_FINE
        && segw_rooted_ok(w)
}

fn packed_ok() -> bool {
    #[cfg(feature = "testing")]
    {
        !sift_test_col_point_unpacked.load(Ordering::Relaxed)
    }
    #[cfg(not(feature = "testing"))]
    {
        true
    }
}

fn gord_ends_ok(w: &ColSegWriter, a: &PointAcc, c: usize) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let def = &*(*w.schema).cols.add(c);
        if !w.pagg.gorderauto
            || w.setting < SIFT_COL_FORMAT_PRESENCE as u8
            || a.n <= 2 * sift_cgord_ends()
            || sift_cgord_leaf_text(def)
        {
            return false;
        }
        #[cfg(feature = "testing")]
        {
            let choice =
                crate::table::col::gorder_meta::sift_test_col_gorder_choice.load(Ordering::Relaxed);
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
        let nc = (*w.schema).ncols as usize;
        let mut mn = vec![0i64; nsb];
        let mut mx = vec![0i64; nsb];
        let mut nv = vec![0u32; nsb];
        for u in 0..nsb {
            let z = *w.zones.add(u * nc + c);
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

fn gord_plain_whole(ob: &OrdBlock) -> bool {
    if ob.nch == 0 {
        return false;
    }
    let mut h = SiftCGOrdHdrC::default();
    // SAFETY: `ob.tab.head.data` is valid.
    let ok = unsafe { sift_cgord_head(ob.tab.head.data.cast(), blob_len(&ob.tab), &mut h) };
    ok && h.vtotal == 0 && h.quant == 0 && h.gcol < 0 && h.strbytes == 0
}

fn sets_from_arrays(
    w: &ColSegWriter,
    a: &PointAcc,
    text: bool,
    vals: &mut SiftEntSetC,
    nulls: &mut SiftEntSetC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let maxrows = segw_set_rows(w);

        sift_eset_init(vals, w.scxt, !text, maxrows);
        sift_eset_init(nulls, w.scxt, true, maxrows);
        for i in 0..(a.n as usize) {
            eset_add(vals, *a.key.add(i), tid_code(*a.tid.add(i)));
        }
        for i in 0..(a.nn as usize) {
            eset_add(nulls, 0, tid_code(*a.ntid.add(i)));
        }
    }
}

fn build_order(
    w: &mut ColSegWriter,
    slot: usize,
    c: usize,
    grouped: bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let dense = gord_dense_ok(w);
        let bmem = segw_blob_mem(w);
        let scxt = w.scxt;
        let a = &mut *w.pt.add(c);
        blob_init(&mut a.ob[slot].tab, scxt, bmem)?;

        if grouped {
            let mut nv = 0u32;
            let mut nl = 0u32;
            for i in 0..(a.n as usize) {
                if *a.gok.add(i) != 0 {
                    nv += 1;
                }
            }
            for i in 0..(a.nn as usize) {
                if *a.ngok.add(i) != 0 {
                    nl += 1;
                }
            }
            a.ob[slot].nent = nv + nl;
            a.ob[slot].nvals = nv;
            if a.ob[slot].nent > 0 {
                let pl = SiftCGOrdPlainC {
                    key: a.key,
                    tid: a.tid,
                    nvals: a.n,
                    ntid: a.ntid,
                    nnull: a.nn,
                };
                let col_type = (*(*w.schema).cols.add(c)).col_type;
                let layout = if col_type == SIFT_COLT_NUMERIC {
                    SIFT_CGORD_L_WHOLE
                } else {
                    sift_cgord_layout_pick(w.pagg.glayout[c], nv)
                };
                let use_plain = segw_gorder_plain(w, c) && gord_plain_whole(&a.ob[0]);

                sift_cgord_build_grouped(
                    a.key,
                    a.tid,
                    a.gk,
                    a.gok,
                    a.n,
                    nv,
                    a.ntid,
                    a.ngk,
                    a.ngok,
                    a.nn,
                    nl,
                    w.pagg.gorder_group - 1,
                    dense,
                    layout,
                    if use_plain { &pl } else { ptr::null() },
                    &mut a.ob[slot].tab,
                );

                let mut h = SiftCGOrdHdrC::default();
                let is_compact = sift_cgord_head(
                    a.ob[slot].tab.head.data.cast(),
                    blob_len(&a.ob[slot].tab),
                    &mut h,
                ) && h.quant != 0;
                w.anycompact |= is_compact;
            }
        } else {
            let def = &*(*w.schema).cols.add(c);
            let text = sift_cgord_leaf_text(def);
            let mut tv: SiftEntSetC = core::mem::zeroed();
            let mut tn: SiftEntSetC = core::mem::zeroed();
            let mut src: SiftEntSrcC = core::mem::zeroed();
            let (vals_ptr, nulls_ptr): (*mut SiftEntSetC, *mut SiftEntSetC) = if a.spool {
                (&mut a.vals, &mut a.nulls)
            } else {
                sets_from_arrays(w, a, text, &mut tv, &mut tn);
                (&mut tv, &mut tn)
            };
            a.ob[slot].nent = a.n + a.nn;
            a.ob[slot].nvals = a.n;
            if text {
                let dict = *w.dict.add(c);
                let order = sift_cgord_text_order(dict, w.pagg.gorder_coll[c]);
                let rank = sift_cgord_text_ranks(order, (*dict).n);
                w.anytextord = true;
                let tperm_base = w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 && !w.inexact;
                #[cfg(feature = "testing")]
                let tperm = tperm_base && !sift_test_col_gorder_strings.load(Ordering::Relaxed);
                #[cfg(not(feature = "testing"))]
                let tperm = tperm_base;
                a.tperm = tperm;

                eset_seal(&mut *vals_ptr, rank);
                eset_seal(&mut *nulls_ptr, ptr::null());
                host_free(rank);
                sift_esrc_open(&mut src, vals_ptr, nulls_ptr);
                sift_rs_cgord_build_text(
                    (&raw mut src).cast(),
                    sift_esrc_read_trampoline,
                    a.n,
                    a.nn,
                    dict,
                    w.pagg.gorder_coll[c],
                    order,
                    dense,
                    false,
                    &mut a.ob[slot].tab,
                );
                sift_esrc_close(&mut src);

                if a.tperm && segw_dict_uncached(w, c, CDICT_CODES_PCT as i32) {
                    a.tperm = false;
                }
                if a.tperm {
                    let min_lookup = f1_limit(c"dict_lookup_min", CDICT_LOOKUP_MIN) as u32;
                    let mut compact = 0usize;
                    let extra = if (*dict).n >= min_lookup {
                        let pol = if w.pol.is_null() {
                            ptr::null()
                        } else {
                            w.pol.add(c)
                        };
                        sift_cdict_blocks_extra(dict, pol, &mut compact)
                    } else {
                        0
                    };
                    let mut codes: SiftBlobC = core::mem::zeroed();
                    blob_init(&mut codes, scxt, bmem)?;

                    sift_esrc_open(&mut src, vals_ptr, nulls_ptr);
                    sift_rs_cgord_build_text(
                        (&raw mut src).cast(),
                        sift_esrc_read_trampoline,
                        a.n,
                        a.nn,
                        dict,
                        w.pagg.gorder_coll[c],
                        order,
                        dense,
                        true,
                        &mut codes,
                    );
                    sift_esrc_close(&mut src);

                    if (blob_len(&codes) + (extra as u64)) * 5 <= blob_len(&a.ob[slot].tab) * 4 {
                        blob_free(&mut a.ob[slot].tab);
                        a.ob[slot].tab = codes;
                    } else {
                        blob_free(&mut codes);
                        a.tperm = false;
                    }
                }
                host_free(order);
                w.anytextperm |= a.tperm;
            } else {
                let layout = if a.ends || def.col_type == SIFT_COLT_NUMERIC {
                    SIFT_CGORD_L_WHOLE
                } else {
                    sift_cgord_layout_pick(w.pagg.glayout[c], a.n)
                };

                eset_seal(&mut *vals_ptr, ptr::null());
                eset_seal(&mut *nulls_ptr, ptr::null());
                sift_esrc_open(&mut src, vals_ptr, nulls_ptr);
                sift_rs_cgord_build(
                    (&raw mut src).cast(),
                    sift_esrc_read_trampoline,
                    a.n,
                    a.nn,
                    dense,
                    a.ends,
                    layout,
                    &mut a.ob[slot].tab,
                );
                sift_esrc_close(&mut src);

                let mut h = SiftCGOrdHdrC::default();
                let has_hdr = sift_cgord_head(
                    a.ob[slot].tab.head.data.cast(),
                    blob_len(&a.ob[slot].tab),
                    &mut h,
                );
                if has_hdr {
                    a.ob[slot].nent = h.entries;
                    a.ob[slot].nvals = h.values;
                    w.anyends |= h.vtotal != 0;
                    w.anycompact |= h.quant != 0;
                }
            }

            sift_eset_free(vals_ptr);
            sift_eset_free(nulls_ptr);
        }

        let mut h = SiftCGOrdHdrC::default();
        let has_seek = sift_cgord_head(
            a.ob[slot].tab.head.data.cast(),
            blob_len(&a.ob[slot].tab),
            &mut h,
        ) && sift_cgord_has_seek(a.ob[slot].tab.head.data.cast(), &h);
        w.anyseek |= has_seek;
        let rows_per_ch = sift_cgord_rows();
        a.ob[slot].nch = a.ob[slot].nent.div_ceil(rows_per_ch);
        w.anyord |= a.ob[slot].nch > 0;
        w.anydense |= dense && a.ob[slot].nch > 0;
        Ok(())
    }
}

unsafe extern "C" fn sift_esrc_read_trampoline(
    src: *mut c_void,
    out: *mut crate::table::col::gorder::SiftEntC,
    m: u32,
) -> u32 {
    // SAFETY: `src` is a valid `*mut SiftEntSrcC` and both `SiftEntC` mirrors are identical `(i64, u64)`.
    unsafe { sift_esrc_read(src.cast(), out, m) }
}

pub(crate) fn segw_drop_spool(a: &mut PointAcc) {
    // SAFETY: frees both entry sets (safe if zeroed).
    unsafe {
        sift_eset_free(&mut a.vals);
        sift_eset_free(&mut a.nulls);
    }
}

pub(crate) fn segw_free_points(w: &mut ColSegWriter) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if w.pt.is_null() {
            return;
        }
        let ncols = (*w.schema).ncols as usize;
        for c in 0..ncols {
            let a = &mut *w.pt.add(c);

            segw_drop_spool(a);
            blob_free(&mut a.ob[0].tab);
            blob_free(&mut a.ob[1].tab);
        }
    }
}

pub(crate) fn segw_build_points(w: &mut ColSegWriter) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if w.pt.is_null() {
            return Ok(());
        }
        let mut mt = super::add::init_writer_sub_tracker(w, c"col_writer_order")?;

        let ncols = (*w.schema).ncols as usize;
        let fine = sift_cgord_rows() == SIFT_CGORD_ROWS_FINE;
        for a in sift_pg_base::guard::opt_slice(w.pt, ncols) {
            w.wantord |= a.ord && !a.bad && (a.n + a.nn) > 0 && fine;
        }
        for c in 0..ncols {
            let a = &*w.pt.add(c);
            let ends = a.ord
                && !a.bad
                && (a.n + a.nn) > 0
                && segw_gorder_plain(w, c)
                && gord_ends_ok(w, a, c);
            (*w.pt.add(c)).ends = ends;
            w.wantends |= ends;
        }
        for c in 0..ncols {
            let (has_ord, do_plain, do_grouped) = {
                let a = &*w.pt.add(c);
                (
                    a.ord && !a.bad && (a.n + a.nn) > 0,
                    segw_gorder_plain(w, c),
                    segw_gorder_grouped(w, c),
                )
            };
            if has_ord {
                if do_plain {
                    build_order(w, 0, c, false)?;
                }
                if do_grouped {
                    let slot = usize::from(do_plain);
                    build_order(w, slot, c, true)?;
                }
                w.anydual |= (*w.pt.add(c)).ob[1].nch > 0;
                crate::leaf::segment_callbacks::mem_assert_within(&mut mt)?;
            }

            let a = &mut *w.pt.add(c);
            if a.want && !a.bad && a.n > 0 {
                sift_r3_si_init(w.pcxt, &mut a.tab)?;
                a.exact = w.setting >= SIFT_COL_FORMAT_PRESENCE as u8;
                let use_packed = a.exact && packed_ok();
                if a.tids {
                    sift_cpoint_build_tids(
                        a.key,
                        a.tid,
                        a.n,
                        a.exact,
                        use_packed,
                        &mut a.par,
                        (&raw mut a.tab).cast(),
                        &mut a.nslots,
                        &mut a.nkeys,
                        &mut a.words,
                    );

                    w.anytids = true;
                } else {
                    let is_elem = segw_elem_point(w, c);
                    let dense = if is_elem {
                        SIFT_CPOINT_DENSE_ROWS.max((w.rows as u32) / SIFT_CPOINT_DENSE_SHARE)
                    } else {
                        0
                    };

                    sift_cpoint_build(
                        a.key,
                        a.row,
                        a.n,
                        dense,
                        a.exact,
                        use_packed,
                        &mut a.par,
                        (&raw mut a.tab).cast(),
                        &mut a.nslots,
                        &mut a.nkeys,
                        &mut a.words,
                        &mut a.n,
                    );

                    w.anytids |= a.nslots > 0 && is_elem;
                }
                w.anypoints |= a.nslots > 0;
                w.anypacked |= a.par.pbits > 0;
            }
            {
                if !a.key.is_null() {
                    host_free(a.key);
                    host_free(a.row);
                    host_free(a.tid);
                    a.key = ptr::null_mut();
                    a.row = ptr::null_mut();
                    a.tid = ptr::null_mut();
                }
                unsafe fn free_null<T>(p: &mut *mut T) {
                    if !p.is_null() {
                        // SAFETY: frees non-null host allocation owned by writer.
                        unsafe { host_free(*p) };
                        *p = ptr::null_mut();
                    }
                }
                free_null(&mut a.ntid);
                free_null(&mut a.gk);
                free_null(&mut a.gok);
                free_null(&mut a.ngk);
                free_null(&mut a.ngok);
            }
        }
        Ok(())
    }
}

unsafe fn blob_write(sw: *mut c_void, b: &SiftBlobC) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    if b.head.len > 0 {
        unsafe { sift_r3_sw_write(sw, b.head.data.cast(), b.head.len as usize) }?;
    }
    if !b.file.is_null() {
        // SAFETY: rewinds spool file.
        let st = unsafe { sift_host_buffile_seek(b.file, 0, 0, SEEK_SET, &mut eb) };
        if st != sift_abi::SiftStatus::Ok {
            return Err(corrupt_err("sift: could not rewind a spool file"));
        }
        let mut buf = vec![0u8; BLOB_COPY];
        let mut left = b.flen;
        while left > 0 {
            let n = (left as usize).min(BLOB_COPY);
            unsafe { sift_pg_base::c_host::buffile_read_exact(b.file, buf.as_mut_ptr(), n) }?;
            unsafe { sift_r3_sw_write(sw, buf.as_ptr().cast(), n) }?;
            left -= n as u64;
        }
    }
    if b.tail.len > 0 {
        unsafe { sift_r3_sw_write(sw, b.tail.data.cast(), b.tail.len as usize) }?;
    }
    Ok(())
}

pub(crate) fn segw_write_points(
    w: &mut ColSegWriter,
    sec: &SiftSectionRefC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !w.anypoints && !w.anyord {
            return Ok(());
        }
        let ncols = (*w.schema).ncols as usize;
        let block = sift_sw_tell(w.sw) - sec.off;
        let ver = if w.anyord {
            SIFT_CPOINT_VERSION_ORD
        } else if w.anytids {
            SIFT_CPOINT_VERSION
        } else {
            SIFT_CPOINT_VERSION_ROWS
        };
        let mut hdr = [SIFT_CPOINT_MAGIC, ver, 0u32, 0u32];
        let mut npacked = 0u32;
        for a in sift_pg_base::guard::opt_slice(w.pt, ncols) {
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
        for (c, a) in sift_pg_base::guard::opt_slice(w.pt, ncols)
            .iter()
            .enumerate()
        {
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
                | if a.par.pbits > 0 {
                    SIFT_CPOINT_PACKED
                } else {
                    0
                };
            let rec = [c as u32, a.nslots, a.n, a.nkeys, a.words, mode];
            for word in rec {
                recs.extend_from_slice(&word.to_ne_bytes());
            }
            recs.extend_from_slice(&at.to_ne_bytes());
            at += a.tab.len as u64;
        }
        for k in 0..(2 * ncols) {
            let o = &(*w.pt.add(k % ncols)).ob[k / ncols];
            if o.nch == 0 {
                continue;
            }
            let blen = blob_len(&o.tab);
            let rec = [
                k as u32,
                o.nch,
                o.nent,
                o.nvals,
                (blen / 8) as u32,
                SIFT_CPOINT_MODE_ORDER,
            ];
            for word in rec {
                recs.extend_from_slice(&word.to_ne_bytes());
            }
            recs.extend_from_slice(&at.to_ne_bytes());
            at += blen;
        }
        for c in 0..ncols {
            let par = &(*w.pt.add(c)).par;
            if par.pbits > 0 {
                let bytes = core::slice::from_raw_parts(
                    (par as *const SiftCPackParC).cast::<u8>(),
                    SIFT_CPOINT_PK_PAR as usize,
                );
                pars.extend_from_slice(bytes);
            }
        }
        let hdr_bytes =
            core::slice::from_raw_parts(hdr.as_ptr().cast::<u8>(), size_of::<[u32; 4]>());
        if !rooted {
            segw_write_mirrored(w, MirrorPrio::Points, hdr_bytes)?;
            segw_write_mirrored(w, MirrorPrio::Points, &recs)?;
            segw_write_mirrored(w, MirrorPrio::Points, &pars)?;
        }
        for a in sift_pg_base::guard::opt_slice(w.pt, ncols) {
            if a.nslots > 0 && a.tab.len > 0 {
                sift_r3_sw_write(w.sw, a.tab.data.cast(), a.tab.len as usize)?;
            }
        }
        for k in 0..(2 * ncols) {
            let o = &(*w.pt.add(k % ncols)).ob[k / ncols];
            if o.nch > 0 {
                let off = sift_sw_tell(w.sw);
                let head_hdr = core::slice::from_raw_parts(
                    o.tab.head.data.cast::<u8>(),
                    SIFT_CGORD_HDR as usize,
                );

                segw_mirror(w, MirrorPrio::Order, off, head_hdr);
                blob_write(w.sw, &o.tab)?;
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
