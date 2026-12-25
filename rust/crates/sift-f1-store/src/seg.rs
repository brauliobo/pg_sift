#![forbid(unsafe_code)]

//! Format 1 immutable column segment wire reader & writer (`UNITS`, `COLD`,
//! `COLZ`, `COLP`, `COLV`, `LST1`, `MRR1`, `NET`, `SBDIR`).
//!
//! Mirrors `src/col/f1/seg/{seg.h,int.h,mirror.c,zone.c,vers.c,verify.c}` and
//! `src/col/f1/seg_write/{seg_write.c,dict.c,summary.c}` over `StreamWriter` /
//! `StreamReader` + `Live1` + `SiftSegHeader`.

use sift_abi::align::align8;
use sift_host::{BlockNo, Host, RelHandle, SiftError};

use crate::dict::{DictSerializeOpts, F1Dict};
use crate::enc::{
    ColStore, F1UnitRecord, SIFT_COL_FORMAT_MAX_READ, SIFT_COL_FORMAT_MIN_READ, SiftCZone,
    decode_f1_unit,
};
use crate::f1_preagg::{ColpHeader, F1CubeBlob, F1LeafAgg, pagg_version_for_minor};
use crate::f1_scope::{ScopeSuperBlock, SegmentScopeMeta};
use crate::live::{LiveRun, live1_write};
use crate::store::{StreamReader, StreamWriter, read_seghdr, write_seghdr};
use crate::wire::{
    SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS, SIFT_SEG_LSTATS,
    SIFT_SEG_NET, SIFT_SEG_VERS, SiftSectionRef, SiftSegEntry, SiftSegHeader, SiftSegKind,
    WireCursor, corrupt_index,
};

pub const DICTS_MAGIC: u32 = 0x4444_4F43;
pub const ZONES_MAGIC: u32 = 0x5A4C_4F43;
pub const LST_MAGIC: u32 = 0x3154_534C;
pub const VERS_MAGIC: u32 = 0x564C_4F43;
pub const MIRROR_MAGIC: u32 = 0x3152_524D;
pub const NET_MAGIC: u32 = 0x3154_454E;

pub const SIFT_CVER_CONST: u8 = 0;
pub const SIFT_CVER_DELTA: u8 = 1;
pub const VU_VEC: u32 = 0x01;
pub const VU_FROZEN: u32 = 0x02;

/// 32-byte unit directory entry (`SiftColSBRef`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SbRef {
    pub id: u32,
    pub nrows: u32,
    pub off: u64,
    pub rank_base: u64,
    pub len: u32,
    pub pad: u32,
}

impl SbRef {
    pub const WIRE_SIZE: usize = 32;

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.id.to_le_bytes());
        out.extend_from_slice(&self.nrows.to_le_bytes());
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.rank_base.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        Ok(Self {
            id: c.read_u32()?,
            nrows: c.read_u32()?,
            off: c.read_u64()?,
            rank_base: c.read_u64()?,
            len: c.read_u32()?,
            pad: c.read_u32()?,
        })
    }
}

pub use crate::seg_aux::*;

// ============================================================================
// Complete Immutable Format 1 Segment Writer & Reader
// ============================================================================

/// Input unit payload for [`F1SegmentBuildInput`].
#[derive(Clone, Debug)]
pub struct F1UnitInput {
    pub sb: u32,
    pub nrows: u32,
    pub encoded_unit: Vec<u8>,
    pub zones: Vec<SiftCZone>,
    pub leaf_aggs: Vec<Option<F1LeafAgg>>,
    pub cube_blob: Vec<u8>,
    pub vers: Option<(Vec<u32>, Vec<u32>)>,
}

/// Full input specification for writing an immutable Format 1 column segment.
#[derive(Clone, Debug)]
pub struct F1SegmentBuildInput {
    pub generation: u64,
    pub format_minor: u8,
    pub stores: Vec<ColStore>,
    pub units: Vec<F1UnitInput>,
    pub dicts: Vec<Option<(F1Dict, DictSerializeOpts)>>,
    pub super_block: Option<ScopeSuperBlock>,
    pub scope_meta: SegmentScopeMeta,
    pub net_payload: Option<Vec<u8>>,
}

