#![forbid(unsafe_code)]

//! Sub-parsers and syntax validators for structured `sift_col` reloptions.

use sift_col_api::{
    ListLookupDecl, SIFT_SCOPE_MAX, ident_take, parse_ident_list, parse_key_order,
    parse_list_lookup_decl,
};
use sift_host::SiftError;

use crate::dispatch::FormatMajor;

use super::{
    CompressionAlgo, CompressionPolicy, KeyOrderExpanded, PreaggCubeArm, PreaggSpec,
    SIFT_F2_KLL_MAX_COLS, SIFT_KLL_K_DEFAULT, SIFT_KLL_K_MAX, SIFT_KLL_K_MIN, ScopeDecl,
    SketchSpec, SkipIndexItem, SkipIndexKind, TimeSliceSpec, TimeSliceUnit,
};

/// Validates `return_columns` syntax (`am_return_walk` with `r == NULL`).
pub fn validate_return_columns_syntax(opt: &str) -> Result<Vec<String>, SiftError> {
    let t = opt.trim();
    if t.is_empty() || t == "off" {
        return Ok(Vec::new());
    }
    let (_, names) = parse_ident_list(t)?;
    Ok(names)
}

/// Expands `key_order` into lead/last/group/key fields (`key_order_expand` in `options.c`).
pub fn expand_key_order(spec: &str, table: bool) -> Result<KeyOrderExpanded, SiftError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed == "off" || trimmed == "auto" {
        return Ok(KeyOrderExpanded::default());
    }
    let auto_chosen = trimmed.starts_with("auto:");
    let items = parse_key_order(trimmed, table)?;
    if items.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid value for key_order: \"{spec}\""),
        });
    }
    let lead = Some(items[0].name.clone());
    let last = items.last().map(|i| i.name.clone());
    let group = if items.len() == 2 { lead.clone() } else { None };
    let key = if items.len() == 2 || auto_chosen {
        None
    } else {
        lead.clone()
    };
    Ok(KeyOrderExpanded {
        items,
        auto_chosen,
        lead,
        last,
        group,
        key,
    })
}

/// Parses `compression` reloption (`'auto; col=zstd:9'`).
pub fn parse_compression_policy(value: &str) -> Result<CompressionPolicy, SiftError> {
    let mut policy = CompressionPolicy::default();
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(policy);
    }
    let mut seen_default = false;
    for part in trimmed.split(';') {
        let entry = part.trim();
        if entry.is_empty() {
            continue;
        }
        if let Some((col, algo_str)) = entry.split_once('=') {
            let (col_name, rest) = ident_take(col, "=")?;
            if col_name.is_empty() || !rest.is_empty() {
                return Err(SiftError::InvalidParam {
                    msg: format!("invalid compression option \"{value}\": empty column name"),
                });
            }
            policy
                .per_column
                .push((col_name, CompressionAlgo::parse(algo_str)?));
        } else {
            if seen_default {
                return Err(SiftError::InvalidParam {
                    msg: format!("invalid compression option \"{value}\": duplicate default"),
                });
            }
            seen_default = true;
            policy.default = CompressionAlgo::parse(entry)?;
        }
    }
    Ok(policy)
}

