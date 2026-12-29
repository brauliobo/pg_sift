#![forbid(unsafe_code)]

//! Safe callback-driven Format 2.1–2.5 derived directory reader (`sift_derived_dir_read`
//! and single-page cursor page loader in `src/col/f2/derived/ledger_dir.c`).

pub use super::cursor_read::read_cursor_node_io;
use crate::host_io::dir::{HAS_DV_LINK_MODE, HAS_LOOKUP_CERT_MODE, RESUME_LINK_MODE};

use sift_f2_wire::caps::{SiftDerivedLinkMode, SiftDerivedState};
use sift_f2_wire::epoch_wire::{
    DERIVED_DIR_V3_MAGIC, DERIVED_DIR_V4_MAGIC, DIR_HEADER, DerivedBranchEntry, GRANULE_DIR_LEVELS,
    GRANULE_DIR_MAGIC, KEYED_DIR_MAGIC, LEAF_CAP, LOOKUP_CERT_BYTES, SiftConnStamp,
    SiftDerivedEpoch, SiftDerivedResumeCursor, SiftDerivedWatermark, V3_BRANCH_CAP, V4_BRANCH_CAP,
    V4_BRANCH_CAP_V2, V4_BRANCH_ENTRY_V2_BYTES, V4_FLAG_LEAF_HASH, V4_LEAF_LZ4_CAP,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_PAYLOAD};
use sift_host::SiftError;

use crate::dir_codec::{
    DecodedRootFields, RawRootV3, check_dir_record, check_v3_branch, compute_tree_shape_levels,
    validate_v3_root_fields, validate_v3_root_header, validate_v4_root,
};
use crate::epoch_tree::inline_epoch_bytes;
use crate::record::{DerivedRecord, INVALID_BLOCK_NUMBER, is_synthetic_gen};
use crate::v4::Lz4Codec;
use crate::v4::V4LeafReadMode;
use crate::v4::decode_v4_leaf;
use crate::v4::decode_v4_leaf_one;

use super::epochs::{read_epoch_chain_io, read_epoch_tree_io};
use super::{DerivedPageHost, corrupt_blk, open_derived_page, rec_key_fields};

pub(crate) const KEYED_LINK_MODE: u8 = 0x80;
const BRANCH_CAP: usize = (SIFT_PAGE_PAYLOAD - DIR_HEADER) / 4;
const KEYED_BRANCH_CAP: usize = (SIFT_PAGE_PAYLOAD - DIR_HEADER - 16) / 4;
const CERT_BRANCH_CAP: usize = (SIFT_PAGE_PAYLOAD - DIR_HEADER - 16 - LOOKUP_CERT_BYTES) / 4;
const SIFT_DERIVED_BATCH_CD: u32 = 1 << 12;

/// Decoded root metadata produced by reading the directory root page.
#[derive(Clone, Debug)]
pub struct DecodedDirRoot {
    pub link_header_bytes: [u8; 48],
    pub link_mode: u8,
    pub keyed: bool,
    pub v3: bool,
    pub v4: bool,
    pub root_blk: u32,
    pub nleaves: usize,
    pub levels: usize,
    pub npages: usize,
    pub fan: usize,
    pub count: [i32; GRANULE_DIR_LEVELS],
    pub offset: [i32; GRANULE_DIR_LEVELS],
    pub fields: DecodedRootFields,
    pub epoch_digest: u64,
    pub epoch_levels: u16,
    pub v4_flags: u16,
    pub epoch_pages: u32,
}

impl DecodedDirRoot {
    #[inline]
    pub const fn v4_has_leaf_hash(&self) -> bool {
        self.v4 && (self.v4_flags & V4_FLAG_LEAF_HASH) != 0
    }
}

