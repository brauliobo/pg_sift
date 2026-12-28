#![forbid(unsafe_code)]

//! Cross-format connection routing, `track_changes` trigger dispatch & cache,
//! and `SIFT_SQL_*` inspection/maintenance dispatch router
//! (`src/col/am/{conn_route.c,track.c,sql_dispatch.c}`).

use sift_col_api::{ConnStamp, HostAttrNum, HostRelId};

use crate::dispatch::FormatMajor;

/// Candidate parent index considered by [`select_serving_index`] (`sift_conn_serving_index`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParentIndexCandidate {
    pub index_oid: HostRelId,
    pub format_major: FormatMajor,
    pub is_sift_col: bool,
    pub is_ready: bool,
    pub is_valid: bool,
    pub is_quarantined: bool,
    pub track_changes: String,
    pub tracked_heap_attno: Option<HostAttrNum>,
    pub covers_key_column: bool,
    pub parent_track_deaf: bool,
    pub f2_journal_id_ok: bool,
    pub accepts_auto_key: bool,
}

/// Selects the serving parent `sift_col` index for `key_attno` (`sift_conn_serving_index`).
///
/// Rules mirrored from `src/col/am/conn_route.c`:
/// - Only ready, valid, non-quarantined `sift_col` indexes qualify.
/// - Tracked indexes beat untracked (`track_changes = 'off'`) indexes.
/// - When `want_major` is `None`, Format 2 beats Format 1; ties prefer lowest OID.
pub fn select_serving_index(
    candidates: &[ParentIndexCandidate],
    key_attno: HostAttrNum,
    want_major: Option<FormatMajor>,
) -> Option<(HostRelId, FormatMajor)> {
    let mut best: Option<(HostRelId, FormatMajor, bool)> = None;
    let mut sorted: Vec<&ParentIndexCandidate> = candidates.iter().collect();
    sift_host::sort::sort_by_key(&mut sorted[..], |c| c.index_oid);

    for cand in sorted {
        if !cand.is_sift_col || !cand.is_ready || !cand.is_valid || cand.is_quarantined {
            continue;
        }
        let rk = cand.track_changes.as_str();
        let automatic = rk == "auto" || rk == "ctid";
        let untracked = rk == "off";
        if automatic || untracked {
            if cand.parent_track_deaf {
                continue;
            }
            if untracked && !cand.covers_key_column {
                continue;
            }
            if !cand.f2_journal_id_ok || !cand.accepts_auto_key {
                continue;
            }
        } else if cand.tracked_heap_attno != Some(key_attno) {
            continue;
        }
        if let Some(want) = want_major
            && cand.format_major != want
        {
            continue;
        }
        if cand.format_major == FormatMajor::F2 && !cand.f2_journal_id_ok {
            continue;
        }
        let replace = match best {
            None => true,
            Some((_, best_major, best_untracked)) => {
                if best_untracked != untracked {
                    best_untracked
                } else {
                    cand.format_major > best_major
                }
            }
        };
        if replace {
            best = Some((cand.index_oid, cand.format_major, untracked));
        }
    }
    best.map(|(oid, major, _)| (oid, major))
}

/// Parses a `pg_repack --only-indexes` replacement index name (`index_<oid>`)
/// (`sift_col_repack_index_oid` in `conn_route.c`).
pub fn parse_repack_index_oid(name: &str) -> Option<HostRelId> {
    let digits = name.strip_prefix("index_")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let oid: u32 = digits.parse().ok()?;
    if oid == 0 { None } else { Some(HostRelId(oid)) }
}

/// Adjusts a scope journal read stamp against `snap_xmin` (`sift_scope_journal_read_stamp`).
#[inline]
pub const fn scope_journal_read_stamp(
    is_index: bool,
    major: FormatMajor,
    mut stamp: ConnStamp,
    snap_xmin: u32,
) -> ConnStamp {
    if (!is_index || matches!(major, FormatMajor::F2)) && xid_precedes(snap_xmin, stamp.xmin) {
        stamp.xmin = snap_xmin;
    }
    stamp
}

/// Wraparound-safe 32-bit PostgreSQL `TransactionIdPrecedes`.
pub use sift_abi::xid::xid_precedes;

#[derive(Debug)]
pub struct JrnlCoversRowsArgs {
    pub is_sift_col: bool,
    pub is_ready: bool,
    pub is_valid: bool,
    pub is_live: bool,
    pub is_partial: bool,
    pub journal_on: bool,
    pub major: FormatMajor,
    pub tracks_ctid: bool,
    pub key_att_not_null_validated: bool,
}
/// Checks whether a parent index journal covers every heap row change (`sift_jrnl_covers_rows`).
pub const fn jrnl_covers_rows(
    JrnlCoversRowsArgs {
        is_sift_col,
        is_ready,
        is_valid,
        is_live,
        is_partial,
        journal_on,
        major,
        tracks_ctid,
        key_att_not_null_validated,
    }: JrnlCoversRowsArgs,
) -> bool {
    if !is_sift_col || !is_ready || !is_valid || !is_live || is_partial || !journal_on {
        return false;
    }
    matches!(major, FormatMajor::F2) || tracks_ctid || key_att_not_null_validated
}

// ---------------------------------------------------------------------------
// `track_changes` trigger dispatch & cache (`src/col/am/track.c`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// `SIFT_SQL_*` inspection & maintenance dispatch (`src/col/am/sql_dispatch.c`)
// ---------------------------------------------------------------------------
