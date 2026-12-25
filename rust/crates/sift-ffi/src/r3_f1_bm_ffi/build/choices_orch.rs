//! Rust orchestration for Format 1 index choices derivation, `sift.help`,
//! and scan-compression reporting (`build/{choices,publish}.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::fmt::Write;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::ffi_guard;
use crate::r3_f1_bm_ffi::root::choices_cube_ffi::{sift_rs_ch_kind_bit, sift_rs_ch_order_minor};
use crate::r3_f1_bm_ffi::seg::SiftColLeafStatsC;

const SIFT_CGORD_SEEK: u32 = 8;
const SIFT_CGORD_POS: u32 = 16;
const SIFT_CGORD_COMPACT: u32 = 2;
const SIFT_COL_FORMAT_ORDLAYOUT: c_int = 41;

/// C-ABI mirror of `SiftMsgRow` (`src/col/f1/build/choices_gen.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMsgRowC {
    pub id: *const c_char,
    pub kind: *const c_char,
    pub choice: *const c_char,
    pub level: *const c_char,
    pub message: *const c_char,
    pub detail: *const c_char,
    pub hint: *const c_char,
    pub decision: *const c_char,
    pub why: *const c_char,
    pub off: *const c_char,
    pub typical: *const c_char,
    pub doc: *const c_char,
}

/// C-ABI mirror of `SiftCcScanSum` (`src/col/codec/codec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCcScanSumC {
    pub n: u64,
    pub raw: f64,
    pub z: f64,
    pub l: f64,
}

/// C-ABI mirror of `SiftCcScanTerms` (`src/col/codec/codec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCcScanTermsC {
    pub zipb: f64,
    pub lipb: f64,
    pub speedup: f64,
    pub growth: f64,
    pub benefit: f64,
    pub cost: f64,
}

fn cstr(p: *const c_char) -> &'static str {
    if p.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
    }
}

fn alloc_cstr(mcxt: *mut HostMemCtx, s: &str) -> *mut c_char {
    let n = s.len();
    let dst = unsafe { host_alloc(mcxt, n + 1, 1, false) }.cast::<u8>();
    if n > 0 {
        unsafe { ptr::copy_nonoverlapping(s.as_ptr(), dst, n) };
    }
    unsafe { *dst.add(n) = 0 };
    dst.cast::<c_char>()
}

/// Looks up a `SiftMsgRow` by `id` in `rows[..nrows]`.
///
/// # Safety
/// `rows[..nrows]` and `id` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ch_find_msg_row(
    rows: *const SiftMsgRowC,
    nrows: c_int,
    id: *const c_char,
) -> *const SiftMsgRowC {
    let want = cstr(id);
    for i in 0..(nrows.max(0) as usize) {
        let r = unsafe { rows.add(i) };
        if cstr(unsafe { (*r).id }) == want {
            return r;
        }
    }
    ptr::null()
}

