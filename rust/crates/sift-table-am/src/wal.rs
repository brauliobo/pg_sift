#![forbid(unsafe_code)]

//! Wire-exact Logical Replication Custom RMGR `152` (+ legacy `RM_EXPERIMENTAL_ID`)
//! encoder/decoder, replica identity key extraction, external TOAST expansion
//! metadata, and publication/decode guards (`src/table/{wal.c,wal.h,rmgr_id.h}`).

use sift_f2_wire::page::Crc32cHasher;
use sift_host::SiftError;

/// Custom WAL Resource Manager ID registered for `sift_table` (`SIFT_TBL_RMGR_ID`).
pub const SIFT_TBL_RMGR_ID: u8 = 152;
/// Custom WAL Resource Manager name (`SIFT_TBL_RMGR_NAME`).
pub const SIFT_TBL_RMGR_NAME: &str = "sift_table";
/// Legacy PostgreSQL `RM_EXPERIMENTAL_ID` (`128`) kept as decode/replay alias.
pub const SIFT_TBL_LEGACY_RMGR_ID: u8 = 128;
/// Legacy Resource Manager name (`SIFT_TBL_LEGACY_RMGR_NAME`).
pub const SIFT_TBL_LEGACY_RMGR_NAME: &str = "sift_table_legacy";

/// WAL opcode info bytes (`XLOG_SIFT_TBL_*` in `src/table/wal.c`).
pub const XLOG_SIFT_TBL_INSERT: u8 = 0x00;
pub const XLOG_SIFT_TBL_UPDATE: u8 = 0x10;
pub const XLOG_SIFT_TBL_DELETE: u8 = 0x20;
/// PostgreSQL `XLR_INFO_MASK` (low 4 bits reserved for generic XLog flags).
pub const XLR_INFO_MASK: u8 = 0x0F;

/// Exact on-disk byte size of `SiftTblChange` (`StaticAssertDecl(sizeof(SiftTblChange) == 20)`).
pub const SIFT_TBL_CHANGE_HDR_SIZE: usize = 20;

/// Maximum logical-replication WAL change payload size (`MaxAllocSize / 2`, EXT-05).
pub const SIFT_TBL_LOG_MAX_BYTES: u64 = 0x3FFF_FFFF / 2;

/// Self-contained CRC32C-protected WAL frame magic (`"STW1"`).
pub const SIFT_TBL_WAL_FRAME_MAGIC: u32 = 0x3157_5453;
/// Byte size of the framed envelope prefix before `SiftTblChange` main data.
pub const SIFT_TBL_WAL_FRAME_PREFIX: usize = 20;
/// Trailing CRC32C checksum size in framed records.
pub const SIFT_TBL_WAL_FRAME_CRC: usize = 4;

/// Returns true iff `rmgr_id` is either current RMGR `152` or legacy `RM_EXPERIMENTAL_ID` (`128`).
#[inline]
pub const fn is_supported_rmgr_id(rmgr_id: u8) -> bool {
    rmgr_id == SIFT_TBL_RMGR_ID || rmgr_id == SIFT_TBL_LEGACY_RMGR_ID
}

/// Logical replication DML operation (`SiftTblOp` in `src/table/wal.h`).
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

    /// Exact identifier returned by `rm_identify` (`tbl_identify` in `src/table/wal.c`).
    #[inline]
    pub const fn identify(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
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
    pub fn encode(&self) -> [u8; SIFT_TBL_CHANGE_HDR_SIZE] {
        let mut out = [0u8; SIFT_TBL_CHANGE_HDR_SIZE];
        out[0..4].copy_from_slice(&self.rlocator.spc_oid.to_le_bytes());
        out[4..8].copy_from_slice(&self.rlocator.db_oid.to_le_bytes());
        out[8..12].copy_from_slice(&self.rlocator.rel_number.to_le_bytes());
        out[12..16].copy_from_slice(&self.newlen.to_le_bytes());
        out[16..20].copy_from_slice(&self.oldlen.to_le_bytes());
        out
    }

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

/// PostgreSQL table `REPLICA IDENTITY` mode (`REPLICA_IDENTITY_*`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ReplicaIdentity {
    #[default]
    Default,
    Index,
    Full,
    Nothing,
}

