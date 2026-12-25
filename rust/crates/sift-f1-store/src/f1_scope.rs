#![forbid(unsafe_code)]

//! Format 1 superunit & scope key-group summaries (`CUPS` minor 12, `CUPK` minor 51),
//! connection/scope journal stamps (`CSTP`/`CSTJ` minor 44/45/49), cut-leaf records
//! (`CCUT`), and keystore value runs (`SIFT_SEG_VALRUN` minor 46/50).
//!
//! Mirrors `src/col/f1/seg/int.h`, `src/col/f1/seg_write/{summary.c,groups.c,seg_write.c}`,
//! and `src/col/f1/preagg/preagg.h`.

use sift_abi::varint::put_varint;
use sift_host::SiftError;

use crate::wire::{SIFT_PAGEMASK_WORDS, SiftSegEntry, SiftSegKind, WireCursor, corrupt_data};

pub const SUPER_MAGIC: u32 = 0x5350_5543;
pub const SUPER_KMAGIC: u32 = 0x4B50_5543;
pub const SEG_STAMPS_MAGIC: u32 = 0x5054_5343;
pub const SEG_STAMPS_JOURNALS_MAGIC: u32 = 0x4A54_5343;
pub const SEG_CUT_MAGIC: u32 = 0x5455_4343;

pub const SIFT_SUPER_MIN_FAN: u32 = 2;
pub const SIFT_SUPER_MAX_FAN: u32 = 256;
pub const SIFT_SUPER_LEAF_OK: u32 = 0x02;
pub const SIFT_SUPER_HEADER_SIZE: usize = 32;
pub const SIFT_SUPER_LEAF_SIZE: usize = 64;
pub const SIFT_COL_CUT_MAX: usize = 4;
pub const SIFT_SCOPE_MAX: usize = 4;
pub const SIFT_SCOPE_JOURNALS: usize = 3;

/// Packs the 64-bit `CUPK` key-group blob split descriptor (`SUPER_X`).
#[inline]
pub const fn super_x_pack(merged: u32, extra: u32, rollup: bool, dset_mask: u8) -> u64 {
    (merged as u64)
        | (((extra as u64) & 0x00FF_FFFF) << 32)
        | (((dset_mask as u64) & 0x7F) << 56)
        | ((rollup as u64) << 63)
}

#[inline]
pub const fn super_x_merged(x: u64) -> u32 {
    (x & 0xFFFF_FFFF) as u32
}

#[inline]
pub const fn super_x_extra(x: u64) -> u32 {
    ((x >> 32) & 0x00FF_FFFF) as u32
}

#[inline]
pub const fn super_x_dsets(x: u64) -> u8 {
    ((x >> 56) & 0x7F) as u8
}

#[inline]
pub const fn super_x_has_rollup(x: u64) -> bool {
    (x >> 63) != 0
}

/// 32-byte `SuperHeader` shared by `CUPS` and `CUPK`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SuperHeader {
    pub magic: u32,
    pub fan: u32,
    pub nsu: u32,
    pub nleaf: u32,
    pub cubedir_off: u64,
    pub cube_bytes: u64,
}

impl SuperHeader {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.fan.to_le_bytes());
        out.extend_from_slice(&self.nsu.to_le_bytes());
        out.extend_from_slice(&self.nleaf.to_le_bytes());
        out.extend_from_slice(&self.cubedir_off.to_le_bytes());
        out.extend_from_slice(&self.cube_bytes.to_le_bytes());
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        let magic = c.read_u32()?;
        let fan = c.read_u32()?;
        let nsu = c.read_u32()?;
        let nleaf = c.read_u32()?;
        let cubedir_off = c.read_u64()?;
        let cube_bytes = c.read_u64()?;
        if (magic != SUPER_MAGIC && magic != SUPER_KMAGIC)
            || fan == 0
            || fan > SIFT_SUPER_MAX_FAN
            || nsu == 0
        {
            return Err(corrupt_data(format!(
                "corrupt SuperHeader (magic=0x{magic:08x}, fan={fan}, nsu={nsu})"
            )));
        }
        Ok(Self {
            magic,
            fan,
            nsu,
            nleaf,
            cubedir_off,
            cube_bytes,
        })
    }
}

/// 64-byte per-group leaf summary (`SiftCSuperLeaf`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SuperLeaf {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub nvals: u32,
    pub sum: i128,
    pub sumsq: i128,
    pub flags: u32,
    pub zflags: u32,
}

