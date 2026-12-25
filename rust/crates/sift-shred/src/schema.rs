//! Shredder schema descriptors, node tree, and column/group metadata matching
//! `src/col/shred/shred.h`, `src/col/shred/int.h`, and `src/col/api/leaf.h`.

use core::cmp::Ordering;

use crate::jsonb::cmp_jsonb_key;

/// Maximum byte length of a `paths = '...'` specification (`SIFT_SHRED_MAX_SPEC_BYTES`).
pub const MAX_SPEC_BYTES: usize = 64 * 1024;
/// Maximum number of shredded leaf columns (`SIFT_SHRED_MAX_COLS = SIFT_F2_MAX_COLS`).
pub const MAX_COLS: usize = 1024;
/// Maximum number of groups including root (`SIFT_SHRED_MAX_GROUPS`).
pub const MAX_GROUPS: usize = 256;
/// Maximum steps in a single declared path (`SIFT_SHRED_MAX_STEPS`).
pub const MAX_STEPS: usize = 16;
/// Default max bytes for a `text` / `astext` leaf (`SIFT_SHRED_DEFAULT_TEXT`).
pub const DEFAULT_TEXT_LEN: u32 = 255;
/// Maximum allowed `text(N)` length (`SIFT_SHRED_MAX_TEXT`).
pub const MAX_TEXT_LEN: u32 = 1024 * 1024;
/// Default per-document element budget across lists/maps (`SIFT_SHRED_DEFAULT_ELEMS`).
pub const DEFAULT_MAX_ELEMS: u32 = 1 << 20;
/// Default per-document text byte budget (`SIFT_SHRED_DEFAULT_BYTES`).
pub const DEFAULT_MAX_BYTES: u32 = 16 << 20;
/// Default max distinct wildcard map keys (`SIFT_SHRED_DEFAULT_KEYS`).
pub const DEFAULT_MAX_KEYS: u32 = 65_536;
/// Maximum byte length of a wildcard map key (`SIFT_SHRED_MAX_KEY_BYTES`).
pub const MAX_KEY_BYTES: u32 = 255;
/// Sentinel key ID when a wildcard key exceeds dictionary limits (`SIFT_SHRED_NO_KEY`).
pub const NO_KEY: u32 = u32::MAX;

/// Declared scalar leaf type (`SiftShredType` in `src/col/shred/shred.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ShredType {
    Bool = 0,
    Int2 = 1,
    Int4 = 2,
    Int8 = 3,
    Float4 = 4,
    Float8 = 5,
    Text = 6,
    /// `->` / `->>` text representation of any JSON scalar.
    AsText = 7,
}

impl ShredType {
    /// Canonical SQL type name used in `sift_shred_spec_deparse`.
    #[inline]
    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Int2 => "int2",
            Self::Int4 => "int4",
            Self::Int8 => "int8",
            Self::Float4 => "float4",
            Self::Float8 => "float8",
            Self::Text => "text",
            Self::AsText => "astext",
        }
    }

    /// Parses any SQL alias accepted by `src/col/shred/spec.c` (ASCII case-insensitive).
    pub fn from_type_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("bool") || name.eq_ignore_ascii_case("boolean") {
            Some(Self::Bool)
        } else if name.eq_ignore_ascii_case("int2") || name.eq_ignore_ascii_case("smallint") {
            Some(Self::Int2)
        } else if name.eq_ignore_ascii_case("int4")
            || name.eq_ignore_ascii_case("int")
            || name.eq_ignore_ascii_case("integer")
        {
            Some(Self::Int4)
        } else if name.eq_ignore_ascii_case("int8") || name.eq_ignore_ascii_case("bigint") {
            Some(Self::Int8)
        } else if name.eq_ignore_ascii_case("float4") || name.eq_ignore_ascii_case("real") {
            Some(Self::Float4)
        } else if name.eq_ignore_ascii_case("float8") || name.eq_ignore_ascii_case("double") {
            Some(Self::Float8)
        } else if name.eq_ignore_ascii_case("text") {
            Some(Self::Text)
        } else if name.eq_ignore_ascii_case("astext") {
            Some(Self::AsText)
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_textual(self) -> bool {
        matches!(self, Self::Text | Self::AsText)
    }

    #[inline]
    pub const fn is_numeric(self) -> bool {
        matches!(
            self,
            Self::Int2 | Self::Int4 | Self::Int8 | Self::Float4 | Self::Float8
        )
    }

    #[inline]
    pub const fn is_integral(self) -> bool {
        matches!(self, Self::Int2 | Self::Int4 | Self::Int8)
    }

    #[inline]
    pub const fn is_float(self) -> bool {
        matches!(self, Self::Float4 | Self::Float8)
    }
}

