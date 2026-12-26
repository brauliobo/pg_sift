//! Direct Rust implementations replacing `f1_pg_scan_ext.c` scan/filter/vet/load/group
//! state machines (`r3_c_filter_inline_text_pg_try`, `r3_c_filter_run_window_try`,
//! `r3_c_unit_group_pg_try`, `r3_c_load_memory_pg_try`, `r3_c_load_stored_pg_try`,
//! `r3_c_filter_tids_pg_try`, `r3_c_vet_pg_try`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::col::SIFT_COLS_INT;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::f1_runs::{SiftCRunC, sift_crun_entries};
use crate::ffi_guard;
use crate::flip2_f1::chunk::sift_rs_cchunk_strs;
use crate::flip2_f1::chunk_dec::{sift_rs_cchunk_decode_sel, sift_rs_cchunk_decode_u32};
use crate::flip2_f1::ctest::SiftCTestC;
use crate::flip2_f1::enc::sift_rs_cunit_encode;
use crate::flip2_f1::unit_read::sift_cunit_parse;
use crate::flip2_f1::{SiftCChunkC, SiftCZoneC, SiftColImageC};
use crate::flip3_f2_storage::codec_ffi::{sift_rs_cc_drop, sift_rs_cc_get, sift_rs_cc_open};
use crate::flip7_core_root::col_dictcache_api::{sift_cseg_lens_find, sift_cseg_lens_keep};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_palloc, sift_cpg_pfree,
    sift_cpg_shared_blks_read, sift_cpg_strinfo_init,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{sift_rs_cseg_unit_plan, sift_rs_cseg_unit_view};
use crate::r3_f1_bm_ffi::seg::sets_ffi::{sift_rs_cseg_run, sift_rs_cseg_run_bytes_read};
use crate::r3_f1_bm_ffi::seg::unitbuf::sift_cseg_unit_release;
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_zone;
use crate::r3_f1_ws_ffi::abi::SiftColSelC;
use crate::r3_f1_ws_ffi::scan::source::ops::sift_col_sel_count;
use crate::r3_f1_ws_ffi::scan::unit::seg::sift_rs_unit_chunk_sel;
use crate::r3_f1_ws_ffi::scan::{
    CS_OFF_ARENA, CS_OFF_CHUNK_UNITS, CS_OFF_CNT, CS_OFF_MCXT, CS_OFF_PLAN_COLD, CS_OFF_PLAN_WANT,
    CS_OFF_SCHEMA, CS_OFF_UNIT_SEG, CS_OFF_UNITS_LOADED, ColCursorC, ColMemC, ColUnitC,
    SIFT_COLENC_CC, SIFT_COLOP_CONTAINS, SIFT_COLOP_PREFIX, SIFT_COLOP_SUFFIX, SIFT_CT_RANGE,
    SiftColCountersFullC, bit_test,
};
use crate::shred::{
    SiftLikeNeedle, SiftLikeShape, sift_like_dict, sift_like_needle_borrow, sift_like_shape_holds,
};

const SIFT_COLZ_INLINE: u32 = 16;
const SIFT_CRUN_ORD: u8 = 1;

#[repr(C)]
pub(crate) struct SiftCLensC {
    pub(crate) nelems: u32,
    pub(crate) counts: *const u16,
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_ahead_cold: bool;
    static mut sift_col_mem_encodes: u64;
}

#[inline]
pub(crate) unsafe fn cs_ptr<T>(src: *mut c_void, off: usize) -> *mut T {
    unsafe { src.cast::<u8>().add(off).cast::<T>() }
}