impl SuperLeaf {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.min.to_le_bytes());
        out.extend_from_slice(&self.max.to_le_bytes());
        out.extend_from_slice(&self.nnull.to_le_bytes());
        out.extend_from_slice(&self.nvals.to_le_bytes());
        let sum_u = self.sum as u128;
        let sumsq_u = self.sumsq as u128;
        out.extend_from_slice(&(sum_u as u64).to_le_bytes());
        out.extend_from_slice(&((sum_u >> 64) as u64).to_le_bytes());
        out.extend_from_slice(&(sumsq_u as u64).to_le_bytes());
        out.extend_from_slice(&((sumsq_u >> 64) as u64).to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.zflags.to_le_bytes());
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        let min = c.read_i64()?;
        let max = c.read_i64()?;
        let nnull = c.read_u32()?;
        let nvals = c.read_u32()?;
        let sum_lo = u128::from(c.read_u64()?);
        let sum_hi = u128::from(c.read_u64()?);
        let sumsq_lo = u128::from(c.read_u64()?);
        let sumsq_hi = u128::from(c.read_u64()?);
        let flags = c.read_u32()?;
        let zflags = c.read_u32()?;
        Ok(Self {
            min,
            max,
            nnull,
            nvals,
            sum: (sum_lo | (sum_hi << 64)) as i128,
            sumsq: (sumsq_lo | (sumsq_hi << 64)) as i128,
            flags,
            zflags,
        })
    }
}

/// Complete `CUPS` (fan-grouped superunits) or `CUPK` (scope key-groups) block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopeSuperBlock {
    pub keyed: bool,
    pub fan: u32,
    pub nsb: u32,
    pub nleaf: u32,
    /// Only present for `CUPK` (`keyed == true`): `(first_unit, n_units, xsplit)` per group.
    pub key_groups: Vec<(u32, u32, u64)>,
    /// One 256-bit page mask (`[u64; 4]`) per unit (`len == nsb`).
    pub unit_pagemasks: Vec<[u64; SIFT_PAGEMASK_WORDS]>,
    /// `[nleaf][nsu]` flattened in leaf-major order (`len == nleaf * nsu`).
    pub leaf_summaries: Vec<SuperLeaf>,
    /// Optional per-group cube blobs (`len == nsu` when non-empty).
    pub group_cubes: Vec<Vec<u8>>,
    /// Optional `CUPK` per-group `dsets` blobs (`len == nsu` when non-empty).
    pub group_dsets: Vec<Vec<u8>>,
}

