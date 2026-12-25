//! Online schema evolution (`SiftF2ColMap`), fast defaults, JSONB declared
//! paths, and DDL/publication guards (`src/table/f2/{ddl,defaults,paths}.c`).

use std::collections::{HashMap, HashSet};

use sift_f2_l0::Cell;
use sift_f2_part::{DefaultKind, DefaultVal, SchemaDefaults};
use sift_f2_wire::page::crc32c;
use sift_granule::ColKind;
use sift_host::SiftError;

/// Maximum columns allowed in a Format 2 `sift_table` (`SIFT_TBL_F2_MAX_COLS`).
pub const SIFT_TBL_F2_MAX_COLS: usize = 1600;

/// Schema-mapping mode for one current leaf relative to an older immutable part.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColMapMode {
    /// Physical column matches current leaf identity and storage kind directly.
    Direct = 0,
    /// Attribute was added after the part was written: synthesize `missing_cell`.
    Missing = 1,
    /// Numeric/integer scale widening (`N64` rescaling from `old_scale` to `new_scale`).
    WidenN64 = 2,
    /// Storage kind changed (e.g., `Int -> Float`, `Int -> Str`, `Float -> Str`).
    Recast = 3,
}

/// Persistent identity of a column/leaf inside a part's `SEC_SCHEMA`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct F2ColIdentity {
    /// 1-based PostgreSQL `attnum`.
    pub attnum: i16,
    /// Column storage kind (`Int`, `Float`, `Str`).
    pub kind: ColKind,
    /// Decimal scale (for fixed-scale `numeric` columns; `0` otherwise).
    pub scale: u8,
    /// Path leaf flags (`0` for base column, non-zero for JSONB declared path leaf).
    pub path_flags: u8,
    /// 16-bit path identity hash (`0` for base column).
    pub path_hash16: u16,
}

impl F2ColIdentity {
    pub const fn base(attnum: i16, kind: ColKind) -> Self {
        Self {
            attnum,
            kind,
            scale: 0,
            path_flags: 0,
            path_hash16: 0,
        }
    }

    pub const fn with_scale(mut self, scale: u8) -> Self {
        self.scale = scale;
        self
    }

    pub const fn path_leaf(attnum: i16, kind: ColKind, path_flags: u8, path_hash16: u16) -> Self {
        Self {
            attnum,
            kind,
            scale: 0,
            path_flags,
            path_hash16,
        }
    }

    /// Returns true if two identities refer to the same logical column or JSONB path leaf.
    #[inline]
    pub const fn same_logical(self, other: Self) -> bool {
        self.attnum == other.attnum
            && self.path_flags == other.path_flags
            && self.path_hash16 == other.path_hash16
    }
}

/// Table-level column descriptor including current default for `ALTER TABLE ADD COLUMN`.
#[derive(Clone, Debug, PartialEq)]
pub struct TableColSpec {
    pub id: F2ColIdentity,
    pub name: String,
    pub dropped: bool,
    pub default_cell: Cell,
}

impl TableColSpec {
    pub fn new(attnum: i16, name: impl Into<String>, kind: ColKind) -> Self {
        Self {
            id: F2ColIdentity::base(attnum, kind),
            name: name.into(),
            dropped: false,
            default_cell: Cell::null(),
        }
    }

    pub fn with_scale(mut self, scale: u8) -> Self {
        self.id.scale = scale;
        self
    }

    pub fn with_default(mut self, cell: Cell) -> Self {
        self.default_cell = cell;
        self
    }

    pub fn as_dropped(mut self) -> Self {
        self.dropped = true;
        self
    }
}

/// Online schema evolution mapping between a part's physical columns and the
/// table's current schema (`SiftF2ColMap`).
#[derive(Clone, Debug, PartialEq)]
pub struct F2ColMap {
    pub cur_ncols: u16,
    pub has_missing: bool,
    pub phys_ncols: usize,
    /// `leaf_of_phys[c]`: current leaf index for physical column `c`, or `-1` if dropped.
    pub leaf_of_phys: Vec<i16>,
    /// `phys_col[leaf]`: physical column index in the part, or `-1` if `Missing`.
    pub phys_col: Vec<i16>,
    pub mode: Vec<ColMapMode>,
    pub old_scale: Vec<u8>,
    pub new_scale: Vec<u8>,
    pub phys_kind: Vec<ColKind>,
    pub cur_kind: Vec<ColKind>,
    pub missing_cell: Vec<Cell>,
}