impl Default for DecodedDirRoot {
    fn default() -> Self {
        Self {
            link_header_bytes: [0u8; 48],
            link_mode: 0,
            keyed: false,
            v3: false,
            v4: false,
            root_blk: INVALID_BLOCK_NUMBER,
            nleaves: 0,
            levels: 0,
            npages: 0,
            fan: 0,
            count: [0; GRANULE_DIR_LEVELS],
            offset: [0; GRANULE_DIR_LEVELS],
            fields: DecodedRootFields::default(),
            epoch_digest: 0,
            epoch_levels: 0,
            v4_flags: 0,
            epoch_pages: 0,
        }
    }
}

fn decode_raw_root_v3(b: &[u8]) -> Result<RawRootV3, SiftError> {
    if b.len() < 96 {
        return Err(SiftError::corrupt_index("truncated V3 root"));
    }
    let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or([0; 4]));
    let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
    Ok(RawRootV3 {
        validated: SiftDerivedWatermark {
            version: u64_at(0),
            head: u32_at(8),
            count: u32_at(12),
        },
        resume: SiftDerivedResumeCursor {
            src_gen: u64_at(16),
            granule: u32_at(24),
            flags: u32_at(28),
        },
        certified_lookup: [
            SiftConnStamp {
                lineage: u64_at(32),
                xmin: u32_at(40),
                reserved: u32_at(44),
            },
            SiftConnStamp {
                lineage: u64_at(48),
                xmin: u32_at(56),
                reserved: u32_at(60),
            },
        ],
        flags: u32_at(64),
        next_slice_id: u32_at(68),
        corr_ack_seq: u64_at(72),
        total_slack_bytes: u64_at(80),
        diag_version: u32_at(88),
        diag_dirty_granules: u32_at(92),
    })
}

pub(super) fn decode_branch_entries_stride(
    raw: &[u8],
    n: usize,
    has_leaf_hash: bool,
) -> (Vec<DerivedBranchEntry>, Vec<u64>) {
    let stride = if has_leaf_hash {
        V4_BRANCH_ENTRY_V2_BYTES
    } else {
        24
    };
    let mut out = Vec::with_capacity(n);
    let mut hashes = if has_leaf_hash {
        Vec::with_capacity(n)
    } else {
        Vec::new()
    };
    for i in 0..n {
        let b = &raw[i * stride..(i + 1) * stride];
        out.push(DerivedBranchEntry {
            max_src_gen: u64::from_le_bytes(b[0..8].try_into().unwrap_or([0; 8])),
            max_subkey: u64::from_le_bytes(b[8..16].try_into().unwrap_or([0; 8])),
            child_blk: u32::from_le_bytes(b[16..20].try_into().unwrap_or([0; 4])),
            subtree_records: u32::from_le_bytes(b[20..24].try_into().unwrap_or([0; 4])),
        });
        if has_leaf_hash {
            hashes.push(u64::from_le_bytes(b[24..32].try_into().unwrap_or([0; 8])));
        }
    }
    (out, hashes)
}

