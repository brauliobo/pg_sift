//! Pure-Rust `sift_col` AM orchestration helpers: option predicates, relcache leaf
//! validation, predicate BPCHAR normalization, connection routing predicates, SQL
//! dispatch major resolution, and track/chain-root cache decisions (`src/col/am/`).

pub use crate::pg::VARHDRSZ;

pub const SIFT_COL_ARRLEN_ON: i32 = 1;
pub const SIFT_COL_ARR_LANES: i32 = 1;
pub const SIFT_COL_ARR_NOIMAGE: i32 = 2;

#[inline]
const fn sixbit(ch: u8) -> i32 {
    ((ch.wrapping_sub(b'0')) & 0x3F) as i32
}

/// PostgreSQL `MAKE_SQLSTATE(c1, c2, c3, c4, c5)` sixbit packing.
pub const fn make_sqlstate(a: u8, b: u8, c: u8, d: u8, e: u8) -> i32 {
    sixbit(a) | (sixbit(b) << 6) | (sixbit(c) << 12) | (sixbit(d) << 18) | (sixbit(e) << 24)
}

/// Maps `sift_r3_raise_err_try` error tag (`1..=12`) to PostgreSQL `ERRCODE_*`.
pub const fn sqlstate_for_tag(tag: i32) -> i32 {
    match tag {
        1 => make_sqlstate(b'2', b'2', b'0', b'2', b'3'), // INVALID_PARAMETER_VALUE
        2 => make_sqlstate(b'0', b'A', b'0', b'0', b'0'), // FEATURE_NOT_SUPPORTED
        3 => make_sqlstate(b'5', b'4', b'0', b'0', b'0'), // PROGRAM_LIMIT_EXCEEDED
        4 => make_sqlstate(b'5', b'5', b'P', b'0', b'3'), // LOCK_NOT_AVAILABLE
        5 => make_sqlstate(b'4', b'2', b'7', b'0', b'3'), // UNDEFINED_COLUMN
        6 => make_sqlstate(b'4', b'2', b'7', b'0', b'4'), // UNDEFINED_OBJECT
        7 => make_sqlstate(b'3', b'9', b'P', b'0', b'3'), // E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED
        8 => make_sqlstate(b'4', b'2', b'8', b'0', b'9'), // WRONG_OBJECT_TYPE
        9 => make_sqlstate(b'4', b'0', b'0', b'0', b'1'), // T_R_SERIALIZATION_FAILURE
        10 => make_sqlstate(b'5', b'4', b'0', b'1', b'1'), // TOO_MANY_COLUMNS
        11 => make_sqlstate(b'5', b'5', b'0', b'0', b'0'), // OBJECT_NOT_IN_PREREQUISITE_STATE
        12 => make_sqlstate(b'2', b'B', b'P', b'0', b'1'), // DEPENDENT_OBJECTS_STILL_EXIST
        13 => make_sqlstate(b'4', b'2', b'7', b'0', b'1'), // DUPLICATE_COLUMN
        14 => make_sqlstate(b'4', b'2', b'8', b'0', b'4'), // DATATYPE_MISMATCH
        15 => make_sqlstate(b'X', b'X', b'0', b'0', b'1'), // DATA_CORRUPTED
        16 => make_sqlstate(b'4', b'2', b'P', b'0', b'1'), // UNDEFINED_TABLE
        17 => make_sqlstate(b'4', b'2', b'5', b'0', b'1'), // INSUFFICIENT_PRIVILEGE
        18 => make_sqlstate(b'4', b'2', b'P', b'0', b'8'), // AMBIGUOUS_PARAMETER
        19 => make_sqlstate(b'4', b'2', b'6', b'0', b'1'), // SYNTAX_ERROR
        20 => make_sqlstate(b'2', b'2', b'0', b'0', b'4'),
        _ => make_sqlstate(b'X', b'X', b'0', b'0', b'0'), // INTERNAL_ERROR
    }
}

