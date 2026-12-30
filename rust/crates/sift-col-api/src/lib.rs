#![forbid(unsafe_code)]

//! Format-neutral column API (`sift-col-api`).
//!
//! Pure, format-independent vocabulary shared by `sift-f1-*`, `sift-f2-*`,
//! `sift-agg-*`, and `sift-col-am` (`src/col/api/`).

pub mod journal_records;
pub mod shred_host_records;
pub mod test_records;
pub mod compress_records;
pub mod track_hear_wire_types;
pub mod types_table_wire_types;
pub mod types_sys_wire_types;
pub mod host_types_f2_abi_wire_abi;
pub mod types_f2_wire_types;
pub mod types_f1_wire_types;
pub mod leaves_access_wire_types;
pub mod types_table_abi_types;
pub mod agg_join;
pub mod card_abi_types;
pub mod f1_abi_types;
pub mod f1_store_abi_types;
pub mod format;
pub mod ident;
pub mod journal;
pub mod kll;
pub mod schema;
pub mod source;

pub use format::*;
pub use ident::*;
pub use journal::*;
pub use schema::*;
pub use source::*;

/// Opaque catalog relation OID (`Oid`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct HostRelId(pub u32);

impl HostRelId {
    pub const INVALID: Self = Self(0);

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

/// 1-based attribute number (`AttrNumber`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct HostAttrNum(pub i16);

impl HostAttrNum {
    pub const INVALID: Self = Self(0);

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 > 0
    }
}

/// One parsed `key_order` column item.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KeyOrderItem {
    pub name: String,
    pub flags: u8,
}

/// Predicate test kind (`SiftColTestKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ColTestKind {
    #[default]
    None,
    NonNull,
    Range,
    NRange,
    Lut,
    IsNull,
    NotNull,
    Set,
    NSet,
    Strs,
}

/// Parsed `list_path.fk -> table(key)` lookup spec fragment.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ListLookupDecl {
    pub list_path: String,
    pub fk: String,
    pub schema: [Option<String>; 2],
    pub relation: [Option<String>; 2],
    pub entity_pk: Option<String>,
    pub entity_attr: Option<String>,
    pub lk_attr: Option<String>,
    pub key: [Option<String>; 2],
    pub raw: [Option<String>; 2],
    pub out: [Option<String>; 2],
    pub where_clause: Option<String>,
    pub bypass: Option<String>,
}
