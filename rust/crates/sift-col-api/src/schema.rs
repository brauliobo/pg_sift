#![forbid(unsafe_code)]

//! Format-neutral column schema, leaf definitions, values, connection stamps,
//! and planner index metadata (`src/col/api/{schema.h,leaf.h,meta.h}`).

use sift_abi::bytes::{i16_at, u16_at, u32_at};
use sift_host::SiftError;

use crate::format::{SIFT_COL_MAX_COLS, SIFT_COL_MAX_LANES};

/// Serialized `SCHEMA` section magic (`"COLS"`).
pub const SCHEMA_MAGIC: u32 = 0x534C_4F43;

/// Leaf definition flags (`SIFT_COLD_*` in `src/col/api/leaf.h`).
pub use sift_abi::col::{
    SIFT_COLD_CODED, SIFT_COLD_DERIVED, SIFT_COLD_FOUND, SIFT_COLD_LOSSY, SIFT_COLD_NET,
    SIFT_COLD_NOIMAGE, SIFT_COLD_SCOPE, SIFT_COLD_SHAPE,
};

/// Shape head kinds (`SIFT_COL_SHAPE_*`).
pub const SIFT_COL_SHAPE_RANGE: u8 = 1;
pub const SIFT_COL_SHAPE_INET: u8 = 2;

/// JSON / overflow value type tags (`SIFT_COLTAG_*` in `src/col/api/leaf.h`).
pub use sift_abi::col::{SIFT_COLTAG_JNULL, SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE};

/// Leaf structural kind (`SiftColKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ColKind {
    #[default]
    Scalar = 1,
    Group = 2,
}

impl ColKind {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Scalar),
            2 => Some(Self::Group),
            _ => None,
        }
    }
}

/// Storage class of a leaf (`SiftColStore` in `src/col/api/leaf.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ColStore {
    #[default]
    Int = 1,
    F4 = 2,
    F8 = 3,
    Str = 4,
    Var = 5,
}

impl ColStore {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Int),
            2 => Some(Self::F4),
            3 => Some(Self::F8),
            4 => Some(Self::Str),
            5 => Some(Self::Var),
            _ => None,
        }
    }
}

/// Logical column type tag (`SiftColType` in `src/col/api/leaf.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ColType {
    #[default]
    Other = 0,
    Bool = 1,
    Int2 = 2,
    Int4 = 3,
    Int8 = 4,
    Float4 = 5,
    Float8 = 6,
    Numeric = 7,
    Text = 8,
    Bytea = 9,
    Date = 10,
    Timestamp = 11,
    Timestamptz = 12,
    Uuid = 13,
    Jsonb = 14,
    Money = 15,
    Interval = 16,
    Time = 17,
    Enum = 18,
    Varlena = 19,
    Macaddr = 20,
    Macaddr8 = 21,
    Timetz = 22,
}

impl ColType {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Other),
            1 => Some(Self::Bool),
            2 => Some(Self::Int2),
            3 => Some(Self::Int4),
            4 => Some(Self::Int8),
            5 => Some(Self::Float4),
            6 => Some(Self::Float8),
            7 => Some(Self::Numeric),
            8 => Some(Self::Text),
            9 => Some(Self::Bytea),
            10 => Some(Self::Date),
            11 => Some(Self::Timestamp),
            12 => Some(Self::Timestamptz),
            13 => Some(Self::Uuid),
            14 => Some(Self::Jsonb),
            15 => Some(Self::Money),
            16 => Some(Self::Interval),
            17 => Some(Self::Time),
            18 => Some(Self::Enum),
            19 => Some(Self::Varlena),
            20 => Some(Self::Macaddr),
            21 => Some(Self::Macaddr8),
            22 => Some(Self::Timetz),
            _ => None,
        }
    }
}

/// One leaf column descriptor (`SiftColDef`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: ColKind,
    pub store: ColStore,
    pub flags: u16,
    pub attno: i16,
    pub col_type: ColType,
    pub path: String,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub name: Option<String>,
}