/// Slot or list state (`SiftShredState` in `src/col/shred/shred.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ShredState {
    #[default]
    Absent = 0,
    Null = 1,
    Value = 2,
    Overflow = 3,
}

/// Column/slot type tag (`SIFT_COLTAG_*` in `src/col/api/leaf.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ColTag {
    #[default]
    Unknown = 0,
    String = 1,
    Number = 2,
    Boolean = 3,
    Object = 4,
    Array = 5,
    None = 6,
    JNull = 7,
    Unsure = 8,
    RootKey = 9,
}

/// Overflow reason bitflags (`SIFT_SHRED_OVF_*` in `src/col/shred/shred.h`).
pub mod ovf_flags {
    pub const SHAPE: u32 = 0x01;
    pub const TYPE: u32 = 0x02;
    pub const RANGE: u32 = 0x04;
    pub const LENGTH: u32 = 0x08;
    pub const TRUNC: u32 = 0x10;
    pub const KEYS: u32 = 0x20;
}

/// Kind of a repetition group (`SiftShredGroupKind` in `src/col/shred/shred.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum GroupKind {
    Root = 0,
    /// JSON array (`key[]`).
    List = 1,
    /// Wildcard object map (`key.*`).
    Map = 2,
}

/// Leaf column descriptor (`SiftShredColDef` in `src/col/shred/shred.h`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColDef {
    /// Canonical flat path (e.g. `items[].category`).
    pub name: String,
    pub ty: ShredType,
    pub group: usize,
    pub maxlen: u32,
    pub explicit_len: bool,
}

/// Group descriptor (`SiftShredGroupDef` in `src/col/shred/shred.h`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GroupDef {
    /// `""` for root, else canonical group path (e.g. `items[]`, `metrics.*`).
    pub name: String,
    pub kind: GroupKind,
    /// `None` for the root group (`-1` in C), else index of parent group.
    pub parent: Option<usize>,
    /// Column indices belonging directly to this group, in declaration order.
    pub cols: Vec<usize>,
    /// Direct child group indices.
    pub children: Vec<usize>,
}

/// Node kind in the compiled path tree (`NodeKind` in `src/col/shred/int.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum NodeKind {
    Obj = 0,
    Leaf = 1,
    List = 2,
    Map = 3,
}

impl NodeKind {
    #[inline]
    pub const fn noun(self) -> &'static str {
        match self {
            Self::Obj => "an object",
            Self::List => "an array",
            Self::Map => "a wildcard",
            Self::Leaf => "a value",
        }
    }
}

/// Declared object member sorted by PostgreSQL JSONB `(len, bytes)` order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Member {
    pub key: String,
    pub node: ShredNode,
}

/// Node in the compiled shredder schema tree (`SiftShredNode` in `src/col/shred/int.h`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShredNode {
    pub kind: NodeKind,
    /// Column index (valid when `kind == NodeKind::Leaf`).
    pub col: usize,
    /// Leaf scalar type (valid when `kind == NodeKind::Leaf`).
    pub ty: ShredType,
    /// Leaf max text length (valid when `kind == NodeKind::Leaf`).
    pub maxlen: u32,
    /// Group whose element this node sits in (for `Obj`/`Leaf`) or its own group (`List`/`Map`).
    pub group: usize,
    /// Parent group (valid when `kind == NodeKind::List || kind == NodeKind::Map`).
    pub pgroup: usize,
    /// Element child node (valid for `List`/`Map`).
    pub elem: Option<Box<ShredNode>>,
    /// Declared object members sorted by `(key.len(), key.as_bytes())` (valid for `Obj`).
    pub members: Vec<Member>,
}