/// Writes a complete immutable Format 1 column segment onto `host`:
/// - Stream sections: `UNITS` (`SIFT_SEC_POSTINGS`), `COLD` (`SIFT_SEC_DICT`),
///   `COLZ` + `COLP` (+ `CUPS`/`CUPK`) (`SIFT_SEC_DICTIDX`), `SBDIR` + `SCHEMA` +
///   `CCUT`/`CSTP`/`CSTJ` + optional `COLV` (`SIFT_SEC_DOCMAP`), optional `LST1`,
///   and optional `NET` trailer.
/// - All-live `Live1` run (`SIFT_PT_LIVE`).
/// - Segment header page (`SIFT_PT_SEGHEADER`) with `MRR1` mirror of `SBDIR`.
pub fn write_f1_segment<H: Host, A>(
    host: &H,
    rel: RelHandle,
    mut input: F1SegmentBuildInput,
    mut alloc_block: A,
    live_first: BlockNo,
    hdr_blk: BlockNo,
) -> Result<(SiftSegEntry, LiveRun), SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    if !(SIFT_COL_FORMAT_MIN_READ..=SIFT_COL_FORMAT_MAX_READ).contains(&input.format_minor) {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid F1 column format minor {}", input.format_minor),
        });
    }
    let ncols = input.stores.len();
    let nsb = input.units.len() as u32;
    let mut sw = StreamWriter::new(host, rel, input.generation, &mut alloc_block);

    // 1. UNITS section (SIFT_SEC_POSTINGS)
    let units_off = sw.tell();
    let mut sbdir = Vec::with_capacity(input.units.len());
    let mut total_rows = 0u64;
    let mut sb_lo = u32::MAX;
    let mut sb_hi = 0u32;
    for u in &input.units {
        sw.pad8()?;
        let off = sw.tell() - units_off;
        sw.write(&u.encoded_unit)?;
        sbdir.push(SbRef {
            id: u.sb,
            nrows: u.nrows,
            off,
            rank_base: total_rows,
            len: u.encoded_unit.len() as u32,
            pad: 0,
        });
        total_rows += u64::from(u.nrows);
        sb_lo = sb_lo.min(u.sb);
        sb_hi = sb_hi.max(u.sb);
    }
    sw.pad8()?;
    let units_len = sw.tell() - units_off;

    // 2. DICTS section (`COLD`, SIFT_SEC_DICT)
    let dicts_off = sw.tell();
    let mut dict_tab = vec![0u64; ncols];
    let mut dict_blobs = Vec::new();
    let dict_hdr_len = 8 + ncols * 8;
    for (c, entry) in input.dicts.iter_mut().enumerate() {
        if let Some((dict, opts)) = entry {
            dict_blobs.resize(align8(dict_blobs.len()), 0);
            dict_tab[c] = (dict_hdr_len + dict_blobs.len()) as u64;
            let raw = dict.serialize(host, opts)?;
            dict_blobs.extend_from_slice(&raw);
        }
    }
    sw.write(&encode_magic_table_section(
        DICTS_MAGIC,
        ncols,
        &dict_tab,
        &dict_blobs,
    ))?;
    let dicts_len = sw.tell() - dicts_off;

    // 3. ZONES (`COLZ`) + PREAGG (`COLP` + optional `CUPS`/`CUPK`) section (SIFT_SEC_DICTIDX)
    let zones_off = sw.tell();
    let mut zone_tab = vec![0u64; ncols];
    let mut zone_body = Vec::new();
    let zone_hdr_len = 8 + ncols * 8;
    for (c, zt) in zone_tab.iter_mut().enumerate().take(ncols) {
        zone_body.resize(align8(zone_body.len()), 0);
        *zt = (zone_hdr_len + zone_body.len()) as u64;
        for u in &input.units {
            zone_body.extend_from_slice(&u.zones[c].min.to_le_bytes());
        }
        for u in &input.units {
            zone_body.extend_from_slice(&u.zones[c].max.to_le_bytes());
        }
        for u in &input.units {
            let s = if input.stores[c] == ColStore::Float {
                u.zones[c].sum_f.to_bits()
            } else {
                u.zones[c].sum_i as u64
            };
            zone_body.extend_from_slice(&s.to_le_bytes());
        }
        for u in &input.units {
            zone_body.extend_from_slice(&u.zones[c].nnull.to_le_bytes());
        }
        for u in &input.units {
            zone_body.extend_from_slice(&u.zones[c].nvals.to_le_bytes());
        }
        for u in &input.units {
            zone_body.extend_from_slice(&u.zones[c].flags.to_le_bytes());
        }
        zone_body.resize(align8(zone_body.len()), 0);
        if input.stores[c] == ColStore::Str {
            for u in &input.units {
                for w in &u.zones[c].set {
                    zone_body.extend_from_slice(&w.to_le_bytes());
                }
            }
        }
    }
    sw.write(&encode_magic_table_section(
        ZONES_MAGIC,
        ncols,
        &zone_tab,
        &zone_body,
    ))?;

    // Append COLP pre-aggregates right after COLZ.
    let pver = pagg_version_for_minor(input.format_minor);
    let mut colp = ColpHeader {
        version: pver,
        ncols: ncols as u32,
        nsb,
        lagg_off: vec![0u64; ncols],
        ..ColpHeader::default()
    };
    let mut colp_body = Vec::new();
    let phdr_len = crate::f1_preagg::pagg_hdr_size(pver, ncols);
    for c in 0..ncols {
        if input.stores[c] == ColStore::Int {
            colp_body.resize(align8(colp_body.len()), 0);
            colp.lagg_off[c] = (phdr_len + colp_body.len()) as u64;
            let laggs: Vec<_> = input
                .units
                .iter()
                .map(|u| u.leaf_aggs[c].unwrap_or_default())
                .collect();
            for extract in [
                |la: &crate::f1_preagg::F1LeafAgg| la.sum as u128 as u64,
                |la: &crate::f1_preagg::F1LeafAgg| (la.sum as u128 >> 64) as u64,
                |la: &crate::f1_preagg::F1LeafAgg| la.sumsq as u128 as u64,
                |la: &crate::f1_preagg::F1LeafAgg| (la.sumsq as u128 >> 64) as u64,
            ] {
                for la in &laggs {
                    colp_body.extend_from_slice(&extract(la).to_le_bytes());
                }
            }
            for la in &laggs {
                colp_body.extend_from_slice(&la.flags.to_le_bytes());
            }
            colp_body.resize(align8(colp_body.len()), 0);
        }
    }
    let any_cube = input.units.iter().any(|u| !u.cube_blob.is_empty());
    if any_cube {
        colp_body.resize(align8(colp_body.len()), 0);
        colp.cubedir_off = (phdr_len + colp_body.len()) as u64;
        let mut cdata = Vec::new();
        let mut coffs = Vec::with_capacity(input.units.len() + 1);
        coffs.push(0u64);
        for u in &input.units {
            cdata.extend_from_slice(&u.cube_blob);
            coffs.push(cdata.len() as u64);
        }
        colp.cube_bytes = cdata.len() as u64;
        for &o in &coffs {
            colp_body.extend_from_slice(&o.to_le_bytes());
        }
        colp_body.extend_from_slice(&cdata);
        colp_body.resize(align8(colp_body.len()), 0);
    }
    if pver >= 4
        && let Some(sb) = &input.super_block
    {
        let sbytes = sb.encode()?;
        colp_body.resize(align8(colp_body.len()), 0);
        colp.super_off = (phdr_len + colp_body.len()) as u64;
        colp.super_bytes = sbytes.len() as u64;
        colp_body.extend_from_slice(&sbytes);
        colp_body.resize(align8(colp_body.len()), 0);
    }
    let colp_hdr_bytes = colp.encode()?;
    sw.write(&colp_hdr_bytes)?;
    sw.write(&colp_body)?;
    sw.pad8()?;
    let zones_len = sw.tell() - zones_off;

    // 4. DOCMAP section (`SBDIR` + schema/stamps + optional `COLV`)
    let docmap_off = sw.tell();
    let mut sbdir_bytes = Vec::with_capacity(sbdir.len() * SbRef::WIRE_SIZE);
    for r in &sbdir {
        r.encode(&mut sbdir_bytes);
    }
    sw.write(&sbdir_bytes)?;
    let mut schema_bytes = Vec::with_capacity(4 + ncols);
    schema_bytes.extend_from_slice(&(ncols as u32).to_le_bytes());
    for &st in &input.stores {
        schema_bytes.push(st as u8);
    }
    input.scope_meta.encode_tail(&mut schema_bytes)?;
    let schema_len = schema_bytes.len() as u32;
    sw.write(&schema_bytes.len().to_le_bytes()[..4])?;
    sw.write(&schema_bytes)?;
    sw.pad8()?;

    let mut seg_flags = SIFT_SEG_LSTATS;
    let has_vers = input.units.iter().any(|u| u.vers.is_some());
    if has_vers {
        seg_flags |= SIFT_SEG_VERS;
        let mut vunits = Vec::with_capacity(input.units.len());
        let mut vblob = Vec::new();
        let mut min_xid = u32::MAX;
        let mut max_xid = 0u32;
        for u in &input.units {
            if let Some((xmins, cmins)) = &u.vers {
                let xenc = encode_cver(xmins)?;
                let cenc = encode_cver(cmins)?;
                let off = vblob.len() as u64;
                vblob.extend_from_slice(&xenc);
                vblob.extend_from_slice(&cenc);
                let xlo = xmins.iter().copied().filter(|&x| x != 0).min().unwrap_or(0);
                let xhi = xmins.iter().copied().max().unwrap_or(0);
                let chi = cmins.iter().copied().max().unwrap_or(0);
                if xlo != 0 {
                    min_xid = min_xid.min(xlo);
                }
                max_xid = max_xid.max(xhi);
                vunits.push(VersUnit {
                    xmin_lo: xlo,
                    xmin_hi: xhi,
                    cmin_hi: chi,
                    flags: VU_VEC | if xmins.contains(&0) { VU_FROZEN } else { 0 },
                    off,
                    xlen: xenc.len() as u32,
                    clen: cenc.len() as u32,
                });
            } else {
                vunits.push(VersUnit::default());
            }
        }
        let mut colv = Vec::new();
        colv.extend_from_slice(&VERS_MAGIC.to_le_bytes());
        colv.extend_from_slice(&1u32.to_le_bytes());
        colv.extend_from_slice(&nsb.to_le_bytes());
        colv.extend_from_slice(&0u32.to_le_bytes());
        colv.extend_from_slice(&(if min_xid == u32::MAX { 0 } else { min_xid }).to_le_bytes());
        colv.extend_from_slice(&max_xid.to_le_bytes());
        colv.extend_from_slice(&(vblob.len() as u64).to_le_bytes());
        for vu in &vunits {
            colv.extend_from_slice(&vu.xmin_lo.to_le_bytes());
            colv.extend_from_slice(&vu.xmin_hi.to_le_bytes());
            colv.extend_from_slice(&vu.cmin_hi.to_le_bytes());
            colv.extend_from_slice(&vu.flags.to_le_bytes());
            colv.extend_from_slice(&vu.off.to_le_bytes());
            colv.extend_from_slice(&vu.xlen.to_le_bytes());
            colv.extend_from_slice(&vu.clen.to_le_bytes());
        }
        colv.extend_from_slice(&vblob);
        colv.resize(align8(colv.len()), 0);
        sw.write(&colv)?;
    }
    let docmap_len = sw.tell() - docmap_off;

    // 5. LST1 leaf statistics block immediately after DOCMAP.
    let mut lst_leaves = Vec::with_capacity(ncols);
    for c in 0..ncols {
        let mut ll = LstLeaf {
            min: i64::MAX,
            max: i64::MIN,
            ..LstLeaf::default()
        };
        for u in &input.units {
            let z = &u.zones[c];
            ll.nvals += f64::from(z.nvals);
            ll.nnull += f64::from(z.nnull);
            ll.nzone += 1.0;
            if z.nnull < z.nvals {
                ll.min = ll.min.min(z.min);
                ll.max = ll.max.max(z.max);
            }
        }
        if ll.min > ll.max {
            ll.min = 0;
            ll.max = 0;
        }
        lst_leaves.push(ll);
    }
    let lst_bytes = encode_lst1(nsb, &lst_leaves);
    sw.write(&lst_bytes)?;
    sw.pad8()?;

    // 6. Optional NET net-of-dead trailer with 16-byte footer `(magic, pad, off, len)`.
    if let Some(net) = &input.net_payload {
        seg_flags |= SIFT_SEG_NET;
        let net_off = sw.tell();
        sw.write(net)?;
        sw.pad8()?;
        let mut trailer = [0u8; 16];
        trailer[0..4].copy_from_slice(&NET_MAGIC.to_le_bytes());
        trailer[4..8].copy_from_slice(&(net.len() as u32).to_le_bytes());
        trailer[8..16].copy_from_slice(&net_off.to_le_bytes());
        sw.write(&trailer)?;
    }

    let total_stream_bytes = sw.tell();
    let extents = sw.finish()?;

    // 7. All-live LIVE1 pages + MRR1 mirror inside SEGHEADER.
    let live_run = live1_write(
        host,
        rel,
        input.generation,
        nsb.max(1),
        total_rows,
        live_first,
    )?;
    let mirror = if sbdir_bytes.len() <= 2048 {
        encode_mirror(&[(docmap_off, &sbdir_bytes)])?
    } else {
        Vec::new()
    };

    let mut sections = [SiftSectionRef::default(); 4];
    sections[SIFT_SEC_DOCMAP] = SiftSectionRef {
        off: docmap_off,
        len: docmap_len,
    };
    sections[SIFT_SEC_POSTINGS] = SiftSectionRef {
        off: units_off,
        len: units_len,
    };
    sections[SIFT_SEC_DICT] = SiftSectionRef {
        off: dicts_off,
        len: dicts_len,
    };
    sections[SIFT_SEC_DICTIDX] = SiftSectionRef {
        off: zones_off,
        len: zones_len,
    };

    let seghdr = SiftSegHeader {
        generation: input.generation,
        ndocs: total_rows,
        sum_dl: u64::from(schema_len),
        nterms: ncols as u64,
        avgdl_ref: 0.0,
        sb_lo: if nsb == 0 { 0 } else { sb_lo },
        sb_hi,
        live_first: live_run.first.as_u32(),
        live_npages: live_run.npages,
        dictroot_n: nsb,
        dictroot_off: total_stream_bytes,
        sections,
        extents,
        extra: mirror,
    };
    let _proof = write_seghdr(host, rel, hdr_blk, &seghdr)?;

    let entry = SiftSegEntry {
        generation: input.generation,
        kind: SiftSegKind::Immutable as u8,
        format: input.format_minor,
        flags: seg_flags,
        header_blk: hdr_blk.as_u32(),
        sb_lo: seghdr.sb_lo,
        sb_hi: seghdr.sb_hi,
        reserved: 0,
        pad: 0,
        ndocs: total_rows,
        sum_dl: 0,
        bytes: total_stream_bytes,
    };
    Ok((entry, live_run))
}

