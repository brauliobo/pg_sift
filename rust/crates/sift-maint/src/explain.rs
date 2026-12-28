//! Pure-Rust EXPLAIN text-line and refusal formatter.

pub const EXPLAIN_XI_KEEP: i32 = 1;
pub const EXPLAIN_XI_SUB: i32 = 2;
pub const EXPLAIN_XI_OPT: i32 = 4;

/// Formats one EXPLAIN text item and updates `open` state, returning the text fragment to append.
pub fn format_explain_item(
    buf_nonempty: bool,
    open: &mut bool,
    num: &str,
    unit: Option<&str>,
    words: Option<&str>,
    flags: i32,
) -> String {
    let mut out = String::new();
    if (flags & EXPLAIN_XI_SUB) != 0 && buf_nonempty {
        out.push_str(if *open { ", " } else { " (" });
        *open = true;
    } else {
        if *open {
            out.push(')');
        }
        *open = false;
        if buf_nonempty {
            out.push_str(", ");
        }
    }
    out.push_str(num);
    if let Some(u) = unit {
        out.push(' ');
        out.push_str(u);
    }
    if let Some(w) = words {
        out.push(' ');
        out.push_str(w);
    }
    out
}

#[derive(Debug)]
pub struct FormatExplainRefusalArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub has_oid: bool,
    pub cand: &'a0 str,
    pub candidate_name: Option<&'a1 str>,
    pub candidate_am: Option<&'a2 str>,
    pub cube_ordinal: i32,
    pub coverage: f64,
    pub linked_ratio: f64,
    pub scan_cost: f64,
    pub slug: &'a3 str,
    pub reason: &'a4 str,
}
/// Formats a refusal line for `EXPLAIN (SIFT)` text output.
pub fn format_explain_refusal(
    FormatExplainRefusalArgs {
        has_oid,
        cand,
        candidate_name,
        candidate_am,
        cube_ordinal,
        coverage,
        linked_ratio,
        scan_cost,
        slug,
        reason,
    }: FormatExplainRefusalArgs<'_, '_, '_, '_, '_>,
) -> String {
    if !has_oid {
        return format!("{cand} [{slug}] \u{2014} {reason}");
    }
    let mut s = String::from(cand);
    if let Some(n) = candidate_name {
        s.push(' ');
        s.push_str(n);
    }
    s.push_str(" (");
    let mut any = false;
    if let Some(am) = candidate_am {
        s.push_str("am=");
        s.push_str(am);
        any = true;
    }
    if cube_ordinal >= 0 {
        if any {
            s.push_str(", ");
        }
        s.push_str(&format!("cube={cube_ordinal}"));
        any = true;
    }
    if coverage >= 0.0 {
        if any {
            s.push_str(", ");
        }
        s.push_str(&format!("coverage={:.1}%", coverage * 100.0));
        any = true;
    }
    if linked_ratio >= 0.0 {
        if any {
            s.push_str(", ");
        }
        s.push_str(&format!("linked={:.1}%", linked_ratio * 100.0));
        any = true;
    }
    if scan_cost > 0.0 {
        if any {
            s.push_str(", ");
        }
        s.push_str(&format!("cost={scan_cost:.2}"));
    }
    s.push_str(&format!(") [{slug}] \u{2014} {reason}"));
    s
}