impl ShredNode {
    pub(crate) fn new(kind: NodeKind, group: usize) -> Self {
        Self {
            kind,
            col: 0,
            ty: ShredType::Bool,
            maxlen: 0,
            group,
            pgroup: 0,
            elem: None,
            members: Vec::new(),
        }
    }

    /// Binary-searches `self.members` for `key` using PostgreSQL JSONB `(len, bytes)` order
    /// (`find_member` in `src/col/shred/spec.c`).
    pub fn find_member_index(&self, key: &[u8]) -> Result<usize, usize> {
        self.members
            .binary_search_by(|m| cmp_jsonb_key(m.key.as_bytes(), key))
    }

    /// Returns the matching member node for `key`, if declared.
    #[inline]
    pub fn find_member(&self, key: &[u8]) -> Option<&ShredNode> {
        self.find_member_index(key)
            .ok()
            .map(|idx| &self.members[idx].node)
    }

    /// Matches a sequence of path segments (`"[]"` for array element, `"*"` for wildcard key,
    /// or literal object key) against this schema subtree.
    pub fn match_segments(&self, segments: &[&str]) -> Option<&ShredNode> {
        let mut cur = self;
        for &seg in segments {
            match cur.kind {
                NodeKind::Obj => {
                    cur = cur.find_member(seg.as_bytes())?;
                }
                NodeKind::List => {
                    if seg != "[]" {
                        return None;
                    }
                    cur = cur.elem.as_deref()?;
                }
                NodeKind::Map => {
                    // Wildcard matches either literal "*" or any concrete member key.
                    cur = cur.elem.as_deref()?;
                }
                NodeKind::Leaf => return None,
            }
        }
        Some(cur)
    }
}

/// Compiled shredder specification (`SiftShredSpec` in `src/col/shred/shred.h`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShredSpec {
    pub cols: Vec<ColDef>,
    pub groups: Vec<GroupDef>,
    pub canonical: String,
    pub fingerprint: u64,
    pub root: ShredNode,
}

impl ShredSpec {
    /// Returns the canonical deparsed `paths` string (`sift_shred_spec_deparse`).
    #[inline]
    pub fn deparse(&self) -> &str {
        &self.canonical
    }

    /// Returns the 64-bit `sift_term_hash64` fingerprint of `self.canonical`.
    #[inline]
    pub const fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// Looks up a declared leaf column by canonical flat path.
    pub fn find_col(&self, path: &str) -> Option<usize> {
        self.cols.iter().position(|c| c.name == path)
    }

    /// Looks up a declared group by canonical group path (`""` for root).
    pub fn find_group(&self, path: &str) -> Option<usize> {
        self.groups.iter().position(|g| g.name == path)
    }

    /// Matches a path of segments against the root schema tree.
    pub fn match_path(&self, segments: &[&str]) -> Option<&ShredNode> {
        self.root.match_segments(segments)
    }

    /// Returns `true` if `g` is a descendant of (or equal to) `ancestor`.
    pub fn group_is_descendant(&self, mut g: usize, ancestor: usize) -> bool {
        loop {
            if g == ancestor {
                return true;
            }
            match self.groups.get(g).and_then(|gd| gd.parent) {
                Some(p) => g = p,
                None => return false,
            }
        }
    }

    /// Compares two keys using PostgreSQL JSONB `(len, bytes)` order.
    #[inline]
    pub fn cmp_key(a: &[u8], b: &[u8]) -> Ordering {
        cmp_jsonb_key(a, b)
    }
}
