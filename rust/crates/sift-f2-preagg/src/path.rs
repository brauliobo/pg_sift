//! Path resolution & validation for preagg cube specs, including fact-level
//! shredded JSONB dimensions alongside `unnest` (`src/col/f2/preagg/path.c` +
//! commit `6e3157b1fd`).

use sift_host::SiftError;

use crate::wire::{
    DimKind, PreaggSketchSpec, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS, SketchKind,
};

/// Aggregate function declared in a preagg measure (`SiftPreaggMeasureFn`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum MeasureFn {
    CountStar = 0,
    Count = 1,
    Sum = 2,
    Avg = 3,
    Min = 4,
    Max = 5,
    CountDistinct = 6,
}

/// Column kind in a base columnar schema (`SiftColKind`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColKind {
    Scalar,
    Group,
}

/// Physical storage class of a base column (`SiftColStore`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColStore {
    Int,
    Str,
    F4,
    F8,
    Other,
}

/// Logical SQL type of a base column (`SiftColType`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColType {
    Bool,
    Int2,
    Int4,
    Int8,
    Float4,
    Float8,
    Numeric,
    Text,
    Uuid,
    Bytea,
    Date,
    Timestamp,
    Timestamptz,
    Other,
}

pub const PATH_FLAG_DERIVED: u32 = 1 << 0;
pub const PATH_FLAG_LOSSY: u32 = 1 << 1;
pub const PATH_FLAG_WIDE: u32 = 1 << 2;

/// Pure-Rust representation of `SiftColDef`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColDef {
    pub name: String,
    pub path: Option<String>,
    pub parent: Option<usize>,
    pub kind: ColKind,
    pub store: ColStore,
    pub col_type: ColType,
    pub scale: u8,
    pub lane: u8,
    pub flags: u32,
    pub is_map_key: bool,
}

impl ColDef {
    pub fn scalar(name: impl Into<String>, store: ColStore, col_type: ColType) -> Self {
        Self {
            name: name.into(),
            path: None,
            parent: None,
            kind: ColKind::Scalar,
            store,
            col_type,
            scale: 0,
            lane: 0,
            flags: 0,
            is_map_key: false,
        }
    }

    pub fn shredded(
        name: impl Into<String>,
        path: impl Into<String>,
        parent: Option<usize>,
        store: ColStore,
        col_type: ColType,
    ) -> Self {
        Self {
            name: name.into(),
            path: Some(path.into()),
            parent,
            kind: ColKind::Scalar,
            store,
            col_type,
            scale: 0,
            lane: 0,
            flags: 0,
            is_map_key: false,
        }
    }

    pub fn group(name: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            path: Some(path.into()),
            parent: None,
            kind: ColKind::Group,
            store: ColStore::Other,
            col_type: ColType::Other,
            scale: 0,
            lane: 0,
            flags: 0,
            is_map_key: false,
        }
    }

    #[inline]
    pub fn has_path(&self) -> bool {
        self.path.as_deref().is_some_and(|p| !p.is_empty())
    }

    #[inline]
    pub const fn is_wide(&self) -> bool {
        (self.flags & PATH_FLAG_WIDE) != 0
    }
}

/// Pure-Rust representation of `SiftColSchema`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ColSchema {
    pub cols: Vec<ColDef>,
}

/// Optional list-lookup join declaration (`SiftListLookupDecl`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ListLookupDecl {
    pub list_path: Option<String>,
    pub fk: String,
    pub raw: [Option<String>; 2],
    pub out: [Option<String>; 2],
    pub bypass: Option<String>,
}

/// One declared measure in a path spec (`SiftPreaggPathMeasure`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreaggPathMeasure {
    pub name: Option<String>,
    pub func: MeasureFn,
    pub fact: bool,
}

/// Input specification to [`validate_paths`] (`SiftPreaggPathSpec`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreaggPathSpec {
    pub unnest: Option<String>,
    pub dims: Vec<String>,
    pub measures: Vec<PreaggPathMeasure>,
    pub bucket: Option<String>,
    pub element_enum: Option<String>,
    pub cuts: [f64; 2],
    pub per_fact: bool,
    pub list_lookup: Option<ListLookupDecl>,
}

/// Resolved leaf indices produced by [`validate_paths`] (`SiftPreaggPaths`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreaggPaths {
    pub group: Option<usize>,
    pub dims: Vec<usize>,
    pub measures: Vec<Option<usize>>,
    pub bucket: Option<usize>,
    pub enum_leaf: Option<usize>,
    pub fk: Option<usize>,
    pub raw: [Option<usize>; 2],
    pub bypass: Option<usize>,
}