impl ColDef {
    /// Constructs a top-level `Group` leaf (element counts of an array of objects).
    pub fn group(id: i16, attno: i16, path: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id,
            parent: -1,
            kind: ColKind::Group,
            store: ColStore::Int,
            flags: 0,
            attno,
            col_type: ColType::Int4,
            path: path.into(),
            scale: 0,
            lanes: 0,
            lane: 0,
            name: Some(name.into()),
        }
    }

    #[inline]
    pub(crate) fn has_path(&self) -> bool {
        !self.path.is_empty()
    }

    #[inline]
    pub(crate) fn has_kinds(&self) -> bool {
        self.store != ColStore::Var
            && self.has_path()
            && self.lane == 0
            && (self.flags & SIFT_COLD_DERIVED) == 0
    }

    #[inline]
    pub(crate) const fn is_image(&self) -> bool {
        matches!(
            self.col_type,
            ColType::Varlena | ColType::Macaddr | ColType::Macaddr8 | ColType::Timetz
        ) || (matches!(self.store, ColStore::Str)
            && matches!(self.col_type, ColType::Uuid | ColType::Bytea))
    }

    #[inline]
    pub(crate) const fn needs_wide(&self) -> bool {
        self.lanes > 0
            || self.lane > 0
            || matches!(
                self.col_type,
                ColType::Money | ColType::Interval | ColType::Time | ColType::Enum
            )
            || self.is_image()
    }

    #[inline]
    pub(crate) const fn shape_kind(&self) -> u8 {
        if self.lane != 0
            || !matches!(self.col_type, ColType::Varlena)
            || (self.flags & SIFT_COLD_SHAPE) == 0
        {
            return 0;
        }
        if (self.flags & SIFT_COLD_NET) != 0 {
            SIFT_COL_SHAPE_INET
        } else if self.lanes == 3 {
            SIFT_COL_SHAPE_RANGE
        } else {
            0
        }
    }
}

/// Validated, format-neutral column schema (`SiftColSchema`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColSchema {
    pub cols: Vec<ColDef>,
    pub ngroups: usize,
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
    /// `child_off[g]..child_off[g + 1]` indexes into `children` for group leaf `g`.
    pub child_off: Vec<usize>,
    pub children: Vec<i16>,
    /// Deterministic structural hash (ids, kinds, stores, types, attnos, parents, paths).
    pub hash: u32,
}

impl ColSchema {
    /// Validates and builds a [`ColSchema`] (`sift_cschema_create`).
    pub fn create(defs: Vec<ColDef>) -> Result<Self, SiftError> {
        let n = defs.len();
        if n == 0 || n > SIFT_COL_MAX_COLS {
            return Err(SiftError::InvalidParam {
                msg: format!("schema must have 1..={SIFT_COL_MAX_COLS} leaves, got {n}"),
            });
        }
        let mut ngroups = 0usize;
        let mut child_counts = vec![0usize; n];
        let mut contain = false;
        let mut wide = false;
        let mut kinds = false;
        let mut connected = false;
        let mut coded = false;
        let mut scoped = false;

        for (i, d) in defs.iter().enumerate() {
            if d.id != i as i16 {
                return Err(SiftError::InvalidParam {
                    msg: format!("leaf {i} has non-sequential id {}", d.id),
                });
            }
            if d.lanes > SIFT_COL_MAX_LANES || d.lane >= SIFT_COL_MAX_LANES {
                return Err(SiftError::InvalidParam {
                    msg: format!("leaf {i} lane metadata out of range"),
                });
            }
            if d.kind == ColKind::Group {
                if d.parent != -1 {
                    return Err(SiftError::InvalidParam {
                        msg: format!("group leaf {i} must be top-level (parent == -1)"),
                    });
                }
                ngroups += 1;
            } else if d.parent >= 0 {
                let p = d.parent as usize;
                if p >= i || defs[p].kind != ColKind::Group {
                    return Err(SiftError::InvalidParam {
                        msg: format!("child leaf {i} parent {p} is not an earlier GROUP leaf"),
                    });
                }
                child_counts[p] += 1;
            } else if d.parent != -1 {
                return Err(SiftError::InvalidParam {
                    msg: format!("leaf {i} has invalid parent {}", d.parent),
                });
            }
            contain |= d.shape_kind() != 0;
            wide |= d.needs_wide();
            kinds |= d.has_kinds();
            connected |= (d.flags & SIFT_COLD_FOUND) != 0;
            coded |= (d.flags & SIFT_COLD_CODED) != 0;
            scoped |= (d.flags & SIFT_COLD_SCOPE) != 0;
        }

        let mut child_off = vec![0usize; n + 1];
        for i in 0..n {
            child_off[i + 1] = child_off[i] + child_counts[i];
        }
        let mut children = vec![0i16; child_off[n]];
        let mut cursor = child_off[..n].to_vec();
        for d in &defs {
            if d.parent >= 0 {
                let p = d.parent as usize;
                children[cursor[p]] = d.id;
                cursor[p] += 1;
            }
        }
        let hash = compute_schema_hash(&defs);
        Ok(Self {
            cols: defs,
            ngroups,
            contain,
            wide,
            kinds,
            connected,
            coded,
            scoped,
            child_off,
            children,
            hash,
        })
    }

    #[inline]
    pub fn ncols(&self) -> usize {
        self.cols.len()
    }