/// Parses `skip_index` (`'col: bloom, col2: trigram'`) mirroring `sift_skip_index_syntax`.
pub fn parse_skip_index_option(value: &str) -> Result<Vec<SkipIndexItem>, SiftError> {
    let mut out = Vec::new();
    let mut rest = value.trim();
    if rest.is_empty() {
        return Ok(out);
    }
    loop {
        let (col, after_col) = ident_take(rest, ":,")?;
        if col.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: "invalid skip_index option: an item is 'column: bloom' or 'column: trigram'"
                    .to_owned(),
            });
        }
        let Some(after_colon) = after_col.strip_prefix(':') else {
            return Err(SiftError::InvalidParam {
                msg: "invalid skip_index option: an item is 'column: bloom' or 'column: trigram'"
                    .to_owned(),
            });
        };
        let after_colon = after_colon.trim_start();
        let (kind, next) = if let Some(n) = after_colon.strip_prefix("bloom") {
            (SkipIndexKind::Bloom, n)
        } else if let Some(n) = after_colon.strip_prefix("trigram") {
            (SkipIndexKind::Trigram, n)
        } else {
            return Err(SiftError::InvalidParam {
                msg: "invalid skip_index option: the kind of a skipping index is bloom or trigram"
                    .to_owned(),
            });
        };
        out.push(SkipIndexItem { column: col, kind });
        let next = next.trim_start();
        if next.is_empty() {
            break;
        }
        let Some(after_comma) = next.strip_prefix(',') else {
            return Err(SiftError::InvalidParam {
                msg: "invalid skip_index option: the items are separated by commas".to_owned(),
            });
        };
        rest = after_comma.trim_start();
        if rest.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: "invalid skip_index option: trailing comma".to_owned(),
            });
        }
    }
    Ok(out)
}

/// Parses `time_slice` (`'off'`, `''`, or `'[N] day|week|month|quarter|year'`).
pub fn parse_time_slice_option(value: &str) -> Result<Option<TimeSliceSpec>, SiftError> {
    let t = value.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    let parts: Vec<&str> = t.split_ascii_whitespace().collect();
    let (count, unit_str) = match parts.as_slice() {
        [u] => (1u32, *u),
        [n, u] => {
            let count: u32 = n.parse().map_err(|_| SiftError::InvalidParam {
                msg: format!("invalid time_slice option \"{value}\": bad count \"{n}\""),
            })?;
            if count == 0 {
                return Err(SiftError::InvalidParam {
                    msg: format!("invalid time_slice option \"{value}\": count must be positive"),
                });
            }
            (count, *u)
        }
        _ => {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "invalid time_slice option \"{value}\": expected '[N] day|week|month|quarter|year'"
                ),
            });
        }
    };
    let unit = match unit_str.to_ascii_lowercase().trim_end_matches('s') {
        "day" => TimeSliceUnit::Day,
        "week" => TimeSliceUnit::Week,
        "month" => TimeSliceUnit::Month,
        "quarter" => TimeSliceUnit::Quarter,
        "year" => TimeSliceUnit::Year,
        _ => {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid time_slice unit \"{unit_str}\""),
            });
        }
    };
    Ok(Some(TimeSliceSpec { count, unit }))
}

/// Parses `preagg` (`''`, `'off'`, `'basic'`, or `'cube(dim: meas, ...; ...)'`).
pub fn parse_preagg_option(value: &str) -> Result<PreaggSpec, SiftError> {
    let t = value.trim();
    if t.is_empty() {
        return Ok(PreaggSpec::Default);
    }
    if t.eq_ignore_ascii_case("off") {
        return Ok(PreaggSpec::Off);
    }
    if t.eq_ignore_ascii_case("basic") || t.eq_ignore_ascii_case("auto") {
        return Ok(PreaggSpec::Basic);
    }
    let inner = t
        .strip_prefix("cube(")
        .and_then(|s| s.strip_suffix(')'))
        .ok_or_else(|| SiftError::InvalidParam {
            msg: format!(
                "invalid preagg option \"{value}\": expected off, basic, or cube(dim: measure, ...)"
            ),
        })?;
    let mut arms = Vec::new();
    for arm_str in inner.split(';') {
        let arm = arm_str.trim();
        if arm.is_empty() {
            continue;
        }
        let (dims, measures) = if let Some((d, m)) = arm.split_once(':') {
            let (_, dims) = parse_ident_list(d)?;
            let (_, measures) = parse_ident_list(m)?;
            (dims, measures)
        } else {
            let (_, dims) = parse_ident_list(arm)?;
            (dims, Vec::new())
        };
        if dims.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid preagg cube arm \"{arm}\": missing dimensions"),
            });
        }
        arms.push(PreaggCubeArm { dims, measures });
    }
    if arms.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid preagg option \"{value}\": empty cube(...)"),
        });
    }
    Ok(PreaggSpec::Cube(arms))
}

