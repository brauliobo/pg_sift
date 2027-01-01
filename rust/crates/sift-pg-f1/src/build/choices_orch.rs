use crate::abi::bm::SIFT_COL_FORMAT_ORDLAYOUT;
use crate::build::pg::choices_par::{sift_cpg_ch_chunks, sift_cpg_ch_leaf_name};
use crate::consts::{SIFT_CGORD_COMPACT, SIFT_CGORD_POS, SIFT_CGORD_SEEK};
use crate::host::RefusalRow;
use crate::seg::SiftColLeafStatsC;
use crate::table::col::api::SiftColDef;
use core::ffi::{CStr, c_char, c_int};
use core::fmt::Write;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct GeneratedText(core::ptr::NonNull<c_char>);
impl GeneratedText {
    pub(crate) fn get(self) -> &'static CStr {
        // SAFETY: these fields point into the static generated message table.
        unsafe { CStr::from_ptr(self.0.as_ptr()) }
    }
}
/// C-ABI mirror of `SiftMsgRow` (`src/col/f1/build/choices_gen.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMsgRowC {
    pub id: GeneratedText,
    pub kind: GeneratedText,
    pub choice: GeneratedText,
    pub level: GeneratedText,
    pub message: GeneratedText,
    pub detail: GeneratedText,
    pub hint: GeneratedText,
    pub decision: GeneratedText,
    pub why: GeneratedText,
    pub off: GeneratedText,
    pub typical: GeneratedText,
    pub doc: GeneratedText,
}
use crate::table::col::dict_ser::SiftCcScanSumC;
use sift_f1_store::build_pg_ops_records::{SIFT_COL_SCAN_LEAVES, SIFT_SCAN_KINDS};
pub(crate) type ScanSums = [[[SiftCcScanSumC; 2]; SIFT_COL_SCAN_LEAVES as usize]; SIFT_SCAN_KINDS as usize];
pub(crate) struct OrderChoice {
    pub value: String,
    pub cost: Option<String>,
    pub minor: c_int,
}
pub(crate) fn order_arrays(
    index: &HostRel,
    heap: Option<&HostRel>,
    defs: &[SiftColDef],
    stats: &[SiftColLeafStatsC],
    group: Option<&str>,
) -> Result<Option<OrderChoice>, SiftError> {
    let mut nm = String::new();
    let (mut rows, mut bytes) = (0.0f64, 0.0f64);
    let (mut n, mut ne) = (0usize, 0usize);
    let (mut has_seek, mut has_perm, mut has_compact) = (false, false, false);
    for (c, s) in stats.iter().enumerate() {
        if s.gord_rows > 0.0 {
            rows += s.gord_rows;
            bytes += s.gord_bytes;
            n += 1;
        }
        if s.gord_rows > 0.0 || s.gord_ends_rows > 0.0 {
            if !nm.is_empty() {
                nm.push_str(", ");
            }
            let lname = sift_cpg_ch_leaf_name(index, &defs[c])?;
            let lname = lname.to_str().unwrap_or("");
            nm.push_str(lname);
            if s.gord_rows <= s.gord_grp_rows {
                if s.gord_ends_rows > 0.0 {
                    nm.push_str(" (ends only)");
                } else {
                    nm.push_str(" (second order only)");
                }
            }
            if sift_cpg_ch_chunks(index, c as i32, SIFT_CGORD_SEEK | SIFT_CGORD_POS, false)? > 0.0 {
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
        return Ok(None);
    }
    let minor = sift_f1_col::choices_logic::select_order_minor(has_seek, has_perm, has_compact, ne > 0);
    if let Some(gl) = group.map(|s| s.trim_start_matches(' ')).filter(|s| !s.is_empty()) {
        let tok = gl.split([',', ';']).next().unwrap_or("");
        let reason = if let Some(heap) = heap {
            crate::keycols::point_auto::sift_rs_col_group_reason(heap, index, tok)?
        } else {
            "hint".to_owned()
        };
        let _ = write!(nm, " (second order by {tok}: {reason})");
    }
    let cost =
        (n > 0).then(|| format!("{:.1} bytes a row, {:.1} MB together", bytes / rows, bytes / (1024.0 * 1024.0)));
    Ok(Some(OrderChoice { value: nm, cost, minor }))
}
pub(crate) fn order_layout(
    index: &HostRel,
    defs: &[SiftColDef],
    stats: &[SiftColLeafStatsC],
    explicit_opt: bool,
) -> Result<Option<OrderChoice>, SiftError> {
    let (mut out, mut cost, mut any) = (String::new(), String::new(), false);
    for (c, s) in stats.iter().enumerate() {
        if s.gord_rows <= 0.0 {
            continue;
        }
        let nm = sift_cpg_ch_leaf_name(index, &defs[c])?;
        let nm = nm.to_str().unwrap_or("");
        if !out.is_empty() {
            out.push_str(", ");
        }
        if !cost.is_empty() {
            cost.push_str(", ");
        }
        if s.gord_compact_blocks > 0.0 {
            any = true;
            let cc = sift_cpg_ch_chunks(index, c as i32, SIFT_CGORD_COMPACT, true)?;
            let _ = write!(out, "{nm} compact in {:.0}% of chunks", 100.0 * cc / s.gord_chunks);
        } else {
            let _ = write!(out, "{nm} exact");
        }
        let _ = write!(cost, "{nm} {:.1} bytes a row", s.gord_bytes / s.gord_rows);
    }
    if out.is_empty() || !(any || explicit_opt) {
        return Ok(None);
    }
    let minor = if any { SIFT_COL_FORMAT_ORDLAYOUT as i32 } else { 0 };
    Ok(Some(OrderChoice { value: out, cost: Some(cost), minor }))
}
pub(crate) unsafe fn key_overflow(defs: &[SiftColDef], stats: &[SiftColLeafStatsC]) -> Option<String> {
    unsafe {
        let mut nm = String::new();
        for (d, stat) in defs.iter().zip(stats) {
            if d.parent < 0 {
                continue;
            }
            let p = d.path().and_then(|p| p.to_str().ok()).unwrap_or("");
            let Some(stem) = p.strip_suffix("#key") else {
                continue;
            };
            if stem.is_empty() {
                continue;
            }
            if stat.novf > 0.0 {
                if !nm.is_empty() {
                    nm.push_str(", ");
                }
                nm.push_str(stem);
            }
        }
        (!nm.is_empty()).then_some(nm)
    }
}
pub(crate) fn sift_rs_ch_help_run(
    rsi: Option<PgRef<'_, sift_pg_base::sys::pg::ReturnSetInfo>>,
    rows: &[SiftMsgRowC],
    all: bool,
    slug: &str,
    refusal: fn(c_int) -> Option<RefusalRow>,
) -> Result<(), SiftError> {
    let want = slug;
    let mut found = all;
    for r in rows {
        if !all && r.id.get().to_str().unwrap_or("") != want {
            continue;
        }
        let off = std::ffi::CString::new(r.off.get().to_string_lossy().replace("%s", "<index>"))
            .map_err(|_| SiftError::invariant("invalid generated option"))?;
        let cells = [
            r.id.get(),
            r.kind.get(),
            r.level.get(),
            r.message.get(),
            r.detail.get(),
            r.hint.get(),
            r.decision.get(),
            r.why.get(),
            &off,
            r.doc.get(),
        ];
        found = true;
        crate::build::pg::choices_par::sift_cpg_ch_help_row(rsi, cells)?;
    }
    if !all {
        let mut i: c_int = 1;
        while let Some(row) = refusal(i) {
            i += 1;
            if row.slug.to_str().unwrap_or("") != want {
                continue;
            }
            let why = if row.limit {
                c"The query has more of something than a fixed limit of the scan."
            } else {
                c"The scan does not answer this shape of query."
            };
            let cells = [
                row.slug,
                c"refusal",
                c"",
                row.text,
                c"",
                row.action,
                c"",
                why,
                c"",
                c"USAGE.md#why-a-query-kept-the-normal-plan",
            ];
            found = true;
            crate::build::pg::choices_par::sift_cpg_ch_help_row(rsi, cells)?;
        }
    }
    if !found {
        return Err(SiftError::host_sqlstate(crate::abi::consts::ERRCODE_INVALID_PARAMETER_VALUE, format!("no message, choice or refusal \"{want}\"")).with_hint("SELECT id FROM sift.help() lists the messages and choices, SELECT slug FROM sift.refusal_slugs() the refusals."));
    }
    Ok(())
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
pub(crate) fn scan_report(
    nleaves: c_int,
    sums: &ScanSums,
    leaf_name: impl Fn(c_int) -> Result<String, SiftError>,
) -> Result<Option<(c_int, c_int, String)>, SiftError> {
    let mut detail = String::new();
    let (mut nlz4, mut nkept) = (0, 0);
    let mut dict = false;
    for (kind, leaves) in sums.iter().enumerate() {
        for (leaf, [lz4, kept]) in leaves.iter().take(nleaves.max(0) as usize).enumerate() {
            if lz4.n + kept.n == 0 {
                continue;
            }
            let (z, l, raw) = (lz4.z + kept.z, lz4.l + kept.l, lz4.raw + kept.raw);
            let t = sift_codec::scan_terms(z, l, raw);
            if lz4.n == 0 && (l > 0.95 * raw || t.benefit < 0.75 * t.cost) {
                continue;
            }
            if lz4.n > 0 {
                nlz4 += 1;
            } else {
                nkept += 1;
            }
            dict |= kind == 1 && lz4.n > 0;
            let name = leaf_name(leaf as i32)?;
            let kname = if kind == 1 { "dictionary" } else { "long strings" };
            let status = if lz4.n == 0 {
                "zstd kept".to_string()
            } else if kept.n == 0 {
                "lz4".to_string()
            } else {
                format!("lz4 in {} of {} parts, zstd in the rest", lz4.n, lz4.n + kept.n)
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
    if detail.is_empty() {
        return Ok(None);
    }
    if dict {
        detail.push_str("\nLZ4 blocks of dictionaries need column format minor 29, which releases before 3.6 refuse.");
    }
    Ok(Some((nlz4, nkept, detail)))
}