pub(super) fn decode_root_header(
    blk: u32,
    payload: &[u8],
    nrecords: usize,
    expect_v3: bool,
    expect_v4: bool,
) -> Result<(DecodedDirRoot, usize), SiftError> {
    if payload.len() < DIR_HEADER {
        return Err(corrupt_blk(blk, "derived directory page"));
    }
    let magic = u32::from_le_bytes(payload[0..4].try_into().unwrap_or([0; 4]));
    let ordinal = u32::from_le_bytes(payload[12..16].try_into().unwrap_or([0; 4]));
    let v4 = magic == DERIVED_DIR_V4_MAGIC;
    let v3 = v4 || magic == DERIVED_DIR_V3_MAGIC;
    let keyed = v3 || magic == KEYED_DIR_MAGIC;
    if (!keyed && magic != GRANULE_DIR_MAGIC) || v4 != expect_v4 || v3 != expect_v3 {
        return Err(corrupt_blk(blk, "derived directory checksum or magic"));
    }
    let mut lh = [0u8; 48];
    lh.copy_from_slice(&payload[16..64]);
    let derived_state = lh[16];
    let raw_link_mode = lh[17];
    let synced_ver = u64::from_le_bytes(lh[24..32].try_into().unwrap_or([0; 8]));

    let (fields, nleaves, link_mode, ep_digest, ep_levels, v4_flags, ep_pages, extra) = if v4 {
        if payload.len() < DIR_HEADER + 112 {
            return Err(corrupt_blk(blk, "Format 2.5 derived directory root"));
        }
        let r3 = decode_raw_root_v3(&payload[DIR_HEADER..DIR_HEADER + 96])?;
        let v4t = &payload[DIR_HEADER + 96..DIR_HEADER + 112];
        let d = u64::from_le_bytes([
            v4t[0], v4t[1], v4t[2], v4t[3], v4t[4], v4t[5], v4t[6], v4t[7],
        ]);
        let el = u16::from_le_bytes([v4t[8], v4t[9]]);
        let v4f = u16::from_le_bytes([v4t[10], v4t[11]]);
        let ep = u32::from_le_bytes([v4t[12], v4t[13], v4t[14], v4t[15]]);
        if (v4f & !V4_FLAG_LEAF_HASH) != 0 {
            return Err(corrupt_blk(blk, "Format 2.5 derived root extension"));
        }
        let f = validate_v3_root_fields(&r3, derived_state, synced_ver, nrecords as i32)
            .map_err(|what| corrupt_blk(blk, what))?;
        validate_v4_root(
            raw_link_mode,
            derived_state,
            ordinal,
            nrecords as i32,
            r3.flags,
            0,
            el,
            ep,
            &f.validated,
        )
        .map_err(|what| corrupt_blk(blk, what))?;
        (f, ordinal as usize, raw_link_mode, d, el, v4f, ep, 112usize)
    } else if v3 {
        if payload.len() < DIR_HEADER + 96 {
            return Err(corrupt_blk(blk, "Format 2.3 derived directory root"));
        }
        let r3 = decode_raw_root_v3(&payload[DIR_HEADER..DIR_HEADER + 96])?;
        validate_v3_root_header(
            raw_link_mode,
            derived_state,
            ordinal,
            nrecords as i32,
            r3.flags,
        )
        .map_err(|what| corrupt_blk(blk, what))?;
        let f = validate_v3_root_fields(&r3, derived_state, synced_ver, nrecords as i32)
            .map_err(|what| corrupt_blk(blk, what))?;
        (f, ordinal as usize, raw_link_mode, 0, 0, 0, 0, 96usize)
    } else {
        let mode = if keyed {
            raw_link_mode
                & !(KEYED_LINK_MODE | HAS_DV_LINK_MODE | RESUME_LINK_MODE | HAS_LOOKUP_CERT_MODE)
        } else {
            raw_link_mode
        };
        let min_leaves = nrecords.div_ceil(LEAF_CAP).max(1);
        let leaves = if keyed { ordinal as usize } else { min_leaves };
        if leaves == 0
            || leaves > 2 * min_leaves
            || leaves * LEAF_CAP < nrecords
            || mode < SiftDerivedLinkMode::Part1To1 as u8
            || mode > SiftDerivedLinkMode::GranuleLinks as u8
            || keyed != ((raw_link_mode & KEYED_LINK_MODE) != 0)
            || derived_state < SiftDerivedState::Building as u8
            || derived_state > SiftDerivedState::Stale as u8
        {
            return Err(corrupt_blk(blk, "derived directory root"));
        }
        let mut f = DecodedRootFields::default();
        let mut extra = 0usize;
        if keyed {
            if payload.len() < DIR_HEADER + 16 {
                return Err(corrupt_blk(blk, "derived directory root"));
            }
            f.has_dv = (raw_link_mode & HAS_DV_LINK_MODE) != 0;
            f.lookup_certified = (raw_link_mode & HAS_LOOKUP_CERT_MODE) != 0;
            let b = &payload[DIR_HEADER..DIR_HEADER + 16];
            if (raw_link_mode & RESUME_LINK_MODE) != 0 {
                f.resume = SiftDerivedResumeCursor {
                    src_gen: u64::from_le_bytes(b[0..8].try_into().unwrap_or([0; 8])),
                    granule: u32::from_le_bytes(b[8..12].try_into().unwrap_or([0; 4])),
                    flags: u32::from_le_bytes(b[12..16].try_into().unwrap_or([0; 4])),
                };
                if f.resume.src_gen == 0 {
                    return Err(corrupt_blk(blk, "derived resume cursor"));
                }
            } else {
                f.validated = SiftDerivedWatermark {
                    version: u64::from_le_bytes(b[0..8].try_into().unwrap_or([0; 8])),
                    head: u32::from_le_bytes(b[8..12].try_into().unwrap_or([0; 4])),
                    count: u32::from_le_bytes(b[12..16].try_into().unwrap_or([0; 4])),
                };
                if f.validated.count as usize > nrecords
                    || (f.validated.count == 0 && f.validated.head != INVALID_BLOCK_NUMBER)
                {
                    return Err(corrupt_blk(blk, "derived validation watermark"));
                }
            }
            extra = 16;
            if f.lookup_certified {
                if payload.len() < DIR_HEADER + 16 + LOOKUP_CERT_BYTES {
                    return Err(corrupt_blk(blk, "derived directory root"));
                }
                let cb = &payload[DIR_HEADER + 16..DIR_HEADER + 16 + LOOKUP_CERT_BYTES];
                for i in 0..2 {
                    let o = i * 16;
                    f.certified_lookup[i] = SiftConnStamp {
                        lineage: u64::from_le_bytes(cb[o..o + 8].try_into().unwrap_or([0; 8])),
                        xmin: u32::from_le_bytes(cb[o + 8..o + 12].try_into().unwrap_or([0; 4])),
                        reserved: u32::from_le_bytes(
                            cb[o + 12..o + 16].try_into().unwrap_or([0; 4]),
                        ),
                    };
                }
                extra += LOOKUP_CERT_BYTES;
            }
        }
        lh[17] = mode;
        (f, leaves, mode, 0, 0, 0, 0, extra)
    };

    let fan = if v4 {
        if (v4_flags & V4_FLAG_LEAF_HASH) != 0 {
            V4_BRANCH_CAP_V2
        } else {
            V4_BRANCH_CAP
        }
    } else if v3 {
        V3_BRANCH_CAP
    } else if fields.lookup_certified {
        CERT_BRANCH_CAP
    } else if keyed {
        KEYED_BRANCH_CAP
    } else {
        BRANCH_CAP
    };
    let (cv, ov, levels_i, npages_i) =
        compute_tree_shape_levels(fan as i32, GRANULE_DIR_LEVELS, nleaves as i32)?;
    let mut count = [0i32; GRANULE_DIR_LEVELS];
    let mut offset = [0i32; GRANULE_DIR_LEVELS];
    count.copy_from_slice(&cv);
    offset.copy_from_slice(&ov);

    Ok((
        DecodedDirRoot {
            link_header_bytes: lh,
            link_mode,
            keyed,
            v3,
            v4,
            root_blk: blk,
            nleaves,
            levels: levels_i as usize,
            npages: npages_i as usize,
            fan,
            count,
            offset,
            fields,
            epoch_digest: ep_digest,
            epoch_levels: ep_levels,
            v4_flags,
            epoch_pages: ep_pages,
        },
        extra,
    ))
}