/// Direct Rust replacement for `r3_c_filter_inline_text_pg_try`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn r3_c_filter_inline_text_pg_try(
    ch: *const SiftCChunkC,
    op: c_int,
    c: *const SiftColValueC,
    negate: bool,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let chr = unsafe { &*ch };
        let cr = unsafe { &*c };
        let nw = chr.n.div_ceil(64) as usize;
        let cur = unsafe { sift_cpg_mcxt_current() };
        let mut off: *mut u32 = ptr::null_mut();
        let mut bytes: *mut c_char = ptr::null_mut();
        host_try(|eb| unsafe { sift_rs_cchunk_strs(ch, cur, &mut off, &mut bytes, eb) })?;
        let mut nd = MaybeUninit::<SiftLikeNeedle>::zeroed();
        unsafe { sift_like_needle_borrow(nd.as_mut_ptr(), cr.v as *const u8, cr.len, false) };
        let nd = unsafe { nd.assume_init() };
        if op == SIFT_COLOP_CONTAINS as c_int {
            let mut matched = vec![0u64; nw.max(1)];
            unsafe {
                sift_like_dict(
                    &nd,
                    chr.n,
                    off,
                    bytes.cast::<u8>(),
                    matched.as_mut_ptr(),
                    ptr::null_mut(),
                );
            }
            for w in 0..nw {
                let m = if negate { !matched[w] } else { matched[w] };
                let nul = if chr.nulls.is_null() {
                    0
                } else {
                    unsafe { *chr.nulls.add(w) }
                };
                let ovf = if chr.ovf.is_null() {
                    0
                } else {
                    unsafe { *chr.ovf.add(w) }
                };
                unsafe { *bits.add(w) &= (m & !nul) | ovf };
            }
        } else {
            let shape = if op == SIFT_COLOP_PREFIX as c_int {
                SiftLikeShape::Prefix
            } else if op == SIFT_COLOP_SUFFIX as c_int {
                SiftLikeShape::Suffix
            } else {
                SiftLikeShape::Equal
            };
            for w in 0..nw {
                let mut m = unsafe { *bits.add(w) };
                while m != 0 {
                    let b = m.trailing_zeros();
                    m &= m - 1;
                    let r = (w as u32) * 64 + b;
                    if unsafe { bit_test(chr.ovf, r) } {
                        continue;
                    }
                    let is_nul = unsafe { bit_test(chr.nulls, r) };
                    let drop_row = if is_nul {
                        true
                    } else {
                        let o0 = unsafe { *off.add(r as usize) };
                        let o1 = unsafe { *off.add(r as usize + 1) };
                        let holds = unsafe {
                            sift_like_shape_holds(
                                shape,
                                &nd,
                                bytes.cast::<u8>().add(o0 as usize),
                                o1 - o0,
                            )
                        };
                        holds == negate
                    };
                    if drop_row {
                        unsafe { *bits.add(w) &= !(1u64 << b) };
                    }
                }
            }
        }
        unsafe {
            sift_cpg_pfree(off.cast());
            sift_cpg_pfree(bytes.cast());
        }
        Ok(())
    })
}

struct RunProbe<'a> {
    c: &'a SiftCChunkC,
    cc: *mut c_void,
    ents: *const u8,
    width: u32,
    nvals: u32,
}

impl RunProbe<'_> {
    fn key(&self, pos: u32) -> Result<i64, SiftError> {
        let mut ord = pos;
        if !self.ents.is_null() {
            ord = 0;
            for b in 0..self.width {
                let byte = unsafe {
                    *self
                        .ents
                        .add((pos as usize) * (self.width as usize) + b as usize)
                };
                ord |= u32::from(byte) << (8 * b);
            }
            if ord >= self.c.n {
                return Err(SiftError::CorruptIndex {
                    msg: "The sorted run holds a row past the end of its unit.".into(),
                    detail: String::new(),
                });
            }
        }
        let mut k = 0i64;
        if !self.cc.is_null() {
            host_try(|eb| unsafe { sift_rs_cc_get(self.cc, ord, &mut k, eb) })?;
            return Ok(k);
        }
        host_try(|eb| unsafe { sift_rs_cchunk_decode_sel(self.c, &ord, 1, &mut k, eb) })?;
        Ok(k)
    }

    fn bound(&self, mut lo: u32, key: i64, upper: bool) -> Result<u32, SiftError> {
        let mut hi = self.nvals;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mk = self.key(mid)?;
            if if upper { mk <= key } else { mk < key } {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }
}

