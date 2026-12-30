//! Immutable partition-epoch directory (`SEC_SCOPE_PART_EPOCHS`, `0x0428`, `SPE1` v1)
//! wire codec, O(K) day-window epoch pruning, compaction trigger policy, and
//! Format 2.5 monolithic-to-epoch-0 compatibility helper.

use core::mem::size_of;

use sift_abi::bytes::{i32_at, u16_at, u32_at};
use sift_host::SiftError;

use crate::corrupt;

/// Section tag for the immutable partition-epoch directory.
pub const SEC_SCOPE_PART_EPOCHS: u16 = 0x0428;
/// Wire magic for `ScopePartEpochHdr`.
pub const SCOPE_PART_EPOCHS_MAGIC: [u8; 4] = *b"SPE1";
/// Wire format version for `SEC_SCOPE_PART_EPOCHS`.
pub const SCOPE_PART_EPOCHS_VERSION: u16 = 1;
/// Maximum number of immutable epochs before compaction back to a single epoch.
pub const SCOPE_PART_EPOCHS_MAX: usize = 16;

/// Entry flag marking an epoch synthesized from a monolithic Format 2.5 scope object.
pub const SCOPE_EPOCH_F_MONOLITHIC: u32 = 1u32 << 0;

/// 12-byte wire header for `SEC_SCOPE_PART_EPOCHS` (`SPE1` v1).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePartEpochHdr {
    pub magic: [u8; 4],
    pub version: u16,
    pub nepochs: u16,
    pub flags: u32,
}

const _: () = assert!(size_of::<ScopePartEpochHdr>() == 12);

impl ScopePartEpochHdr {
    pub const WIRE_SIZE: usize = 12;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.nepochs.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("SEC_SCOPE_PART_EPOCHS header is truncated"));
        }
        let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
        let version = u16_at(bytes, 4);
        let nepochs = u16_at(bytes, 6);
        let flags = u32_at(bytes, 8);
        if magic != SCOPE_PART_EPOCHS_MAGIC {
            return Err(corrupt("SEC_SCOPE_PART_EPOCHS header magic mismatch"));
        }
        if version != SCOPE_PART_EPOCHS_VERSION {
            return Err(corrupt("SEC_SCOPE_PART_EPOCHS unsupported version"));
        }
        if usize::from(nepochs) > SCOPE_PART_EPOCHS_MAX {
            return Err(corrupt("SEC_SCOPE_PART_EPOCHS nepochs exceeds maximum"));
        }
        Ok(Self {
            magic,
            version,
            nepochs,
            flags,
        })
    }
}

/// 48-byte wire descriptor for one immutable scope partition epoch.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePartEpochEntry {
    pub epoch_id: u32,
    pub part_id_lo: u32,
    pub part_id_hi: u32,
    pub route_off: u32,
    pub route_len: u32,
    pub cubes_off: u32,
    pub cubes_len: u32,
    pub em_off: u32,
    pub em_len: u32,
    pub min_day: i32,
    pub max_day: i32,
    pub flags: u32,
}

const _: () = assert!(size_of::<ScopePartEpochEntry>() == 48);

impl ScopePartEpochEntry {
    pub const WIRE_SIZE: usize = 48;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.epoch_id.to_le_bytes());
        out.extend_from_slice(&self.part_id_lo.to_le_bytes());
        out.extend_from_slice(&self.part_id_hi.to_le_bytes());
        out.extend_from_slice(&self.route_off.to_le_bytes());
        out.extend_from_slice(&self.route_len.to_le_bytes());
        out.extend_from_slice(&self.cubes_off.to_le_bytes());
        out.extend_from_slice(&self.cubes_len.to_le_bytes());
        out.extend_from_slice(&self.em_off.to_le_bytes());
        out.extend_from_slice(&self.em_len.to_le_bytes());
        out.extend_from_slice(&self.min_day.to_le_bytes());
        out.extend_from_slice(&self.max_day.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("SEC_SCOPE_PART_EPOCHS entry is truncated"));
        }
        Ok(Self {
            epoch_id: u32_at(bytes, 0),
            part_id_lo: u32_at(bytes, 4),
            part_id_hi: u32_at(bytes, 8),
            route_off: u32_at(bytes, 12),
            route_len: u32_at(bytes, 16),
            cubes_off: u32_at(bytes, 20),
            cubes_len: u32_at(bytes, 24),
            em_off: u32_at(bytes, 28),
            em_len: u32_at(bytes, 32),
            min_day: i32_at(bytes, 36),
            max_day: i32_at(bytes, 40),
            flags: u32_at(bytes, 44),
        })
    }
}