pub(super) fn parse_dir_page_prefix(
    raw: &[u8; BLCKSZ],
    blk: u32,
    expected_gen: u64,
) -> Result<(&[u8], u32, usize, usize, u32), SiftError> {
    let payload = open_derived_page(
        raw,
        blk,
        expected_gen,
        "derived directory checksum or magic",
    )?;
    if payload.len() < DIR_HEADER {
        return Err(corrupt_blk(blk, "derived directory page"));
    }
    let magic = u32::from_le_bytes(payload[0..4].try_into().unwrap_or([0; 4]));
    let pg_level = u16::from_le_bytes(payload[4..6].try_into().unwrap_or([0; 2])) as usize;
    let n = u16::from_le_bytes(payload[6..8].try_into().unwrap_or([0; 2])) as usize;
    let ordinal = u32::from_le_bytes(payload[12..16].try_into().unwrap_or([0; 4]));
    Ok((payload, magic, pg_level, n, ordinal))
}

pub(super) fn check_non_root_magic(
    blk: u32,
    magic: u32,
    expect_v4: bool,
    expect_v3: bool,
    expect_keyed: bool,
) -> Result<(), SiftError> {
    let v4 = magic == DERIVED_DIR_V4_MAGIC;
    let v3 = v4 || magic == DERIVED_DIR_V3_MAGIC;
    let keyed = v3 || magic == KEYED_DIR_MAGIC;
    if (!keyed && magic != GRANULE_DIR_MAGIC)
        || v4 != expect_v4
        || v3 != expect_v3
        || keyed != expect_keyed
    {
        return Err(corrupt_blk(blk, "derived directory checksum or magic"));
    }
    Ok(())
}

