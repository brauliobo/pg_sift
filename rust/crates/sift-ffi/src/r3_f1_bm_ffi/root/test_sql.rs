//! `SIFT_TESTING` segment, partition, scope, and tombstone-log SQL inspection helpers
//! (replaces loops in `src/col/f1/test/{core,scope,tomblog}.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::format::{SIFT_BOUND_COMPS, SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};
use sift_abi::pg::FROZEN_XID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_col_am::range::SiftComp;
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftCZoneC;
use crate::flip7_core_root::range::{SiftBound, sift_bound_comp, sift_bound_unpack};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_cstr_to_text, sift_cpg_int4_array_datum, sift_cpg_srf_put, sift_cpg_tid_datum,
};
use crate::r3_f1_bm_ffi::root::verify_orch::SiftDirPartC;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::dict_search_ffi::{sift_rs_cseg_dict_count, sift_rs_cseg_dict_tsig};
use crate::r3_f1_bm_ffi::seg::gorder_core_ffi::{sift_rs_cseg_gorder, sift_rs_cseg_gorder_chunk};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{sift_rs_cseg_close, sift_rs_cseg_open};
use crate::r3_f1_bm_ffi::seg::verify::sift_cseg_mirror_range;
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_zone;
use crate::r3_f1_bm_ffi::track::SiftTombC;
use crate::r3_f1_ws_ffi::scan::r3_c_cseg_unit_of_block;

const SIFT_SEG_ROOTS: u16 = 0x0004;
const SIFT_SEG_SCOPE: u16 = 0x0008;
const SIFT_SEG_BYKEY: u16 = 0x0020;
const SIFT_SEG_BYTID: u16 = 0x0010;
const SIFT_SEG_KEYED: u16 = 0x0800;
const SIFT_SEG_LSTATS: u16 = 0x1000;
const SIFT_COL_FORMAT_KEYED: u8 = 17;
const SIFT_CGORD_CAP: usize = 1032;

fn cstr_datum(s: &str) -> Result<usize, SiftError> {
    let mut d = 0usize;
    host_try(|eb| unsafe {
        sift_cpg_cstr_to_text(s.as_ptr().cast::<c_char>(), s.len() as c_int, &mut d, eb)
    })?;
    Ok(d)
}

fn put_row<const N: usize>(
    rsi: *mut c_void,
    vals: [usize; N],
    nulls: [bool; N],
) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr(), eb) })
}

fn with_open_seg<F>(
    index: *mut c_void,
    e: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
    f: F,
) -> Result<(), SiftError>
where
    F: FnOnce(*mut SiftColSegmentC) -> Result<(), SiftError>,
{
    let mut seg: *mut SiftColSegmentC = ptr::null_mut();
    host_try(|eb| unsafe { sift_rs_cseg_open(index, e, mcxt, &mut seg, eb) })?;
    let res = f(seg);
    let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
    res?;
    cl
}