fn strip_req<'a>(s: &'a str, pat: &str, entry: &str, msg: &str) -> Result<&'a str, SiftError> {
    s.trim_start()
        .strip_prefix(pat)
        .ok_or_else(|| SiftError::InvalidParam {
            msg: format!("invalid scope entry \"{entry}\": {msg}"),
        })
}

/// Parses `scope` (`'key_name: fk -> [schema.]rel(member, scope_key) [cols(..)] [max_multiplicity(n)]; ...'`).
pub fn parse_scope_option(value: &str) -> Result<Vec<ScopeDecl>, SiftError> {
    let limit_msg = format!("scope declares more than {SIFT_SCOPE_MAX} scopes");
    sift_col_api::parse_semicolon_list(value, Some((SIFT_SCOPE_MAX, &limit_msg)), parse_scope_decl)
}

fn parse_scope_decl(entry: &str) -> Result<ScopeDecl, SiftError> {
    let (key_name, after_key) = ident_take(entry, ":")?;
    let after_colon = strip_req(
        after_key,
        ":",
        entry,
        "expected 'key_name: fk -> rel(member, scope_key)'",
    )?;
    let (fk, schema, relation, after_rel) = sift_col_api::parse_fk_target(after_colon, || {
        format!("invalid scope entry \"{entry}\": missing '->'")
    })?;
    let after_open = strip_req(after_rel, "(", entry, "missing '(member, scope_key)'")?;
    let (member_col, after_mem) = ident_take(after_open, ",")?;
    let after_comma = strip_req(after_mem, ",", entry, "expected '(member, scope_key)'")?;
    let (scope_col, after_sc) = ident_take(after_comma, ")")?;
    let mut tail = strip_req(after_sc, ")", entry, "missing ')'")?.trim();
    let mut cols = Vec::new();
    let mut max_multiplicity = None;
    while !tail.is_empty() {
        if let Some(after_cols) = tail.strip_prefix("cols(") {
            let end = after_cols
                .find(')')
                .ok_or_else(|| SiftError::InvalidParam {
                    msg: format!("invalid scope entry \"{entry}\": unclosed cols(...)"),
                })?;
            let (_, parsed_cols) = parse_ident_list(&after_cols[..end])?;
            cols = parsed_cols;
            tail = after_cols[end + 1..].trim();
        } else if let Some(after_mm) = tail.strip_prefix("max_multiplicity(") {
            let end = after_mm.find(')').ok_or_else(|| SiftError::InvalidParam {
                msg: format!("invalid scope entry \"{entry}\": unclosed max_multiplicity(...)"),
            })?;
            let n: u32 = after_mm[..end]
                .trim()
                .parse()
                .map_err(|_| SiftError::InvalidParam {
                    msg: format!("invalid max_multiplicity in scope \"{entry}\""),
                })?;
            if n == 0 {
                return Err(SiftError::InvalidParam {
                    msg: "scope max_multiplicity must be positive".to_owned(),
                });
            }
            max_multiplicity = Some(n);
            tail = after_mm[end + 1..].trim();
        } else {
            return Err(SiftError::InvalidParam {
                msg: format!("unexpected trailing text \"{tail}\" in scope \"{entry}\""),
            });
        }
    }
    if key_name.is_empty()
        || fk.is_empty()
        || relation.is_empty()
        || member_col.is_empty()
        || scope_col.is_empty()
    {
        return Err(SiftError::InvalidParam {
            msg: format!("incomplete scope entry \"{entry}\""),
        });
    }
    Ok(ScopeDecl {
        key_name,
        fk,
        schema,
        relation,
        member_col,
        scope_col,
        cols,
        max_multiplicity,
    })
}

