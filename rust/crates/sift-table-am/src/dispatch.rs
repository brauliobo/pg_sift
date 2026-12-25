#![forbid(unsafe_code)]

//! Format-agnostic `sift_table` Table AM router, `new_file_major` upgrade /
//! no-downgrade invariant, and `sift.table_option_values` / `sift.table_paths`
//! trigger validation (`src/table/{am.c,dispatch.h,options_int.h}`).

use sift_col_api::{HostAttrNum, HostRelId, parse_key_order};
use sift_f2_wire::caps::SIFT_FORMAT2_MAJOR;
use sift_host::SiftError;

/// Format major 1 constant (`SIFT_FORMAT_MAJOR`).
pub const SIFT_TBL_FORMAT1_MAJOR: u16 = 1;
/// Format major 2 constant (`SIFT_FORMAT2_MAJOR`).
pub const SIFT_TBL_FORMAT2_MAJOR: u16 = SIFT_FORMAT2_MAJOR;

/// Supported on-disk format majors for `sift_table` relations.
#[repr(u16)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum TableFormatMajor {
    F1 = 1,
    #[default]
    F2 = 2,
}

impl TableFormatMajor {
    #[inline]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Resolves a numeric format major or raises `ERRCODE_FEATURE_NOT_SUPPORTED`
    /// (`sift_tbl_ops_of_major` in `src/table/am.c`).
    pub fn from_u16(major: u16) -> Result<Self, SiftError> {
        match major {
            1 => Ok(Self::F1),
            2 => Ok(Self::F2),
            _ => Err(SiftError::unsupported(
                format!("sift_table has no engine for format major {major}"),
                "Install the pg_sift release that wrote the table.",
            )),
        }
    }

    #[inline]
    pub const fn name(self) -> &'static str {
        match self {
            Self::F1 => "format1",
            Self::F2 => "format2",
        }
    }
}

/// Core rewrite promotion invariant (`new_file_ops` in `src/table/am.c`):
///
/// `new_file_major(requested, old) = max(requested, old)`.
/// - When creating a new table (`old == None`), uses `requested`.
/// - When rewriting an F1 table with `requested == F2`, upgrades cleanly to `F2`.
/// - When rewriting an F2 table with `requested == F1`, **NEVER downgrades** to `F1`!
#[inline]
pub const fn new_file_major(
    requested: TableFormatMajor,
    old: Option<TableFormatMajor>,
) -> TableFormatMajor {
    match old {
        None => requested,
        Some(prev) => {
            if (requested as u16) >= (prev as u16) {
                requested
            } else {
                prev
            }
        }
    }
}

/// PostgreSQL version-dependent `sift_table` AM capabilities (`table/am.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TableAmCapabilities {
    pub needs_toast_table: bool,
    pub supports_bitmap_scan: bool,
}

impl TableAmCapabilities {
    /// Returns capabilities for `pg_version_num` (e.g. `170000`, `180000`, `190000`).
    /// Bitmap heap scans are enabled on PG 18+ only (PG 17 prefetches virtual block numbers).
    #[inline]
    pub const fn for_pg_version(pg_version_num: u32) -> Self {
        Self {
            needs_toast_table: false,
            supports_bitmap_scan: pg_version_num >= 180_000,
        }
    }
}

/// Table target descriptor passed into [`TableAmRouter`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct TableTarget {
    pub relid: HostRelId,
    pub cached_major: Option<TableFormatMajor>,
}

/// Scan handle tagged with its owning table format major (`SiftTblScanHeader`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct TableScanHandle {
    pub major: TableFormatMajor,
    pub scan_id: u64,
}

/// Index-fetch handle tagged with its owning table format major (`SiftTblFetchHeader`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct TableFetchHandle {
    pub major: TableFormatMajor,
    pub fetch_id: u64,
}

/// Catalog tables cleared when forgetting a dropped `sift_table` (`sift_tbl_forget_catalogs`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CatalogForgetTarget {
    TableOptionValues,
    TablePaths,
    TtlPolicies,
    TierPolicies,
}