/// Encodes `epochs` into a `SEC_SCOPE_PART_EPOCHS` (`SPE1` v1) wire buffer.
pub fn encode_part_epochs(
    epochs: &[ScopePartEpochEntry],
    flags: u32,
) -> Result<Vec<u8>, SiftError> {
    if epochs.len() > SCOPE_PART_EPOCHS_MAX {
        return Err(corrupt("SEC_SCOPE_PART_EPOCHS exceeds maximum epoch count"));
    }
    let mut out = Vec::with_capacity(
        ScopePartEpochHdr::WIRE_SIZE + epochs.len() * ScopePartEpochEntry::WIRE_SIZE,
    );
    ScopePartEpochHdr {
        magic: SCOPE_PART_EPOCHS_MAGIC,
        version: SCOPE_PART_EPOCHS_VERSION,
        nepochs: epochs.len() as u16,
        flags,
    }
    .encode(&mut out);
    for &entry in epochs {
        entry.encode(&mut out);
    }
    Ok(out)
}

/// Decodes a `SEC_SCOPE_PART_EPOCHS` (`SPE1` v1) wire buffer into header and epoch entries.
pub fn decode_part_epochs(
    bytes: &[u8],
) -> Result<(ScopePartEpochHdr, Vec<ScopePartEpochEntry>), SiftError> {
    let hdr = ScopePartEpochHdr::decode(bytes)?;
    let n = usize::from(hdr.nepochs);
    let expected_len = ScopePartEpochHdr::WIRE_SIZE + n * ScopePartEpochEntry::WIRE_SIZE;
    if bytes.len() != expected_len {
        return Err(corrupt(
            "SEC_SCOPE_PART_EPOCHS payload length does not match nepochs",
        ));
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let off = ScopePartEpochHdr::WIRE_SIZE + i * ScopePartEpochEntry::WIRE_SIZE;
        out.push(ScopePartEpochEntry::decode(
            &bytes[off..off + ScopePartEpochEntry::WIRE_SIZE],
        )?);
    }
    Ok((hdr, out))
}

/// Selects indices of epochs whose `[min_day, max_day]` overlaps `[lo_day, hi_day]` in O(K).
pub fn select_overlapping_epochs(
    epochs: &[ScopePartEpochEntry],
    lo_day: i32,
    hi_day: i32,
) -> Vec<usize> {
    if lo_day > hi_day {
        return Vec::new();
    }
    let selected: Vec<_> = (epochs.iter().enumerate())
        .into_iter()
        .filter_map(|(i, ep)| {
            (ep.min_day <= ep.max_day && ep.max_day >= lo_day && ep.min_day <= hi_day).then(|| i)
        })
        .collect();
    selected
}

/// Returns true when the epoch directory should be compacted back to a single epoch
/// (`nepochs > SCOPE_PART_EPOCHS_MAX` or any partition covered by an epoch has been retired).
#[inline]
pub const fn should_compact_epochs(nepochs: usize, has_retired_part: bool) -> bool {
    nepochs > SCOPE_PART_EPOCHS_MAX || has_retired_part
}

/// Wraps a legacy monolithic Format 2.5 scope object as immutable epoch 0 so readers and
/// planners handle monolithic and multi-epoch objects uniformly without manual `REINDEX`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn monolithic_as_epoch0(
    part_id_lo: u32,
    part_id_hi: u32,
    route_off: u32,
    route_len: u32,
    cubes_off: u32,
    cubes_len: u32,
    em_off: u32,
    em_len: u32,
    min_day: i32,
    max_day: i32,
) -> ScopePartEpochEntry {
    ScopePartEpochEntry {
        epoch_id: 0,
        part_id_lo,
        part_id_hi,
        route_off,
        route_len,
        cubes_off,
        cubes_len,
        em_off,
        em_len,
        min_day,
        max_day,
        flags: SCOPE_EPOCH_F_MONOLITHIC,
    }
}