impl F2ColMap {
    /// Builds a schema map from `part_cols` (with optional `part_defaults`) to
    /// `cur_cols`. Returns `None` when the part matches `cur_cols` 1:1 directly.
    pub fn build(
        cur_cols: &[TableColSpec],
        part_cols: &[F2ColIdentity],
        part_defaults: Option<&SchemaDefaults>,
    ) -> Option<Self> {
        let cur_n = cur_cols.len();
        let phys_n = part_cols.len();
        let mut leaf_of_phys = vec![-1i16; phys_n];
        let mut phys_col = vec![-1i16; cur_n];
        let mut mode = vec![ColMapMode::Missing; cur_n];
        let mut old_scale = vec![0u8; cur_n];
        let mut new_scale = vec![0u8; cur_n];
        let mut phys_kind = vec![ColKind::Int; cur_n];
        let mut cur_kind = Vec::with_capacity(cur_n);
        let mut missing_cell = Vec::with_capacity(cur_n);

        let mut identity = cur_n == phys_n;
        let mut has_missing = false;

        for (leaf, spec) in cur_cols.iter().enumerate() {
            cur_kind.push(spec.id.kind);
            new_scale[leaf] = spec.id.scale;

            if spec.dropped {
                mode[leaf] = ColMapMode::Missing;
                missing_cell.push(Cell::null());
                has_missing = true;
                identity = false;
                continue;
            }

            if let Some(pidx) = part_cols.iter().position(|p| p.same_logical(spec.id)) {
                let p = part_cols[pidx];
                leaf_of_phys[pidx] = leaf as i16;
                phys_col[leaf] = pidx as i16;
                old_scale[leaf] = p.scale;
                phys_kind[leaf] = p.kind;
                missing_cell.push(Cell::null());

                if pidx != leaf {
                    identity = false;
                }
                if p.kind == spec.id.kind && p.scale == spec.id.scale {
                    mode[leaf] = ColMapMode::Direct;
                } else if p.kind == ColKind::Int
                    && spec.id.kind == ColKind::Int
                    && spec.id.scale > p.scale
                {
                    mode[leaf] = ColMapMode::WidenN64;
                    identity = false;
                } else {
                    mode[leaf] = ColMapMode::Recast;
                    identity = false;
                }
            } else {
                mode[leaf] = ColMapMode::Missing;
                has_missing = true;
                identity = false;
                let fallback = part_defaults
                    .and_then(|d| lookup_schema_default(d, spec.id.attnum))
                    .unwrap_or_else(|| spec.default_cell.clone());
                missing_cell.push(fallback);
            }
        }

        if identity {
            return None;
        }

        Some(Self {
            cur_ncols: cur_n as u16,
            has_missing,
            phys_ncols: phys_n,
            leaf_of_phys,
            phys_col,
            mode,
            old_scale,
            new_scale,
            phys_kind,
            cur_kind,
            missing_cell,
        })
    }

    /// Physical column index for direct pass-through, or `None` if transformed/missing.
    #[inline]
    pub fn direct_col(&self, leaf: usize) -> Option<usize> {
        if self.mode.get(leaf).copied() == Some(ColMapMode::Direct) {
            usize::try_from(self.phys_col[leaf]).ok()
        } else {
            None
        }
    }

    /// Maps a physical cell (or `None` when `Missing`) into the current schema's `Cell`.
    pub fn map_cell(&self, leaf: usize, phys: Option<&Cell>) -> Result<Cell, SiftError> {
        let Some(&m) = self.mode.get(leaf) else {
            return Err(crate::invalid(format!("leaf {leaf} out of range")));
        };
        match m {
            ColMapMode::Missing => Ok(self.missing_cell[leaf].clone()),
            ColMapMode::Direct => Ok(phys.cloned().unwrap_or_else(Cell::null)),
            ColMapMode::WidenN64 => {
                let Some(c) = phys else {
                    return Ok(Cell::null());
                };
                if c.isnull {
                    return Ok(Cell::null());
                }
                let diff = u32::from(self.new_scale[leaf].saturating_sub(self.old_scale[leaf]));
                let factor = 10_i64.checked_pow(diff).ok_or_else(|| SiftError::Range {
                    msg: "numeric scale widening overflow".to_owned(),
                })?;
                let widened = c.i.checked_mul(factor).ok_or_else(|| SiftError::Range {
                    msg: "numeric value overflow during scale widening".to_owned(),
                })?;
                Ok(Cell::int(widened))
            }
            ColMapMode::Recast => {
                let Some(c) = phys else {
                    return Ok(Cell::null());
                };
                if c.isnull {
                    return Ok(Cell::null());
                }
                recast_cell(
                    c,
                    self.phys_kind[leaf],
                    self.cur_kind[leaf],
                    self.old_scale[leaf],
                )
            }
        }
    }
}