/// Dispatcher for immutable-segment inspection SRFs:
/// `which`: 0=segment_keys, 1=cuts, 2=mirror, 3=dict_tsig, 4=dict_count,
///          5=unit_of_block, 6=gorder, 7=scope_stamps, 8=scope_journal_stamps, 9=conn_stamps.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_seg_inspect(
    which: c_int,
    rsi: *mut c_void,
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    leaf: c_int,
    arg_i64: i64,
    s_ptr: *const c_char,
    s_len: u32,
    op_code: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut kv = if which == 6 {
            vec![0i64; SIFT_CGORD_CAP]
        } else {
            Vec::new()
        };
        let mut av = if which == 6 {
            vec![0u64; SIFT_CGORD_CAP]
        } else {
            Vec::new()
        };
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            if which == 10 {
                put_row(
                    rsi,
                    [
                        e.seg_gen as usize,
                        usize::from(e.format),
                        usize::from((e.flags & SIFT_SEG_LSTATS) != 0),
                        usize::from((e.flags & SIFT_SEG_ROOTS) != 0),
                    ],
                    [false; 4],
                )?;
                continue;
            }
            if which == 0 && (e.flags & SIFT_SEG_BYKEY) == 0 {
                continue;
            }
            with_open_seg(index, e, mcxt, |seg| {
                let sg = unsafe { &*seg };
                match which {
                    0 => {
                        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
                        for u in 0..sg.nsb {
                            let mut z: SiftCZoneC = unsafe { MaybeUninit::zeroed().assume_init() };
                            host_try(|eb| unsafe {
                                sift_rs_cseg_zone(seg, sg.cut[0], u, &mut z, eb)
                            })?;
                            if z.nvals == z.nnull {
                                continue;
                            }
                            lo = lo.min(z.min);
                            hi = hi.max(z.max);
                        }
                        put_row(
                            rsi,
                            [
                                e.seg_gen as usize,
                                sg.nsb as usize,
                                e.ndocs as usize,
                                lo as usize,
                                hi as usize,
                            ],
                            [false; 5],
                        )?;
                    }
                    1 => {
                        let mut arr = 0usize;
                        host_try(|eb| unsafe {
                            sift_cpg_int4_array_datum(sg.cut.as_ptr(), sg.ncut, &mut arr, eb)
                        })?;
                        put_row(
                            rsi,
                            [
                                e.seg_gen as usize,
                                usize::from((e.flags & SIFT_SEG_BYKEY) != 0),
                                usize::from((e.flags & SIFT_SEG_BYTID) != 0),
                                arr,
                            ],
                            [false; 4],
                        )?;
                    }
                    2 => {
                        let mut r = 0u32;
                        let (mut off, mut len, mut blk) = (0u64, 0u32, 0u32);
                        while unsafe {
                            sift_cseg_mirror_range(seg, r, &mut off, &mut len, &mut blk)
                        } {
                            put_row(
                                rsi,
                                [
                                    e.seg_gen as usize,
                                    r as usize,
                                    off as usize,
                                    len as usize,
                                    blk as usize,
                                ],
                                [false; 5],
                            )?;
                            r += 1;
                        }
                    }
                    3 => {
                        let (mut passed, mut total, mut signed_) = (0u32, 0u32, false);
                        host_try(|eb| unsafe {
                            sift_rs_cseg_dict_tsig(
                                seg,
                                leaf,
                                s_ptr,
                                s_len,
                                &mut passed,
                                &mut total,
                                &mut signed_,
                                eb,
                            )
                        })?;
                        put_row(
                            rsi,
                            [
                                e.seg_gen as usize,
                                usize::from(signed_),
                                passed as usize,
                                total as usize,
                            ],
                            [false; 4],
                        )?;
                    }
                    4 => {
                        let mut cval: SiftColValueC =
                            unsafe { MaybeUninit::zeroed().assume_init() };
                        cval.v = s_ptr as usize;
                        cval.len = s_len;
                        let (mut rows, mut counted) = (0u64, false);
                        host_try(|eb| unsafe {
                            sift_rs_cseg_dict_count(
                                seg,
                                leaf,
                                op_code,
                                &cval,
                                &mut rows,
                                &mut counted,
                                eb,
                            )
                        })?;
                        put_row(
                            rsi,
                            [e.seg_gen as usize, usize::from(counted), rows as usize],
                            [false; 3],
                        )?;
                    }
                    5 => {
                        let u = unsafe { r3_c_cseg_unit_of_block(seg.cast(), arg_i64 as u32) };
                        let keyed = (sg.entry.flags & SIFT_SEG_KEYED) != 0
                            || sg.entry.format == SIFT_COL_FORMAT_KEYED;
                        let kname = if u == u32::MAX {
                            "unknown"
                        } else if u >= sg.nsb {
                            "none"
                        } else {
                            "unit"
                        };
                        let kd = cstr_datum(kname)?;
                        put_row(
                            rsi,
                            [i, usize::from(keyed), u as usize, kd],
                            [false, false, u >= sg.nsb, false],
                        )?;
                    }
                    6 => {
                        let (mut entries, mut values, mut has) = (0u32, 0u32, false);
                        host_try(|eb| unsafe {
                            sift_rs_cseg_gorder(seg, leaf, &mut entries, &mut values, &mut has, eb)
                        })?;
                        if has {
                            let (mut c, mut base) = (0u32, 0u32);
                            while base < entries {
                                let mut m = 0u32;
                                host_try(|eb| unsafe {
                                    sift_rs_cseg_gorder_chunk(
                                        seg,
                                        leaf,
                                        c,
                                        kv.as_mut_ptr(),
                                        av.as_mut_ptr(),
                                        &mut m,
                                        eb,
                                    )
                                })?;
                                for k in 0..(m as usize) {
                                    let pos = base + (k as u32);
                                    let mut td = 0usize;
                                    host_try(|eb| unsafe {
                                        sift_cpg_tid_datum(
                                            (av[k] >> 16) as u32,
                                            (av[k] & 0xFFFF) as u16,
                                            &mut td,
                                            eb,
                                        )
                                    })?;
                                    put_row(
                                        rsi,
                                        [
                                            i,
                                            pos as usize,
                                            kv[k] as usize,
                                            td,
                                            usize::from(pos >= values),
                                        ],
                                        [false, false, pos >= values, false, false],
                                    )?;
                                }
                                base += m;
                                c += 1;
                            }
                        }
                    }
                    7 => {
                        let is_sc = (e.flags & SIFT_SEG_SCOPE) != 0;
                        let ord = if is_sc { e.pad as i32 } else { -1 };
                        let kind_d = cstr_datum(if is_sc { "scope" } else { "base" })?;
                        for s in 0..(sg.nscope.max(0) as usize) {
                            put_row(
                                rsi,
                                [
                                    e.seg_gen as usize,
                                    kind_d,
                                    ord as u32 as usize,
                                    s,
                                    sg.scope[s][0].lineage as usize,
                                    sg.scope[s][0].xmin as usize,
                                ],
                                [false; 6],
                            )?;
                        }
                    }
                    8 => {
                        let is_sc = (e.flags & SIFT_SEG_SCOPE) != 0;
                        let kind_d = cstr_datum(if is_sc { "scope" } else { "base" })?;
                        for s in 0..(sg.nscope.max(0) as usize) {
                            for j in 0..(sg.scope_journals[s].max(0) as usize) {
                                put_row(
                                    rsi,
                                    [
                                        e.seg_gen as usize,
                                        kind_d,
                                        s,
                                        j,
                                        sg.scope[s][j].lineage as usize,
                                        sg.scope[s][j].xmin as usize,
                                    ],
                                    [false; 6],
                                )?;
                            }
                        }
                    }
                    9 => {
                        let nconn = sg.nconn.max(0) as usize;
                        let nscope = sg.nscope.max(0) as usize;
                        for c in 0..(nconn + nscope) {
                            let st = if c < nconn {
                                &sg.conn[c]
                            } else {
                                &sg.scope[c - nconn][0]
                            };
                            put_row(
                                rsi,
                                [e.seg_gen as usize, c, st.lineage as usize, st.xmin as usize],
                                [false; 4],
                            )?;
                        }
                    }
                    _ => {}
                }
                Ok(())
            })?;
        }
        Ok(())
    })
}