/// Sink for receiving decoded 384-byte `SiftDerivedRecord`s during `read_dir_io`.
pub trait DerivedRecSink {
    fn put_raw(&mut self, raw: &[u8; 384]) -> Result<(), SiftError>;
}

/// Result of reading a Format 2.1–2.5 derived directory (`sift_derived_dir_read`).
#[derive(Clone, Debug)]
pub struct DirReadOut {
    pub root: DecodedDirRoot,
    pub first_record: Option<[u8; 384]>,
    pub blocks: Vec<u32>,
    pub leaf_ends: Vec<i32>,
    pub leaf_hashes: Option<Vec<u64>>,
    pub epochs: Vec<SiftDerivedEpoch>,
    pub epoch_leaf_ends: Vec<i32>,
    pub epochs_rev: bool,
    pub nrecords: usize,
    pub gens: i32,
    pub has_batch_cd: bool,
    pub pages_read: u64,
    pub epoch_pages_read: u64,
}

struct DirWalker<'a, H: DerivedPageHost, C: Lz4Codec, S: DerivedRecSink> {
    host: &'a mut H,
    lz4: &'a C,
    sink: &'a mut S,
    nrecords_expected: usize,
    packed: bool,
    slices: bool,
    header_only: bool,
    want_first: bool,
    expect_v3: bool,
    expect_v4: bool,
    root: DecodedDirRoot,
    first_record: Option<[u8; 384]>,
    blocks: Vec<u32>,
    leaf_ends: Vec<i32>,
    leaf_hashes: Vec<u64>,
    inline_epochs: Vec<SiftDerivedEpoch>,
    nread: usize,
    prev_rec: Option<DerivedRecord>,
    v4_recs: Vec<DerivedRecord>,
    gens: i32,
    has_batch_cd: bool,
    pages_read: u64,
}