fn lookup_schema_default(defs: &SchemaDefaults, attnum: i16) -> Option<Cell> {
    let val = defs.entries.iter().find(|e| e.attnum == attnum)?;
    if val.isnull {
        return Some(Cell::null());
    }
    match val.kind {
        DefaultKind::Int => Some(Cell::int(val.int_val)),
        DefaultKind::F8 => Some(Cell::f8(val.f8_val)),
        DefaultKind::Str => Some(Cell::bytes(val.str_val.clone())),
    }
}

/// Converts table column specs with non-null defaults or dropped attributes into
/// a serializable [`SchemaDefaults`] payload for `SEC_SCHEMA_DEFAULTS`.
pub fn build_schema_defaults(cur_cols: &[TableColSpec]) -> Option<SchemaDefaults> {
    let mut defs = SchemaDefaults::new();
    let mut sorted: Vec<&TableColSpec> = cur_cols.iter().collect();
    sorted.sort_by_key(|c| c.id.attnum);
    for c in sorted {
        if c.dropped {
            let _ = defs.add_dropped(c.id.attnum);
            continue;
        }
        if !c.default_cell.isnull {
            let dv = match c.id.kind {
                ColKind::Int => DefaultVal::int(c.id.attnum, c.default_cell.i),
                ColKind::F8 => DefaultVal::f8(c.id.attnum, c.default_cell.f),
                ColKind::Str => DefaultVal::bytes(c.id.attnum, c.default_cell.s.clone()),
            };
            let _ = defs.add(dv);
        }
    }
    if defs.entries.is_empty() && defs.dropped.is_empty() {
        return None;
    }
    Some(defs)
}

fn recast_cell(c: &Cell, from: ColKind, to: ColKind, old_scale: u8) -> Result<Cell, SiftError> {
    match (from, to) {
        (ColKind::Int, ColKind::F8) => {
            let v = if old_scale > 0 {
                (c.i as f64) / 10_f64.powi(i32::from(old_scale))
            } else {
                c.i as f64
            };
            Ok(Cell::f8(v))
        }
        (ColKind::Int, ColKind::Str) => Ok(Cell::str_val(&c.i.to_string())),
        (ColKind::F8, ColKind::Int) => Ok(Cell::int(c.f.round() as i64)),
        (ColKind::F8, ColKind::Str) => Ok(Cell::str_val(&c.f.to_string())),
        (ColKind::Str, ColKind::Int) => {
            let s = core::str::from_utf8(&c.s).map_err(|_| SiftError::Encoding {
                msg: "invalid UTF-8 during string-to-int recast".to_owned(),
            })?;
            let v = s.trim().parse::<i64>().map_err(|_| SiftError::Range {
                msg: format!("cannot recast \"{s}\" to integer"),
            })?;
            Ok(Cell::int(v))
        }
        (ColKind::Str, ColKind::F8) => {
            let s = core::str::from_utf8(&c.s).map_err(|_| SiftError::Encoding {
                msg: "invalid UTF-8 during string-to-float recast".to_owned(),
            })?;
            let v = s.trim().parse::<f64>().map_err(|_| SiftError::Range {
                msg: format!("cannot recast \"{s}\" to float"),
            })?;
            Ok(Cell::f8(v))
        }
        (a, b) if a == b => Ok(c.clone()),
        _ => Err(SiftError::unsupported(
            format!("recast from {from:?} to {to:?} is not supported"),
            "Rewrite the table when performing incompatible type changes.",
        )),
    }
}

/// One declared JSONB path leaf (`table/f2/paths.c`).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct DeclaredPath {
    pub attnum: i16,
    pub path: String,
    pub kind: ColKind,
    pub flags: u8,
    pub hash16: u16,
}