/// Rust implementation of `sift_test_col_part_bounds` loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_part_bounds(
    rsi: *mut c_void,
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    parts: *const SiftDirPartC,
    np: c_int,
    rows_within: unsafe extern "C" fn(
        seg: *mut SiftColSegmentC,
        lo: *const SiftBound,
        hi: *const SiftBound,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nparts = np.max(0) as usize;
        for k in 0..nparts {
            let pk = unsafe { &*parts.add(k) };
            let mut lo = MaybeUninit::<SiftBound>::zeroed();
            let mut next = MaybeUninit::<SiftBound>::zeroed();
            let has_next = k + 1 < nparts;
            let lo_ok = unsafe { sift_bound_unpack(pk.lo.as_ptr(), lo.as_mut_ptr()) };
            let next_ok = !has_next
                || unsafe { sift_bound_unpack((*parts.add(k + 1)).lo.as_ptr(), next.as_mut_ptr()) };
            if !lo_ok || !next_ok {
                return Err(SiftError::Invariant {
                    msg: "sift test: the bound of a partition is no bound".into(),
                });
            }
            let lo_v = unsafe { lo.assume_init() };
            let mut from_lo = true;
            let mut below_next = true;
            for e in pk.first..(pk.first + pk.n) {
                with_open_seg(index, unsafe { segs.add(e as usize) }, mcxt, |seg| {
                    let mut ok1 = false;
                    let mut ok2 = false;
                    host_try(|eb| unsafe { rows_within(seg, &lo_v, ptr::null(), &mut ok1, eb) })?;
                    host_try(|eb| unsafe {
                        rows_within(
                            seg,
                            ptr::null(),
                            if has_next { next.as_ptr() } else { ptr::null() },
                            &mut ok2,
                            eb,
                        )
                    })?;
                    from_lo &= ok1;
                    below_next &= ok2;
                    Ok(())
                })?;
            }
            let mut text = String::new();
            for c in 0..(SIFT_BOUND_COMPS as u32) {
                let mut key = 0i64;
                let kind = unsafe { sift_bound_comp(&lo_v, c, &mut key) };
                if kind == SiftComp::None {
                    break;
                }
                if c > 0 {
                    text.push(',');
                }
                if kind == SiftComp::Null {
                    text.push_str("NULL");
                } else {
                    text.push_str(&key.to_string());
                }
            }
            let td = cstr_datum(&text)?;
            put_row(
                rsi,
                [
                    pk.first as usize,
                    pk.n as usize,
                    usize::from(lo_v.len == 0),
                    usize::from(from_lo),
                    usize::from(below_next),
                    td,
                ],
                [false; 6],
            )?;
        }
        Ok(())
    })
}

