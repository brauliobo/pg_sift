//! `SEC_SCHEMA_DEFAULTS` (`0x0305`, `SDFL` v1) schema default persistence
//! (`src/col/f2/defaults.{h,c}`) and part auto-choices / policy advisor
//! (`src/col/f2/choices.{h,c}`).

/// 32-byte `SEC_SCHEMA_DEFAULTS` header (`SiftDefaultsHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DefaultsHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub stamp: u32,
    pub nentries: u32,
    pub ndropped: u32,
    pub values_len: u32,
    pub reserved: u64,
}

const _: () = assert!(core::mem::size_of::<DefaultsHdr>() == 32);

impl DefaultsHdr {}

/// 16-byte default attribute entry (`SiftDefaultsEnt`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DefaultsEnt {
    pub attnum: i16,
    pub kind: u8,
    pub flags: u8,
    pub off: u32,
    pub len: u32,
    pub reserved: u32,
}

const _: () = assert!(core::mem::size_of::<DefaultsEnt>() == 16);

impl DefaultsEnt {}

// ---------------------------------------------------------------------------
// Auto-Choices & Policy Advisor (`src/col/f2/choices.{h,c}`)
// ---------------------------------------------------------------------------