/// Resolves a group path such as `"items"` / `"items[]"` / `"items.*"` (`sift_preagg_find_group`).
pub fn find_group(base: &ColSchema, name: &str) -> Option<usize> {
    let wildcard_prefix = name.strip_suffix(".*");
    let mut array = None;
    for (i, leaf) in base.cols.iter().enumerate() {
        if leaf.kind != ColKind::Group || !leaf.has_path() {
            continue;
        }
        let path = leaf.path.as_deref().unwrap_or("");
        if path == name || path.strip_suffix("[]") == Some(name) {
            return Some(i);
        }
        if let Some(prefix) = wildcard_prefix
            && path.strip_suffix("[]") == Some(prefix)
        {
            array = Some(i);
        }
    }
    array
}

fn path_matches(leaf: &ColDef, group: Option<&str>, name: &str) -> bool {
    let Some(path) = leaf.path.as_deref().filter(|p| !p.is_empty()) else {
        return group.is_none() && leaf.name == name;
    };
    if path == name {
        return true;
    }
    if let Some(grp) = group
        && let Some(rest) = path.strip_prefix(grp)
    {
        if rest.strip_prefix('.') == Some(name) {
            return true;
        }
        if grp.ends_with(".*") {
            return (rest.is_empty() && name == "value") || (rest == "#key" && name == "key");
        }
    }
    false
}

/// Finds a scalar non-derived leaf under `parent` (`find_leaf`).
pub fn find_leaf(base: &ColSchema, parent: Option<usize>, name: &str) -> Option<usize> {
    if name.is_empty() {
        return None;
    }
    let group = parent
        .and_then(|p| base.cols.get(p))
        .and_then(|c| c.path.as_deref());
    for (i, leaf) in base.cols.iter().enumerate() {
        if leaf.parent == parent
            && leaf.kind == ColKind::Scalar
            && leaf.lane == 0
            && (leaf.flags & PATH_FLAG_DERIVED) == 0
            && path_matches(leaf, group, name)
        {
            return Some(i);
        }
    }
    None
}

/// Maps a column definition to its preagg dimension kind (`sift_preagg_dimension_kind`).
pub fn dimension_kind(d: &ColDef) -> Option<DimKind> {
    if d.is_wide() || (d.flags & PATH_FLAG_LOSSY) != 0 {
        return None;
    }
    if d.store == ColStore::Int {
        return Some(DimKind::Int64);
    }
    if d.store != ColStore::Str {
        return None;
    }
    match d.col_type {
        ColType::Text => Some(DimKind::Dict32),
        ColType::Uuid | ColType::Bytea => Some(DimKind::Image32),
        _ => None,
    }
}

/// Dimension kind eligible for filter pushdown (`sift_preagg_filter_kind`).
pub fn filter_kind(d: &ColDef) -> Option<DimKind> {
    let kind = dimension_kind(d)?;
    if kind == DimKind::Dict32 || (kind == DimKind::Int64 && d.col_type != ColType::Numeric) {
        Some(kind)
    } else {
        None
    }
}

/// True when a column leaf supports numeric preagg measures (`numeric_leaf`).
pub fn numeric_leaf(leaf: &ColDef) -> bool {
    !leaf.is_wide()
        && matches!(
            leaf.col_type,
            ColType::Int2 | ColType::Int4 | ColType::Int8 | ColType::Float4 | ColType::Float8
        )
        || (!leaf.is_wide() && leaf.col_type == ColType::Numeric && leaf.store == ColStore::Int)
}

fn measure_leaf(base: &ColSchema, group: Option<usize>, m: &PreaggPathMeasure) -> Option<usize> {
    let name = m.name.as_deref()?;
    let leaf = if m.fact {
        None
    } else {
        find_leaf(base, group, name)
    };
    if leaf.is_some() || m.func != MeasureFn::CountDistinct {
        return leaf;
    }
    let fact = find_leaf(base, None, name)?;
    (!base.cols[fact].has_path()).then_some(fact)
}

/// Validates option bucket cuts (`sift_preagg_bucket_check`).
pub fn bucket_check(col: &ColDef, name: &str, cuts: [f64; 2]) -> Result<(), SiftError> {
    if !cuts[0].is_finite() || !cuts[1].is_finite() || cuts[0] >= cuts[1] {
        return Err(SiftError::InvalidParam {
            msg: "buckets require two finite ascending cuts".to_owned(),
        });
    }
    if !matches!(col.store, ColStore::Int | ColStore::F4 | ColStore::F8) {
        return Err(SiftError::InvalidParam {
            msg: format!("bucket leaf \"{name}\" is not a number"),
        });
    }
    if col.store == ColStore::Int && col.scale > 0 {
        return Err(SiftError::InvalidParam {
            msg: format!("scaled numeric bucket leaf \"{name}\" is not supported"),
        });
    }
    let max_exact: f64 = 4_503_599_627_370_496.0; // 0x1p52
    if col.store == ColStore::Int
        && (cuts[0] != cuts[0].round_ties_even()
            || cuts[1] != cuts[1].round_ties_even()
            || cuts[0].abs() > max_exact
            || cuts[1].abs() > max_exact)
    {
        return Err(SiftError::InvalidParam {
            msg: format!("the cuts of the integer bucket leaf \"{name}\" must be integers"),
        });
    }
    Ok(())
}