impl ScopeSuperBlock {
    pub fn nsu(&self) -> u32 {
        if self.keyed {
            self.key_groups.len() as u32
        } else {
            self.nsb.div_ceil(self.fan.max(1))
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        let nsu = self.nsu();
        if nsu == 0
            || self.unit_pagemasks.len() != self.nsb as usize
            || self.leaf_summaries.len() != (self.nleaf as usize) * (nsu as usize)
        {
            return Err(SiftError::InvalidParam {
                msg: "ScopeSuperBlock dimensions inconsistent".to_owned(),
            });
        }
        let has_cubes =
            !self.group_cubes.is_empty() && self.group_cubes.iter().any(|b| !b.is_empty());
        if has_cubes && self.group_cubes.len() != nsu as usize {
            return Err(SiftError::InvalidParam {
                msg: "ScopeSuperBlock group_cubes length != nsu".to_owned(),
            });
        }
        let mut cube_offs = Vec::with_capacity(nsu as usize + 1);
        let mut cube_data = Vec::new();
        if has_cubes {
            cube_offs.push(0u64);
            for b in &self.group_cubes {
                cube_data.extend_from_slice(b);
                cube_offs.push(cube_data.len() as u64);
            }
        }

        let keyed_prefix = if self.keyed {
            (nsu as usize) * 4 + (nsu as usize) * 4 + 8 + (nsu as usize) * 8
        } else {
            0
        };
        let pmask_bytes = (self.nsb as usize) * SIFT_PAGEMASK_WORDS * 8;
        let leaf_bytes = self.leaf_summaries.len() * SIFT_SUPER_LEAF_SIZE;
        let cubedir_off = if has_cubes {
            (SIFT_SUPER_HEADER_SIZE + keyed_prefix + pmask_bytes + leaf_bytes) as u64
        } else {
            0
        };

        let hdr = SuperHeader {
            magic: if self.keyed {
                SUPER_KMAGIC
            } else {
                SUPER_MAGIC
            },
            fan: self.fan,
            nsu,
            nleaf: self.nleaf,
            cubedir_off,
            cube_bytes: cube_data.len() as u64,
        };
        let mut out = Vec::new();
        hdr.encode(&mut out);
        if self.keyed {
            for &(first, _, _) in &self.key_groups {
                out.extend_from_slice(&first.to_le_bytes());
            }
            for &(_, n, _) in &self.key_groups {
                out.extend_from_slice(&n.to_le_bytes());
            }
            out.extend_from_slice(&u64::from(self.fan).to_le_bytes());
            for &(_, _, x) in &self.key_groups {
                out.extend_from_slice(&x.to_le_bytes());
            }
        }
        for pm in &self.unit_pagemasks {
            for w in pm {
                out.extend_from_slice(&w.to_le_bytes());
            }
        }
        for sl in &self.leaf_summaries {
            sl.encode(&mut out);
        }
        if has_cubes {
            for &o in &cube_offs {
                out.extend_from_slice(&o.to_le_bytes());
            }
            out.extend_from_slice(&cube_data);
        }
        if self.keyed
            && !self.group_dsets.is_empty()
            && self.group_dsets.iter().any(|b| !b.is_empty())
        {
            if self.group_dsets.len() != nsu as usize {
                return Err(SiftError::InvalidParam {
                    msg: "CUPK group_dsets length != nsu".to_owned(),
                });
            }
            let mut soffs = Vec::with_capacity(nsu as usize + 1);
            let mut sdata = Vec::new();
            soffs.push(0u64);
            for b in &self.group_dsets {
                sdata.extend_from_slice(b);
                soffs.push(sdata.len() as u64);
            }
            for &o in &soffs {
                out.extend_from_slice(&o.to_le_bytes());
            }
            out.extend_from_slice(&sdata);
        }
        Ok(out)
    }

    pub fn decode(data: &[u8], nsb: u32) -> Result<Self, SiftError> {
        let mut c = WireCursor::new(data);
        let hdr = SuperHeader::decode(&mut c)?;
        let keyed = hdr.magic == SUPER_KMAGIC;
        let nsu = hdr.nsu as usize;

        let mut key_groups = Vec::new();
        if keyed {
            let mut gfirst = Vec::with_capacity(nsu);
            let mut gn = Vec::with_capacity(nsu);
            let mut xsplit = Vec::with_capacity(nsu);
            for _ in 0..nsu {
                gfirst.push(c.read_u32()?);
            }
            for _ in 0..nsu {
                gn.push(c.read_u32()?);
            }
            let fan_rep = c.read_u64()?;
            if fan_rep != u64::from(hdr.fan) {
                return Err(corrupt_data("CUPK repeated fan mismatch"));
            }
            for _ in 0..nsu {
                xsplit.push(c.read_u64()?);
            }
            for i in 0..nsu {
                if gn[i] < SIFT_SUPER_MIN_FAN
                    || gn[i] > SIFT_SUPER_MAX_FAN
                    || gfirst[i] + gn[i] > nsb
                {
                    return Err(corrupt_data("CUPK key group unit range invalid"));
                }
                key_groups.push((gfirst[i], gn[i], xsplit[i]));
            }
        } else if hdr.nsu != nsb.div_ceil(hdr.fan) {
            return Err(corrupt_data("CUPS nsu != ceil(nsb / fan)"));
        }

        let mut unit_pagemasks = Vec::with_capacity(nsb as usize);
        for _ in 0..nsb {
            unit_pagemasks.push([c.read_u64()?, c.read_u64()?, c.read_u64()?, c.read_u64()?]);
        }
        let mut leaf_summaries = Vec::with_capacity((hdr.nleaf as usize) * nsu);
        for _ in 0..(hdr.nleaf as usize) * nsu {
            leaf_summaries.push(SuperLeaf::decode(&mut c)?);
        }

        let mut group_cubes = Vec::new();
        if hdr.cubedir_off != 0 {
            if c.pos() != hdr.cubedir_off as usize {
                return Err(corrupt_data("SuperHeader cubedir_off mismatch"));
            }
            let mut coffs = Vec::with_capacity(nsu + 1);
            for _ in 0..=nsu {
                coffs.push(c.read_u64()?);
            }
            if coffs[0] != 0 || coffs[nsu] != hdr.cube_bytes {
                return Err(corrupt_data("SuperHeader cube directory bounds mismatch"));
            }
            let cbytes = c.read_bytes(hdr.cube_bytes as usize)?;
            for i in 0..nsu {
                if coffs[i + 1] < coffs[i] {
                    return Err(corrupt_data("SuperHeader cube offsets not monotonic"));
                }
                group_cubes.push(cbytes[coffs[i] as usize..coffs[i + 1] as usize].to_vec());
            }
        }

        let mut group_dsets = Vec::new();
        if keyed && !c.is_eof() {
            let mut soffs = Vec::with_capacity(nsu + 1);
            for _ in 0..=nsu {
                soffs.push(c.read_u64()?);
            }
            let total_s = soffs[nsu] as usize;
            if soffs[0] != 0 || total_s > c.remaining() {
                return Err(corrupt_data("CUPK dsets directory bounds invalid"));
            }
            let sbytes = c.read_bytes(total_s)?;
            for i in 0..nsu {
                if soffs[i + 1] < soffs[i] {
                    return Err(corrupt_data("CUPK dsets offsets not monotonic"));
                }
                group_dsets.push(sbytes[soffs[i] as usize..soffs[i + 1] as usize].to_vec());
            }
        }

        Ok(Self {
            keyed,
            fan: hdr.fan,
            nsb,
            nleaf: hdr.nleaf,
            key_groups,
            unit_pagemasks,
            leaf_summaries,
            group_cubes,
            group_dsets,
        })
    }
}

/// Connection / scope journal stamp (`SiftConnStamp`, 16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ConnStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

/// Schema section tail encoding `CCUT` (key-cut leaves) + `CSTP`/`CSTJ` stamps.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SegmentScopeMeta {
    pub cut_leaves: Vec<i16>,
    pub conn_stamps: Vec<ConnStamp>,
    /// Per scope: 1 stamp (`CSTP`) or up to 3 journal stamps (`CSTJ`, minor 49 two-hop).
    pub scope_stamps: Vec<Vec<ConnStamp>>,
}