/// Returns the catalog tables to clean up for a dropped `sift_table`
/// (`sift_tbl_forget_catalogs` in `src/table/am.c`).
pub fn catalog_forget_targets(include_tier: bool) -> Vec<CatalogForgetTarget> {
    let mut out = vec![
        CatalogForgetTarget::TableOptionValues,
        CatalogForgetTarget::TablePaths,
        CatalogForgetTarget::TtlPolicies,
    ];
    if include_tier {
        out.push(CatalogForgetTarget::TierPolicies);
    }
    out
}

/// Block 0 format resolver for `sift_table` relations.
pub trait TableFormatSource {
    fn peek_block0_major(&self, target: &TableTarget) -> Result<TableFormatMajor, SiftError>;
}

/// Format-specific `sift_table` provider trait (`SiftTableFormatOps` in `table/dispatch.h`).
pub trait TableFormatOps {
    fn major(&self) -> TableFormatMajor;
    fn stages_rows(&self) -> bool;
    fn scan_begin(&mut self, target: &TableTarget) -> Result<TableScanHandle, SiftError>;
    fn scan_next(&mut self, scan: TableScanHandle) -> Result<Option<u64>, SiftError>;
    fn scan_end(&mut self, scan: TableScanHandle) -> Result<(), SiftError>;
    fn index_fetch_begin(&mut self, target: &TableTarget) -> Result<TableFetchHandle, SiftError>;
    fn index_fetch_tuple(&mut self, fetch: TableFetchHandle, tid: u64) -> Result<bool, SiftError>;
    fn index_fetch_end(&mut self, fetch: TableFetchHandle) -> Result<(), SiftError>;
    fn tuple_insert(&mut self, target: &TableTarget, tid: u64) -> Result<(), SiftError>;
    fn tuple_delete(&mut self, target: &TableTarget, tid: u64) -> Result<bool, SiftError>;
    fn tuple_update(
        &mut self,
        target: &TableTarget,
        old_tid: u64,
        new_tid: u64,
    ) -> Result<bool, SiftError>;
    fn set_new_filelocator(&mut self, target: &TableTarget) -> Result<(), SiftError>;
    fn copy_for_cluster(
        &mut self,
        old_table: &TableTarget,
        new_table: &TableTarget,
    ) -> Result<u64, SiftError>;
    fn relation_vacuum(&mut self, target: &TableTarget) -> Result<(), SiftError>;
    fn paths_changed(&mut self, target: &TableTarget) -> Result<(), SiftError>;
    fn dropping(&mut self, relid: HostRelId);
}

/// Format-agnostic `sift_table` AM router dispatching Format 1 and Format 2 providers.
#[derive(Debug)]
pub struct TableAmRouter<F1, F2> {
    f1: F1,
    f2: F2,
    default_new_major: TableFormatMajor,
}

impl<F1: TableFormatOps, F2: TableFormatOps> TableAmRouter<F1, F2> {
    pub const fn new(f1: F1, f2: F2, default_new_major: TableFormatMajor) -> Self {
        Self {
            f1,
            f2,
            default_new_major,
        }
    }

    pub const fn f1(&self) -> &F1 {
        &self.f1
    }

    pub const fn f2(&self) -> &F2 {
        &self.f2
    }

    pub fn set_default_new_major(&mut self, major: TableFormatMajor) {
        self.default_new_major = major;
    }

    pub const fn default_new_major(&self) -> TableFormatMajor {
        self.default_new_major
    }

    pub fn resolve_major<S: TableFormatSource>(
        &self,
        src: &S,
        target: &TableTarget,
    ) -> Result<TableFormatMajor, SiftError> {
        if let Some(m) = target.cached_major {
            return Ok(m);
        }
        src.peek_block0_major(target)
    }