fn validate_lookup_paths(
    base: &ColSchema,
    decl: &ListLookupDecl,
    out: &mut PreaggPaths,
) -> Result<(), SiftError> {
    let list = out
        .group
        .and_then(|g| base.cols.get(g))
        .and_then(|c| c.path.as_deref())
        .is_some_and(|p| p.ends_with("[]"));
    if !list
        || decl
            .list_path
            .as_deref()
            .is_some_and(|lp| find_group(base, lp) != out.group)
    {
        return Err(SiftError::InvalidParam {
            msg: "list_lookup must name the shredded list selected by unnest".to_owned(),
        });
    }
    let fk = find_leaf(base, None, &decl.fk);
    let fk_ok = fk.is_some_and(|idx| {
        let c = &base.cols[idx];
        !c.has_path() && matches!(c.col_type, ColType::Int2 | ColType::Int4 | ColType::Int8)
    });
    if !fk_ok {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "list_lookup foreign key \"{}\" is not an indexed integer column",
                decl.fk
            ),
        });
    }
    out.fk = fk;
    for i in 0..2 {
        if let Some(raw_name) = decl.raw[i].as_deref() {
            let r = find_leaf(base, out.group, raw_name);
            if !r.is_some_and(|idx| base.cols[idx].col_type == ColType::Text) {
                return Err(SiftError::InvalidParam {
                    msg: format!(
                        "list_lookup key \"{raw_name}\" is not a shredded text leaf of unnest"
                    ),
                });
            }
            out.raw[i] = r;
        }
    }
    if let Some(bypass_name) = decl.bypass.as_deref() {
        out.bypass = find_leaf(base, None, bypass_name);
        if out.bypass.is_none() || (decl.out[1].is_some() && out.raw[1].is_none()) {
            return Err(SiftError::InvalidParam {
                msg:
                    "list_lookup bypass requires an indexed row leaf and a raw key for each output"
                        .to_owned(),
            });
        }
    }
    Ok(())
}

