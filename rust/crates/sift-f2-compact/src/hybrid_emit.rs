//! Safe Rust granule metadata assembly (`emit_subpart`), dict-plan policy checks
//! (`sift_hybrid_build_dict_plan`), and point-directory exception checks.

use crate::hybrid_ops::{SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT};

/// Mirror of `SiftZone` (24 opaque bytes).
pub type ZoneRaw = [u8; 24];
/// Mirror of `SiftVariantExcSummary` (16 bytes; `granule: u32` at bytes `0..4`, `col: u16` at `4..6`).
pub type ExcRaw = [u8; 16];
/// Mirror of `SiftRangeZone` (48 bytes; `granule: u32` at bytes `0..4`).
pub type RangeZoneRaw = [u8; 48];
/// Mirror of `SiftTimeStride` (16 opaque bytes).
pub type TStrideRaw = [u8; 16];
/// Mirror of `SiftRowVer` (8 opaque bytes).
pub type RowVerRaw = [u8; 8];

/// Per-input-part read-only slices for [`assemble_emit_granule_meta`].
#[derive(Copy, Clone, Debug)]
pub struct EmitInPartMeta<'a> {
    pub ngranules: u32,
    pub zones: &'a [ZoneRaw],
    pub excs: &'a [ExcRaw],
    pub rzs: &'a [RangeZoneRaw],
    pub tstride_sec: Option<&'a [u8]>,
}

/// Per-output-granule descriptor for [`assemble_emit_granule_meta`].
#[derive(Copy, Clone, Debug)]
pub struct EmitOutGranMeta<'a> {
    pub is_pass: bool,
    pub src_part: u16,
    pub src_g: u32,
    pub gd_flags: u32,
    pub gd_nrows: u16,
    pub zones: &'a [ZoneRaw],
    pub excs: &'a [ExcRaw],
    pub rzs: &'a [RangeZoneRaw],
    pub tstrides: &'a [TStrideRaw],
    pub vers: &'a [RowVerRaw],
}

/// Output buffers produced by [`assemble_emit_granule_meta`].
#[derive(Clone, Debug, Default)]
pub struct EmitMetaAssembled {
    pub zones: Vec<ZoneRaw>,
    pub excs: Vec<ExcRaw>,
    pub rzs: Vec<RangeZoneRaw>,
    pub tstride_off: Vec<u32>,
    pub tstrides: Vec<TStrideRaw>,
    pub vers: Vec<RowVerRaw>,
}