    /// Routes `relation_set_new_filelocator`, enforcing `new_file_major(requested, old)`.
    pub fn set_new_filelocator(
        &mut self,
        target: &TableTarget,
        old_source_major: Option<TableFormatMajor>,
    ) -> Result<TableFormatMajor, SiftError> {
        let chosen = new_file_major(self.default_new_major, old_source_major);
        match chosen {
            TableFormatMajor::F1 => self.f1.set_new_filelocator(target)?,
            TableFormatMajor::F2 => self.f2.set_new_filelocator(target)?,
        }
        Ok(chosen)
    }

    /// Routes `relation_copy_for_cluster` to `new_table`'s format (`tbl_relation_copy_for_cluster`).
    pub fn copy_for_cluster<S: TableFormatSource>(
        &mut self,
        src: &S,
        old_table: &TableTarget,
        new_table: &TableTarget,
    ) -> Result<(TableFormatMajor, u64), SiftError> {
        let major = self.resolve_major(src, new_table)?;
        let rows = match major {
            TableFormatMajor::F1 => self.f1.copy_for_cluster(old_table, new_table)?,
            TableFormatMajor::F2 => self.f2.copy_for_cluster(old_table, new_table)?,
        };
        Ok((major, rows))
    }

    pub fn scan_begin<S: TableFormatSource>(
        &mut self,
        src: &S,
        target: &TableTarget,
    ) -> Result<TableScanHandle, SiftError> {
        match self.resolve_major(src, target)? {
            TableFormatMajor::F1 => self.f1.scan_begin(target),
            TableFormatMajor::F2 => self.f2.scan_begin(target),
        }
    }

    pub fn scan_next(&mut self, scan: TableScanHandle) -> Result<Option<u64>, SiftError> {
        match scan.major {
            TableFormatMajor::F1 => self.f1.scan_next(scan),
            TableFormatMajor::F2 => self.f2.scan_next(scan),
        }
    }

    pub fn scan_end(&mut self, scan: TableScanHandle) -> Result<(), SiftError> {
        match scan.major {
            TableFormatMajor::F1 => self.f1.scan_end(scan),
            TableFormatMajor::F2 => self.f2.scan_end(scan),
        }
    }

    pub fn index_fetch_begin<S: TableFormatSource>(
        &mut self,
        src: &S,
        target: &TableTarget,
    ) -> Result<TableFetchHandle, SiftError> {
        match self.resolve_major(src, target)? {
            TableFormatMajor::F1 => self.f1.index_fetch_begin(target),
            TableFormatMajor::F2 => self.f2.index_fetch_begin(target),
        }
    }

    pub fn index_fetch_tuple(
        &mut self,
        fetch: TableFetchHandle,
        tid: u64,
    ) -> Result<bool, SiftError> {
        match fetch.major {
            TableFormatMajor::F1 => self.f1.index_fetch_tuple(fetch, tid),
            TableFormatMajor::F2 => self.f2.index_fetch_tuple(fetch, tid),
        }
    }

    pub fn index_fetch_end(&mut self, fetch: TableFetchHandle) -> Result<(), SiftError> {
        match fetch.major {
            TableFormatMajor::F1 => self.f1.index_fetch_end(fetch),
            TableFormatMajor::F2 => self.f2.index_fetch_end(fetch),
        }
    }

    pub fn tuple_insert<S: TableFormatSource>(
        &mut self,
        src: &S,
        target: &TableTarget,
        tid: u64,
    ) -> Result<(), SiftError> {
        match self.resolve_major(src, target)? {
            TableFormatMajor::F1 => self.f1.tuple_insert(target, tid),
            TableFormatMajor::F2 => self.f2.tuple_insert(target, tid),
        }
    }

    pub fn tuple_delete<S: TableFormatSource>(
        &mut self,
        src: &S,
        target: &TableTarget,
        tid: u64,
    ) -> Result<bool, SiftError> {
        match self.resolve_major(src, target)? {
            TableFormatMajor::F1 => self.f1.tuple_delete(target, tid),
            TableFormatMajor::F2 => self.f2.tuple_delete(target, tid),
        }
    }

