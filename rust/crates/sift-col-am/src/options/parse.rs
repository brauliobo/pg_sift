#![forbid(unsafe_code)]

//! Main reloptions table parser and Format 2 deprecation checker (`am_col_amoptions`).

use sift_col_api::{ident_take, parse_connect_option, parse_ident_list};
use sift_host::SiftError;

use super::syntax::{
    expand_key_order, parse_bool, parse_compression_policy, parse_f64, parse_format_option,
    parse_i32, parse_list_lookup_option, parse_preagg_option, parse_scope_option,
    parse_sketches_option, parse_skip_index_option, parse_time_slice_option,
    validate_buckets_syntax, validate_cold_tier_option, validate_order_layout_syntax,
    validate_paths_syntax, validate_projection_syntax, validate_return_columns_syntax,
    validate_rollup_columns_syntax,
};
use super::{
    ColTriState, FORMAT1_ONLY_RELOPTS, OptionNotice, SIFT_MAX_WRITE_BUFFER_LIMIT,
    SIFT_MIN_WRITE_BUFFER_LIMIT, SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN, SiftColOptions,
};

/// Parses and validates `sift_col` reloptions (`am_col_amoptions` in `options.c`).
pub fn parse_col_options(
    pairs: &[(&str, &str)],
    validate: bool,
) -> Result<(SiftColOptions, Vec<OptionNotice>), SiftError> {
    let mut opts = SiftColOptions::default();
    let mut notices = Vec::new();
    let mut alias_rollup: Option<String> = None;
    let mut alias_rollup_dims: Option<String> = None;

    for &(raw_key, raw_val) in pairs {
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim();
        match key.as_str() {
            "compact_l0_threshold" => {
                let v = parse_i32("compact_l0_threshold", val)?;
                if validate && v != -1 && v < 2 {
                    return Err(SiftError::InvalidParam {
                        msg: "compact_l0_threshold must be -1 or at least 2".to_owned(),
                    });
                }
                opts.compact_l0_threshold = v;
            }
            "dead_scale_factor" => {
                let v = parse_f64("dead_scale_factor", val)?;
                if validate && v != -1.0 && !(0.0..=1.0).contains(&v) {
                    return Err(SiftError::InvalidParam {
                        msg: "dead_scale_factor must be -1 or between 0 and 1".to_owned(),
                    });
                }
                opts.dead_scale_factor = v;
            }
            "write_buffer_limit" => {
                let v = parse_i32("write_buffer_limit", val)?;
                if validate
                    && !(SIFT_MIN_WRITE_BUFFER_LIMIT..=SIFT_MAX_WRITE_BUFFER_LIMIT).contains(&v)
                {
                    return Err(SiftError::InvalidParam {
                        msg: format!(
                            "write_buffer_limit must be between {SIFT_MIN_WRITE_BUFFER_LIMIT} and {SIFT_MAX_WRITE_BUFFER_LIMIT}"
                        ),
                    });
                }
                opts.write_buffer_limit = v;
            }
            "dead_rewrite_pct" => {
                let v = parse_i32("dead_rewrite_pct", val)?;
                if validate && !(0..=100).contains(&v) {
                    return Err(SiftError::InvalidParam {
                        msg: "dead_rewrite_pct must be between 0 and 100".to_owned(),
                    });
                }
                opts.dead_rewrite_pct = v;
            }
            "vacuum_truncate" => opts.vacuum_truncate = parse_bool("vacuum_truncate", val)?,
            "rollup_on_demand" => opts.rollup_on_demand = parse_bool("rollup_on_demand", val)?,
            "cluster_advice" => opts.cluster_advice = parse_bool("cluster_advice", val)?,
            "cube_minmax" => opts.cube_minmax = parse_bool("cube_minmax", val)?,
            "key_table" => opts.key_table = parse_bool("key_table", val)?,
            "array_lengths" => opts.array_lengths = ColTriState::parse(val)?,
            "dict_lookup" => opts.dict_lookup = ColTriState::parse(val)?,
            "superunit" => {
                let v = parse_i32("superunit", val)?;
                if validate && v != 0 && !(SIFT_SUPER_MIN_FAN..=SIFT_SUPER_MAX_FAN).contains(&v) {
                    return Err(SiftError::InvalidParam {
                        msg: format!(
                            "superunit must be 0 or between {SIFT_SUPER_MIN_FAN} and {SIFT_SUPER_MAX_FAN}"
                        ),
                    });
                }
                opts.superunit = v;
            }
            "paths" => {
                if validate {
                    validate_paths_syntax(val)?;
                }
                opts.paths = val.to_owned();
            }
            "compression" => {
                opts.compression_parsed = parse_compression_policy(val)?;
                opts.compression = val.to_owned();
            }
            "preagg" => {
                opts.preagg_parsed = parse_preagg_option(val)?;
                opts.preagg = val.to_owned();
            }
            "buckets" => {
                if validate && !val.is_empty() && val != "off" {
                    validate_buckets_syntax(val)?;
                }
                opts.buckets = val.to_owned();
            }
            "rollup" => {
                if validate && !val.is_empty() && val != "auto" && val != "off" {
                    let _ = parse_ident_list(val)?;
                }
                if validate {
                    notices.push(OptionNotice::Alias {
                        old: "rollup",
                        new: "rollup_leaves",
                    });
                }
                alias_rollup = Some(val.to_owned());
            }
            "rollup_leaves" => {
                validate_opt_ident_list(validate, val, &["auto", "off"])?;
                opts.rollup_leaves = val.to_owned();
            }
            "rollup_dims" => {
                if validate {
                    validate_rollup_columns_syntax(val)?;
                    notices.push(OptionNotice::Alias {
                        old: "rollup_dims",
                        new: "rollup_columns",
                    });
                }
                alias_rollup_dims = Some(val.to_owned());
            }
            "rollup_columns" => {
                if validate {
                    validate_rollup_columns_syntax(val)?;
                }
                opts.rollup_columns = val.to_owned();
            }
            "calendar_columns" => {
                set_ident_list_opt(&mut opts.calendar_columns, validate, val, &["all", "off"])?;
            }
            "return_columns" => {
                if validate {
                    validate_return_columns_syntax(val)?;
                }
                opts.return_columns = val.to_owned();
            }
            "order_array_columns" => {
                set_opt_ident_list(
                    &mut opts.order_array_columns,
                    validate,
                    val,
                    &["auto", "off"],
                )?;
            }
            "order_array_group" => {
                set_ident_list_opt(&mut opts.order_array_group, validate, val, &["auto", "off"])?;
            }
            "order_layout" => {
                if validate {
                    validate_order_layout_syntax(val)?;
                }
                opts.order_layout = val.to_owned();
            }
            "key_order" => {
                opts.key_order_expanded = expand_key_order(val, false)?;
                opts.key_order = val.to_owned();
            }
            "key_cut" => {
                set_opt_ident_list(&mut opts.key_cut, validate, val, &["auto", "off"])?;
            }
            "key_columns" => {
                set_opt_ident_list(&mut opts.key_columns, validate, val, &["auto", "off"])?;
            }
            "count_columns" => {
                set_ident_list_opt(&mut opts.count_columns, validate, val, &["off"])?;
            }
            "point_tid_columns" => {
                set_ident_list_opt(&mut opts.point_tid_columns, validate, val, &["off"])?;
            }
            "hll_columns" => {
                set_ident_list_opt(&mut opts.hll_columns, validate, val, &["off"])?;
            }
            "sketches" => {
                opts.sketches_parsed = parse_sketches_option(val)?;
                opts.sketches = val.to_owned();
            }
            "skip_index" => {
                opts.skip_index_parsed = parse_skip_index_option(val)?;
                opts.skip_index = val.to_owned();
            }
            "time_slice" => {
                opts.time_slice_parsed = parse_time_slice_option(val)?;
                opts.time_slice = val.to_owned();
            }
            "track_changes" => {
                let (name, rest) = ident_take(val, ",;")?;
                if validate && (!rest.is_empty() || name.is_empty()) {
                    return Err(SiftError::InvalidParam {
                        msg: format!(
                            "invalid track_changes option \"{val}\": a single column: a composite key is not supported"
                        ),
                    });
                }
                opts.track_changes = name;
            }
            "connect" => {
                opts.connect_parsed = parse_connect_option(val)?;
                opts.connect = val.to_owned();
            }
            "scope" => {
                opts.scope_parsed = parse_scope_option(val)?;
                opts.scope = val.to_owned();
            }
            "list_lookup" => {
                opts.list_lookup_parsed = parse_list_lookup_option(val)?;
                opts.list_lookup = Some(val.to_owned());
            }
            "projection" => {
                if validate {
                    validate_projection_syntax(val)?;
                }
                opts.projection = val.to_owned();
            }
            "format" => opts.format = parse_format_option(val)?,
            "cold_tier" => {
                if validate {
                    validate_cold_tier_option(val)?;
                }
                opts.cold_tier = val.to_owned();
            }
            "key_cut_rows" | "point_columns" | "order_columns" => {
                if key == "key_cut_rows" && validate {
                    let v = parse_i32("key_cut_rows", val)?;
                    if v < 0 {
                        return Err(SiftError::InvalidParam {
                            msg: "key_cut_rows must be non-negative".to_owned(),
                        });
                    }
                }
                if validate {
                    notices.push(OptionNotice::Removed { name: key });
                }
            }
            _ => {
                if validate {
                    return Err(SiftError::InvalidParam {
                        msg: format!("unrecognized parameter \"{raw_key}\""),
                    });
                }
            }
        }
    }

    if opts.rollup_leaves.is_empty()
        && let Some(old) = alias_rollup
    {
        opts.rollup_leaves = old;
    }
    if opts.rollup_columns.is_empty()
        && let Some(old) = alias_rollup_dims
    {
        opts.rollup_columns = old;
    }

    Ok((opts, notices))
}

