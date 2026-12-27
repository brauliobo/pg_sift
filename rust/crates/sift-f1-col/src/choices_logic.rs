#![forbid(unsafe_code)]

//! Pure choices/caps formatting and classification logic drained from
//! `src/col/f1/build/pg_choices.c` and `src/col/f1/rollup.c`.

/// Choice kind bit flags (`SIFT_CHOICE_*`).
pub const CHOICE_AUTO: i32 = 1;
pub const CHOICE_ADVICE: i32 = 2;
pub(crate) const CHOICE_CAP: i32 = 4;
pub(crate) const CHOICE_ACTION: i32 = 8;

/// Column format minors for global order choices (`src/col/api/format.h`).
const SIFT_COL_FORMAT_ADDRPACK: i32 = 38;
const SIFT_COL_FORMAT_ENDORD: i32 = 40;
const SIFT_COL_FORMAT_ORDLAYOUT: i32 = 41;
const SIFT_COL_FORMAT_TEXTPERM: i32 = 42;
const SIFT_COL_FORMAT_SEEKORD: i32 = 44;

/// Caps reporting threshold percentage (`CAPS_REPORT_PCT`).
const CAPS_REPORT_PCT: u64 = 10;

/// Maps a choice kind string (`"auto"`, `"advice"`, `"limit"`, else action) to its bit flag.
#[must_use]
pub fn choice_kind_bit(kind: &str) -> i32 {
    match kind {
        "auto" => CHOICE_AUTO,
        "advice" => CHOICE_ADVICE,
        "limit" => CHOICE_CAP,
        _ => CHOICE_ACTION,
    }
}

/// Strips a leading `"auto:"` and spaces; returns `None` if absent or empty.
#[must_use]
pub fn after_auto(opt: &str) -> Option<&str> {
    let rest = opt.strip_prefix("auto:")?;
    let trimmed = rest.trim_start_matches(' ');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Abbreviates a choice value string to at most 48 characters (`sift_rs_bld_short_value`).
#[must_use]
pub fn short_choice_value(v: &str) -> String {
    let s = v.as_bytes();
    const VALUE_MAX: usize = 48;
    if s.len() <= VALUE_MAX {
        return v.to_owned();
    }
    let mut cut: Option<usize> = None;
    let limit = VALUE_MAX.saturating_sub(12);
    for i in 0..limit.min(s.len().saturating_sub(1)) {
        if s[i] == b',' && s[i + 1] == b' ' {
            cut = Some(i);
        }
    }
    match cut {
        None => {
            let mut n = VALUE_MAX - 9;
            while n > 0 && s[n] != b' ' {
                n -= 1;
            }
            let take = if n > 0 { n } else { VALUE_MAX - 9 };
            format!("{} and more", String::from_utf8_lossy(&s[..take]))
        }
        Some(c) => {
            let left = s[c..].iter().filter(|&&b| b == b',').count();
            format!("{}, and {left} more", String::from_utf8_lossy(&s[..c]))
        }
    }
}

/// Splits auto-discovered comma-separated paths into `(jsonb_paths, array_elements)`
/// (`pg_choices.c:d_paths`).
#[must_use]
pub fn split_auto_paths(paths: &str) -> (String, String) {
    let mut js = String::new();
    let mut ar = String::new();
    for tok in paths.split(',') {
        if tok.is_empty() {
            continue;
        }
        let nm = tok.trim_start_matches([' ', '+']);
        if let Some(br_idx) = nm.find("[] ")
            && !nm.contains('.')
            && !nm.contains(':')
        {
            if !ar.is_empty() {
                ar.push_str(", ");
            }
            ar.push_str(&nm[..br_idx]);
            continue;
        }
        if !js.is_empty() {
            js.push_str(", ");
        }
        js.push_str(nm);
    }
    (js, ar)
}

/// Filters `row_key` out of a comma-separated `point_tid_columns` list (`pg_choices.c:d_point_tid`).
#[must_use]
pub fn filter_point_tid_list(list: &str, row_key: Option<&str>) -> String {
    let trimmed = list.trim_start_matches(' ');
    let Some(rk) = row_key else {
        return trimmed.to_owned();
    };
    let mut out = String::new();
    for tok in trimmed.split(',') {
        if tok.is_empty() {
            continue;
        }
        let t = tok.trim_start_matches(' ');
        if t != rk {
            if !out.is_empty() {
                out.push_str(", ");
            }
            out.push_str(t);
        }
    }
    out
}

/// Selects the minimum required column format minor for global-order features (`pg_choices.c:order_minor`).
#[must_use]
pub const fn select_order_minor(
    has_seek: bool,
    has_perm: bool,
    has_compact: bool,
    has_ends: bool,
) -> i32 {
    let m = if has_seek {
        SIFT_COL_FORMAT_SEEKORD
    } else if has_perm {
        SIFT_COL_FORMAT_TEXTPERM
    } else if has_compact {
        SIFT_COL_FORMAT_ORDLAYOUT
    } else {
        SIFT_COL_FORMAT_ADDRPACK
    };
    if has_ends && m < SIFT_COL_FORMAT_ENDORD {
        SIFT_COL_FORMAT_ENDORD
    } else {
        m
    }
}

/// One choice entry to summarize in `sift_r3_ch_choices_say`.
#[derive(Copy, Clone, Debug)]
pub struct ChoiceSummaryItem<'a> {
    pub kind_bit: i32,
    pub choice: &'a str,
    pub value: &'a str,
}