    pub fn tuple_update<S: TableFormatSource>(
        &mut self,
        src: &S,
        target: &TableTarget,
        old_tid: u64,
        new_tid: u64,
    ) -> Result<bool, SiftError> {
        match self.resolve_major(src, target)? {
            TableFormatMajor::F1 => self.f1.tuple_update(target, old_tid, new_tid),
            TableFormatMajor::F2 => self.f2.tuple_update(target, old_tid, new_tid),
        }
    }

    pub fn relation_vacuum<S: TableFormatSource>(
        &mut self,
        src: &S,
        target: &TableTarget,
    ) -> Result<(), SiftError> {
        match self.resolve_major(src, target)? {
            TableFormatMajor::F1 => self.f1.relation_vacuum(target),
            TableFormatMajor::F2 => self.f2.relation_vacuum(target),
        }
    }

    /// Notifies every format on relation drop (`sift_tbl_dropping`) and returns
    /// any catalog tables to clean up immediately (temporary tables only).
    pub fn dropping(&mut self, relid: HostRelId, is_temp: bool) -> Vec<CatalogForgetTarget> {
        self.f1.dropping(relid);
        self.f2.dropping(relid);
        if is_temp {
            catalog_forget_targets(false)
        } else {
            Vec::new()
        }
    }
}

// ---------------------------------------------------------------------------
// `sift.table_option_values` & `sift.table_paths` trigger validation
// ---------------------------------------------------------------------------

/// Known per-table options for Format 1 (`table/f1/options.c`).
pub const F1_TABLE_OPTIONS: &[&str] = &[
    "write_buffer_limit",
    "dead_rewrite_pct",
    "vacuum_truncate",
    "compression",
    "key_order",
    "preagg",
    "rollup_columns",
    "rollup_leaves",
    "calendar_columns",
    "cube_minmax",
    "key_columns",
    "key_table",
    "hll_columns",
    "superunit",
    "auto_promote",
    "auto_defrag",
    "row_group_rows",
];

/// Known per-table options for Format 2 (`table/f2/options.c`).
pub const F2_TABLE_OPTIONS: &[&str] = &[
    "compression",
    "key_order",
    "preagg",
    "buckets",
    "sketches",
    "skip_index",
    "time_slice",
    "compact_l0_threshold",
    "dead_scale_factor",
    "vacuum_truncate",
    "cold_tier",
    "row_pack",
    "col_delta",
];

/// Row in `sift.table_option_values`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableOptionRow {
    pub relid: HostRelId,
    pub name: String,
    pub value: String,
}