/// Direct Rust replacement for `r3_c_filter_run_window_try`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn r3_c_filter_run_window_try(
    cu: *mut ColUnitC,
    col: c_int,
    t: *const SiftCTestC,
    c: *const SiftCChunkC,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { *out = false };
        let (cur, tr, cr) = unsafe { (&mut *cu, &*t, &*c) };
        if cur.seg.is_null()
            || tr.kind != SIFT_CT_RANGE
            || !cr.ovf.is_null()
            || cr.n < 1024
            || unsafe { sift_col_sel_count(sel) } < 64
        {
            return Ok(());
        }
        let schema = unsafe { *cs_ptr::<*const SiftColSchema>(cur.src, CS_OFF_SCHEMA) };
        if unsafe { (*(*schema).cols.add(col as usize)).store } != SIFT_COLS_INT {
            return Ok(());
        }
        let mut z = SiftCZoneC::default();
        host_try(|eb| unsafe { sift_rs_cseg_zone(cur.seg.cast(), col, cur.u, &mut z, eb) })?;
        if (z.flags & SIFT_COLZ_INLINE) == 0
            && z.max > z.min
            && ((tr.hi.min(z.max) as f64) - (tr.lo.max(z.min) as f64)) * 4.0
                > (z.max as f64) - (z.min as f64)
        {
            return Ok(());
        }
        if !cur.run.known || cur.run.col != col {
            cur.run.col = col;
            cur.run.known = true;
            let mut found = false;
            host_try(|eb| unsafe {
                sift_rs_cseg_run(
                    cur.seg.cast(),
                    col,
                    cur.u,
                    cur.run.r_raw.as_mut_ptr().cast(),
                    &mut cur.run.at,
                    &mut found,
                    eb,
                )
            })?;
            cur.run.found = found;
        }
        if !cur.run.found {
            return Ok(());
        }
        let rr = unsafe { &*cur.run.r_raw.as_ptr().cast::<SiftCRunC>() };
        if rr.n != cr.n {
            return Ok(());
        }
        let mut buf: Vec<u8> = Vec::new();
        let ents = if rr.kind == SIFT_CRUN_ORD {
            buf.resize((rr.nvals as usize) * usize::from(rr.width) + 1, 0);
            host_try(|eb| unsafe {
                sift_rs_cseg_run_bytes_read(
                    cur.seg.cast(),
                    cur.run.at,
                    rr,
                    0,
                    rr.nvals,
                    buf.as_mut_ptr(),
                    eb,
                )
            })?;
            buf.as_ptr()
        } else {
            ptr::null()
        };
        let mut cc = ptr::null_mut();
        if cr.enc == SIFT_COLENC_CC {
            host_try(|eb| unsafe {
                sift_rs_cc_open(
                    cr.payload,
                    cr.paylen as usize,
                    false,
                    true,
                    cr.n,
                    &mut cc,
                    eb,
                )
            })?;
        }
        let rp = RunProbe {
            c: cr,
            cc,
            ents,
            width: u32::from(rr.width),
            nvals: rr.nvals,
        };
        let step = (|| -> Result<bool, SiftError> {
            let first = rp.bound(0, tr.lo, false)?;
            let probe_end = first + cr.n / 8;
            let last = if probe_end >= rp.nvals || rp.key(probe_end)? > tr.hi {
                rp.bound(first, tr.hi, true)?
            } else {
                rp.nvals
            };
            if last - first <= cr.n / 8 {
                let cnt = (last - first) as usize;
                let mut ords = vec![0u32; cnt.max(1)];
                let src_p = if buf.is_empty() {
                    ptr::null()
                } else {
                    unsafe { buf.as_ptr().add((first as usize) * usize::from(rr.width)) }
                };
                if !unsafe { sift_crun_entries(rr, src_p, first, last - first, ords.as_mut_ptr()) }
                {
                    return Err(SiftError::CorruptIndex {
                        msg: "The sorted run entries are not rows of their unit.".into(),
                        detail: String::new(),
                    });
                }
                let nw = unsafe { (*sel).nwords } as usize;
                let mut mask = vec![0u64; nw.max(1)];
                for &ord in &ords[..cnt] {
                    mask[(ord >> 6) as usize] |= 1u64 << (ord & 63);
                }
                for w in 0..nw {
                    unsafe { *(*sel).bits.add(w) &= mask[w] };
                }
                unsafe { (*cs_ptr::<SiftColCountersFullC>(cur.src, CS_OFF_CNT)).run_windows += 1 };
                return Ok(true);
            }
            Ok(false)
        })();
        if !cc.is_null() {
            unsafe { sift_rs_cc_drop(cc) };
        }
        unsafe { *out = step? };
        Ok(())
    })
}