/// Formats `(head, detail)` notice text for `sift_r3_ch_choices_say` (returning `None` when
/// there are no non-action choices).
#[must_use]
pub fn format_choices_notice(
    name: &str,
    items: &[ChoiceSummaryItem<'_>],
) -> Option<(String, String)> {
    const KINDS: [(i32, &str, &str, &str); 3] = [
        (CHOICE_AUTO, "automatic choice", "automatic choices", ""),
        (CHOICE_ADVICE, "advice", "advice", "advice: "),
        (CHOICE_CAP, "limit", "limits", "limit: "),
    ];
    let total = items
        .iter()
        .filter(|it| it.kind_bit != CHOICE_ACTION)
        .count();
    if total == 0 {
        return None;
    }
    let mut head = String::new();
    for &(bit, one, many, _) in &KINDS {
        let mut n = 0usize;
        let mut seen: Vec<&str> = Vec::new();
        let mut kn = String::new();
        for it in items {
            if it.kind_bit != bit {
                continue;
            }
            n += 1;
            if !seen.contains(&it.choice) {
                seen.push(it.choice);
                if !kn.is_empty() {
                    kn.push_str(", ");
                }
                kn.push_str(it.choice);
            }
        }
        if n > 0 {
            if !head.is_empty() {
                head.push_str(", ");
            }
            let lbl = if n == 1 { one } else { many };
            head.push_str(&format!("{n} {lbl} ({kn})"));
        }
    }
    if name.len() + head.len() > 80 {
        head.clear();
        for &(bit, one, many, _) in &KINDS {
            let n = items.iter().filter(|it| it.kind_bit == bit).count();
            if n > 0 {
                if !head.is_empty() {
                    head.push_str(", ");
                }
                let lbl = if n == 1 { one } else { many };
                head.push_str(&format!("{n} {lbl}"));
            }
        }
    }

    let mut detail = String::new();
    let mut line = String::new();
    let mut lines = 1usize;
    let mut shown = 0usize;
    let mut full = false;
    for j in 0..3 {
        let i = (j + 1) % 3;
        let (bit, _, _, label) = KINDS[i];
        for it in items {
            if it.kind_bit != bit || full {
                continue;
            }
            let sv = short_choice_value(it.value);
            let entry = format!("{label}{} = {sv}", it.choice);
            if !line.is_empty() && line.len() + 2 + entry.len() > 112 {
                if lines == 2 {
                    full = true;
                    continue;
                }
                detail.push_str(&line);
                detail.push_str(";\n");
                line.clear();
                lines += 1;
            }
            if !line.is_empty() {
                line.push_str("; ");
            }
            line.push_str(&entry);
            shown += 1;
        }
    }
    if shown < total {
        line.push_str(&format!("; and {} more", total - shown));
    }
    detail.push_str(&line);
    Some((head, detail))
}

/// Formats cap-report choice pairs `(id, csv_names)` for `sift_col_caps` (`src/col/f1/rollup.c`).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn format_col_caps(
    units: u32,
    sets_units: u32,
    pres_units: u32,
    rows_units: u32,
    fixed: bool,
    keyauto: bool,
    dim_labels: &[&str],
    with_dim: &[u32],
    col_labels: &[&str],
    col_pres: &[bool],
    bloom: &[u32],
    no_set: &[u32],
    no_pres: &[u32],
    roll_labels: &[&str],
    roll_is_rows: &[bool],
    with_roll: &[u32],
) -> Vec<(&'static str, String)> {
    let hits = |n: u32, u: u32| u > 0 && u64::from(n) * 100 >= u64::from(u) * CAPS_REPORT_PCT;
    let push_csv = |s: &mut String, item: &str| {
        if !s.is_empty() {
            s.push_str(", ");
        }
        s.push_str(item);
    };

    let mut dims = String::new();
    let mut blooms = String::new();
    let mut no_sums = String::new();
    let mut no_lists = String::new();
    let mut no_rolls = String::new();

    if units > 0 && fixed {
        for (lbl, &wd) in dim_labels.iter().zip(with_dim.iter()) {
            if u64::from(units - wd) * 100 >= u64::from(units) * CAPS_REPORT_PCT {
                push_csv(&mut dims, lbl);
            }
        }
    }
    if units > 0 && !keyauto {
        for i in 0..col_labels.len() {
            if !col_pres[i] && u64::from(bloom[i]) * 100 >= u64::from(units) * CAPS_REPORT_PCT {
                push_csv(&mut blooms, col_labels[i]);
            }
            if hits(no_set[i], sets_units) {
                push_csv(&mut no_sums, col_labels[i]);
            }
            if hits(no_pres[i], pres_units) {
                push_csv(&mut no_lists, col_labels[i]);
            }
        }
    }
    if rows_units > 0 {
        for i in 0..roll_labels.len() {
            if roll_is_rows[i] && hits(rows_units - with_roll[i], rows_units) {
                push_csv(&mut no_rolls, roll_labels[i]);
            }
        }
    }

    let mut out = Vec::new();
    if !dims.is_empty() {
        out.push(("cube-dim-no-histogram", dims));
    }
    if !blooms.is_empty() {
        out.push(("keys-bloom-filter", blooms));
    }
    if !no_sums.is_empty() {
        out.push(("keys-no-summary", no_sums));
    }
    if !no_lists.is_empty() {
        out.push(("keys-no-list", no_lists));
    }
    if !no_rolls.is_empty() {
        out.push(("rollup-not-written", no_rolls));
    }
    out
}