impl SegmentScopeMeta {
    pub fn encode_tail(&self, out: &mut Vec<u8>) -> Result<(), SiftError> {
        if self.cut_leaves.len() > SIFT_COL_CUT_MAX || self.scope_stamps.len() > SIFT_SCOPE_MAX {
            return Err(SiftError::InvalidParam {
                msg: "cut_leaves or scope_stamps exceeds Format 1 limits".to_owned(),
            });
        }
        if !self.cut_leaves.is_empty() {
            for &leaf in &self.cut_leaves {
                out.extend_from_slice(&leaf.to_le_bytes());
            }
            out.extend_from_slice(&(self.cut_leaves.len() as u32).to_le_bytes());
            out.extend_from_slice(&SEG_CUT_MAGIC.to_le_bytes());
        }
        if !self.conn_stamps.is_empty() || !self.scope_stamps.is_empty() {
            let multi = self.scope_stamps.iter().any(|s| s.len() > 1);
            let mut total = self.conn_stamps.len() as u32;
            for st in &self.conn_stamps {
                out.extend_from_slice(&st.lineage.to_le_bytes());
                out.extend_from_slice(&st.xmin.to_le_bytes());
                out.extend_from_slice(&st.reserved.to_le_bytes());
            }
            for sc in &self.scope_stamps {
                total += sc.len() as u32;
                for st in sc {
                    out.extend_from_slice(&st.lineage.to_le_bytes());
                    out.extend_from_slice(&st.xmin.to_le_bytes());
                    out.extend_from_slice(&st.reserved.to_le_bytes());
                }
            }
            if multi {
                for sc in &self.scope_stamps {
                    out.extend_from_slice(&(sc.len() as u32).to_le_bytes());
                }
            }
            out.extend_from_slice(&total.to_le_bytes());
            let magic = if multi {
                SEG_STAMPS_JOURNALS_MAGIC
            } else {
                SEG_STAMPS_MAGIC
            };
            out.extend_from_slice(&magic.to_le_bytes());
        }
        Ok(())
    }