impl<H: DerivedPageHost, C: Lz4Codec, S: DerivedRecSink> DirWalker<'_, H, C, S> {
    fn entry_count(&self, level: usize, at: usize) -> usize {
        if level == 0 {
            LEAF_CAP.min(self.nrecords_expected.saturating_sub(at * LEAF_CAP))
        } else {
            self.root
                .fan
                .min((self.root.count[level - 1] as usize).saturating_sub(at * self.root.fan))
        }
    }

    fn visit(
        &mut self,
        blk: u32,
        expected_gen: u64,
        level_opt: Option<usize>,
        at: usize,
    ) -> Result<(), SiftError> {
        let mut raw = [0u8; BLCKSZ];
        self.host.read_page(blk, &mut raw)?;
        self.pages_read += 1;
        let is_root = level_opt.is_none();
        let (payload, magic, pg_level, n, ordinal) =
            parse_dir_page_prefix(&raw, blk, if is_root { expected_gen } else { 0 })?;

        let (level, extra) = if is_root {
            let (dr, ex) = decode_root_header(
                blk,
                payload,
                self.nrecords_expected,
                self.expect_v3,
                self.expect_v4,
            )?;
            let top = dr.levels - 1;
            if !self.header_only {
                self.blocks = vec![INVALID_BLOCK_NUMBER; dr.npages];
                self.leaf_ends = vec![0i32; dr.nleaves];
                if dr.v4_has_leaf_hash() && dr.levels > 1 {
                    self.leaf_hashes = vec![0u64; dr.nleaves];
                }
            }
            self.root = dr;
            (top, ex)
        } else {
            check_non_root_magic(blk, magic, self.root.v4, self.root.v3, self.root.keyed)?;
            (level_opt.unwrap_or(0), 0usize)
        };

        let stamps = if extra > 0 {
            inline_epoch_bytes(&self.root.fields.validated)
        } else {
            0
        };
        let leaf_cap = if self.root.v4 {
            V4_LEAF_LZ4_CAP
        } else {
            LEAF_CAP
        };
        self.v4_recs.clear();
        let branch_stride = if self.root.v4_has_leaf_hash() {
            V4_BRANCH_ENTRY_V2_BYTES
        } else if self.root.v3 {
            24
        } else {
            4
        };
        let bytes = if self.root.v4 && level == 0 {
            if payload.len() < DIR_HEADER + extra + stamps || payload.len() > SIFT_PAGE_PAYLOAD {
                return Err(corrupt_blk(blk, "Format 2.5 derived directory page"));
            }
            let leaf_avail = &payload[DIR_HEADER + extra..payload.len() - stamps];
            if self.header_only {
                let res = decode_v4_leaf(self.lz4, blk, leaf_avail, n, V4LeafReadMode::VerifyOnly)?;
                if self.want_first && n > 0 {
                    let rec0 = decode_v4_leaf_one(self.lz4, blk, leaf_avail, n, 0)?;
                    let mut raw0 = [0u8; 384];
                    rec0.encode(&mut raw0)?;
                    self.first_record = Some(raw0);
                }
                res.used_bytes
            } else {
                let res = decode_v4_leaf(
                    self.lz4,
                    blk,
                    leaf_avail,
                    n,
                    V4LeafReadMode::DecodeAll(&mut self.v4_recs),
                )?;
                res.used_bytes
            }
        } else {
            let esz = if level == 0 { 384 } else { branch_stride };
            n * esz
        };

        if pg_level != level
            || payload.len() != DIR_HEADER + extra + bytes + stamps
            || DIR_HEADER + extra + bytes + stamps > SIFT_PAGE_PAYLOAD
            || ((!self.root.keyed || (!is_root && level > 0)) && ordinal != at as u32)
            || (!self.root.keyed && n != self.entry_count(level, at))
            || if level == 0 {
                n > leaf_cap
                    || (n == 0 && (!is_root || self.nrecords_expected > 0))
                    || n > self.nrecords_expected.saturating_sub(self.nread)
            } else {
                n != self.entry_count(level, at)
            }
        {
            return Err(corrupt_blk(blk, "derived directory page"));
        }

        let entries = &payload[DIR_HEADER + extra..DIR_HEADER + extra + bytes];
        if level > 0 && self.root.v3 {
            let (bents, hashes) =
                decode_branch_entries_stride(entries, n, self.root.v4_has_leaf_hash());
            self.host.note_v3_check_branch();
            check_v3_branch(&bents, is_root, self.nrecords_expected as i32)
                .map_err(|msg| SiftError::corrupt_index(format!("Block {blk}: {msg}")))?;
            if level == 1 && !self.header_only && self.root.v4_has_leaf_hash() {
                let base = at * self.root.fan;
                self.leaf_hashes[base..base + n].copy_from_slice(&hashes);
            }
        }
        if level == 0 && self.root.keyed && !is_root {
            let first_gen = if self.root.v4 {
                if let Some(r0) = self.v4_recs.first() {
                    r0.link.src_gen as u32
                } else if let Some(ref raw0) = self.first_record {
                    rec_key_fields(raw0).0 as u32
                } else {
                    let leaf_avail = &payload[DIR_HEADER + extra..payload.len() - stamps];
                    let r0 = decode_v4_leaf_one(self.lz4, blk, leaf_avail, n, 0)?;
                    r0.link.src_gen as u32
                }
            } else {
                u64::from_le_bytes(entries[0..8].try_into().unwrap_or([0; 8])) as u32
            };
            if ordinal != first_gen {
                return Err(corrupt_blk(blk, "derived directory generation"));
            }
        }
        if stamps > 0 {
            let sb = &payload[DIR_HEADER + extra + bytes..];
            let ecnt = stamps / SiftDerivedEpoch::WIRE_SIZE;
            self.inline_epochs.reserve(ecnt);
            for i in 0..ecnt {
                let off = i * SiftDerivedEpoch::WIRE_SIZE;
                self.inline_epochs.push(SiftDerivedEpoch::decode(
                    &sb[off..off + SiftDerivedEpoch::WIRE_SIZE],
                )?);
            }
        }
        if self.header_only && !self.want_first {
            return Ok(());
        }
        if !self.header_only {
            self.blocks[self.root.offset[level] as usize + at] = blk;
        }
        if level == 0 {
            if self.header_only {
                if !self.root.v4 && n > 0 {
                    let mut raw0 = [0u8; 384];
                    raw0.copy_from_slice(&entries[0..384]);
                    self.first_record = Some(raw0);
                }
                return Ok(());
            }
            if self.root.v4 {
                for i in 0..self.v4_recs.len() {
                    let r = self.v4_recs[i];
                    self.consume_record(&r)?;
                }
            } else {
                for i in 0..n {
                    let mut rb = [0u8; 384];
                    rb.copy_from_slice(&entries[i * 384..(i + 1) * 384]);
                    let r = DerivedRecord::decode(&rb)?;
                    self.consume_record_raw(&r, &rb)?;
                }
            }
            self.leaf_ends[at] = self.nread as i32;
        } else {
            let limit = if self.header_only { 1 } else { n };
            let mut children = Vec::with_capacity(limit);
            if self.root.v3 {
                for i in 0..limit {
                    let o = i * branch_stride + 16;
                    children.push(u32::from_le_bytes(
                        entries[o..o + 4].try_into().unwrap_or([0; 4]),
                    ));
                }
            } else {
                for i in 0..limit {
                    let o = i * 4;
                    children.push(u32::from_le_bytes(
                        entries[o..o + 4].try_into().unwrap_or([0; 4]),
                    ));
                }
            }
            for (i, child) in children.into_iter().enumerate() {
                self.visit(child, expected_gen, Some(level - 1), at * self.root.fan + i)?;
            }
        }
        Ok(())
    }

    fn consume_record(&mut self, r: &DerivedRecord) -> Result<(), SiftError> {
        let mut raw = [0u8; 384];
        r.encode(&mut raw)?;
        self.consume_record_raw(r, &raw)
    }

    fn consume_record_raw(&mut self, r: &DerivedRecord, raw: &[u8; 384]) -> Result<(), SiftError> {
        if !check_dir_record(
            self.root.link_mode,
            r,
            self.prev_rec.as_ref(),
            self.packed,
            self.slices,
            false,
        ) {
            return Err(SiftError::corrupt_index(
                "An invalid record is in the derived directory.",
            ));
        }
        if !is_synthetic_gen(r.link.src_gen)
            && self
                .prev_rec
                .as_ref()
                .is_none_or(|p| p.link.src_gen != r.link.src_gen)
        {
            self.gens += 1;
        }
        self.has_batch_cd |= (r.link.flags & SIFT_DERIVED_BATCH_CD) != 0;
        self.prev_rec = Some(*r);
        self.sink.put_raw(raw)?;
        self.nread += 1;
        Ok(())
    }
}