impl DeclaredPath {
    pub fn new(attnum: i16, path: impl Into<String>, kind: ColKind, is_elem: bool) -> Self {
        let path = path.into();
        let hash = crc32c(path.as_bytes());
        let hash16 = ((hash ^ (hash >> 16)) & 0xFFFF) as u16;
        let flags = if is_elem { 0x03 } else { 0x01 };
        Self {
            attnum,
            path,
            kind,
            flags,
            hash16,
        }
    }

    pub const fn identity(&self) -> F2ColIdentity {
        F2ColIdentity::path_leaf(self.attnum, self.kind, self.flags, self.hash16)
    }
}

/// Declared JSONB path registry and per-part readiness tracker (`f2_paths.c`).
#[derive(Clone, Debug, Default)]
pub struct DeclaredPathSet {
    pub paths: Vec<DeclaredPath>,
    /// Part generations known to contain every declared path leaf.
    pub ready_parts: HashSet<u64>,
    pub by_attnum: HashMap<i16, Vec<usize>>,
}

impl DeclaredPathSet {
    /// Parses a comma-separated path specification (`"col.a.b:int, col.tags[]:text"`).
    pub fn parse(spec: &str, col_lookup: &HashMap<String, i16>) -> Result<Self, SiftError> {
        let mut set = Self::default();
        for raw_item in spec.split(',') {
            let item = raw_item.trim();
            if item.is_empty() {
                continue;
            }
            let (path_part, kind_str) = match item.split_once(':') {
                Some((p, k)) => (p.trim(), k.trim().to_ascii_lowercase()),
                None => (item, "text".to_owned()),
            };
            let (col_name, sub_path) =
                path_part.split_once('.').ok_or_else(|| SiftError::Syntax {
                    msg: format!("declared path \"{item}\" must have the form column.path[:type]"),
                })?;
            let &attnum =
                col_lookup
                    .get(col_name.trim())
                    .ok_or_else(|| SiftError::InvalidParam {
                        msg: format!("declared path references unknown column \"{col_name}\""),
                    })?;
            let kind = match kind_str.as_str() {
                "int" | "int8" | "bigint" | "bool" | "numeric" => ColKind::Int,
                "float" | "float8" | "double" => ColKind::F8,
                "text" | "str" | "string" | "jsonb" => ColKind::Str,
                _ => {
                    return Err(SiftError::InvalidParam {
                        msg: format!("unknown declared path type \"{kind_str}\""),
                    });
                }
            };
            let is_elem = sub_path.contains("[]");
            let idx = set.paths.len();
            set.paths
                .push(DeclaredPath::new(attnum, sub_path, kind, is_elem));
            set.by_attnum.entry(attnum).or_default().push(idx);
        }
        Ok(set)
    }

    /// Marks `part_gen` as containing all currently declared paths.
    pub fn mark_part_ready(&mut self, part_gen: u64) {
        self.ready_parts.insert(part_gen);
    }

    /// Returns true if every part generation in `part_gens` has all declared paths.
    pub fn all_parts_ready(&self, part_gens: &[u64]) -> bool {
        self.paths.is_empty() || part_gens.iter().all(|g| self.ready_parts.contains(g))
    }

    /// Checks total column + path leaf count does not exceed `SIFT_TBL_F2_MAX_COLS`.
    pub fn check_ncols(&self, base_ncols: usize) -> Result<(), SiftError> {
        let total = base_ncols.saturating_add(self.paths.len());
        if total > SIFT_TBL_F2_MAX_COLS {
            return Err(SiftError::limit(
                format!("table leaf count {total} exceeds limit {SIFT_TBL_F2_MAX_COLS}"),
                "Reduce the number of columns or declared JSONB paths.",
            ));
        }
        Ok(())
    }
}

/// Publication guard (`EXT-04`, `sift_tbl_f2_guard_publication`).
pub fn guard_publication(in_publication: bool, pg_sift_preloaded: bool) -> Result<(), SiftError> {
    if in_publication && !pg_sift_preloaded {
        return Err(SiftError::unsupported(
            "sift_table in a logical publication requires pg_sift in shared_preload_libraries",
            "Add pg_sift to shared_preload_libraries and restart the server.",
        ));
    }
    Ok(())
}