/// Parses `sketches` (`'kll(latency, size(k=400)); hll(user_id)'`).
pub fn parse_sketches_option(value: &str) -> Result<Vec<SketchSpec>, SiftError> {
    let t = value.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("off") {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut nkll = 0usize;
    for raw in t.split(';') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if let Some(inner) = entry.strip_prefix("kll(").and_then(|s| s.strip_suffix(')')) {
            let (col, rest) = ident_take(inner, ",")?;
            if col.is_empty() {
                return Err(SiftError::InvalidParam {
                    msg: format!("invalid sketches entry \"{entry}\": missing column name"),
                });
            }
            let k = if let Some(after_comma) = rest.strip_prefix(',') {
                let s = after_comma.trim();
                let k_inner = s
                    .strip_prefix("size(")
                    .and_then(|x| x.strip_suffix(')'))
                    .and_then(|x| x.trim().strip_prefix("k="))
                    .ok_or_else(|| SiftError::InvalidParam {
                        msg: format!("invalid kll size modifier \"{s}\": expected size(k=N)"),
                    })?;
                let k: u16 = k_inner
                    .trim()
                    .parse()
                    .map_err(|_| SiftError::InvalidParam {
                        msg: format!("invalid kll k value \"{k_inner}\""),
                    })?;
                if !(SIFT_KLL_K_MIN..=SIFT_KLL_K_MAX).contains(&k) {
                    return Err(SiftError::limit(
                        format!(
                            "kll sketch accuracy {k} is outside {SIFT_KLL_K_MIN}..={SIFT_KLL_K_MAX}"
                        ),
                        format!("Use a k value between {SIFT_KLL_K_MIN} and {SIFT_KLL_K_MAX}."),
                    ));
                }
                k
            } else {
                SIFT_KLL_K_DEFAULT
            };
            nkll += 1;
            if nkll > SIFT_F2_KLL_MAX_COLS {
                return Err(SiftError::limit(
                    format!("sketches names {nkll} kll columns, at most {SIFT_F2_KLL_MAX_COLS}"),
                    "Name fewer columns in kll(...).",
                ));
            }
            out.push(SketchSpec::Kll { column: col, k });
        } else if let Some(inner) = entry.strip_prefix("hll(").and_then(|s| s.strip_suffix(')')) {
            let (_, cols) = parse_ident_list(inner)?;
            if cols.is_empty() {
                return Err(SiftError::InvalidParam {
                    msg: format!("invalid sketches entry \"{entry}\": empty hll(...)"),
                });
            }
            for col in cols {
                out.push(SketchSpec::Hll { column: col });
            }
        } else {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid sketches entry \"{entry}\": expected kll(...) or hll(...)"),
            });
        }
    }
    Ok(out)
}

pub(super) fn parse_list_lookup_option(value: &str) -> Result<Vec<ListLookupDecl>, SiftError> {
    sift_col_api::parse_semicolon_list(value, None, parse_list_lookup_decl)
}

pub(super) fn validate_paths_syntax(value: &str) -> Result<(), SiftError> {
    let t = value.trim();
    if t.is_empty() || t == "auto" {
        return Ok(());
    }
    let spec = t.strip_prefix("auto:").map_or(t, str::trim_start);
    if spec.is_empty() {
        return Ok(());
    }
    for entry in spec.split(',') {
        let item = entry.trim();
        if item.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid paths option \"{value}\": empty path entry"),
            });
        }
        let path = item.split_ascii_whitespace().next().unwrap_or("");
        if path.is_empty() || path.starts_with('.') || path.ends_with('.') {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid paths entry \"{item}\""),
            });
        }
    }
    Ok(())
}

pub(super) fn validate_buckets_syntax(value: &str) -> Result<(), SiftError> {
    for raw in value.split(';') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((path, cuts)) = entry.split_once(':') else {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid buckets entry \"{entry}\": expected 'path: [c1, c2]'"),
            });
        };
        if path.trim().is_empty() {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid buckets entry \"{entry}\": missing path"),
            });
        }
        let inner = cuts
            .trim()
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .ok_or_else(|| SiftError::InvalidParam {
                msg: format!("invalid buckets entry \"{entry}\": expected '[c1, c2]'"),
            })?;
        let nums: Vec<f64> = inner
            .split(',')
            .map(|x| x.trim().parse::<f64>())
            .collect::<Result<_, _>>()
            .map_err(|_| SiftError::InvalidParam {
                msg: format!("invalid bucket cuts \"{inner}\""),
            })?;
        if nums.len() != 2 || !nums[0].is_finite() || !nums[1].is_finite() || nums[0] >= nums[1] {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid buckets entry \"{entry}\": need two ascending finite cuts"),
            });
        }
    }
    Ok(())
}