/// Whether raw `paths` option is empty or `"auto"` (unresolved).
#[inline]
pub fn paths_is_unresolved(opt: &str) -> bool {
    opt.is_empty() || opt == "auto"
}

/// Whether `track_changes` implies ctid tracking for a format's `tracks_addresses` flag.
#[inline]
pub fn track_ctid_for_row_key(tracks_addresses: bool, row_key: &str) -> bool {
    if tracks_addresses {
        row_key != "off"
    } else {
        row_key == "ctid"
    }
}

/// Whether `key_order` starts with `"auto:"`.
#[inline]
pub fn key_order_is_auto(opt: &str) -> bool {
    opt.starts_with("auto:")
}

/// Whether `key_order` is literally `"auto"`.
#[inline]
pub fn key_order_is_auto_pending(opt: &str) -> bool {
    opt == "auto"
}

/// Whether `track_changes == "ctid"` and `connect == "off"` (scope journal index).
#[inline]
pub fn is_scope_journal_opts(row_key: &str, connect: &str) -> bool {
    row_key == "ctid" && connect == "off"
}

/// Whether `key_cut` option is auto-selected.
#[inline]
pub fn key_cut_is_auto(key_cut_off: i32, ko_key_off: i32, key_cut_str: Option<&str>) -> bool {
    if key_cut_off == 0 && ko_key_off == 0 {
        return true;
    }
    key_cut_off != 0 && key_cut_str.is_some_and(|s| s.starts_with("auto"))
}

/// Computes `ko_lead`, `ko_last`, `ko_group`, `ko_key` offsets after expanding `key_order`.
#[inline]
pub fn expand_key_order_offsets(ko_names: &[i32], autochosen: bool) -> (i32, i32, i32, i32) {
    let n = ko_names.len();
    if n == 0 {
        return (0, 0, 0, 0);
    }
    let lead = ko_names[0];
    let last = ko_names[n - 1];
    let group = if n == 2 { lead } else { 0 };
    let key = if n == 2 || autochosen { 0 } else { lead };
    (lead, last, group, key)
}

/// Computes `sift_col_att_leaves` array-lane mode flag.
#[inline]
pub const fn att_array_lane_mode(array_lengths_opt: i32, kshred: i32, keeps_image: bool) -> i32 {
    if array_lengths_opt != SIFT_COL_ARRLEN_ON {
        0
    } else if kshred > 0 && !keeps_image {
        SIFT_COL_ARR_NOIMAGE
    } else {
        SIFT_COL_ARR_LANES
    }
}

/// Outcome of validating one index attribute's leaf count during `build_rel_with`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RelAttLeafOutcome {
    Ok {
        final_k: i32,
        paths_pending: bool,
        dropped_present: bool,
    },
    NeedJsonbPaths,
    TooManyCols {
        total: i32,
    },
}

/// Evaluates leaf count, pending jsonb paths, and max_leaves limit for an attribute.
pub const fn evaluate_rel_att_leaves(
    is_json: bool,
    k: i32,
    infer_paths: bool,
    paths_unresolved: bool,
    cur_n: i32,
    max_leaves: i32,
    has_droppable_present: bool,
) -> RelAttLeafOutcome {
    if is_json && k == 0 {
        if infer_paths && paths_unresolved {
            return RelAttLeafOutcome::Ok {
                final_k: 0,
                paths_pending: true,
                dropped_present: false,
            };
        }
        return RelAttLeafOutcome::NeedJsonbPaths;
    }
    let mut final_k = k;
    let mut dropped = false;
    if cur_n + final_k > max_leaves && has_droppable_present {
        final_k -= 1;
        dropped = true;
    }
    if cur_n + final_k > max_leaves {
        return RelAttLeafOutcome::TooManyCols {
            total: cur_n + final_k,
        };
    }
    RelAttLeafOutcome::Ok {
        final_k,
        paths_pending: false,
        dropped_present: dropped,
    }
}