/// Direct Rust replacement for `r3_c_unit_group_pg_try`.
///
/// # Safety
/// `cu` and `err` must be valid.
pub(crate) unsafe fn r3_c_unit_group_pg_try(
    cu: *mut ColUnitC,
    group: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cur = unsafe { &mut *cu };
        let g = unsafe { &mut *cur.grp.add(group as usize) };
        let arena = unsafe { *cs_ptr::<*mut HostMemCtx>(cur.src, CS_OFF_ARENA) };
        let n = cur.v.nrows;
        let kept = if !cur.seg.is_null() {
            unsafe { sift_cseg_lens_find(cur.seg, cur.u, group, arena) }.cast::<SiftCLensC>()
        } else {
            ptr::null()
        };
        let cap_counts = ((n as usize + 15) & !15) + 17;
        let cap_eoff = ((n as usize + 16) & !15) + 16;
        let mut lead_raw = ptr::null_mut();
        let mut eoff_raw = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_palloc(
                arena,
                cap_counts * size_of::<u32>(),
                true,
                &mut lead_raw,
                eb,
            )
        })?;
        host_try(|eb| unsafe {
            sift_cpg_palloc(arena, cap_eoff * size_of::<u32>(), true, &mut eoff_raw, eb)
        })?;
        let lead = lead_raw.cast::<u32>();
        g.counts = unsafe { lead.add(1) };
        g.eoff = eoff_raw.cast::<u32>();
        let mut c = MaybeUninit::<SiftCChunkC>::zeroed();
        let mut have = false;
        host_try(|eb| unsafe {
            sift_rs_unit_chunk_sel(cu, group, ptr::null(), 0, c.as_mut_ptr(), &mut have, eb)
        })?;
        let ch = unsafe { c.assume_init() };
        if !kept.is_null() && have && ch.n == n {
            let kr = unsafe { &*kept };
            let mut acc = 0u32;
            unsafe { *g.eoff = 0 };
            for i in 0..(n as usize) {
                let v = u32::from(unsafe { *kr.counts.add(i) });
                unsafe { *g.counts.add(i) = v };
                acc = acc.wrapping_add(v);
                unsafe { *g.eoff.add(i + 1) = acc };
            }
            g.nelems = kr.nelems;
            g.nulls = ch.nulls;
            g.ovf = ch.ovf;
            g.ready = true;
        } else {
            if have {
                if ch.n != n {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "The counts of group {group} hold {} values for {n} rows.",
                            ch.n
                        ),
                        detail: String::new(),
                    });
                }
                host_try(|eb| unsafe { sift_rs_cchunk_decode_u32(&ch, g.counts, eb) })?;
                g.nulls = ch.nulls;
                g.ovf = ch.ovf;
                unsafe {
                    (*cs_ptr::<SiftColCountersFullC>(cur.src, CS_OFF_CNT)).bytes_decoded +=
                        u64::from(ch.paylen);
                }
            }
            let mut total = 0u64;
            unsafe { *g.eoff = 0 };
            for i in 0..(n as usize) {
                let v = unsafe { *g.counts.add(i) };
                total += u64::from(v);
                unsafe { *g.eoff.add(i + 1) = total as u32 };
            }
            if total != u64::from(unsafe { *g.eoff.add(n as usize) }) {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "The counts of group {group} add up to more than {} elements.",
                        u32::MAX
                    ),
                    detail: String::new(),
                });
            }
            g.nelems = total as u32;
            if have && !cur.seg.is_null() {
                unsafe { sift_cseg_lens_keep(cur.seg, cur.u, group, n, g.counts, g.nelems) };
            }
            g.ready = true;
        }
        Ok(())
    })
}