#[inline]
fn raw_granule_id(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[inline]
fn set_raw_granule_id(bytes: &mut [u8], g: u32) {
    bytes[0..4].copy_from_slice(&g.to_le_bytes());
}

/// Assembles output `zones[nc * ng]`, renumbered `excs`, renumbered `rzs`, `tstride_off[ng + 1]`,
/// `tstrides`, and `vers` across all output granules (`emit_subpart` in `hybrid_write.c`).
pub fn assemble_emit_granule_meta(
    in_parts: &[EmitInPartMeta<'_>],
    out_grans: &[EmitOutGranMeta<'_>],
    ncols: usize,
    has_tstride: bool,
) -> EmitMetaAssembled {
    let ng = out_grans.len();
    let np = in_parts.len();
    let mut zones = vec![[0u8; 24]; ncols.saturating_mul(ng)];
    let mut excs = Vec::new();
    let mut rzs = Vec::new();
    let mut tstride_off = vec![0u32; ng + 1];
    let mut tstrides: Vec<TStrideRaw> = Vec::new();
    let mut vers: Vec<RowVerRaw> = Vec::new();
    let mut exc_cur = vec![0usize; np];
    let mut rz_cur = vec![0usize; np];
    let mut tstride_total = 0u32;

    for (g, og) in out_grans.iter().enumerate() {
        let g_u32 = g as u32;
        if (og.gd_flags & (SIFT_GDESC_ALL_FROZEN | SIFT_GDESC_SINGLE_XACT)) == 0
            && !og.vers.is_empty()
        {
            let take = usize::from(og.gd_nrows).min(og.vers.len());
            vers.extend_from_slice(&og.vers[..take]);
        }
        if og.is_pass {
            let sp = usize::from(og.src_part);
            let hin = &in_parts[sp];
            let sg = og.src_g as usize;
            let in_ng = hin.ngranules as usize;
            for c in 0..ncols {
                zones[c * ng + g] = hin.zones[c * in_ng + sg];
            }
            let mut e = exc_cur[sp];
            while e < hin.excs.len() && raw_granule_id(&hin.excs[e]) < og.src_g {
                e += 1;
            }
            while e < hin.excs.len() && raw_granule_id(&hin.excs[e]) == og.src_g {
                let mut item = hin.excs[e];
                set_raw_granule_id(&mut item, g_u32);
                excs.push(item);
                e += 1;
            }
            exc_cur[sp] = e;

            let mut r = rz_cur[sp];
            while r < hin.rzs.len() && raw_granule_id(&hin.rzs[r]) < og.src_g {
                r += 1;
            }
            while r < hin.rzs.len() && raw_granule_id(&hin.rzs[r]) == og.src_g {
                let mut item = hin.rzs[r];
                set_raw_granule_id(&mut item, g_u32);
                rzs.push(item);
                r += 1;
            }
            rz_cur[sp] = r;

            if has_tstride {
                tstride_off[g] = tstride_total;
                if let Some(tsec) = hin.tstride_sec
                    && tsec.len() >= 8
                {
                    let th_ng = u32::from_le_bytes([tsec[0], tsec[1], tsec[2], tsec[3]]) as usize;
                    let off_pos0 = 8 + sg * 4;
                    let off_pos1 = 8 + (sg + 1) * 4;
                    if off_pos1 + 4 <= tsec.len() {
                        let o0 = u32::from_le_bytes([
                            tsec[off_pos0],
                            tsec[off_pos0 + 1],
                            tsec[off_pos0 + 2],
                            tsec[off_pos0 + 3],
                        ]);
                        let o1 = u32::from_le_bytes([
                            tsec[off_pos1],
                            tsec[off_pos1 + 1],
                            tsec[off_pos1 + 2],
                            tsec[off_pos1 + 3],
                        ]);
                        let sc = o1.saturating_sub(o0);
                        let first = (8 + (th_ng + 1) * 4 + 7) & !7;
                        let start = first + (o0 as usize) * 16;
                        let end = start + (sc as usize) * 16;
                        if sc > 0 && end <= tsec.len() {
                            for ch in tsec[start..end].chunks_exact(16) {
                                let mut arr = [0u8; 16];
                                arr.copy_from_slice(ch);
                                tstrides.push(arr);
                            }
                        }
                        tstride_total = tstride_total.saturating_add(sc);
                    }
                }
            }
        } else {
            for c in 0..ncols {
                zones[c * ng + g] = og.zones[c];
            }
            for item in og.excs {
                let mut copy = *item;
                set_raw_granule_id(&mut copy, g_u32);
                excs.push(copy);
            }
            for item in og.rzs {
                let mut copy = *item;
                set_raw_granule_id(&mut copy, g_u32);
                rzs.push(copy);
            }
            if has_tstride {
                tstride_off[g] = tstride_total;
                tstrides.extend_from_slice(og.tstrides);
                tstride_total = tstride_total.saturating_add(og.tstrides.len() as u32);
            }
        }
    }
    if has_tstride {
        tstride_off[ng] = tstride_total;
    }
    EmitMetaAssembled {
        zones,
        excs,
        rzs,
        tstride_off,
        tstrides,
        vers,
    }
}

/// Checks if any output granule has a variant exception on `leaf` (`point_leaf_has_exc`).
pub fn point_leaf_has_exception(
    in_excs: &[&[ExcRaw]],
    out_grans: &[(bool, u16, u32, &[ExcRaw])],
    leaf: u16,
) -> bool {
    for &(is_pass, src_part, src_g, rew_excs) in out_grans {
        if is_pass {
            let excs = in_excs[usize::from(src_part)];
            if excs
                .iter()
                .any(|e| raw_granule_id(e) == src_g && u16::from_le_bytes([e[4], e[5]]) == leaf)
            {
                return true;
            }
        } else if rew_excs
            .iter()
            .any(|e| u16::from_le_bytes([e[4], e[5]]) == leaf)
        {
            return true;
        }
    }
    false
}