    /// Parses a `COLS` schema section (`sift_cschema_parse`).
    pub fn parse(data: &[u8]) -> Result<Self, SiftError> {
        let bad = |msg: String| SiftError::CorruptIndex {
            msg,
            detail: String::new(),
        };
        if data.len() < 12 {
            return Err(bad("COLS schema section truncated".to_owned()));
        }
        let magic = u32_at(data, 0);
        let ncols = u32_at(data, 4) as usize;
        let stored_hash = u32_at(data, 8);
        if magic != SCHEMA_MAGIC || ncols == 0 || ncols > SIFT_COL_MAX_COLS {
            return Err(bad(format!(
                "invalid COLS header (magic=0x{magic:08x}, ncols={ncols})"
            )));
        }
        let mut pos = 12usize;
        let mut defs = Vec::with_capacity(ncols);
        for _ in 0..ncols {
            let chunk = data
                .get(pos..pos + 16)
                .ok_or_else(|| bad("COLS leaf entry truncated".to_owned()))?;
            let id = i16_at(chunk, 0);
            let parent = i16_at(chunk, 2);
            let kind = ColKind::from_u8(chunk[4])
                .ok_or_else(|| bad(format!("invalid ColKind {}", chunk[4])))?;
            let store = ColStore::from_u8(chunk[5])
                .ok_or_else(|| bad(format!("invalid ColStore {}", chunk[5])))?;
            let flags = u16_at(chunk, 6);
            let attno = i16_at(chunk, 8);
            let col_type = ColType::from_u8(chunk[10])
                .ok_or_else(|| bad(format!("invalid ColType {}", chunk[10])))?;
            let plen = u16_at(chunk, 14) as usize;
            pos += 16;
            let pslice = data
                .get(pos..pos + plen)
                .ok_or_else(|| bad("COLS leaf path truncated".to_owned()))?;
            let path = std::str::from_utf8(pslice)
                .map_err(|_| bad("COLS leaf path invalid UTF-8".to_owned()))?
                .to_owned();
            pos += plen;
            defs.push(ColDef {
                id,
                parent,
                kind,
                store,
                flags,
                attno,
                col_type,
                path,
                scale: chunk[11],
                lanes: chunk[12],
                lane: chunk[13],
                name: None,
            });
        }
        let schema = Self::create(defs)?;
        if schema.hash != stored_hash {
            return Err(bad(format!(
                "COLS schema hash mismatch (stored=0x{stored_hash:08x}, computed=0x{:08x})",
                schema.hash
            )));
        }
        Ok(schema)
    }
}

fn compute_schema_hash(defs: &[ColDef]) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
    };
    for d in defs {
        mix(&d.id.to_le_bytes());
        mix(&d.parent.to_le_bytes());
        mix(&[
            d.kind as u8,
            d.store as u8,
            d.col_type as u8,
            d.scale,
            d.lanes,
            d.lane,
        ]);
        mix(&d.attno.to_le_bytes());
        mix(d.path.as_bytes());
        mix(&[0]);
    }
    h
}

/// Scalar leaf value or predicate constant (`SiftColValue`).
#[derive(Clone, Debug, PartialEq)]
pub enum ColScalar {
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
}

/// Complete leaf value including NULL, overflow, wide low-word, and JSON tag (`SiftColValue`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColValue {
    pub scalar: Option<ColScalar>,
    /// Wide 128-bit low lane key (for 2-lane INT heads).
    pub lo: i64,
    pub overflow: bool,
    pub extra_payload: Option<Vec<u8>>,
    pub tag: u8,
}

impl ColValue {
    pub const fn null() -> Self {
        Self {
            scalar: None,
            lo: 0,
            overflow: false,
            extra_payload: None,
            tag: SIFT_COLTAG_UNKNOWN,
        }
    }

    pub const fn float(v: f64) -> Self {
        Self {
            scalar: Some(ColScalar::Float(v)),
            lo: 0,
            overflow: false,
            extra_payload: None,
            tag: SIFT_COLTAG_UNKNOWN,
        }
    }

    pub fn bytes(v: impl Into<Vec<u8>>) -> Self {
        Self {
            scalar: Some(ColScalar::Bytes(v.into())),
            lo: 0,
            overflow: false,
            extra_payload: None,
            tag: SIFT_COLTAG_UNKNOWN,
        }
    }

    #[inline]
    pub const fn is_null(&self) -> bool {
        self.scalar.is_none()
    }

    #[inline]
    pub fn as_i64(&self) -> Option<i64> {
        match self.scalar {
            Some(ColScalar::Int(v)) => Some(v),
            _ => None,
        }
    }

    #[inline]
    pub fn as_f64(&self) -> Option<f64> {
        match self.scalar {
            Some(ColScalar::Float(v)) => Some(v),
            _ => None,
        }
    }

    #[inline]
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match &self.scalar {
            Some(ColScalar::Bytes(b)) => Some(b),
            _ => None,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ConnStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

impl ConnStamp {}
