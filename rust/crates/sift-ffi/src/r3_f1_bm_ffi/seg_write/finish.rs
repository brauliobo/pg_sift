//! Segment writer finalization (`sift_colw_finish`) and header-page mirror
//! assembly (`seg_write/mirror.c` + tail of `seg_write/seg_write.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{
    sift_cschema_nconn, sift_cschema_nscope, sift_cschema_serialize,
};
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::f1_gorder_meta::sift_cgord_rows;
use crate::am_table_ffi::f1_ktab::sift_ktab_finish;
use crate::am_table_ffi::host_helpers::{host_alloc, host_free};
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::f1_limit;
use crate::flip2_f1::mirror::seg_mirror_sum;
use crate::r3_f1_bm_ffi::abi::{
    BLCKSZ, DICT_BLOCKS, DICT_LOOKUP, MIRROR_MAGIC, MirrorHeaderC, MirrorRangeC, SEG_CUT_MAGIC,
    SEG_HDR_EXTENTS_OFF, SEG_STAMPS_JOURNALS_MAGIC, SEG_STAMPS_MAGIC, SIFT_CGORD_ROWS_FINE,
    SIFT_COL_FORMAT_ADDRPACK, SIFT_COL_FORMAT_CONN, SIFT_COL_FORMAT_CONTAIN, SIFT_COL_FORMAT_COUNT,
    SIFT_COL_FORMAT_DICTIDX, SIFT_COL_FORMAT_DICTPACK, SIFT_COL_FORMAT_ENDORD,
    SIFT_COL_FORMAT_EXACTSLOT, SIFT_COL_FORMAT_EXCEPT, SIFT_COL_FORMAT_FINEORD,
    SIFT_COL_FORMAT_GORDER, SIFT_COL_FORMAT_GROUPORD, SIFT_COL_FORMAT_HASH, SIFT_COL_FORMAT_HEADS,
    SIFT_COL_FORMAT_HLL, SIFT_COL_FORMAT_KEYED, SIFT_COL_FORMAT_KTAB, SIFT_COL_FORMAT_MEASLEN,
    SIFT_COL_FORMAT_ORDLAYOUT, SIFT_COL_FORMAT_PACKED, SIFT_COL_FORMAT_POINTTID,
    SIFT_COL_FORMAT_PRESENCE, SIFT_COL_FORMAT_ROOT, SIFT_COL_FORMAT_RUNL, SIFT_COL_FORMAT_RUNS,
    SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_SCOPEKEY, SIFT_COL_FORMAT_SEEKORD, SIFT_COL_FORMAT_SETS,
    SIFT_COL_FORMAT_TABFIRST, SIFT_COL_FORMAT_TEXTORD, SIFT_COL_FORMAT_TEXTPERM,
    SIFT_COL_FORMAT_TWOHOP, SIFT_PAGE_PAYLOAD, SIFT_SCOPE_MAX, SIFT_SEC_DICT, SIFT_SEC_DICTIDX,
    SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS, SIFT_SEG_BYKEY, SIFT_SEG_BYTID, SIFT_SEG_CUTREC,
    SIFT_SEG_IMMUTABLE, SIFT_SEG_KEYED, SIFT_SEG_LSTATS, SIFT_SEG_VERS, SiftColSBRefC,
    SiftConnStampC, SiftSectionRefC, SiftSegHeaderDataC, sift_r3_fill_scope_journals,
    sift_r3_fill_scope_stamp, sift_r3_fill_stamp, sift_r3_live_write, sift_r3_mcxt_current,
    sift_r3_si_init, sift_r3_sw_finish, sift_r3_sw_write, sift_r3_wt_write_seghdr, sift_sw_tell,
};
use crate::r3_f1_bm_ffi::seg_write::dict::segw_write_dicts;
use crate::r3_f1_bm_ffi::seg_write::points::{
    segw_build_points, segw_free_points, segw_put8, segw_rooted_ok,
};
use crate::r3_f1_bm_ffi::seg_write::summary::{segw_write_vers, segw_write_zones};
use crate::r3_f1_bm_ffi::seg_write::{
    CDICT_LOOKUP_MIN, ColSegWriter, MirrorPiece, MirrorPrio, segw_sw_pad8,
};
use crate::r3_f1_bm_ffi::{align8, corrupt_err, zero_si};