pub(super) fn validate_rollup_columns_syntax(value: &str) -> Result<(), SiftError> {
    let t = value.trim();
    if t.is_empty() || t == "auto" || t == "off" {
        return Ok(());
    }
    if let Some((dims, meas)) = t.split_once(':') {
        let _ = parse_ident_list(dims)?;
        let _ = parse_ident_list(meas)?;
    } else {
        let _ = parse_ident_list(t)?;
    }
    Ok(())
}

pub(super) fn validate_order_layout_syntax(value: &str) -> Result<(), SiftError> {
    let t = value.trim();
    if t.is_empty() || matches!(t, "auto" | "whole" | "compact") {
        return Ok(());
    }
    for entry in t.split(';') {
        let item = entry.trim();
        if item.is_empty() {
            continue;
        }
        let Some((kind, cols)) = item.split_once(':') else {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid order_layout option \"{value}\""),
            });
        };
        if !matches!(kind.trim(), "whole" | "compact" | "auto") {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid order_layout kind \"{}\"", kind.trim()),
            });
        }
        let _ = parse_ident_list(cols)?;
    }
    Ok(())
}

pub(super) fn validate_projection_syntax(value: &str) -> Result<(), SiftError> {
    if value.is_empty() {
        return Ok(());
    }
    for part in value.split(',') {
        let name = part.trim();
        let valid = !name.is_empty()
            && !name.as_bytes()[0].is_ascii_digit()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'$');
        if !valid {
            return Err(SiftError::InvalidParam {
                msg: "invalid projection option: a list of projection names (lower case letters, digits, _ and $) separated by commas".to_owned(),
            });
        }
    }
    Ok(())
}

pub(super) fn parse_format_option(value: &str) -> Result<Option<FormatMajor>, SiftError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Ok(None),
        "1" | "f1" | "format1" => Ok(Some(FormatMajor::F1)),
        "2" | "f2" | "format2" => Ok(Some(FormatMajor::F2)),
        _ => Err(SiftError::InvalidParam {
            msg: format!("invalid format option \"{value}\": expected auto, 1, or 2"),
        }),
    }
}

pub(super) fn validate_cold_tier_option(value: &str) -> Result<(), SiftError> {
    let t = value.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("off") {
        return Ok(());
    }
    if t.starts_with("s3://") || t.starts_with("r2://") || t.starts_with("file://") {
        return Ok(());
    }
    Err(SiftError::InvalidParam {
        msg: format!(
            "invalid cold_tier option \"{value}\": expected off, s3://..., r2://..., or file://..."
        ),
    })
}

pub(super) fn parse_i32(name: &str, s: &str) -> Result<i32, SiftError> {
    s.parse().map_err(|_| SiftError::InvalidParam {
        msg: format!("invalid integer value \"{s}\" for parameter \"{name}\""),
    })
}

pub(super) fn parse_f64(name: &str, s: &str) -> Result<f64, SiftError> {
    let v: f64 = s.parse().map_err(|_| SiftError::InvalidParam {
        msg: format!("invalid float value \"{s}\" for parameter \"{name}\""),
    })?;
    if !v.is_finite() {
        return Err(SiftError::InvalidParam {
            msg: format!("non-finite float value \"{s}\" for parameter \"{name}\""),
        });
    }
    Ok(v)
}

pub(super) fn parse_bool(name: &str, s: &str) -> Result<bool, SiftError> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Ok(true),
        "false" | "off" | "no" | "0" => Ok(false),
        _ => Err(SiftError::InvalidParam {
            msg: format!("invalid boolean value \"{s}\" for parameter \"{name}\""),
        }),
    }
}