/// Checks if any of the 3 present-layout schema hashes already matches `stored_hash`.
#[inline]
pub const fn rekey_hash_matches_any(hashes: [u32; 3], stored_hash: u32) -> bool {
    hashes[0] == stored_hash || hashes[1] == stored_hash || hashes[2] == stored_hash
}

/// Trims trailing ASCII spaces from a `BPCHAR` byte slice and returns the new length.
#[inline]
pub fn bpchar_trimmed_len(bytes: &[u8]) -> usize {
    let mut len = bytes.len();
    while len > 0 && bytes[len - 1] == b' ' {
        len -= 1;
    }
    len
}

/// Computes how many spaces to pad a `BPCHAR` datum to match `typmod`.
#[inline]
pub const fn bpchar_pad_spaces(typmod: i32, mb_char_len: i32) -> usize {
    let pad = typmod - VARHDRSZ - mb_char_len;
    if pad > 0 { pad as usize } else { 0 }
}

/// Whether `track_changes` is one of the non-explicit keywords (`"auto"`, `"ctid"`, `"off"`).
#[inline]
pub fn conn_rk_is_auto_or_off(rk: &str) -> bool {
    matches!(rk, "auto" | "ctid" | "off")
}

/// Whether a serving index candidate should inspect its on-disk format major.
#[inline]
pub fn conn_cand_wants_service_major(
    auto_or_off: bool,
    f2_uninspected_ok: bool,
    rk: &str,
    covers_key_col: bool,
    tracks_key: bool,
) -> bool {
    (auto_or_off && f2_uninspected_ok && (rk != "off" || covers_key_col)) || tracks_key
}

/// Classifies parent-relation resolution error code (`0` = ok, `1..=5` = error kind).
#[inline]
pub const fn classify_parent_resolve_err(
    fk_found_and_indexed: bool,
    fk_is_int: bool,
    is_self_ref: bool,
    parent_is_plain_heap: bool,
    parent_key_found: bool,
) -> i32 {
    if !fk_found_and_indexed {
        1
    } else if !fk_is_int {
        2
    } else if is_self_ref {
        3
    } else if !parent_is_plain_heap {
        4
    } else if !parent_key_found {
        5
    } else {
        0
    }
}

/// Resolves target format major for SQL inspection dispatch.
#[inline]
pub const fn resolve_sql_major(
    is_derived: bool,
    index_major: u16,
    table_major: u16,
    f1_major: u16,
    f2_major: u16,
) -> u16 {
    if is_derived {
        return f2_major;
    }
    if index_major != 0 {
        index_major
    } else if table_major != 0 {
        table_major
    } else {
        f1_major
    }
}

#[derive(Debug)]
pub struct ChainRootMemoHitArgs {
    pub roots_read: bool,
    pub memo_rel: u32,
    pub rel: u32,
    pub memo_relnum: u32,
    pub relnum: u32,
    pub memo_blk: u32,
    pub blk: u32,
    pub memo_cid: u32,
    pub cid: u32,
}
/// Evaluates whether a `SiftChainRoots` memo cache hit applies for `(rel, relnumber, blk, cid)`.
#[inline]
pub const fn chain_root_memo_hit(
    ChainRootMemoHitArgs {
        roots_read,
        memo_rel,
        rel,
        memo_relnum,
        relnum,
        memo_blk,
        blk,
        memo_cid,
        cid,
    }: ChainRootMemoHitArgs,
) -> bool {
    roots_read && memo_rel == rel && memo_relnum == relnum && memo_blk == blk && memo_cid == cid
}

/// Whether an `XactEvent` ends the transaction and must reset the track trigger cache.
#[inline]
pub const fn track_is_xact_end_event(ev: i32) -> bool {
    matches!(ev, 0 | 1 | 2 | 4 | 5)
}