const LST_SHARE_DIV: i64 = 33;
const SEG_MIRROR_BYTES: i64 = 6144;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_cut_record: core::sync::atomic::AtomicI32 =
    core::sync::atomic::AtomicI32::new(0);

#[inline]
fn cut_record_enabled() -> bool {
    #[cfg(feature = "testing")]
    {
        sift_test_col_cut_record.load(core::sync::atomic::Ordering::Relaxed) == 0
    }
    #[cfg(not(feature = "testing"))]
    {
        true
    }
}

#[inline]
fn cut_flags_enabled() -> bool {
    #[cfg(feature = "testing")]
    {
        sift_test_col_cut_record.load(core::sync::atomic::Ordering::Relaxed) < 2
    }
    #[cfg(not(feature = "testing"))]
    {
        true
    }
}

pub(crate) fn segw_mirror(w: &mut ColSegWriter, prio: MirrorPrio, off: u64, data: &[u8]) {
    if f1_limit(c"mirror_bytes", SEG_MIRROR_BYTES) == 0
        || data.is_empty()
        || data.len() > SIFT_PAGE_PAYLOAD
    {
        return;
    }
    let at = w.mirror_bytes.len() as u32;
    w.mirror.push(MirrorPiece {
        off,
        len: data.len() as u32,
        at,
        prio,
    });
    w.mirror_bytes.extend_from_slice(data);
}

pub(crate) unsafe fn segw_write_mirrored(
    w: &mut ColSegWriter,
    prio: MirrorPrio,
    data: &[u8],
) -> Result<(), SiftError> {
    // SAFETY: `w.sw` is valid.
    let off = unsafe { sift_sw_tell(w.sw) };
    segw_mirror(w, prio, off, data);
    if !data.is_empty() {
        crate::guard::host_try(|eb| {
            // SAFETY: writes `data` to `w.sw`.
            unsafe { sift_r3_sw_write(w.sw, data.as_ptr().cast(), data.len(), eb) }
        })?;
    }
    Ok(())
}

fn mirror_block_size(w: &ColSegWriter, prio: MirrorPrio) -> usize {
    let mut size = size_of::<MirrorHeaderC>();
    let mut end = 0u64;
    let mut open = false;
    for p in &w.mirror {
        if p.prio > prio {
            continue;
        }
        if !open || p.off != end {
            size += size_of::<MirrorRangeC>();
        }
        open = true;
        end = p.off + u64::from(p.len);
        size += p.len as usize;
    }
    size + 8 * w.mirror.len()
}

fn segw_mirror_block(w: &ColSegWriter, nextents: u32) -> Option<Vec<u8>> {
    if w.mirror.is_empty() {
        return None;
    }
    let limit = f1_limit(c"mirror_bytes", SEG_MIRROR_BYTES).max(0) as usize;
    let max_room = SIFT_PAGE_PAYLOAD.saturating_sub(SEG_HDR_EXTENTS_OFF + (nextents as usize) * 8);
    let room = limit.min(max_room);
    let prios = [
        MirrorPrio::ZoneArr,
        MirrorPrio::Head,
        MirrorPrio::Sets,
        MirrorPrio::Pagg,
        MirrorPrio::Zones,
        MirrorPrio::Points,
        MirrorPrio::Order,
    ];
    let picked = prios
        .into_iter()
        .find(|&p| mirror_block_size(w, p) <= room)?;

    let mut nranges = 0u32;
    let mut end = 0u64;
    for p in &w.mirror {
        if p.prio <= picked {
            if nranges == 0 || p.off != end {
                nranges += 1;
            }
            end = p.off + u64::from(p.len);
        }
    }
    let mut blk = vec![0u8; mirror_block_size(w, picked) + 8];
    let mut at =
        align8(size_of::<MirrorHeaderC>() + (nranges as usize) * size_of::<MirrorRangeC>());
    let mut ranges: Vec<MirrorRangeC> = Vec::with_capacity(nranges as usize);
    end = 0;
    for p in &w.mirror {
        if p.prio > picked {
            continue;
        }
        if ranges.is_empty() || p.off != end {
            at = align8(at);
            ranges.push(MirrorRangeC {
                off: p.off,
                len: 0,
                at: at as u32,
            });
        }
        let plen = p.len as usize;
        let pat = p.at as usize;
        blk[at..at + plen].copy_from_slice(&w.mirror_bytes[pat..pat + plen]);
        if let Some(last) = ranges.last_mut() {
            last.len += p.len;
        }
        at += plen;
        end = p.off + u64::from(p.len);
    }
    let hlen = align8(at);
    // SAFETY: writes `MirrorRangeC` slice into `blk` right after `MirrorHeaderC`.
    unsafe {
        let rbytes = core::slice::from_raw_parts(
            ranges.as_ptr().cast::<u8>(),
            ranges.len() * size_of::<MirrorRangeC>(),
        );
        blk[size_of::<MirrorHeaderC>()..size_of::<MirrorHeaderC>() + rbytes.len()]
            .copy_from_slice(rbytes);
    }
    // SAFETY: `seg_mirror_sum` is a Rust FFI helper.
    let sum = unsafe {
        seg_mirror_sum(
            blk.as_ptr().add(size_of::<MirrorHeaderC>()).cast(),
            hlen - size_of::<MirrorHeaderC>(),
        )
    };
    let h = MirrorHeaderC {
        magic: MIRROR_MAGIC,
        nranges: ranges.len() as u32,
        len: hlen as u64,
        sum,
    };
    // SAFETY: writes 24-byte `MirrorHeaderC` at start of `blk`.
    unsafe {
        let hbytes = core::slice::from_raw_parts(
            (&h as *const MirrorHeaderC).cast::<u8>(),
            size_of::<MirrorHeaderC>(),
        );
        blk[0..size_of::<MirrorHeaderC>()].copy_from_slice(hbytes);
    }
    blk.truncate(hlen);
    Some(blk)
}

