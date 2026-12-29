#![forbid(unsafe_code)]

//! Format-agnostic `sift_table` Table AM router, `new_file_major` upgrade /
//! no-downgrade invariant, and `sift.table_option_values` / `sift.table_paths`
//! trigger validation (`src/table/{am.c,dispatch.h,options_int.h}`).

use sift_host::SiftError;

/// Supported on-disk format majors for `sift_table` relations.
#[repr(u16)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum TableFormatMajor {
    F1 = 1,
    #[default]
    F2 = 2,
}

impl TableFormatMajor {
    /// All supported on-disk format majors in ascending version order.
    pub const ALL: &'static [Self] = &[Self::F1, Self::F2];

    #[inline]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    #[inline]
    pub const fn is_v2_or_newer(self) -> bool {
        self.as_u16() >= Self::F2.as_u16()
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

// ---------------------------------------------------------------------------
// `sift.table_option_values` & `sift.table_paths` trigger validation
// ---------------------------------------------------------------------------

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