/// Direct Rust replacement for `r3_c_load_stored_pg_try`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn r3_c_load_stored_pg_try(
    cu: *mut ColUnitC,
    c: *mut ColCursorC,
    u: u32,
    next_kept: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (cur, cr) = unsafe { (&mut *cu, &*c) };
        let src = cur.src;
        let seg = cr.seg.cast::<SiftColSegmentC>();
        let reads = unsafe { sift_cpg_shared_blks_read() };
        let unit_seg_p = unsafe { cs_ptr::<*mut SiftColSegmentC>(src, CS_OFF_UNIT_SEG) };
        if unsafe { !(*unit_seg_p).is_null() && *unit_seg_p != seg } {
            unsafe { sift_cseg_unit_release(*unit_seg_p) };
        }
        unsafe { *unit_seg_p = seg };
        cur.seg = seg.cast();
        cur.u = u;
        cur.sb = unsafe { (*(*seg).sbdir.add(u as usize)).id };
        let mut ok = false;
        host_try(|eb| unsafe { sift_rs_cseg_unit_view(seg, u, &mut cur.v, &mut ok, eb) })?;
        if !ok {
            return Err(SiftError::CorruptIndex {
                msg: format!("Unit {u} of segment {} does not parse.", unsafe {
                    (*seg).entry.seg_gen
                }),
                detail: String::new(),
            });
        }
        let plan_cold = unsafe { cs_ptr::<bool>(src, CS_OFF_PLAN_COLD) };
        if reads != unsafe { sift_cpg_shared_blks_read() } {
            unsafe { *plan_cold = true };
        }
        #[cfg(feature = "testing")]
        if unsafe { sift_test_ahead_cold } {
            unsafe { *plan_cold = true };
        }
        let chunk_units = unsafe { *cs_ptr::<*const u32>(src, CS_OFF_CHUNK_UNITS) };
        let units_loaded = unsafe { cs_ptr::<u32>(src, CS_OFF_UNITS_LOADED) };
        let ncols = unsafe { (*(*seg).schema).ncols.max(0) as usize };
        if unsafe { *plan_cold && !chunk_units.is_null() && *units_loaded > 0 } {
            let pw_p = unsafe { cs_ptr::<*mut bool>(src, CS_OFF_PLAN_WANT) };
            if unsafe { (*pw_p).is_null() } {
                let mcxt = unsafe { *cs_ptr::<*mut HostMemCtx>(src, CS_OFF_MCXT) };
                let mut p = ptr::null_mut();
                host_try(|eb| unsafe { sift_cpg_palloc(mcxt, ncols.max(1), false, &mut p, eb) })?;
                unsafe { *pw_p = p.cast() };
            }
            let ul = unsafe { *units_loaded };
            let pw = unsafe { *pw_p };
            for col in 0..ncols {
                unsafe { *pw.add(col) = *chunk_units.add(col) == ul };
            }
            let mut planned = 0u64;
            host_try(|eb| unsafe {
                sift_rs_cseg_unit_plan(seg, u, &cur.v, pw.cast(), next_kept, &mut planned, eb)
            })?;
            unsafe { *plan_cold = planned > 0 };
        }
        unsafe { *units_loaded += 1 };
        let arena = unsafe { *cs_ptr::<*mut HostMemCtx>(src, CS_OFF_ARENA) };
        let mut ld = ptr::null_mut();
        host_try(|eb| unsafe { sift_cpg_palloc(arena, ncols.max(1), true, &mut ld, eb) })?;
        cur.loaded = ld.cast();
        Ok(())
    })
}

