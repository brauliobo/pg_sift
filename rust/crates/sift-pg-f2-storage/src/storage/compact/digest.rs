use crate::f2::storage::abi::base::{CColIn, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use crate::f2::storage::abi::structs::{
    CSiftCompactLineageGran, CSiftHybridCtx, CSiftHybridOutGran, CSiftPartSpec, CSiftRowBuf,
};
use core::ffi::c_int;

use sift_abi::HostRel;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_compact::digest::CompactLineageGran;
use sift_f2_compact::hybrid::HybClassItem;
use sift_f2_compact::xform::CachedFoldedGs;
use sift_pg_base::pg::frame::pg_result_out;
const SIFT_GSTATE_HASH_SEED0: u64 = 0x9E37_79B9_7F4A_7C15;
const SIFT_GSTATE_HASH_SEED1: u64 = 0xBF58_476D_1CE4_E5B9;
const SIFT_TRANSFORM_VERSION_V2: u16 = 2;
const SIFT_XFORM_F_COL_LINEAGE: u16 = 512;
const SIFT_XFORM_STATE_GRAN_FOLD: u16 = 2;
use crate::f2::consts::{
    SIFT_GSTATE_DV_SETTLED, SIFT_GSTATE_EXACT_DIGEST, SIFT_GSTATE_HAS_DELTA, SIFT_GSTATE_HAS_DV,
    SIFT_GSTATE_NO_DV_SLICE,
};
use crate::f2::storage::abi::consts::SIFT_GSTATE_HDR_FOLDED;
use crate::f2::storage::build::delta_hooks::{sift_f2d_cd_att_bit, sift_f2d_f24_ext_write_allowed};
use crate::f2::storage::build::hooks::sift_f2d_hash_bytes_ext;
use crate::f2::storage::build::pruning_hooks::sift_f2d_meta_resolve_minor_try;
use crate::f2::storage::part::granule_state::write_granule_states;
use crate::f2::storage::root::stor::{sift_f2d_store_delta_attnum, sift_f2d_store_open_try};
pub use sift_f2_compact::compact_digest_wire_types::CTransformColDigest;
use sift_f2_part::granule_state::{GranuleColDigest, GranuleState};
#[inline]
fn digest_mix(h0: &mut u64, h1: &mut u64, data: &[u8]) {
    *h0 = sift_f2d_hash_bytes_ext(data, *h0);
    *h1 = sift_f2d_hash_bytes_ext(data, *h1);
}
unsafe fn digest_one_col(col: &CColIn, nrows: c_int, attnum: i16) -> Option<CTransformColDigest> {
    unsafe {
        let kind = col.kind;
        if col.group1 > 0 || !col.eoff.is_null() {
            return None;
        }
        let nv = nrows.max(0) as usize;
        let tag = col.tag;
        if !tag.is_null() && nv > 0 {
            if sift_pg_base::guard::opt_slice(tag, nv).iter().any(|&t| t != 0) {
                return None;
            }
        }
        let mut h0 = SIFT_GSTATE_HASH_SEED0 ^ (u64::from(attnum as u16).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut h1 = SIFT_GSTATE_HASH_SEED1 ^ (((nrows as u64) << 32) | (nv as u64));
        let kind_byte = kind as u8;
        digest_mix(&mut h0, &mut h1, core::slice::from_ref(&kind_byte));
        if nv > 0 {
            let isnull = col.isnull;
            if !isnull.is_null() {
                digest_mix(&mut h0, &mut h1, sift_pg_base::guard::opt_slice(isnull.cast::<u8>(), nv));
            }
            let digest_fixed8 = |h0: &mut u64, h1: &mut u64, ptr_v: *const u8, nv: usize| -> Option<()> {
                if ptr_v.is_null() {
                    return None;
                }
                let bytes = sift_pg_base::guard::opt_slice(ptr_v, nv * 8);
                if isnull.is_null() {
                    digest_mix(h0, h1, bytes);
                } else {
                    let zero = [0u8; 8];
                    for r in 0..nv {
                        let src = if *isnull.add(r) { &zero[..] } else { &bytes[r * 8..(r + 1) * 8] };
                        digest_mix(h0, h1, src);
                    }
                }
                Some(())
            };
            if kind == (SIFT_CELL_INT as i32) {
                digest_fixed8(&mut h0, &mut h1, col.i.cast::<u8>(), nv)?;
            } else if kind == (SIFT_CELL_F8 as i32) {
                digest_fixed8(&mut h0, &mut h1, col.f.cast::<u8>(), nv)?;
            } else if kind == (SIFT_CELL_STR as i32) {
                let sv = col.s.cast::<*const u8>();
                let slen = col.slen;
                if sv.is_null() || slen.is_null() {
                    return None;
                }
                for r in 0..nv {
                    if !isnull.is_null() && *isnull.add(r) {
                        continue;
                    }
                    let len = *slen.add(r);
                    digest_mix(&mut h0, &mut h1, &len.to_ne_bytes());
                    let sp = *sv.add(r);
                    if len > 0 && !sp.is_null() {
                        digest_mix(&mut h0, &mut h1, sift_pg_base::guard::opt_slice(sp, len as usize));
                    }
                }
            } else {
                return None;
            }
        }
        if h0 == 0 && h1 == 0 {
            h0 = 1;
        }
        Some(CTransformColDigest { attnum, _pad: [0; 6], hash_lo: h0, hash_hi: h1 })
    }
}
pub unsafe fn sift_col_lineage_write_allowed(rel: &HostRel) -> bool {
    unsafe {
        sift_f2d_f24_ext_write_allowed()
            && pg_result_out(rel.as_ptr(), false, |ok| {
                *ok = sift_f2d_meta_resolve_minor_try(rel)? >= SIFT_F2_FMT_2_4;
                Ok(())
            })
    }
}
pub unsafe fn sift_col_digest_cols(
    rel: &HostRel,
    cols: &[CColIn],
    nrows: c_int,
) -> Result<Option<Vec<CTransformColDigest>>, sift_host::SiftError> {
    unsafe {
        if cols.is_empty() {
            return Ok(None);
        }
        let Some(store) = sift_f2d_store_open_try(rel)? else { return Ok(None) };
        Ok(cols
            .iter()
            .enumerate()
            .map(|(c, col)| digest_one_col(col, nrows, sift_f2d_store_delta_attnum(store, c as i32)))
            .collect())
    }
}
pub unsafe fn sift_col_digest_rowbuf(
    rel: &HostRel,
    rb: &mut CSiftRowBuf,
    spec: &CSiftPartSpec,
) -> Result<Option<Vec<CTransformColDigest>>, sift_host::SiftError> {
    if rb.n <= 0 || rb.ncols <= 0 {
        return Ok(None);
    }
    let mut cols = vec![CColIn::default(); rb.ncols as usize];
    unsafe {
        crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_rows(
            &*core::ptr::from_ref(rb).cast(),
            cols.as_mut_ptr(),
            core::ptr::from_ref(spec).cast(),
        );
        sift_col_digest_cols(rel, &cols, rb.n)
    }
}
pub unsafe fn sift_hybrid_match_col_lineage(
    hxr: &CSiftHybridCtx<'_>,
    items: &[HybClassItem],
    epoch_id: i64,
    out: &mut [CSiftHybridOutGran],
) {
    unsafe {
        let spec = hxr.spec;
        let nc = (*spec).ncols;
        if !hxr.has_draft || nc <= 0 {
            return;
        }
        let kb = usize::from(hxr.km.key_bytes);
        let mut used = vec![false; items.len()];
        for og in out {
            let dd = og.out_col_digests.cast::<CTransformColDigest>().cast_const();
            let gnrows = og.gd.nrows;
            if og.is_pass || dd.is_null() || gnrows == 0 {
                continue;
            }
            let (has_src, mut matched) = (og.has_lineage_src, -1isize);
            let item_ok = |i: usize| -> Option<&HybClassItem> {
                let it = &items[i];
                (it.rewrite && it.src_col_digests.is_some() && it.src_nrows == u32::from(gnrows)).then_some(it)
            };
            if has_src {
                let (sp, sg) = (og.src_part, og.src_g);
                for (i, &u) in used.iter().enumerate() {
                    if u {
                        continue;
                    }
                    let Some(it) = item_ok(i) else {
                        continue;
                    };
                    if it.part_idx == sp && it.granule == sg {
                        matched = i as isize;
                        break;
                    }
                }
            } else {
                let olo = &og.key_lo[..kb];
                let ohi = &og.key_hi[..kb];
                for (i, &u) in used.iter().enumerate() {
                    if u {
                        continue;
                    }
                    let Some(it) = item_ok(i) else {
                        continue;
                    };
                    if it.epoch_id != epoch_id {
                        continue;
                    }
                    if kb > 0 && (&it.lo[..kb] > ohi || olo > &it.hi[..kb]) {
                        continue;
                    }
                    if matched >= 0 {
                        matched = -2;
                        break;
                    }
                    matched = i as isize;
                }
            }
            if matched < 0 {
                continue;
            }
            let m_idx = matched as usize;
            let it = &items[m_idx];
            let (mut diff_bloom, mut same_cols) = (0u64, 0usize);
            for (c, &sdc) in it.src_col_digests.iter().flatten().enumerate() {
                let ddc = *dd.add(c);
                if sdc.attnum != ddc.attnum || sdc.hash_lo != ddc.hash_lo || sdc.hash_hi != ddc.hash_hi {
                    diff_bloom |= sift_f2d_cd_att_bit(ddc.attnum);
                } else {
                    same_cols += 1;
                }
            }
            if same_cols > 0 && (!has_src || diff_bloom != 0) {
                used[m_idx] = true;
                og.has_col_lineage = true;
                og.src_part = it.part_idx;
                og.src_g = it.granule;
                og.col_diff_bloom = diff_bloom;
            }
        }
    }
}
pub(crate) fn build_folded_states(
    event: &CachedFoldedGs,
    view: &mut super::lineage::CSiftCompactLineageView,
) -> Result<(), sift_host::SiftError> {
    if event.version < SIFT_TRANSFORM_VERSION_V2
        || event.flags & SIFT_XFORM_F_COL_LINEAGE == 0
        || event.states.is_empty()
    {
        return Ok(());
    }
    let mut src_base = Vec::with_capacity(event.initial_srcs.len());
    let mut base = 0u32;
    for source in &event.initial_srcs {
        src_base.push(base);
        base += source.ngranules;
    }
    let mut entries: Vec<GranuleState> = Vec::new();
    let mut cols_buf: Vec<GranuleColDigest> = Vec::new();
    for st in &event.states {
        if (st.flags & u32::from(SIFT_XFORM_STATE_GRAN_FOLD)) == 0 {
            continue;
        }
        let (sidx, gran) = (st.src_idx, st.granule);
        let Some(source) = event.initial_srcs.get(sidx as usize) else { continue };
        if gran >= source.ngranules {
            continue;
        }
        let dhi = st.delta_hash_hi;
        let col_off = (dhi & 0xFFFF_FFFF) as u32;
        let col_count = (dhi >> 32) as u32;
        let Some(cols) = event.col_digests.get(col_off as usize..(col_off as usize).saturating_add(col_count as usize))
        else {
            continue;
        };
        if cols.is_empty() {
            continue;
        }
        let out_off = cols_buf.len() as u32;
        cols_buf.extend(cols.iter().map(|c| GranuleColDigest {
            attnum: c.attnum,
            reserved: c.reserved,
            hash_lo: c.hash_lo,
            hash_hi: c.hash_hi,
        }));
        let dv_gen = st.dv_gen;
        entries.push(GranuleState {
            slot: src_base[sidx as usize] + gran,
            flags: SIFT_GSTATE_HAS_DELTA
                | SIFT_GSTATE_EXACT_DIGEST
                | if dv_gen != 0 { SIFT_GSTATE_HAS_DV | SIFT_GSTATE_DV_SETTLED } else { 0 },
            dv_gen,
            delta_cut: st.delta_cut,
            hash_lo: st.delta_hash_lo,
            hash_hi: dhi,
            ndead: st.ndead,
            dv_slice: SIFT_GSTATE_NO_DV_SLICE,
            col_off: out_off,
            col_count,
        });
    }
    if entries.is_empty() {
        return Ok(());
    }
    (view.event_folded_gs, _) = write_granule_states(&entries, &cols_buf, SIFT_GSTATE_HDR_FOLDED)?;
    Ok(())
}
const _: () = assert!(size_of::<CSiftCompactLineageGran>() == size_of::<CompactLineageGran>());