/// Opened Format 1 column segment reader (`SiftColSegment`).
#[derive(Debug)]
pub struct F1SegmentReader<'a, H: Host> {
    pub entry: SiftSegEntry,
    pub hdr: SiftSegHeader,
    pub stores: Vec<ColStore>,
    pub sbdir: Vec<SbRef>,
    pub mirror: Vec<(u64, Vec<u8>)>,
    pub live: LiveRun,
    sr: StreamReader<'a, H>,
}

impl<'a, H: Host> F1SegmentReader<'a, H> {
    pub fn open(host: &'a H, rel: RelHandle, entry: SiftSegEntry) -> Result<Self, SiftError> {
        if !(SIFT_COL_FORMAT_MIN_READ..=SIFT_COL_FORMAT_MAX_READ).contains(&entry.format) {
            return Err(SiftError::unsupported(
                format!(
                    "unsupported F1 column segment format minor {}",
                    entry.format
                ),
                "Upgrade pg_sift to read this Format 1 segment.",
            ));
        }
        let hdr = read_seghdr(host, rel, &entry)?;
        let mirror = if !hdr.extra.is_empty() {
            decode_mirror(&hdr.extra)?
        } else {
            Vec::new()
        };
        let mut sr = StreamReader::new(host, rel, hdr.extents.clone(), entry.generation);
        let nsb = hdr.dictroot_n as usize;
        let docmap = hdr.sections[SIFT_SEC_DOCMAP];
        let sbdir_len = nsb * SbRef::WIRE_SIZE;
        let sbdir_raw = Self::read_mirrored(&mut sr, &mirror, docmap.off, sbdir_len)?;
        let mut sc = WireCursor::new(&sbdir_raw);
        let mut sbdir = Vec::with_capacity(nsb);
        for _ in 0..nsb {
            sbdir.push(SbRef::decode(&mut sc)?);
        }

        let slen_raw = sr.read_vec(docmap.off + sbdir_len as u64, 4)?;
        let slen =
            u32::from_le_bytes([slen_raw[0], slen_raw[1], slen_raw[2], slen_raw[3]]) as usize;
        let schema_raw = sr.read_vec(docmap.off + sbdir_len as u64 + 4, slen)?;
        let mut sch_c = WireCursor::new(&schema_raw);
        let ncols = sch_c.read_u32()? as usize;
        let mut stores = Vec::with_capacity(ncols);
        for _ in 0..ncols {
            let st = match sch_c.read_u8()? {
                0 => ColStore::Int,
                1 => ColStore::Float,
                2 => ColStore::Str,
                3 => ColStore::Var,
                other => return Err(corrupt_index(format!("unknown ColStore {other}"))),
            };
            stores.push(st);
        }
        let live = LiveRun {
            generation: entry.generation,
            first: BlockNo::new(hdr.live_first),
            npages: hdr.live_npages,
            nsb: (nsb as u32).max(1),
            nbits: hdr.ndocs,
        };
        live.check_hdr()?;
        Ok(Self {
            entry,
            hdr,
            stores,
            sbdir,
            mirror,
            live,
            sr,
        })
    }

