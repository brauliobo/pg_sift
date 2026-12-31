//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftPartColIdentity` (`src/col/f2/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartColId {
    pub attnum: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub flags: u8,
    pub path_hash16: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCurColSpec {
    pub attnum: i16,
    pub kind: u8,
    pub hint: u8,
    pub scale: u8,
    pub is_path: bool,
    pub path_flags: u8,
    pub _pad: u8,
    pub path_hash16: u16,
    pub _pad2: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColMapEntry {
    pub phys_col: i16,
    pub phys_kind: u8,
    pub old_scale: u8,
    pub mode: c_int,
}

impl From<&CPartColId> for crate::ddl_vac_engine::PartColId {
    fn from(p: &CPartColId) -> Self {
        Self {
            attnum: p.attnum,
            phys_kind: p.phys_kind,
            phys_hint: p.phys_hint,
            phys_scale: p.phys_scale,
            flags: p.flags,
            path_hash16: p.path_hash16,
        }
    }
}

impl From<&CCurColSpec> for crate::ddl_vac_engine::CurColSpec {
    fn from(c: &CCurColSpec) -> Self {
        Self {
            attnum: c.attnum,
            kind: c.kind,
            hint: c.hint,
            scale: c.scale,
            is_path: c.is_path,
            path_flags: c.path_flags,
            path_hash16: c.path_hash16,
        }
    }
}
