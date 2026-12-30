//! Pure-Rust data records and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Debug)]
pub struct ApPartKey {
    pub exprs: u64,
    pub family: u64,
    pub collation: u64,
}

#[repr(C)]
#[derive(Debug)]
pub struct ApRelation {
    pub natts: u64,
    pub generated: u64,
    pub options: u64,
    pub size: u64,
    pub oid: u64,
}

#[repr(C)]
#[derive(Debug)]
pub struct ApIndexRelation {
    pub oid: u32,
    pub am: u32,
    pub index_relid: u32,
    pub first_key: i16,
    pub has_index: bool,
    pub valid_lead: bool,
}

#[repr(C)]
#[derive(Debug)]
pub struct ApStoreFeatures {
    pub zone: u64,
    pub order: u64,
    pub json: u64,
    pub scope: u64,
}

#[repr(C)]
#[derive(Debug)]
pub struct ApInterval {
    pub infinite: u64,
    pub month: u64,
    pub day: u64,
    pub time: u64,
}

#[derive(Debug)]
pub struct Attribute {
    pub ty: u64,
    pub typmod: u64,
    pub collation: u64,
    pub flags: u64,
}
