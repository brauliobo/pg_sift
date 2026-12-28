use crate::abi::bm::SIFT_COL_FORMAT_ORDLAYOUT;
use crate::consts::{SIFT_CGORD_COMPACT, SIFT_CGORD_POS, SIFT_CGORD_SEEK};
use crate::root::choices_cube_exports::sift_rs_ch_kind_bit;
use crate::seg::SiftColLeafStatsC;
use crate::table::col::api::SiftColDef;
use crate::table::host_helpers::host_alloc;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::fmt::Write;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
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
pub use crate::table::col::dict_ser::SiftCcScanSumC;
/// C-ABI mirror of `SiftCcScanTerms` (`src/col/hll.h`).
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
    unsafe {
        let n = s.len();
        let dst = (host_alloc(mcxt, n + 1, 1, false)).cast::<u8>();
        if n > 0 {
            ptr::copy_nonoverlapping(s.as_ptr(), dst, n);
        }
        *dst.add(n) = 0;
        dst.cast::<c_char>()
    }
}
pub(crate) unsafe fn sift_rs_ch_find_msg_row(
    rows: *const SiftMsgRowC,
    nrows: c_int,
    id: *const c_char,
) -> *const SiftMsgRowC {
    unsafe {
        let want = cstr(id);
        for i in 0..(nrows.max(0) as usize) {
            let r = rows.add(i);
            if cstr((*r).id) == want {
                return r;
            }
        }
        ptr::null()
    }
}
pub(crate) struct SiftRsChDeriveOrderArraysArgs<'a0, 'a1, 'a2> {
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) index: *mut HostRel,
    pub(crate) heap: *mut HostRel,
    pub(crate) defs: *const SiftColDef,
    pub(crate) ncols: c_int,
    pub(crate) ls: *const SiftColLeafStatsC,
    pub(crate) al: bool,
    pub(crate) ga: bool,
    pub(crate) gl_raw: *const c_char,
    pub(crate) leaf_name_cb:
        unsafe fn(index: *mut HostRel, def: *const SiftColDef) -> *const c_char,
    pub(crate) chunks_cb: unsafe fn(index: *mut HostRel, col: c_int, flags: u32, any: bool) -> u64,
    pub(crate) group_reason_cb:
        unsafe fn(heap: *mut HostRel, index: *mut HostRel, col: *const c_char) -> *const c_char,
    pub(crate) out_val: &'a0 mut *mut c_char,
    pub(crate) out_cost: &'a1 mut *mut c_char,
    pub(crate) out_minor: &'a2 mut c_int,
}
pub(crate) unsafe fn sift_rs_ch_derive_order_arrays(
    SiftRsChDeriveOrderArraysArgs {
        mcxt,
        index,
        heap,
        defs,
        ncols,
        ls,
        al,
        ga,
        gl_raw,
        leaf_name_cb,
        chunks_cb,
        group_reason_cb,
        out_val,
        out_cost,
        out_minor,
    }: SiftRsChDeriveOrderArraysArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let nc = ncols.max(0) as usize;
        let mut nm = String::new();
        let (mut rows, mut bytes) = (0.0f64, 0.0f64);
        let (mut n, mut ne) = (0usize, 0usize);
        let (mut has_seek, mut has_perm, mut has_compact) = (false, false, false);
        for (c, s) in opt_slice(ls, nc).iter().enumerate() {
            if s.gord_rows > 0.0 {
                rows += s.gord_rows;
                bytes += s.gord_bytes;
                n += 1;
            }
            if s.gord_rows > 0.0 || s.gord_ends_rows > 0.0 {
                if !nm.is_empty() {
                    nm.push_str(", ");
                }
                let lname = cstr(leaf_name_cb(index, defs.add(c)));
                nm.push_str(lname);
                if s.gord_rows <= s.gord_grp_rows {
                    if s.gord_ends_rows > 0.0 {
                        nm.push_str(" (ends only)");
                    } else {
                        nm.push_str(" (second order only)");
                    }
                }
                if chunks_cb(index, c as i32, SIFT_CGORD_SEEK | SIFT_CGORD_POS, false) > 0 {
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
        let minor =
            sift_f1_col::choices_logic::select_order_minor(has_seek, has_perm, has_compact, ne > 0);
        let gl = cstr(gl_raw).trim_start_matches(' ');
        if ga && !gl.is_empty() {
            let tok = gl.split([',', ';']).next().unwrap_or("");
            let reason = if heap.is_null() {
                "hint"
            } else {
                let mut cbuf = Vec::with_capacity(tok.len() + 1);
                cbuf.extend_from_slice(tok.as_bytes());
                cbuf.push(0);
                cstr(group_reason_cb(heap, index, cbuf.as_ptr().cast::<c_char>()))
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
        *out_val = alloc_cstr(mcxt, &nm);
        *out_cost = cost_p;
        *out_minor = minor;
        true
    }
}
pub(crate) struct SiftRsChDeriveOrderLayoutArgs<'a0, 'a1, 'a2> {
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) index: *mut HostRel,
    pub(crate) defs: *const SiftColDef,
    pub(crate) ncols: c_int,
    pub(crate) ls: *const SiftColLeafStatsC,
    pub(crate) explicit_opt: bool,
    pub(crate) leaf_name_cb:
        unsafe fn(index: *mut HostRel, def: *const SiftColDef) -> *const c_char,
    pub(crate) chunks_cb: unsafe fn(index: *mut HostRel, col: c_int, flags: u32, any: bool) -> u64,
    pub(crate) out_val: &'a0 mut *mut c_char,
    pub(crate) out_cost: &'a1 mut *mut c_char,
    pub(crate) out_minor: &'a2 mut c_int,
}
pub(crate) unsafe fn sift_rs_ch_derive_order_layout(
    SiftRsChDeriveOrderLayoutArgs {
        mcxt,
        index,
        defs,
        ncols,
        ls,
        explicit_opt,
        leaf_name_cb,
        chunks_cb,
        out_val,
        out_cost,
        out_minor,
    }: SiftRsChDeriveOrderLayoutArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let nc = ncols.max(0) as usize;
        let (mut out, mut cost, mut any) = (String::new(), String::new(), false);
        for (c, s) in opt_slice(ls, nc).iter().enumerate() {
            if s.gord_rows <= 0.0 {
                continue;
            }
            let nm = cstr(leaf_name_cb(index, defs.add(c)));
            if !out.is_empty() {
                out.push_str(", ");
            }
            if !cost.is_empty() {
                cost.push_str(", ");
            }
            if s.gord_compact_blocks > 0.0 {
                any = true;
                let cc = chunks_cb(index, c as i32, SIFT_CGORD_COMPACT, true) as f64;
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
        *out_val = alloc_cstr(mcxt, &out);
        *out_cost = alloc_cstr(mcxt, &cost);
        *out_minor = if any {
            SIFT_COL_FORMAT_ORDLAYOUT as i32
        } else {
            0
        };
        true
    }
}
pub(crate) unsafe fn sift_rs_ch_derive_key_overflow(
    mcxt: *mut HostMemCtx,
    defs: *const SiftColDef,
    ncols: c_int,
    ls: *const SiftColLeafStatsC,
    out_val: &mut *mut c_char,
) -> bool {
    unsafe {
        let nc = ncols.max(0) as usize;
        let mut nm = String::new();
        for (c, d) in opt_slice(defs, nc).iter().enumerate() {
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
            if (*ls.add(c)).novf > 0.0 {
                if !nm.is_empty() {
                    nm.push_str(", ");
                }
                nm.push_str(stem);
            }
        }
        if nm.is_empty() {
            return false;
        }
        *out_val = alloc_cstr(mcxt, &nm);
        true
    }
}
pub(crate) unsafe fn sift_rs_ch_help_run(
    rsi: *mut sift_abi::handles::ReturnSetInfo,
    rows: *const SiftMsgRowC,
    nrows: c_int,
    all: bool,
    slug: *const c_char,
    refusal_cb: unsafe fn(
        i: c_int,
        rslug: *mut *const c_char,
        text: *mut *const c_char,
        action: *mut *const c_char,
        limit: *mut bool,
    ) -> bool,
    put_row_cb: unsafe fn(
        rsi: *mut sift_abi::handles::ReturnSetInfo,
        cells: *const *const c_char,
        n: c_int,
    ),
) -> Result<(), SiftError> {
    unsafe {
        let want = cstr(slug);
        let mut found = all;
        for r in opt_slice(rows, nrows.max(0) as usize) {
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
            put_row_cb(rsi, cells.as_ptr(), cells.len() as i32);
        }
        if !all {
            let mut i: c_int = 1;
            loop {
                let (mut rslug, mut text, mut action) = (ptr::null(), ptr::null(), ptr::null());
                let mut limit = false;
                if !(refusal_cb(i, &mut rslug, &mut text, &mut action, &mut limit)) {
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
                put_row_cb(rsi, cells.as_ptr(), cells.len() as i32);
            }
        }
        if !found {
            return Err(SiftError::new(sift_host::SiftErrorKind::HostSqlState {
            sqlstate: crate::abi::consts::ERRCODE_INVALID_PARAMETER_VALUE,
            detail: String::new(),
            hint: "SELECT id FROM sift.help() lists the messages and choices, SELECT slug FROM sift.refusal_slugs() the refusals.".into(),
            msg: format!("no message, choice or refusal \"{want}\""),
        }));
        }
        let _ = sift_rs_ch_kind_bit;
        Ok(())
    }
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
pub struct SiftRsColbScanReportFmtArgs<'a0, 'a1, 'a2> {
    pub mcxt: *mut HostMemCtx,
    pub nleaves: c_int,
    pub nkinds: c_int,
    pub max_leaves: c_int,
    pub sums: *const SiftCcScanSumC,
    pub leaf_name_cb: unsafe fn(ctx: *mut c_void, leaf: c_int) -> *const c_char,
    pub terms_cb: unsafe fn(z: f64, l: f64, raw: f64, out: *mut SiftCcScanTermsC),
    pub ctx: *mut c_void,
    pub nlz4_out: &'a0 mut c_int,
    pub nkept_out: &'a1 mut c_int,
    pub detail_out: &'a2 mut *mut c_char,
}
impl core::fmt::Debug for SiftRsColbScanReportFmtArgs<'_, '_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsColbScanReportFmtArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_colb_scan_report_fmt(
    SiftRsColbScanReportFmtArgs {
        mcxt,
        nleaves,
        nkinds,
        max_leaves,
        sums,
        leaf_name_cb,
        terms_cb,
        ctx,
        nlz4_out,
        nkept_out,
        detail_out,
    }: SiftRsColbScanReportFmtArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let mut detail = String::new();
        let mut nlz4: c_int = 0;
        let mut nkept: c_int = 0;
        let (mut dict, mut any) = (false, false);
        let ml = max_leaves.max(0) as usize;
        let nl = (nleaves.max(0) as usize).min(ml);
        for kind in 0..(nkinds.max(0) as usize) {
            for leaf in 0..nl {
                let base = (kind * ml + leaf) * 2;
                let (lz4, kept) = (&*sums.add(base), &*sums.add(base + 1));
                if lz4.n + kept.n == 0 {
                    continue;
                }
                let (z, l, raw) = (lz4.z + kept.z, lz4.l + kept.l, lz4.raw + kept.raw);
                let mut t = SiftCcScanTermsC::default();
                terms_cb(z, l, raw, &mut t);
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
                let name = cstr(leaf_name_cb(ctx, leaf as i32));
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
        *nlz4_out = nlz4;
        *nkept_out = nkept;
        *detail_out = alloc_cstr(mcxt, &detail);
        true
    }
}