    pub fn decode_tail(
        mut tail: &[u8],
        nconn: usize,
        nscope: usize,
    ) -> Result<(Self, usize), SiftError> {
        let mut meta = Self::default();
        let mut consumed = 0usize;

        if tail.len() >= 8 {
            let magic = u32::from_le_bytes(tail[tail.len() - 4..].try_into().unwrap_or([0u8; 4]));
            if magic == SEG_STAMPS_MAGIC || magic == SEG_STAMPS_JOURNALS_MAGIC {
                let total = u32::from_le_bytes(
                    tail[tail.len() - 8..tail.len() - 4]
                        .try_into()
                        .unwrap_or([0u8; 4]),
                ) as usize;
                let counts_len = if magic == SEG_STAMPS_JOURNALS_MAGIC {
                    nscope * 4
                } else {
                    0
                };
                let stamps_bytes = total * 16;
                let need = stamps_bytes + counts_len + 8;
                if tail.len() < need {
                    return Err(corrupt_data("CSTP/CSTJ stamp tail truncated"));
                }
                let start = tail.len() - need;
                let mut sc = WireCursor::new(&tail[start..]);
                let mut all_stamps = Vec::with_capacity(total);
                for _ in 0..total {
                    all_stamps.push(ConnStamp {
                        lineage: sc.read_u64()?,
                        xmin: sc.read_u32()?,
                        reserved: sc.read_u32()?,
                    });
                }
                let scope_counts: Vec<usize> = if magic == SEG_STAMPS_JOURNALS_MAGIC {
                    let mut v = Vec::with_capacity(nscope);
                    for _ in 0..nscope {
                        let cnt = sc.read_u32()? as usize;
                        if cnt == 0 || cnt > SIFT_SCOPE_JOURNALS {
                            return Err(corrupt_data("CSTJ scope journal count out of range"));
                        }
                        v.push(cnt);
                    }
                    v
                } else {
                    vec![1usize; nscope]
                };
                if nconn + scope_counts.iter().sum::<usize>() != total {
                    return Err(corrupt_data("CSTP/CSTJ total stamp count mismatch"));
                }
                meta.conn_stamps = all_stamps[..nconn].to_vec();
                let mut pos = nconn;
                for cnt in scope_counts {
                    meta.scope_stamps.push(all_stamps[pos..pos + cnt].to_vec());
                    pos += cnt;
                }
                tail = &tail[..start];
                consumed += need;
            }
        }

        if tail.len() >= 8 {
            let magic = u32::from_le_bytes(tail[tail.len() - 4..].try_into().unwrap_or([0u8; 4]));
            if magic == SEG_CUT_MAGIC {
                let ncut = u32::from_le_bytes(
                    tail[tail.len() - 8..tail.len() - 4]
                        .try_into()
                        .unwrap_or([0u8; 4]),
                ) as usize;
                let need = ncut * 2 + 8;
                if ncut > SIFT_COL_CUT_MAX || tail.len() < need {
                    return Err(corrupt_data("CCUT record invalid or truncated"));
                }
                let start = tail.len() - need;
                let mut cc = WireCursor::new(&tail[start..]);
                for _ in 0..ncut {
                    meta.cut_leaves.push(cc.read_i16()?);
                }
                consumed += need;
            }
        }

        Ok((meta, consumed))
    }
}

/// Constructs a Format 1 keystore value-run directory entry (`SIFT_SEG_VALRUN`, minor 46/50).
pub fn valrun_seg_entry(
    generation: u64,
    format: u8,
    header_blk: u32,
    epoch: u32,
    first_code: u64,
    nvalues: u64,
    bytes: u64,
) -> SiftSegEntry {
    SiftSegEntry {
        generation,
        kind: SiftSegKind::ValRun as u8,
        format,
        flags: 0,
        header_blk,
        sb_lo: 0,
        sb_hi: 0,
        reserved: epoch,
        pad: 0,
        ndocs: nvalues,
        sum_dl: first_code,
        bytes,
    }
}

/// Compact calendar-month ID set (`dsets`) encoder/decoder for `CUPK` key groups.
pub fn encode_dsets_blob(cal_leaf: u16, leaf_ids: &[u16], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    put_varint(&mut out, u64::from(cal_leaf));
    put_varint(&mut out, leaf_ids.len() as u64);
    for &l in leaf_ids {
        put_varint(&mut out, u64::from(l));
    }
    put_varint(&mut out, payload.len() as u64);
    out.extend_from_slice(payload);
    out
}

pub fn decode_dsets_blob(data: &[u8]) -> Result<(u16, Vec<u16>, Vec<u8>), SiftError> {
    let mut c = WireCursor::new(data);
    let cal_leaf = c.read_varint_u64()? as u16;
    let n = c.read_varint_u64()? as usize;
    if n > 128 {
        return Err(corrupt_data("dsets leaf count exceeds max"));
    }
    let mut leaves = Vec::with_capacity(n);
    for _ in 0..n {
        leaves.push(c.read_varint_u64()? as u16);
    }
    let plen = c.read_varint_u64()? as usize;
    let payload = c.read_bytes(plen)?.to_vec();
    if !c.is_eof() {
        return Err(corrupt_data("trailing bytes in dsets blob"));
    }
    Ok((cal_leaf, leaves, payload))
}