/// Rust implementation of `d_order_arrays` + `r3_order_minor` formatting and minor calculation.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ch_derive_order_arrays(
    mcxt: *mut HostMemCtx,
    index: *mut c_void,
    heap: *mut c_void,
    defs: *const SiftColDef,
    ncols: c_int,
    ls: *const SiftColLeafStatsC,
    al: bool,
    ga: bool,
    gl_raw: *const c_char,
    leaf_name_cb: unsafe extern "C" fn(index: *mut c_void, def: *const SiftColDef) -> *const c_char,
    chunks_cb: unsafe extern "C" fn(index: *mut c_void, col: c_int, flags: u32, any: bool) -> u64,
    group_reason_cb: unsafe extern "C" fn(
        heap: *mut c_void,
        index: *mut c_void,
        col: *const c_char,
    ) -> *const c_char,
    out_val: *mut *mut c_char,
    out_cost: *mut *mut c_char,
    out_minor: *mut c_int,
) -> bool {
    let nc = ncols.max(0) as usize;
    let mut nm = String::new();
    let (mut rows, mut bytes) = (0.0f64, 0.0f64);
    let (mut n, mut ne) = (0usize, 0usize);
    let (mut has_seek, mut has_perm, mut has_compact) = (false, false, false);
    for c in 0..nc {
        let s = unsafe { &*ls.add(c) };
        if s.gord_rows > 0.0 {
            rows += s.gord_rows;
            bytes += s.gord_bytes;
            n += 1;
        }
        if s.gord_rows > 0.0 || s.gord_ends_rows > 0.0 {
            if !nm.is_empty() {
                nm.push_str(", ");
            }
            let lname = cstr(unsafe { leaf_name_cb(index, defs.add(c)) });
            nm.push_str(lname);
            if s.gord_rows <= s.gord_grp_rows {
                if s.gord_ends_rows > 0.0 {
                    nm.push_str(" (ends only)");
                } else {
                    nm.push_str(" (second order only)");
                }
            }
            if unsafe { chunks_cb(index, c as c_int, SIFT_CGORD_SEEK | SIFT_CGORD_POS, false) } > 0
            {
                has_seek = true;
            }
        }
        if s.gord_ends_rows > 0.0 {
            ne += 1;
        }
        has_perm |= s.gord_perm > 0.0;
        has_compact |= s.gord_compact_blocks > 0.0;
    }
    if n + ne == 0 {
        return false;
    }
    let minor = sift_rs_ch_order_minor(has_seek, has_perm, has_compact, ne > 0);
    let gl = cstr(gl_raw).trim_start_matches(' ');
    if ga && !gl.is_empty() {
        let tok = gl.split([',', ';']).next().unwrap_or("");
        let reason = if heap.is_null() {
            "hint"
        } else {
            let mut cbuf = Vec::with_capacity(tok.len() + 1);
            cbuf.extend_from_slice(tok.as_bytes());
            cbuf.push(0);
            cstr(unsafe { group_reason_cb(heap, index, cbuf.as_ptr().cast::<c_char>()) })
        };
        let _ = write!(nm, " (second order by {tok}: {reason})");
    }
    let cost_p = if n > 0 {
        let cs = format!(
            "{:.1} bytes a row, {:.1} MB together",
            bytes / rows,
            bytes / (1024.0 * 1024.0)
        );
        alloc_cstr(mcxt, &cs)
    } else {
        ptr::null_mut()
    };
    let _ = al;
    unsafe {
        *out_val = alloc_cstr(mcxt, &nm);
        *out_cost = cost_p;
        *out_minor = minor;
    }
    true
}

/// Rust implementation of `d_order_layout`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ch_derive_order_layout(
    mcxt: *mut HostMemCtx,
    index: *mut c_void,
    defs: *const SiftColDef,
    ncols: c_int,
    ls: *const SiftColLeafStatsC,
    explicit_opt: bool,
    leaf_name_cb: unsafe extern "C" fn(index: *mut c_void, def: *const SiftColDef) -> *const c_char,
    chunks_cb: unsafe extern "C" fn(index: *mut c_void, col: c_int, flags: u32, any: bool) -> u64,
    out_val: *mut *mut c_char,
    out_cost: *mut *mut c_char,
    out_minor: *mut c_int,
) -> bool {
    let nc = ncols.max(0) as usize;
    let mut out = String::new();
    let mut cost = String::new();
    let mut any = false;
    for c in 0..nc {
        let s = unsafe { &*ls.add(c) };
        if s.gord_rows <= 0.0 {
            continue;
        }
        let nm = cstr(unsafe { leaf_name_cb(index, defs.add(c)) });
        if !out.is_empty() {
            out.push_str(", ");
        }
        if !cost.is_empty() {
            cost.push_str(", ");
        }
        if s.gord_compact_blocks > 0.0 {
            any = true;
            let cc = unsafe { chunks_cb(index, c as c_int, SIFT_CGORD_COMPACT, true) } as f64;
            let _ = write!(
                out,
                "{nm} compact in {:.0}% of chunks",
                100.0 * cc / s.gord_chunks
            );
        } else {
            let _ = write!(out, "{nm} exact");
        }
        let _ = write!(cost, "{nm} {:.1} bytes a row", s.gord_bytes / s.gord_rows);
    }
    if out.is_empty() || !(any || explicit_opt) {
        return false;
    }
    unsafe {
        *out_val = alloc_cstr(mcxt, &out);
        *out_cost = alloc_cstr(mcxt, &cost);
        *out_minor = if any { SIFT_COL_FORMAT_ORDLAYOUT } else { 0 };
    }
    true
}