/// Reads a Format 2.1–2.5 derived directory (header-only or full tree + epochs)
/// (`sift_derived_dir_read` in `src/col/f2/derived/ledger_dir.c`).
pub fn read_dir_io<H: DerivedPageHost, C: Lz4Codec, S: DerivedRecSink>(
    host: &mut H,
    lz4: &C,
    sink: &mut S,
    root_blk: u32,
    root_gen: u64,
    nrecords: usize,
    packed: bool,
    slices: bool,
    expect_v3: bool,
    expect_v4: bool,
    header_only: bool,
    want_first: bool,
) -> Result<DirReadOut, SiftError> {
    let mut w = DirWalker {
        host,
        lz4,
        sink,
        nrecords_expected: nrecords,
        packed,
        slices,
        header_only,
        want_first,
        expect_v3,
        expect_v4,
        root: DecodedDirRoot::default(),
        first_record: None,
        blocks: Vec::new(),
        leaf_ends: Vec::new(),
        leaf_hashes: Vec::new(),
        inline_epochs: Vec::new(),
        nread: 0,
        prev_rec: None,
        v4_recs: Vec::new(),
        gens: 0,
        has_batch_cd: false,
        pages_read: 0,
    };
    w.visit(root_blk, root_gen, None, 0)?;

    if header_only {
        if let Some(ref raw0) = w.first_record {
            let r0 = DerivedRecord::decode(raw0)?;
            if !check_dir_record(w.root.link_mode, &r0, None, packed, slices, false) {
                return Err(SiftError::corrupt_index(
                    "An invalid record is in the derived directory.",
                ));
            }
        }
        return Ok(DirReadOut {
            root: w.root,
            first_record: w.first_record,
            blocks: Vec::new(),
            leaf_ends: Vec::new(),
            leaf_hashes: None,
            epochs: w.inline_epochs,
            epoch_leaf_ends: Vec::new(),
            epochs_rev: false,
            nrecords: 0,
            gens: 0,
            has_batch_cd: false,
            pages_read: w.pages_read,
            epoch_pages_read: 0,
        });
    }

    if w.nread != nrecords {
        return Err(SiftError::corrupt_index(
            "The derived directory record count disagrees with its anchor.",
        ));
    }

    let mut epochs = w.inline_epochs;
    let mut epoch_leaf_ends = Vec::new();
    let mut epochs_rev = false;
    let mut epoch_pages_read = 0u64;
    if w.root.fields.validated.count > 0 && epochs.is_empty() {
        if w.root.v4 {
            let er = read_epoch_tree_io(
                w.host,
                w.lz4,
                &w.root.fields.validated,
                w.root.epoch_levels,
                w.root.epoch_pages,
                None,
                true,
            )?;
            w.blocks.extend_from_slice(&er.blocks);
            epochs = er.epochs;
            epoch_leaf_ends = er.leaf_ends;
            epoch_pages_read = er.pages_read;
        } else {
            let er = read_epoch_chain_io(w.host, &w.root.fields.validated, None, true)?;
            w.blocks.extend_from_slice(&er.blocks);
            epochs = er.epochs;
            epochs_rev = er.is_rev;
            epoch_pages_read = er.pages_read;
        }
    }

    Ok(DirReadOut {
        root: w.root,
        first_record: w.first_record,
        blocks: w.blocks,
        leaf_ends: w.leaf_ends,
        leaf_hashes: (!w.leaf_hashes.is_empty()).then_some(w.leaf_hashes),
        epochs,
        epoch_leaf_ends,
        epochs_rev,
        nrecords: w.nread,
        gens: w.gens,
        has_batch_cd: w.has_batch_cd,
        pages_read: w.pages_read,
        epoch_pages_read,
    })
}