/// Identifies Format 1-only reloptions written by a CREATE/ALTER on a Format 2 index
/// (`sift_col_warn_f2_deprecated_relopts` in `options.c`).
pub fn warn_f2_deprecated_relopts(
    current: &[(&str, &str)],
    before: &[(&str, &str)],
) -> Vec<String> {
    let mut warned = Vec::new();
    for &(name, val) in current {
        if !FORMAT1_ONLY_RELOPTS.contains(&name) {
            continue;
        }
        let unchanged = before
            .iter()
            .any(|&(old_name, old_val)| old_name == name && old_val == val);
        if !unchanged {
            warned.push(name.to_owned());
        }
    }
    warned
}

fn validate_opt_ident_list(validate: bool, val: &str, sentinels: &[&str]) -> Result<(), SiftError> {
    if validate && !val.is_empty() && !sentinels.contains(&val) {
        let _ = parse_ident_list(val)?;
    }
    Ok(())
}

fn set_ident_list_opt(
    dst: &mut String,
    validate: bool,
    val: &str,
    sentinels: &[&str],
) -> Result<(), SiftError> {
    validate_opt_ident_list(validate, val, sentinels)?;
    *dst = val.to_owned();
    Ok(())
}

fn set_opt_ident_list(
    dst: &mut Option<String>,
    validate: bool,
    val: &str,
    sentinels: &[&str],
) -> Result<(), SiftError> {
    validate_opt_ident_list(validate, val, sentinels)?;
    *dst = Some(val.to_owned());
    Ok(())
}