/// Rust implementation of `d_key_overflow`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ch_derive_key_overflow(
    mcxt: *mut HostMemCtx,
    defs: *const SiftColDef,
    ncols: c_int,
    ls: *const SiftColLeafStatsC,
    out_val: *mut *mut c_char,
) -> bool {
    let nc = ncols.max(0) as usize;
    let mut nm = String::new();
    for c in 0..nc {
        let d = unsafe { &*defs.add(c) };
        if d.parent < 0 {
            continue;
        }
        let p = cstr(d.path);
        let Some(stem) = p.strip_suffix("#key") else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
        if unsafe { (*ls.add(c)).novf } > 0.0 {
            if !nm.is_empty() {
                nm.push_str(", ");
            }
            nm.push_str(stem);
        }
    }
    if nm.is_empty() {
        return false;
    }
    unsafe { *out_val = alloc_cstr(mcxt, &nm) };
    true
}

/// Rust implementation of `sift_r3_ch_help` scan and error reporting.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ch_help_run(
    rsi: *mut c_void,
    rows: *const SiftMsgRowC,
    nrows: c_int,
    all: bool,
    slug: *const c_char,
    refusal_cb: unsafe extern "C" fn(
        i: c_int,
        rslug: *mut *const c_char,
        text: *mut *const c_char,
        action: *mut *const c_char,
        limit: *mut bool,
    ) -> bool,
    put_row_cb: unsafe extern "C" fn(rsi: *mut c_void, cells: *const *const c_char, n: c_int),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let want = cstr(slug);
        let mut found = all;
        for i in 0..(nrows.max(0) as usize) {
            let r = unsafe { &*rows.add(i) };
            if !all && cstr(r.id) != want {
                continue;
            }
            let off_s = cstr(r.off);
            let off_replaced = if off_s.is_empty() {
                String::new()
            } else {
                let mut tmp = off_s.replace("%s", "<index>");
                tmp.push('\0');
                tmp
            };
            let off_ptr = if off_replaced.is_empty() {
                c"".as_ptr()
            } else {
                off_replaced.as_ptr().cast::<c_char>()
            };
            let cells = [
                r.id, r.kind, r.level, r.message, r.detail, r.hint, r.decision, r.why, off_ptr,
                r.doc,
            ];
            found = true;
            unsafe { put_row_cb(rsi, cells.as_ptr(), cells.len() as c_int) };
        }
        if !all {
            let mut i: c_int = 1;
            loop {
                let (mut rslug, mut text, mut action) = (ptr::null(), ptr::null(), ptr::null());
                let mut limit = false;
                if !unsafe { refusal_cb(i, &mut rslug, &mut text, &mut action, &mut limit) } {
                    break;
                }
                i += 1;
                if cstr(rslug) != want {
                    continue;
                }
                let why = if limit {
                    c"The query has more of something than a fixed limit of the scan.".as_ptr()
                } else {
                    c"The scan does not answer this shape of query.".as_ptr()
                };
                let cells = [
                    rslug,
                    c"refusal".as_ptr(),
                    c"".as_ptr(),
                    text,
                    c"".as_ptr(),
                    action,
                    c"".as_ptr(),
                    why,
                    c"".as_ptr(),
                    c"USAGE.md#why-a-query-kept-the-normal-plan".as_ptr(),
                ];
                found = true;
                unsafe { put_row_cb(rsi, cells.as_ptr(), cells.len() as c_int) };
            }
        }
        if !found {
            return Err(SiftError::InvalidParam {
                msg: format!("no message, choice or refusal \"{want}\""),
            });
        }
        let _ = sift_rs_ch_kind_bit;
        Ok(())
    })
}