/// Metadata tracking external TOAST values expanded before logging (`detoast_slot_tuple`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ToastExpansionMeta {
    /// 1-based attribute numbers whose external TOAST pointers were expanded inline.
    pub expanded_attrs: Vec<u16>,
    /// Total expanded payload bytes inlined into the logged tuple.
    pub expanded_bytes: u32,
}

/// Complete logical-replication WAL change record for RMGR `152` / legacy `128`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TblChangeRecord {
    pub rmgr_id: u8,
    pub op: TblWalOp,
    pub rlocator: WalRelLocator,
    pub xmin: u32,
    pub xmax: u32,
    pub origin_id: u16,
    pub new_tuple: Option<Vec<u8>>,
    pub old_key: Option<Vec<u8>>,
    pub toast_meta: ToastExpansionMeta,
}

impl TblChangeRecord {
    pub fn insert(rlocator: WalRelLocator, xmin: u32, new_tuple: Vec<u8>) -> Self {
        Self {
            rmgr_id: SIFT_TBL_RMGR_ID,
            op: TblWalOp::Insert,
            rlocator,
            xmin,
            xmax: 0,
            origin_id: 0,
            new_tuple: Some(new_tuple),
            old_key: None,
            toast_meta: ToastExpansionMeta::default(),
        }
    }

    pub fn update(
        rlocator: WalRelLocator,
        xmin: u32,
        xmax: u32,
        new_tuple: Vec<u8>,
        old_key: Option<Vec<u8>>,
    ) -> Self {
        Self {
            rmgr_id: SIFT_TBL_RMGR_ID,
            op: TblWalOp::Update,
            rlocator,
            xmin,
            xmax,
            origin_id: 0,
            new_tuple: Some(new_tuple),
            old_key,
            toast_meta: ToastExpansionMeta::default(),
        }
    }

    pub fn delete(rlocator: WalRelLocator, xmax: u32, old_key: Option<Vec<u8>>) -> Self {
        Self {
            rmgr_id: SIFT_TBL_RMGR_ID,
            op: TblWalOp::Delete,
            rlocator,
            xmin: 0,
            xmax,
            origin_id: 0,
            new_tuple: None,
            old_key,
            toast_meta: ToastExpansionMeta::default(),
        }
    }