/// Validates a `sift.table_option_values` option name and value for `major`.
pub fn validate_table_option(
    major: TableFormatMajor,
    name: &str,
    value: &str,
) -> Result<(), SiftError> {
    let key = name.trim().to_ascii_lowercase();
    let val = value.trim();
    let known = match major {
        TableFormatMajor::F1 => F1_TABLE_OPTIONS.contains(&key.as_str()),
        TableFormatMajor::F2 => {
            F2_TABLE_OPTIONS.contains(&key.as_str()) || F1_TABLE_OPTIONS.contains(&key.as_str())
        }
    };
    if !known {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "unknown sift_table option \"{name}\" for format major {}",
                major.as_u16()
            ),
        });
    }
    match key.as_str() {
        "key_order" => {
            if !val.is_empty() && val != "off" && val != "auto" {
                let _ = parse_key_order(val, true)?;
            }
        }
        "write_buffer_limit" => {
            check_int_opt(
                "write_buffer_limit",
                val,
                |v| (64..=1_048_576).contains(&v),
                "write_buffer_limit must be between 64 and 1048576",
            )?;
        }
        "dead_rewrite_pct" => {
            check_int_opt(
                "dead_rewrite_pct",
                val,
                |v| (0..=100).contains(&v),
                "dead_rewrite_pct must be between 0 and 100",
            )?;
        }
        "compact_l0_threshold" => {
            check_int_opt(
                "compact_l0_threshold",
                val,
                |v| v == -1 || v >= 2,
                "compact_l0_threshold must be -1 or at least 2",
            )?;
        }
        "dead_scale_factor" => {
            let v: f64 = val.parse().map_err(|_| SiftError::InvalidParam {
                msg: format!("invalid float \"{val}\" for dead_scale_factor"),
            })?;
            if !v.is_finite() || (v != -1.0 && !(0.0..=1.0).contains(&v)) {
                return Err(SiftError::InvalidParam {
                    msg: "dead_scale_factor must be -1 or between 0 and 1".to_owned(),
                });
            }
        }
        "vacuum_truncate" | "cube_minmax" | "key_table" | "auto_promote" | "auto_defrag"
        | "row_pack" | "col_delta" => {
            if !matches!(
                val.to_ascii_lowercase().as_str(),
                "true" | "false" | "on" | "off" | "1" | "0"
            ) {
                return Err(SiftError::InvalidParam {
                    msg: format!("invalid boolean \"{val}\" for {name}"),
                });
            }
        }
        "superunit" => {
            check_int_opt(
                "superunit",
                val,
                |v| v == 0 || (2..=256).contains(&v),
                "superunit must be 0 or between 2 and 256",
            )?;
        }
        "compression" => {
            for part in val.split(';') {
                let item = part.trim();
                if item.is_empty() {
                    continue;
                }
                let algo = item
                    .split_once('=')
                    .map_or(item, |(_, rhs)| rhs.trim())
                    .to_ascii_lowercase();
                let valid = matches!(
                    algo.as_str(),
                    "auto" | "none" | "off" | "lz4" | "zstd" | "encodings"
                ) || algo
                    .strip_prefix("zstd:")
                    .and_then(|s| s.parse::<i32>().ok())
                    .is_some_and(|lvl| (1..=22).contains(&lvl));
                if !valid {
                    return Err(SiftError::InvalidParam {
                        msg: format!("invalid compression value \"{val}\""),
                    });
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Row in `sift.table_paths`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TablePathsRow {
    pub relid: HostRelId,
    pub attno: HostAttrNum,
    pub spec: String,
}

/// Trigger DML event kind on `sift.table_paths` (`sift_table_paths_trg`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TablePathsTriggerEvent {
    Insert,
    Update,
    Delete,
}

/// Action plan emitted by [`validate_table_paths_trigger`] (`sift_table_paths_trg` in `table/am.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TablePathsTriggerAction {
    /// Target `sift_table` relations requiring `AccessExclusiveLock` + `paths_changed` flush
    /// and relcache invalidation.
    pub flush_relids: Vec<HostRelId>,
}

/// Validates a `BEFORE ROW` trigger change on `sift.table_paths` (`sift_table_paths_trg`).
pub fn validate_table_paths_trigger<F>(
    event: TablePathsTriggerEvent,
    old_row: Option<&TablePathsRow>,
    new_row: Option<&TablePathsRow>,
    mut is_sift_table: F,
) -> Result<TablePathsTriggerAction, SiftError>
where
    F: FnMut(HostRelId) -> bool,
{
    if let Some(row) = new_row {
        if !row.attno.is_valid() {
            return Err(SiftError::InvalidParam {
                msg: format!("sift.table_paths: invalid attribute number {}", row.attno.0),
            });
        }
        validate_table_paths_spec(&row.spec)?;
    }
    let mut flush_relids = Vec::new();
    let mut consider = |row: Option<&TablePathsRow>| {
        if let Some(r) = row
            && r.relid.is_valid()
            && is_sift_table(r.relid)
            && !flush_relids.contains(&r.relid)
        {
            flush_relids.push(r.relid);
        }
    };
    match event {
        TablePathsTriggerEvent::Insert => consider(new_row),
        TablePathsTriggerEvent::Delete => consider(old_row),
        TablePathsTriggerEvent::Update => {
            consider(old_row);
            consider(new_row);
        }
    }
    Ok(TablePathsTriggerAction { flush_relids })
}

fn check_int_opt(
    name: &str,
    val: &str,
    in_range: impl FnOnce(i32) -> bool,
    range_msg: &str,
) -> Result<(), SiftError> {
    let v: i32 = val.parse().map_err(|_| SiftError::InvalidParam {
        msg: format!("invalid integer \"{val}\" for {name}"),
    })?;
    if !in_range(v) {
        return Err(SiftError::InvalidParam {
            msg: range_msg.to_owned(),
        });
    }
    Ok(())
}

fn validate_table_paths_spec(spec: &str) -> Result<(), SiftError> {
    for item in spec.trim().split(',').filter(|_| !spec.trim().is_empty()) {
        let trimmed = item.trim();
        let path = trimmed.split_ascii_whitespace().next().unwrap_or("");
        if trimmed.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: format!("sift.table_paths: empty path entry in \"{spec}\""),
            });
        }
        if path.starts_with('.') || path.ends_with('.') {
            return Err(SiftError::InvalidParam {
                msg: format!("sift.table_paths: malformed path \"{path}\""),
            });
        }
    }
    Ok(())
}