unsafe fn segw_scope_journals(w: &ColSegWriter, s: c_int) -> Result<c_int, SiftError> {
    if w.fill.is_null() {
        return Ok(1);
    }
    // SAFETY: `w.fill` is valid.
    if unsafe { (*w.fill).scope_journals.is_none() } {
        return Ok(1);
    }
    let mut out = 1;
    crate::guard::host_try(|eb| {
        // SAFETY: invokes `fill->scope_journals` under `SIFT_HOST_TRY`.
        unsafe { sift_r3_fill_scope_journals(w.fill, s, &mut out, eb) }
    })?;
    Ok(out)
}

unsafe fn segw_scope_multi(w: &ColSegWriter) -> Result<bool, SiftError> {
    // SAFETY: `w.schema` is valid.
    let nscope = unsafe { sift_cschema_nscope(w.schema) };
    for s in 0..nscope {
        // SAFETY: `w` is valid.
        if unsafe { segw_scope_journals(w, s) }? > 1 {
            return Ok(true);
        }
    }
    Ok(false)
}

unsafe fn segw_put_stamps(w: &ColSegWriter, schema_buf: &mut Vec<u8>) -> Result<(), SiftError> {
    // SAFETY: `w.schema` is valid.
    let nconn = unsafe { sift_cschema_nconn(w.schema) };
    // SAFETY: pointers and bounds validated by segment writer invariants.
    let nscope = unsafe { sift_cschema_nscope(w.schema) };
    // SAFETY: `w` is valid.
    let multi = unsafe { segw_scope_multi(w) }?;
    let mut total_stamps = nconn as u32;
    let mut counts = [0u32; SIFT_SCOPE_MAX];

    for i in 0..nconn {
        let mut st_val = SiftConnStampC::default();
        if !w.fill.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: invokes `fill->stamp` under `SIFT_HOST_TRY`.
                unsafe { sift_r3_fill_stamp(w.fill, i, &mut st_val, eb) }
            })?;
        }
        schema_buf.extend_from_slice(&st_val.lineage.to_ne_bytes());
        schema_buf.extend_from_slice(&st_val.xmin.to_ne_bytes());
        schema_buf.extend_from_slice(&st_val.reserved.to_ne_bytes());
    }
    for s in 0..nscope {
        // SAFETY: `w` is valid.
        let nj = unsafe { segw_scope_journals(w, s) }?;
        counts[s as usize] = nj as u32;
        total_stamps += nj as u32;
        for j in 0..nj {
            let mut st_val = SiftConnStampC::default();
            // SAFETY: pointers and bounds validated by segment writer invariants.
            if !w.fill.is_null() && unsafe { (*w.fill).scope_stamp.is_some() } {
                crate::guard::host_try(|eb| {
                    // SAFETY: invokes `fill->scope_stamp` under `SIFT_HOST_TRY`.
                    unsafe { sift_r3_fill_scope_stamp(w.fill, s, j, &mut st_val, eb) }
                })?;
            }
            schema_buf.extend_from_slice(&st_val.lineage.to_ne_bytes());
            schema_buf.extend_from_slice(&st_val.xmin.to_ne_bytes());
            schema_buf.extend_from_slice(&st_val.reserved.to_ne_bytes());
        }
    }
    if multi {
        for &cnt in counts.iter().take(nscope as usize) {
            schema_buf.extend_from_slice(&cnt.to_ne_bytes());
        }
    }
    let magic = if multi {
        SEG_STAMPS_JOURNALS_MAGIC
    } else {
        SEG_STAMPS_MAGIC
    };
    schema_buf.extend_from_slice(&total_stamps.to_ne_bytes());
    schema_buf.extend_from_slice(&magic.to_ne_bytes());
    Ok(())
}