fn scan_bytes_fmt(b: f64) -> String {
    if b >= 1e6 {
        format!("{:.1} MB", (b / 1e5).floor() / 10.0)
    } else if b >= 1e4 {
        format!("about {:.0} kB", (b / 1e4).floor() * 10.0)
    } else {
        format!("about {:.0} kB", (b / 1e3).floor())
    }
}

/// Rust implementation of `sift_colb_scan_report` formatting loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colb_scan_report_fmt(
    mcxt: *mut HostMemCtx,
    nleaves: c_int,
    nkinds: c_int,
    max_leaves: c_int,
    sums: *const SiftCcScanSumC,
    leaf_name_cb: unsafe extern "C" fn(ctx: *mut c_void, leaf: c_int) -> *const c_char,
    terms_cb: unsafe extern "C" fn(z: f64, l: f64, raw: f64, out: *mut SiftCcScanTermsC),
    ctx: *mut c_void,
    nlz4_out: *mut c_int,
    nkept_out: *mut c_int,
    detail_out: *mut *mut c_char,
) -> bool {
    let mut detail = String::new();
    let mut nlz4: c_int = 0;
    let mut nkept: c_int = 0;
    let mut dict = false;
    let mut any = false;
    let ml = max_leaves.max(0) as usize;
    let nl = (nleaves.max(0) as usize).min(ml);
    for kind in 0..(nkinds.max(0) as usize) {
        for leaf in 0..nl {
            let base = (kind * ml + leaf) * 2;
            let lz4 = unsafe { &*sums.add(base) };
            let kept = unsafe { &*sums.add(base + 1) };
            if lz4.n + kept.n == 0 {
                continue;
            }
            let z = lz4.z + kept.z;
            let l = lz4.l + kept.l;
            let raw = lz4.raw + kept.raw;
            let mut t = SiftCcScanTermsC::default();
            unsafe { terms_cb(z, l, raw, &mut t) };
            if lz4.n == 0 && (l > 0.95 * raw || t.benefit < 0.75 * t.cost) {
                continue;
            }
            if lz4.n > 0 {
                nlz4 += 1;
            } else {
                nkept += 1;
            }
            dict |= kind == 0 && lz4.n > 0;
            any = true;
            let name = cstr(unsafe { leaf_name_cb(ctx, leaf as c_int) });
            let kname = if kind == 0 {
                "dictionary"
            } else {
                "long strings"
            };
            let status = if lz4.n == 0 {
                "zstd kept".to_string()
            } else if kept.n == 0 {
                "lz4".to_string()
            } else {
                format!(
                    "lz4 in {} of {} parts, zstd in the rest",
                    lz4.n,
                    lz4.n + kept.n
                )
            };
            if !detail.is_empty() {
                detail.push('\n');
            }
            let _ = write!(
                detail,
                "{name} ({kname}): {status}; a test reads {:.1} M instructions a MB of text with zstd and {:.1} M with lz4 ({:.1} times fewer), lz4 takes {} more ({:+.0}%): benefit {:.0} against cost {:.0}.",
                t.zipb,
                t.lipb,
                t.speedup,
                scan_bytes_fmt(l - z),
                t.growth,
                t.benefit,
                t.cost
            );
        }
    }
    if !any {
        return false;
    }
    if dict {
        detail.push_str(
            "\nLZ4 blocks of dictionaries need column format minor 29, which releases before 3.6 refuse.",
        );
    }
    unsafe {
        *nlz4_out = nlz4;
        *nkept_out = nkept;
        *detail_out = alloc_cstr(mcxt, &detail);
    }
    true
}