    /// Validates payload size guard (`log_guard` in `src/table/wal.c`) and op/payload invariants.
    pub fn validate(&self) -> Result<(), SiftError> {
        if !is_supported_rmgr_id(self.rmgr_id) {
            return Err(SiftError::CorruptOtherData {
                msg: format!("unsupported sift_table rmgr id {}", self.rmgr_id),
                detail: String::new(),
            });
        }
        let newlen = self.new_tuple.as_ref().map_or(0u64, |v| v.len() as u64);
        let oldlen = self.old_key.as_ref().map_or(0u64, |v| v.len() as u64);
        check_log_size_limit(newlen, oldlen)?;
        match self.op {
            TblWalOp::Insert => {
                if newlen == 0 || oldlen > 0 {
                    return Err(SiftError::CorruptOtherData {
                        msg: format!(
                            "invalid INSERT WAL payload lengths (new={newlen}, old={oldlen})"
                        ),
                        detail: String::new(),
                    });
                }
            }
            TblWalOp::Update => {
                if newlen == 0 {
                    return Err(SiftError::CorruptOtherData {
                        msg: "invalid UPDATE WAL record with empty new_tuple".to_owned(),
                        detail: String::new(),
                    });
                }
            }
            TblWalOp::Delete => {
                if newlen > 0 {
                    return Err(SiftError::CorruptOtherData {
                        msg: format!("invalid DELETE WAL record carrying {newlen} new_tuple bytes"),
                        detail: String::new(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Encodes the exact PostgreSQL `XLogRegisterData` main-data bytes (`SiftTblChange` +
    /// `new_tuple` + `old_key`) and returns `(info_byte, main_data)`.
    pub fn encode_pg_main_data(&self) -> Result<(u8, Vec<u8>), SiftError> {
        self.validate()?;
        let new_bytes = self.new_tuple.as_deref().unwrap_or(&[]);
        let old_bytes = self.old_key.as_deref().unwrap_or(&[]);
        let newlen = u32::try_from(new_bytes.len()).map_err(|_| SiftError::CorruptOtherData {
            msg: "new_tuple exceeds u32 length".to_owned(),
            detail: String::new(),
        })?;
        let oldlen = u32::try_from(old_bytes.len()).map_err(|_| SiftError::CorruptOtherData {
            msg: "old_key exceeds u32 length".to_owned(),
            detail: String::new(),
        })?;
        let hdr = TblChangeHeader {
            rlocator: self.rlocator,
            newlen,
            oldlen,
        };
        let mut buf =
            Vec::with_capacity(SIFT_TBL_CHANGE_HDR_SIZE + new_bytes.len() + old_bytes.len());
        buf.extend_from_slice(&hdr.encode());
        buf.extend_from_slice(new_bytes);
        buf.extend_from_slice(old_bytes);
        Ok((self.op.info_byte(), buf))
    }

    /// Decodes a PostgreSQL `SiftTblChange` main-data buffer (`change_of` + `tbl_decode`).
    pub fn decode_pg_main_data(
        rmgr_id: u8,
        info: u8,
        data: &[u8],
        xmin: u32,
        xmax: u32,
        origin_id: u16,
    ) -> Result<Self, SiftError> {
        if !is_supported_rmgr_id(rmgr_id) {
            return Err(SiftError::CorruptOtherData {
                msg: format!("unsupported sift_table rmgr id {rmgr_id}"),
                detail: String::new(),
            });
        }
        let op = TblWalOp::from_info(info).ok_or_else(|| SiftError::CorruptOtherData {
            msg: format!("unknown sift_table WAL info byte 0x{info:02x}"),
            detail: String::new(),
        })?;
        let hdr = TblChangeHeader::decode(data)?;
        let expected_body = u64::from(hdr.newlen) + u64::from(hdr.oldlen);
        let actual_body = (data.len() - SIFT_TBL_CHANGE_HDR_SIZE) as u64;
        if expected_body != actual_body {
            return Err(SiftError::CorruptOtherData {
                msg: format!(
                    "the sift_table change holds {} bytes, mismatching header (new={}, old={})",
                    data.len(),
                    hdr.newlen,
                    hdr.oldlen
                ),
                detail: String::new(),
            });
        }
        let new_start = SIFT_TBL_CHANGE_HDR_SIZE;
        let new_end = new_start + hdr.newlen as usize;
        let old_end = new_end + hdr.oldlen as usize;
        let new_tuple = if hdr.newlen > 0 {
            Some(data[new_start..new_end].to_vec())
        } else {
            None
        };
        let old_key = if hdr.oldlen > 0 {
            Some(data[new_end..old_end].to_vec())
        } else {
            None
        };
        let rec = Self {
            rmgr_id,
            op,
            rlocator: hdr.rlocator,
            xmin,
            xmax,
            origin_id,
            new_tuple,
            old_key,
            toast_meta: ToastExpansionMeta::default(),
        };
        rec.validate()?;
        Ok(rec)
    }

    /// Encodes a self-contained CRC32C-verified WAL frame carrying `rmgr_id`, `info`,
    /// `xmin`, `xmax`, `origin_id`, TOAST expansion metadata, and exact `SiftTblChange` bytes.
    pub fn encode_wal_frame(&self) -> Result<Vec<u8>, SiftError> {
        let (info, main_data) = self.encode_pg_main_data()?;
        let nattrs =
            u16::try_from(self.toast_meta.expanded_attrs.len()).map_err(|_| SiftError::Limit {
                msg: "too many expanded TOAST attributes".to_owned(),
                detail: String::new(),
                hint: "Keep expanded attributes below 65535.".to_owned(),
            })?;
        let toast_bytes_len = usize::from(nattrs) * 2;
        let mut frame = Vec::with_capacity(
            SIFT_TBL_WAL_FRAME_PREFIX + toast_bytes_len + main_data.len() + SIFT_TBL_WAL_FRAME_CRC,
        );
        frame.extend_from_slice(&SIFT_TBL_WAL_FRAME_MAGIC.to_le_bytes());
        frame.push(self.rmgr_id);
        frame.push(info);
        frame.extend_from_slice(&self.origin_id.to_le_bytes());
        frame.extend_from_slice(&self.xmin.to_le_bytes());
        frame.extend_from_slice(&self.xmax.to_le_bytes());
        frame.extend_from_slice(&self.toast_meta.expanded_bytes.to_le_bytes());
        frame.extend_from_slice(&nattrs.to_le_bytes());
        for &att in &self.toast_meta.expanded_attrs {
            frame.extend_from_slice(&att.to_le_bytes());
        }
        frame.extend_from_slice(&main_data);
        let mut hasher = Crc32cHasher::new();
        hasher.update(&frame);
        let crc = hasher.finalize();
        frame.extend_from_slice(&crc.to_le_bytes());
        Ok(frame)
    }

    /// Decodes and CRC32C-verifies a framed WAL record produced by [`Self::encode_wal_frame`].
    pub fn decode_wal_frame(frame: &[u8]) -> Result<Self, SiftError> {
        let min_len =
            SIFT_TBL_WAL_FRAME_PREFIX + 2 + SIFT_TBL_CHANGE_HDR_SIZE + SIFT_TBL_WAL_FRAME_CRC;
        if frame.len() < min_len {
            return Err(SiftError::CorruptOtherData {
                msg: format!("sift_table WAL frame truncated: {} bytes", frame.len()),
                detail: String::new(),
            });
        }
        let body_len = frame.len() - SIFT_TBL_WAL_FRAME_CRC;
        let stored_crc = u32::from_le_bytes([
            frame[body_len],
            frame[body_len + 1],
            frame[body_len + 2],
            frame[body_len + 3],
        ]);
        let mut hasher = Crc32cHasher::new();
        hasher.update(&frame[..body_len]);
        let computed_crc = hasher.finalize();
        if stored_crc != computed_crc {
            return Err(SiftError::CorruptOtherData {
                msg: format!(
                    "sift_table WAL frame CRC32C mismatch (stored=0x{stored_crc:08x}, computed=0x{computed_crc:08x})"
                ),
                detail: String::new(),
            });
        }
        let magic = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
        if magic != SIFT_TBL_WAL_FRAME_MAGIC {
            return Err(SiftError::CorruptOtherData {
                msg: format!("invalid sift_table WAL frame magic 0x{magic:08x}"),
                detail: String::new(),
            });
        }
        let rmgr_id = frame[4];
        let info = frame[5];
        let origin_id = u16::from_le_bytes([frame[6], frame[7]]);
        let xmin = u32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]);
        let xmax = u32::from_le_bytes([frame[12], frame[13], frame[14], frame[15]]);
        let expanded_bytes = u32::from_le_bytes([frame[16], frame[17], frame[18], frame[19]]);
        let nattrs = u16::from_le_bytes([frame[20], frame[21]]) as usize;
        let attrs_end =
            22usize
                .checked_add(nattrs * 2)
                .ok_or_else(|| SiftError::CorruptOtherData {
                    msg: "TOAST attribute list overflow".to_owned(),
                    detail: String::new(),
                })?;
        if attrs_end > body_len {
            return Err(SiftError::CorruptOtherData {
                msg: "sift_table WAL frame truncated inside TOAST metadata".to_owned(),
                detail: String::new(),
            });
        }
        let mut expanded_attrs = Vec::with_capacity(nattrs);
        for i in 0..nattrs {
            let off = 22 + i * 2;
            expanded_attrs.push(u16::from_le_bytes([frame[off], frame[off + 1]]));
        }
        let mut rec = Self::decode_pg_main_data(
            rmgr_id,
            info,
            &frame[attrs_end..body_len],
            xmin,
            xmax,
            origin_id,
        )?;
        rec.toast_meta = ToastExpansionMeta {
            expanded_attrs,
            expanded_bytes,
        };
        Ok(rec)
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

/// Formats a human-readable WAL record description (`tbl_desc` in `src/table/wal.c`).
pub fn describe_record(info: u8, data: &[u8]) -> String {
    if TblWalOp::from_info(info).is_none() {
        return format!("invalid: {} bytes", data.len());
    }
    match TblChangeHeader::decode(data) {
        Ok(hdr)
            if u64::from(hdr.newlen) + u64::from(hdr.oldlen)
                == (data.len() - SIFT_TBL_CHANGE_HDR_SIZE) as u64 =>
        {
            format!(
                "rel {}/{}/{} new {} old {} bytes",
                hdr.rlocator.spc_oid,
                hdr.rlocator.db_oid,
                hdr.rlocator.rel_number,
                hdr.newlen,
                hdr.oldlen
            )
        }
        _ => format!("invalid: {} bytes", data.len()),
    }
}

/// Reduces a row's attribute vector according to `replica_identity` and `identity_key_attnos`
/// (`identity_of_values` / `sift_tbl_slot_old_key` in `src/table/wal.c`).
/// Returns `None` when nothing should be logged for `old_key` (`NOTHING` or empty key).
pub fn extract_old_key_attrs<T: Clone>(
    replica_identity: ReplicaIdentity,
    identity_key_attnos: &[u16],
    attrs: &[Option<T>],
) -> Option<Vec<Option<T>>> {
    match replica_identity {
        ReplicaIdentity::Nothing => None,
        ReplicaIdentity::Full => Some(attrs.to_vec()),
        ReplicaIdentity::Default | ReplicaIdentity::Index => {
            if identity_key_attnos.is_empty() {
                return None;
            }
            let mut out = vec![None; attrs.len()];
            for (idx, val) in attrs.iter().enumerate() {
                let attno = (idx + 1) as u16;
                if identity_key_attnos.contains(&attno) {
                    out[idx] = val.clone();
                }
            }
            Some(out)
        }
    }
}

/// Models `sift_tbl_check_publication` / `sift_tbl_decoded` (`src/table/wal.c`).
///
/// Returns `Ok(true)` when row changes must be WAL-logged via RMGR `152`, `Ok(false)` when
/// no logical decoding applies, or `Err(SiftError::Unsupported)` when a published permanent
/// table under `wal_level = logical` lacks preloaded RMGR registration.
pub fn check_publication_decode(
    relname: &str,
    wal_level_logical: bool,
    is_permanent: bool,
    is_published: bool,
    has_non_pgoutput_slot: bool,
    rmgr_registered: bool,
) -> Result<bool, SiftError> {
    if !wal_level_logical || !is_permanent {
        return Ok(false);
    }
    let decoded = is_published || (rmgr_registered && has_non_pgoutput_slot);
    if !decoded {
        return Ok(false);
    }
    if !rmgr_registered {
        return Err(SiftError::Unsupported {
            msg: format!(
                "sift_table table \"{relname}\" is published and wal_level is \"logical\", but pg_sift is not in shared_preload_libraries"
            ),
            detail: "Logical replication of a sift_table table needs the pg_sift resource manager, which is registered only when the library is preloaded.".to_owned(),
            hint: format!(
                "Add pg_sift to shared_preload_libraries (primary and every standby) and restart, or publish a heap staging table instead of \"{relname}\"."
            ),
        });
    }
    Ok(true)
}

/// Evaluates whether `tbl_decode` should enqueue a decoded change into the reorder buffer.
#[inline]
pub const fn should_emit_decoded_change(
    record_db_oid: u32,
    slot_db_oid: u32,
    snap_full: bool,
    snap_process_change: bool,
    fast_forward: bool,
    origin_filtered: bool,
) -> bool {
    snap_full
        && snap_process_change
        && !fast_forward
        && record_db_oid == slot_db_oid
        && !origin_filtered
}