    fn read_mirrored(
        sr: &mut StreamReader<'_, H>,
        mirror: &[(u64, Vec<u8>)],
        off: u64,
        len: usize,
    ) -> Result<Vec<u8>, SiftError> {
        for (moff, mdata) in mirror {
            if off >= *moff && off + len as u64 <= *moff + mdata.len() as u64 {
                let s = (off - *moff) as usize;
                return Ok(mdata[s..s + len].to_vec());
            }
        }
        sr.read_vec(off, len)
    }

    /// Reads and decodes unit `u`.
    pub fn read_unit(&mut self, u: usize) -> Result<F1UnitRecord, SiftError> {
        let r = self
            .sbdir
            .get(u)
            .ok_or_else(|| corrupt_index("unit index out of range"))?;
        let sec = self.hdr.sections[SIFT_SEC_POSTINGS];
        let raw = self.sr.read_vec(sec.off + r.off, r.len as usize)?;
        decode_f1_unit(&raw, self.stores.len(), r.id)
    }

    /// Reads and parses dictionary for column `col` (if present).
    pub fn read_dict(&mut self, host: &H, col: usize) -> Result<Option<F1Dict>, SiftError> {
        let sec = self.hdr.sections[SIFT_SEC_DICT];
        let raw = self.sr.read_vec(sec.off, sec.len as usize)?;
        let mut c = WireCursor::new(&raw);
        let magic = c.read_u32()?;
        let ncols = c.read_u32()? as usize;
        if magic != DICTS_MAGIC || ncols != self.stores.len() || col >= ncols {
            return Err(corrupt_index("COLD section header mismatch"));
        }
        let mut tab = Vec::with_capacity(ncols);
        for _ in 0..ncols {
            tab.push(c.read_u64()? as usize);
        }
        if tab[col] == 0 {
            return Ok(None);
        }
        let end = tab[col + 1..]
            .iter()
            .copied()
            .find(|&o| o != 0)
            .unwrap_or(raw.len());
        let (dict, _) = F1Dict::parse(host, &raw[tab[col]..end])?;
        Ok(Some(dict))
    }