fn segw_cut_flags(w: &ColSegWriter) -> u16 {
    if !cut_flags_enabled() {
        return SIFT_SEG_KEYED;
    }
    if w.ncut == 0 {
        return SIFT_SEG_KEYED | SIFT_SEG_BYTID;
    }
    SIFT_SEG_KEYED
        | SIFT_SEG_BYKEY
        | if cut_record_enabled() && !w.arrival {
            SIFT_SEG_CUTREC
        } else {
            0
        }
}

fn segw_put_cut(w: &ColSegWriter, schema_buf: &mut Vec<u8>) {
    for &leaf in w.cut.iter().take(w.ncut) {
        schema_buf.extend_from_slice(&(leaf as i16).to_ne_bytes());
    }
    schema_buf.extend_from_slice(&(w.ncut as u32).to_ne_bytes());
    schema_buf.extend_from_slice(&SEG_CUT_MAGIC.to_ne_bytes());
}

/// FFI entrypoint for `sift_colw_finish`.
///
/// # Safety
/// `w`, `entry`, and `err` must be valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colw_finish(
    w: *mut ColSegWriter,
    entry: *mut SiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller guarantees valid `w` and `entry`.
        let w = unsafe { &mut *w };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let entry = unsafe { &mut *entry };
        if w.nsb == 0 {
            return Err(corrupt_err("sift_col: a segment needs at least one unit"));
        }
        // SAFETY: `w.schema` is valid.
        let s = unsafe { &*w.schema };
        let ncols = s.ncols as usize;

        for (flag, fmt) in [
            (
                w.anysets,
                if w.anypres {
                    SIFT_COL_FORMAT_PRESENCE
                } else {
                    SIFT_COL_FORMAT_SETS
                },
            ),
            (w.anyrunl, SIFT_COL_FORMAT_RUNL),
            (
                w.anyruns,
                if w.anyheads {
                    SIFT_COL_FORMAT_HEADS
                } else {
                    SIFT_COL_FORMAT_RUNS
                },
            ),
            (w.anyexc, SIFT_COL_FORMAT_EXCEPT),
            (w.anyhll, SIFT_COL_FORMAT_HLL),
        ] {
            if flag {
                w.format = w.format.max(fmt);
            }
        }
        // SAFETY: builds point directories and global order arrays.
        unsafe { segw_build_points(w) }?;
        if w.anypoints {
            let fmt = if w.setting >= SIFT_COL_FORMAT_PRESENCE {
                SIFT_COL_FORMAT_EXACTSLOT
            } else if w.anytids {
                SIFT_COL_FORMAT_POINTTID
            } else {
                SIFT_COL_FORMAT_DICTIDX
            };
            w.format = w.format.max(fmt);
        }
        if w.anypacked {
            w.format = w.format.max(SIFT_COL_FORMAT_PACKED);
        }
        if segw_rooted_ok(w) {
            w.format = w.format.max(SIFT_COL_FORMAT_ROOT);
        }
        if w.anyord {
            let fmt = if sift_cgord_rows() == SIFT_CGORD_ROWS_FINE {
                SIFT_COL_FORMAT_FINEORD
            } else {
                SIFT_COL_FORMAT_GORDER
            };
            w.format = w.format.max(fmt);
        }
        if w.anydense {
            w.format = w.format.max(SIFT_COL_FORMAT_ADDRPACK);
        }
        if w.anydual {
            w.format = w.format.max(SIFT_COL_FORMAT_GROUPORD);
        }
        if w.anytextord {
            w.format = w.format.max(SIFT_COL_FORMAT_TEXTORD);
        }
        if w.anytextperm {
            w.format = w.format.max(SIFT_COL_FORMAT_TEXTPERM);
        }
        if w.anyends {
            w.format = w.format.max(SIFT_COL_FORMAT_ENDORD);
        }
        if w.anycompact {
            w.format = w.format.max(SIFT_COL_FORMAT_ORDLAYOUT);
        }
        if w.anyseek {
            w.format = w.format.max(SIFT_COL_FORMAT_SEEKORD);
        }
        if w.keyed {
            w.format = w.format.max(if w.setting >= SIFT_COL_FORMAT_PRESENCE {
                SIFT_COL_FORMAT_TABFIRST
            } else {
                SIFT_COL_FORMAT_KEYED
            });
        }
        if s.contain {
            w.format = w.format.max(SIFT_COL_FORMAT_CONTAIN);
        }
        if s.connected {
            w.format = w.format.max(SIFT_COL_FORMAT_CONN);
        }
        if s.scoped {
            // SAFETY: `w` is valid.
            let multi = unsafe { segw_scope_multi(w) }?;
            w.format = w.format.max(if multi {
                SIFT_COL_FORMAT_TWOHOP
            } else {
                SIFT_COL_FORMAT_SCOPE
            });
        }
        if s.coded {
            w.format = w.format.max(SIFT_COL_FORMAT_SCOPEKEY);
        }
        if w.anymeaslen {
            w.format = w.format.max(SIFT_COL_FORMAT_MEASLEN);
        }

        if w.setting >= SIFT_COL_FORMAT_DICTIDX && !w.inexact {
            let mut order_bytes = 0usize;
            // SAFETY: `w.sw` is valid.
            let mut seg_bytes = unsafe { sift_sw_tell(w.sw) } as usize;
            // SAFETY: allocates `w.dform` in current context.
            w.dform = unsafe { host_alloc(ptr::null_mut(), ncols.max(1), 1, true) }.cast();
            if w.pagg.lookup_pct != 0 {
                for c in 0..ncols {
                    // SAFETY: `w.dict` has `ncols` entries.
                    let dptr = unsafe { *w.dict.add(c) };
                    if !dptr.is_null() {
                        // SAFETY: `dptr` is valid.
                        let d = unsafe { &*dptr };
                        seg_bytes += d.nbytes + ((d.n as usize) + 1) * size_of::<u32>();
                    }
                }
            }
            let min_lookup = f1_limit(c"dict_lookup_min", CDICT_LOOKUP_MIN) as u32;
            for c in 0..ncols {
                // SAFETY: `w.dict` has `ncols` entries.
                let dptr = unsafe { *w.dict.add(c) };
                if dptr.is_null() || !w.pagg.lookup[c] {
                    continue;
                }
                // SAFETY: `dptr` is valid.
                let d = unsafe { &mut *dptr };
                if d.n < min_lookup {
                    continue;
                }
                let add_bytes = (d.n as usize) * size_of::<u32>();
                if w.pagg.lookup_pct != 0
                    && (order_bytes + add_bytes) * 100 > usize::from(w.pagg.lookup_pct) * seg_bytes
                {
                    continue;
                }
                order_bytes += add_bytes;
                // SAFETY: `c < ncols`.
                unsafe { *w.dform.add(c) = DICT_LOOKUP as u8 };
                w.format = w.format.max(SIFT_COL_FORMAT_DICTIDX);
                if w.setting >= SIFT_COL_FORMAT_PRESENCE {
                    d.hashed = true;
                    w.format = w.format.max(SIFT_COL_FORMAT_HASH);
                    let pack_ok = {
                        #[cfg(feature = "testing")]
                        {
                            use core::sync::atomic::Ordering;
                            !(crate::r3_f1_bm_ffi::seg_write::points::sift_test_col_dict_unpacked
                                .load(Ordering::Relaxed)
                                || crate::r3_f1_bm_ffi::seg_write::points::sift_test_col_point_unrooted
                                    .load(Ordering::Relaxed))
                        }
                        #[cfg(not(feature = "testing"))]
                        {
                            true
                        }
                    };
                    if pack_ok {
                        d.packperm = true;
                        w.format = w.format.max(SIFT_COL_FORMAT_DICTPACK);
                    }
                }
                if !w.cnt.is_null() && w.pagg.count[c] {
                    // SAFETY: `c < ncols`.
                    let cnt = unsafe { &*w.cnt.add(c) };
                    if !cnt.bad && cnt.cap >= d.n {
                        d.rows = cnt.rows;
                        w.format = w.format.max(SIFT_COL_FORMAT_COUNT);
                    }
                }
            }
            for c in 0..ncols {
                // SAFETY: `w.pt`, `w.dict`, `w.dform` have `ncols` entries.
                if !w.pt.is_null()
                    // SAFETY: pointers and bounds validated by segment writer invariants.
                    && unsafe { (*w.pt.add(c)).tperm }
                    // SAFETY: pointers and bounds validated by segment writer invariants.
                    && !unsafe { (*w.dict.add(c)).is_null() }
                    // SAFETY: pointers and bounds validated by segment writer invariants.
                    && unsafe { *w.dform.add(c) } == 0
                    // SAFETY: pointers and bounds validated by segment writer invariants.
                    && unsafe { (**w.dict.add(c)).n } >= min_lookup
                {
                    // SAFETY: pointers and bounds validated by segment writer invariants.
                    unsafe { *w.dform.add(c) = DICT_BLOCKS as u8 };
                }
            }
        }

        let mut h = SiftSegHeaderDataC::default();
        // SAFETY: `w.sw` is valid.
        h.sections[SIFT_SEC_POSTINGS] = SiftSectionRefC {
            off: 0,
            // SAFETY: pointers and bounds validated by segment writer invariants.
            len: unsafe { sift_sw_tell(w.sw) },
        };
        // SAFETY: writes DICTS + point directories + global orders.
        unsafe { segw_write_dicts(w, &mut h.sections[SIFT_SEC_DICT]) }?;

        // SAFETY: initializes `w.ktab` in current context.
        let cur = unsafe { sift_r3_mcxt_current() };
        crate::guard::host_try(|eb| {
            // SAFETY: pointers and bounds validated by segment writer invariants.
            unsafe { sift_r3_si_init(cur, &mut w.ktab, eb) }
        })?;
        if !w.kt.is_null() {
            // SAFETY: `w.sw` and `w.kt` are valid.
            let bytes = unsafe { sift_sw_tell(w.sw) } as usize;
            // SAFETY: pointers and bounds validated by segment writer invariants.
            unsafe { sift_ktab_finish(w.kt, bytes, (&mut w.ktab as *mut StringInfoDataC).cast()) };
        }
        if w.ktab.len > 0 {
            w.format = w.format.max(SIFT_COL_FORMAT_KTAB);
        }
        // SAFETY: writes ZONES + pre-aggregates.
        unsafe { segw_write_zones(w, &mut h.sections[SIFT_SEC_DICTIDX]) }?;

        let mut schema_si = zero_si();
        crate::guard::host_try(|eb| {
            // SAFETY: initializes temporary `schema_si`.
            unsafe { sift_r3_si_init(cur, &mut schema_si, eb) }
        })?;
        // SAFETY: serializes schema into `schema_si`.
        unsafe {
            sift_cschema_serialize(w.schema, (&mut schema_si as *mut StringInfoDataC).cast())
        };
        let mut schema_bytes = if schema_si.len > 0 {
            // SAFETY: `schema_si.data` has `schema_si.len` bytes.
            unsafe {
                core::slice::from_raw_parts(schema_si.data.cast::<u8>(), schema_si.len as usize)
            }
            .to_vec()
        } else {
            Vec::new()
        };
        // SAFETY: frees temporary `schema_si.data`.
        unsafe { host_free(schema_si.data.cast()) };

        // SAFETY: pads `w.sw` to 8 bytes.
        unsafe { segw_sw_pad8(w.sw) }?;
        if w.ncut > 0 && cut_record_enabled() && !w.arrival {
            segw_put_cut(w, &mut schema_bytes);
        }
        if s.connected || s.scoped {
            // SAFETY: appends connection and scope stamps.
            unsafe { segw_put_stamps(w, &mut schema_bytes) }?;
        }
        // SAFETY: writes DOCMAP section (schema, sbdir, optional vers).
        let docmap_off = unsafe { sift_sw_tell(w.sw) };
        h.sections[SIFT_SEC_DOCMAP].off = docmap_off;
        h.dictroot_off = schema_bytes.len() as u64;
        // SAFETY: pointers and bounds validated by segment writer invariants.
        unsafe { segw_write_mirrored(w, MirrorPrio::Head, &schema_bytes) }?;
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let sbdir_bytes = unsafe {
            core::slice::from_raw_parts(
                w.sbdir.cast::<u8>(),
                (w.nsb as usize) * size_of::<SiftColSBRefC>(),
            )
        };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let sbdir_off = unsafe { segw_put8(w, sbdir_bytes) }?;
        segw_mirror(w, MirrorPrio::Head, sbdir_off, sbdir_bytes);
        // SAFETY: pointers and bounds validated by segment writer invariants.
        unsafe { segw_sw_pad8(w.sw) }?;
        if w.anyver {
            // SAFETY: writes version section.
            unsafe { segw_write_vers(w) }?;
        }
        // SAFETY: pointers and bounds validated by segment writer invariants.
        h.sections[SIFT_SEC_DOCMAP].len = unsafe { sift_sw_tell(w.sw) } - docmap_off;

        let lst_div = f1_limit(c"lst_share_div", LST_SHARE_DIV).max(0) as u64;
        // SAFETY: pointers and bounds validated by segment writer invariants.
        if !w.lst.is_null() && (w.lstlen as u64) * lst_div <= unsafe { sift_sw_tell(w.sw) } {
            // SAFETY: pads and writes leaf statistics block.
            unsafe { segw_sw_pad8(w.sw) }?;
            crate::guard::host_try(|eb| {
                // SAFETY: pointers and bounds validated by segment writer invariants.
                unsafe { sift_r3_sw_write(w.sw, w.lst.cast(), w.lstlen, eb) }
            })?;
        } else {
            w.lst = ptr::null_mut();
        }

        let mut nextents = 0i32;
        let mut ext = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: finishes stream writer and gets extent list.
            unsafe { sift_r3_sw_finish(w.sw, &mut nextents, &mut ext, eb) }
        })?;

        crate::guard::host_try(|eb| {
            // SAFETY: writes all-live liveness pages.
            unsafe {
                sift_r3_live_write(
                    w.wt,
                    w.seg_gen,
                    w.sb_hi - w.sb_lo + 1,
                    w.rows,
                    &mut h.live_first,
                    &mut h.live_npages,
                    eb,
                )
            }
        })?;

        h.seg_gen = w.seg_gen;
        h.ndocs = w.rows;
        h.nterms = ncols as u64;
        h.sb_lo = w.sb_lo;
        h.sb_hi = w.sb_hi;
        h.dictroot_n = w.nsb;
        h.nextents = nextents as u32;
        let mut blocks = 1u64 + u64::from(h.live_npages);
        for i in 0..(nextents as usize) {
            // SAFETY: `ext` has `nextents` entries.
            blocks += u64::from(unsafe { (*ext.add(i)).nblocks });
        }

        let mirror = segw_mirror_block(w, nextents as u32);
        let (m_ptr, m_len) = match mirror {
            Some(ref v) => (v.as_ptr().cast::<c_void>(), v.len() as u32),
            None => (ptr::null(), 0u32),
        };
        let mut header_blk = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: writes segment header page with extents and mirror.
            unsafe {
                sift_r3_wt_write_seghdr(
                    w.wt,
                    &h,
                    ext,
                    nextents as u32,
                    m_ptr,
                    m_len,
                    &mut header_blk,
                    eb,
                )
            }
        })?;

        // SAFETY: populates output `SiftSegEntry`.
        *entry = unsafe { core::mem::zeroed() };
        entry.seg_gen = w.seg_gen;
        entry.kind = SIFT_SEG_IMMUTABLE;
        entry.format = w.format;
        entry.header_blk = header_blk;
        entry.sb_lo = w.sb_lo;
        entry.sb_hi = w.sb_hi;
        if w.anyver {
            entry.flags |= SIFT_SEG_VERS;
            entry.reserved = w.vmin;
        }
        if w.keyed {
            entry.flags |= segw_cut_flags(w);
        }
        if !w.lst.is_null() {
            entry.flags |= SIFT_SEG_LSTATS;
        }
        entry.ndocs = w.rows;
        entry.bytes = blocks * (BLCKSZ as u64);

        // SAFETY: releases point/order spools and files.
        unsafe { segw_free_points(w) };
        Ok(())
    })
}
