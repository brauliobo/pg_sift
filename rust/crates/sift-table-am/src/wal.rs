#![forbid(unsafe_code)]

//! Wire-exact Logical Replication Custom RMGR `152` (+ legacy `RM_EXPERIMENTAL_ID`)
//! encoder/decoder, replica identity key extraction, external TOAST expansion
//! metadata, and publication/decode guards (`src/table/{wal.c,wal.h,rmgr_id.h}`).

use sift_host::SiftError;

/// WAL opcode info bytes (`XLOG_SIFT_TBL_*` in `src/table/wal.c`).
pub(crate) const XLOG_SIFT_TBL_INSERT: u8 = 0x00;
pub(crate) const XLOG_SIFT_TBL_UPDATE: u8 = 0x10;
pub(crate) const XLOG_SIFT_TBL_DELETE: u8 = 0x20;
/// PostgreSQL `XLR_INFO_MASK` (low 4 bits reserved for generic XLog flags).
pub(crate) const XLR_INFO_MASK: u8 = 0x0F;

/// Exact on-disk byte size of `SiftTblChange` (`StaticAssertDecl(sizeof(SiftTblChange) == 20)`).
pub const SIFT_TBL_CHANGE_HDR_SIZE: usize = 20;

/// Maximum logical-replication WAL change payload size (`MaxAllocSize / 2`, EXT-05).
pub const SIFT_TBL_LOG_MAX_BYTES: u64 = 0x3FFF_FFFF / 2;

/// Logical replication DML operation (`SiftTblOp` in `src/table/ffi.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum TblWalOp {
    Insert = 0,
    Update = 1,
    Delete = 2,
}

impl TblWalOp {
    /// Returns the PG WAL `xl_info` opcode nibble (`XLOG_SIFT_TBL_*`).
    #[inline]
    pub const fn info_byte(self) -> u8 {
        match self {
            Self::Insert => XLOG_SIFT_TBL_INSERT,
            Self::Update => XLOG_SIFT_TBL_UPDATE,
            Self::Delete => XLOG_SIFT_TBL_DELETE,
        }
    }

    /// Parses a PG WAL `xl_info` byte (masking out `XLR_INFO_MASK`).
    #[inline]
    pub const fn from_info(info: u8) -> Option<Self> {
        match info & !XLR_INFO_MASK {
            XLOG_SIFT_TBL_INSERT => Some(Self::Insert),
            XLOG_SIFT_TBL_UPDATE => Some(Self::Update),
            XLOG_SIFT_TBL_DELETE => Some(Self::Delete),
            _ => None,
        }
    }
}

/// PostgreSQL physical relation file locator (`RelFileLocator`, 12 bytes LE).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct WalRelLocator {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
}

/// Wire-exact 20-byte `SiftTblChange` header (`src/table/wal.c`).
///
/// Layout:
/// - `0..4`: `rlocator.spcOid` (`u32` LE)
/// - `4..8`: `rlocator.dbOid` (`u32` LE)
/// - `8..12`: `rlocator.relNumber` (`u32` LE)
/// - `12..16`: `newlen` (`u32` LE)
/// - `16..20`: `oldlen` (`u32` LE)
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TblChangeHeader {
    pub rlocator: WalRelLocator,
    pub newlen: u32,
    pub oldlen: u32,
}

impl TblChangeHeader {
    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < SIFT_TBL_CHANGE_HDR_SIZE {
            return Err(SiftError::CorruptOtherData {
                msg: format!(
                    "sift_table WAL header truncated: {} bytes (need {SIFT_TBL_CHANGE_HDR_SIZE})",
                    bytes.len()
                ),
                detail: String::new(),
            });
        }
        Ok(Self {
            rlocator: WalRelLocator {
                spc_oid: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                db_oid: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
                rel_number: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            },
            newlen: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            oldlen: u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
        })
    }
}

/// Checks `newlen + oldlen + 64 <= SIFT_TBL_LOG_MAX_BYTES` (`log_guard` in `src/table/wal.c`).
pub fn check_log_size_limit(newlen: u64, oldlen: u64) -> Result<(), SiftError> {
    let total = newlen.saturating_add(oldlen).saturating_add(64);
    if total > SIFT_TBL_LOG_MAX_BYTES {
        return Err(SiftError::Limit {
            msg: format!(
                "logical replication WAL record is {total} bytes, exceeding the {SIFT_TBL_LOG_MAX_BYTES}-byte limit"
            ),
            detail: format!(
                "sift_table stores wide rows without TOAST; record must fit within {SIFT_TBL_LOG_MAX_BYTES} bytes (new={newlen}, old={oldlen})."
            ),
            hint: format!(
                "Use a primary key REPLICA IDENTITY instead of FULL or keep values above {} MB out of published columns.",
                SIFT_TBL_LOG_MAX_BYTES / (1024 * 1024)
            ),
        });
    }
    Ok(())
}