/// Direct Rust replacement for `r3_c_load_memory_pg_try`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn r3_c_load_memory_pg_try(
    cu: *mut ColUnitC,
    m: *const ColMemC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (cur, mr) = unsafe { (&mut *cu, &*m) };
        let b = mr.b;
        let br = unsafe { &mut *b };
        let mut im = br.image;
        if im.is_null() {
            let old = unsafe { sift_cpg_mcxt_switch(br.mcxt) };
            let enc_res = (|| -> Result<*mut SiftColImageC, SiftError> {
                let mut buf = StringInfoDataC {
                    data: ptr::null_mut(),
                    len: 0,
                    maxlen: 0,
                    cursor: 0,
                };
                host_try(|eb| unsafe { sift_cpg_strinfo_init((&raw mut buf).cast(), eb) })?;
                let mut im_raw = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_cpg_palloc(
                        ptr::null_mut(),
                        size_of::<SiftColImageC>(),
                        false,
                        &mut im_raw,
                        eb,
                    )
                })?;
                let ncols = unsafe { (*br.schema).ncols.max(0) as usize };
                let mut zones_raw = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_cpg_palloc(
                        ptr::null_mut(),
                        ncols.max(1) * size_of::<SiftCZoneC>(),
                        false,
                        &mut zones_raw,
                        eb,
                    )
                })?;
                #[cfg(feature = "testing")]
                unsafe {
                    sift_col_mem_encodes += 1;
                }
                let mut start = 0usize;
                host_try(|eb| unsafe {
                    sift_rs_cunit_encode(
                        b,
                        ptr::null(),
                        ptr::null(),
                        ptr::null(),
                        true,
                        false,
                        ptr::null(),
                        (&raw mut buf).cast(),
                        &mut start,
                        zones_raw.cast(),
                        eb,
                    )
                })?;
                let imp = im_raw.cast::<SiftColImageC>();
                unsafe {
                    (*imp).buf = buf.data;
                    (*imp).off = start;
                    (*imp).len = (buf.len as usize).saturating_sub(start);
                    (*imp).zones = zones_raw.cast();
                }
                Ok(imp)
            })();
            unsafe { sift_cpg_mcxt_switch(old) };
            im = enc_res?;
            br.image = im;
        }
        let imr = unsafe { &*im };
        cur.mzones = imr.zones;
        if !unsafe {
            sift_cunit_parse(
                imr.buf.cast::<u8>().add(imr.off),
                imr.len as u32,
                br.schema.cast(),
                &mut cur.v,
            )
        } {
            return Err(SiftError::Invariant {
                msg: "sift_col: an in-memory unit does not parse".into(),
            });
        }
        cur.batch = b;
        cur.sb = br.sb;
        cur.memid = mr.id;
        cur.lane = mr.lane;
        cur.xstamp = mr.xstamp;
        cur.roots = mr.roots;
        cur.clean_ready = true;
        cur.clean = br.ndead == 0;
        if !cur.clean {
            let nw = cur.v.nrows.div_ceil(64) as usize;
            let alloc_nw = crate::r3_f1_ws_ffi::abi::col_nwords(cur.v.nrows as usize).max(1);
            let mut live_raw = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_cpg_palloc(
                    ptr::null_mut(),
                    alloc_nw * size_of::<u64>(),
                    true,
                    &mut live_raw,
                    eb,
                )
            })?;
            cur.live = live_raw.cast();
            let dnw = (br.deadrows / 64) as usize;
            for w in 0..nw {
                let d = if w < dnw && !br.dead.is_null() {
                    unsafe { *br.dead.add(w) }
                } else {
                    0
                };
                unsafe { *cur.live.add(w) = !d };
            }
            if (cur.v.nrows & 63) != 0 {
                unsafe { *cur.live.add(nw - 1) &= (1u64 << (cur.v.nrows & 63)) - 1 };
            }
        }
        Ok(())
    })
}