    /// Reads `COLP` header, optional unit cube, and optional `CUPS`/`CUPK` superunit block.
    pub fn read_colp(
        &mut self,
    ) -> Result<(ColpHeader, Vec<F1CubeBlob>, Option<ScopeSuperBlock>), SiftError> {
        let sec = self.hdr.sections[SIFT_SEC_DICTIDX];
        let raw = self.sr.read_vec(sec.off, sec.len as usize)?;
        let mut c = WireCursor::new(&raw);
        let magic = c.read_u32()?;
        let ncols = c.read_u32()? as usize;
        if magic != ZONES_MAGIC || ncols != self.stores.len() {
            return Err(corrupt_index("COLZ section header mismatch"));
        }
        let mut zend = 8 + ncols * 8;
        let nsb = self.sbdir.len();
        for col in 0..ncols {
            let off = c.read_u64()? as usize;
            let sz = align8(nsb * (3 * 8 + 3 * 4))
                + if self.stores[col] == ColStore::Str {
                    nsb * 32
                } else {
                    0
                };
            zend = zend.max(align8(off + sz));
        }
        let colp_slice = raw
            .get(zend..)
            .ok_or_else(|| corrupt_index("COLP section missing after COLZ"))?;
        let hdr = ColpHeader::decode(colp_slice)?;
        let mut cubes = Vec::new();
        if hdr.cubedir_off != 0 {
            let dir_slice = colp_slice
                .get(hdr.cubedir_off as usize..)
                .ok_or_else(|| corrupt_index("COLP cubedir_off out of bounds"))?;
            let mut cc = WireCursor::new(dir_slice);
            let mut offs = Vec::with_capacity(nsb + 1);
            for _ in 0..=nsb {
                offs.push(cc.read_u64()? as usize);
            }
            let blobs = cc.read_bytes(hdr.cube_bytes as usize)?;
            for i in 0..nsb {
                cubes.push(F1CubeBlob::decode(
                    &blobs[offs[i]..offs[i + 1]],
                    &self.stores,
                )?);
            }
        }
        let super_blk = if hdr.super_off != 0 && hdr.super_bytes > 0 {
            let s = hdr.super_off as usize;
            let e = s + hdr.super_bytes as usize;
            let sslice = colp_slice
                .get(s..e)
                .ok_or_else(|| corrupt_index("COLP super_off out of bounds"))?;
            Some(ScopeSuperBlock::decode(sslice, nsb as u32)?)
        } else {
            None
        };
        Ok((hdr, cubes, super_blk))
    }