/// PostgreSQL-compatible `hash_combine(a, b)` (`src/include/common/hashfn.h`).
#[inline]
#[must_use]
pub const fn pg_hash_combine(a: u32, b: u32) -> u32 {
    a ^ b
        .wrapping_add(0x9e37_79b9)
        .wrapping_add(a << 6)
        .wrapping_add(a >> 2)
}

/// Extracts explicit path declarations from a `paths` option value, stripping
/// any leading `auto` or `auto: ` prefix (`tbl_defaults_paths.rs`).
#[must_use]
pub fn explicit_paths_opt(opt: &[u8]) -> Option<&[u8]> {
    if opt.is_empty() {
        return None;
    }
    let tail = if opt.starts_with(b"auto") {
        if opt.len() == 4 {
            &[][..]
        } else if opt[4] == b':' {
            let mut rest = &opt[5..];
            while let Some((&b' ', next)) = rest.split_first() {
                rest = next;
            }
            rest
        } else {
            opt
        }
    } else {
        opt
    };
    if tail.is_empty() { None } else { Some(tail) }
}

/// Computes the 24-bit path identity tag and sub-path slice relative to `col_name`.
#[must_use]
pub fn path_identity_parts<'a>(
    path: &'a [u8],
    col_name: &[u8],
    kind: u8,
    store: u8,
    col_type: u8,
    flags: u32,
    parent: i16,
) -> (&'a [u8], u32) {
    use sift_abi::col::SIFT_COLK_SCALAR;
    use sift_abi::col::SIFT_COLS_INT;
    use sift_abi::col::SIFT_COLT_INT8;

    let below = path.strip_prefix(col_name).unwrap_or(path);
    let mut tag: u32 = (u32::from(kind) << 24)
        | (u32::from(store) << 16)
        | (u32::from(col_type) << 8)
        | (flags & 0xFF);
    if kind == SIFT_COLK_SCALAR
        && parent >= 0
        && store == SIFT_COLS_INT
        && col_type == SIFT_COLT_INT8
        && (flags & 0xFF) == 0
        && path.ends_with(b"[]")
    {
        tag |= 1u32 << 20;
    }
    (below, tag)
}

/// Collision result for [`check_path_hashes_distinct`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PathHashIssue {
    ZeroHash(usize),
    Duplicate(usize, usize),
}

/// Verifies that every 24-bit path hash in `hashes` is non-zero and pairwise distinct.
#[must_use]
pub fn check_path_hashes_distinct(hashes: &[u32]) -> Option<PathHashIssue> {
    let mut entries: Vec<(u32, usize)> = Vec::with_capacity(hashes.len());
    for (i, &h) in hashes.iter().enumerate() {
        if h == 0 {
            return Some(PathHashIssue::ZeroHash(i));
        }
        entries.push((h, i));
    }
    if entries.len() > 1 {
        entries.sort_unstable();
        for pair in entries.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Some(PathHashIssue::Duplicate(pair[0].1, pair[1].1));
            }
        }
    }
    None
}