/// Pure-Rust `page_tombs` binary-search helper for `sift_test_col_unit_tombs`.
///
/// # Safety
/// `a[..na]` and `offmask[..5]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_page_tombs(
    a: *const SiftTombC,
    na: u32,
    lo: u64,
    offmask: *const u64,
    any_io: *mut u32,
    own_io: *mut u32,
) {
    if a.is_null() || na == 0 {
        return;
    }
    let slice = unsafe { core::slice::from_raw_parts(a, na as usize) };
    let mask = unsafe { core::slice::from_raw_parts(offmask, SIFT_OFFMASK_WORDS) };
    let mut l = slice.partition_point(|e| e.key < lo);
    let hi = lo | 0xFFFF;
    let mut any = unsafe { *any_io };
    let mut own = unsafe { *own_io };
    while l < slice.len() && slice[l].key <= hi {
        if slice[l].xid != FROZEN_XID {
            any += 1;
            let off = (slice[l].key & 0xFFFF) as usize;
            if off >= 1
                && off <= 64 * SIFT_OFFMASK_WORDS
                && ((mask[(off - 1) / 64] >> ((off - 1) % 64)) & 1) != 0
            {
                own += 1;
            }
        }
        l += 1;
    }
    unsafe {
        *any_io = any;
        *own_io = own;
    }
}

/// Pure-Rust sequence sort for `sift_test_col_log_entries`.
///
/// # Safety
/// `all[..n]` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_sort_tombs_by_seq(all: *mut SiftTombC, n: u32) {
    if all.is_null() || n < 2 {
        return;
    }
    let slice = unsafe { core::slice::from_raw_parts_mut(all, n as usize) };
    slice.sort_by_key(|e| e.seq);
}