/// Validates and resolves a preagg path specification (`sift_preagg_paths_validate`).
///
/// Mirrors commit `6e3157b1fd`: when `unnest` selects a group, a dimension not
/// found inside the unnest group falls back to a fact-level shredded JSONB path
/// (`parent == None && leaf.has_path()`, e.g. `doc2.k`).
pub fn validate_paths(base: &ColSchema, spec: &PreaggPathSpec) -> Result<PreaggPaths, SiftError> {
    let mut paths = PreaggPaths {
        group: None,
        dims: Vec::with_capacity(spec.dims.len()),
        measures: Vec::with_capacity(spec.measures.len()),
        bucket: None,
        enum_leaf: None,
        fk: None,
        raw: [None, None],
        bypass: None,
    };

    if let Some(unnest) = spec.unnest.as_deref() {
        let g = find_group(base, unnest).ok_or_else(|| SiftError::InvalidParam {
            msg: format!("unnest path \"{unnest}\" is not a group in the base paths"),
        })?;
        paths.group = Some(g);
    }
    if spec.per_fact && paths.group.is_none() {
        return Err(SiftError::InvalidParam {
            msg: "per_fact requires a shredded unnest group".to_owned(),
        });
    }
    if spec.dims.len() > SIFT_PREAGG_MAX_DIMS {
        return Err(SiftError::InvalidParam {
            msg: "too many preagg dimensions".to_owned(),
        });
    }

    for name in &spec.dims {
        let mut leaf = find_leaf(base, paths.group, name);
        if let Some(ll) = &spec.list_lookup {
            for (out_idx, out_name) in ll.out.iter().enumerate() {
                if out_name.as_deref() == Some(name.as_str()) {
                    leaf = Some(base.cols.len() + out_idx);
                }
            }
        }
        // Commit 6e3157b1fd: allow fact-level shredded JSONB dims (e.g. `doc2.k`)
        // alongside an `unnest` group.
        if leaf.is_none()
            && paths.group.is_some()
            && let Some(fact) = find_leaf(base, None, name)
            && base.cols[fact].has_path()
        {
            leaf = Some(fact);
        }
        let leaf_idx = leaf.ok_or_else(|| SiftError::InvalidParam {
            msg: format!("dimension \"{name}\" is not in the selected base paths"),
        })?;
        if leaf_idx < base.cols.len() && dimension_kind(&base.cols[leaf_idx]).is_none() {
            return Err(SiftError::InvalidParam {
                msg: format!("dimension \"{name}\" cannot be grouped in preagg cells"),
            });
        }
        if paths.dims.contains(&leaf_idx) {
            return Err(SiftError::InvalidParam {
                msg: format!("dimension \"{name}\" is listed more than once"),
            });
        }
        paths.dims.push(leaf_idx);
    }

    if spec.measures.len() > SIFT_PREAGG_MAX_MEAS {
        return Err(SiftError::InvalidParam {
            msg: "invalid number of preagg measures".to_owned(),
        });
    }
    for m in &spec.measures {
        if m.func == MeasureFn::CountStar {
            if m.name.is_some() {
                return Err(SiftError::InvalidParam {
                    msg: "count(*) takes no base leaf".to_owned(),
                });
            }
            paths.measures.push(None);
            continue;
        }
        let leaf_idx =
            measure_leaf(base, paths.group, m).ok_or_else(|| SiftError::InvalidParam {
                msg: format!(
                    "measure \"{}\" is not in the selected base paths",
                    m.name.as_deref().unwrap_or("")
                ),
            })?;
        if m.func != MeasureFn::Count
            && m.func != MeasureFn::CountDistinct
            && !numeric_leaf(&base.cols[leaf_idx])
        {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "measure \"{}\" requires a numeric base leaf",
                    m.name.as_deref().unwrap_or("")
                ),
            });
        }
        paths.measures.push(Some(leaf_idx));
    }

    if let Some(bucket_name) = spec.bucket.as_deref() {
        let b =
            find_leaf(base, paths.group, bucket_name).ok_or_else(|| SiftError::InvalidParam {
                msg: format!(
                    "bucket \"{bucket_name}\" is not a numeric leaf of the selected base paths"
                ),
            })?;
        if !numeric_leaf(&base.cols[b]) {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "bucket \"{bucket_name}\" is not a numeric leaf of the selected base paths"
                ),
            });
        }
        bucket_check(&base.cols[b], bucket_name, spec.cuts)?;
        paths.bucket = Some(b);
    }

    if let Some(ll) = &spec.list_lookup {
        validate_lookup_paths(base, ll, &mut paths)?;
    }

    if let Some(enum_name) = spec.element_enum.as_deref() {
        let el = find_leaf(base, paths.group, enum_name);
        let is_list = paths
            .group
            .and_then(|g| base.cols.get(g))
            .and_then(|c| c.path.as_deref())
            .is_some_and(|p| p.ends_with("[]"));
        let ok = spec.per_fact
            && is_list
            && el.is_some_and(|idx| dimension_kind(&base.cols[idx]) == Some(DimKind::Dict32));
        if !ok {
            return Err(SiftError::InvalidParam {
                msg: "element_enum requires a shredded text leaf of a per_fact list.".to_owned(),
            });
        }
        paths.enum_leaf = el;
    }

    Ok(paths)
}

/// Validates and resolves a sketch column path (`sift_preagg_sketch_path`).
pub fn validate_sketch_path(
    base: &ColSchema,
    group: Option<usize>,
    name: &str,
    kll: bool,
    k: u16,
) -> Result<PreaggSketchSpec, SiftError> {
    let leaf = find_leaf(base, group, name).ok_or_else(|| SiftError::InvalidParam {
        msg: format!("sketch \"{name}\" is not a supported leaf of the selected base paths"),
    })?;
    let d = &base.cols[leaf];
    if d.is_wide() {
        return Err(SiftError::InvalidParam {
            msg: format!("sketch \"{name}\" is not a supported leaf of the selected base paths"),
        });
    }
    let kind = if kll {
        match d.col_type {
            ColType::Date => Some(SketchKind::KllDate),
            ColType::Timestamp | ColType::Timestamptz => Some(SketchKind::KllTimestamp),
            _ if numeric_leaf(d) => Some(SketchKind::Kll),
            _ => None,
        }
    } else if d.store == ColStore::Str && matches!(d.col_type, ColType::Text | ColType::Uuid) {
        Some(SketchKind::HllBytes)
    } else if matches!(d.col_type, ColType::Int2 | ColType::Int4 | ColType::Date) {
        Some(SketchKind::Hll32)
    } else if matches!(
        d.col_type,
        ColType::Int8 | ColType::Timestamp | ColType::Timestamptz
    ) {
        Some(SketchKind::Hll64)
    } else {
        None
    };
    let spec = PreaggSketchSpec {
        leaf: leaf as u16,
        kind: kind.map_or(0, |k| k as u16),
        k: if kll { k } else { 0 },
        pad: 0,
    };
    if !spec.is_valid(base.cols.len()) {
        return Err(SiftError::InvalidParam {
            msg: format!("sketch \"{name}\" has an unsupported type or parameter"),
        });
    }
    Ok(spec)
}