    /// Reads `LST1` leaf statistics block (if `SIFT_SEG_LSTATS` is set).
    pub fn read_lst1(&mut self) -> Result<Option<(u32, Vec<LstLeaf>)>, SiftError> {
        if (self.entry.flags & SIFT_SEG_LSTATS) == 0 {
            return Ok(None);
        }
        let docmap = self.hdr.sections[SIFT_SEC_DOCMAP];
        let lst_off = docmap.off + docmap.len;
        let hdr_raw = self.sr.read_vec(lst_off, 24)?;
        let len = u64::from_le_bytes(hdr_raw[16..24].try_into().unwrap_or([0u8; 8])) as usize;
        let full = self.sr.read_vec(lst_off, len)?;
        Ok(Some(decode_lst1(&full)?))
    }

    /// Verifies mirror bytes against stream bytes, all units, `COLD`, `COLZ`/`COLP`, and `LST1`.
    pub fn verify(&mut self, host: &H) -> Result<(), SiftError> {
        for (off, bytes) in &self.mirror {
            let stream_bytes = self.sr.read_vec(*off, bytes.len())?;
            if &stream_bytes != bytes {
                return Err(corrupt_index("MRR1 mirror bytes diverge from stream"));
            }
        }
        for u in 0..self.sbdir.len() {
            let unit = self.read_unit(u)?;
            if unit.keys.len() != self.sbdir[u].nrows as usize {
                return Err(corrupt_index("unit row count != SBDIR nrows"));
            }
        }
        for c in 0..self.stores.len() {
            let _ = self.read_dict(host, c)?;
        }
        let _ = self.read_colp()?;
        let _ = self.read_lst1()?;
        Ok(())
    }
}

fn encode_magic_table_section(magic: u32, ncols: usize, tab: &[u64], body: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8 + ncols * 8 + body.len());
    buf.extend_from_slice(&magic.to_le_bytes());
    buf.extend_from_slice(&(ncols as u32).to_le_bytes());
    for &o in tab {
        buf.extend_from_slice(&o.to_le_bytes());
    }
    buf.extend_from_slice(body);
    buf.resize(align8(buf.len()), 0);
    buf
}
