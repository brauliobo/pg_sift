use crate::consts::SIFT_CDCOL_GROUP_REPLACE;
use crate::leaf::pg::{cd_patch_iter_empty, cd_patch_next, key_row_present};
use crate::sink::pull::Pull;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_f2_agg::scan::SIFT_COLTAG_JNULL;
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_agg_exec::{CSiftVec, CSiftVecParts};
use sift_pg_base::abi::SIFT_CDCOL_IS_NULL;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_f2_storage::manifest::col_delta_idx::sift_rs_cdi_walk_group;
use sift_pg_f2_storage::manifest::col_delta_overlay::{
    CSiftColDeltaGranMap, sift_col_delta_patches_all, sift_col_delta_patches_of,
};
use sift_pg_f2_storage::manifest::col_delta_types::{CSiftCell as CdCell, CSiftColDeltaPatch};
use sift_pg_f2_storage::storage::abi::consts::SIFT_CDCOL_HAS_TAG;
use sift_vec::VEC_WORDS;

#[inline]
fn set_valid_bit(bits: &mut [u64], ju: usize, set: bool) {
    if set {
        bits[ju >> 6] |= 1u64 << (ju & 63);
    } else {
        bits[ju >> 6] &= !(1u64 << (ju & 63));
    }
}

/// Walks a group-replace patch and invokes `f` for every non-element root cell (`!is_elem && elem_idx == 0`).
fn walk_group_root_cells(
    patch: &CSiftColDeltaPatch,
    f: &mut dyn FnMut(u16, &CdCell) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    sift_rs_cdi_walk_group(patch, |leaf, _, is_elem, j, _, cell| {
        if !is_elem
            && j == 0
            && let Some(cell) = cell
        {
            f(leaf, cell)?;
        }
        Ok(())
    })
}

fn for_each_cd_patch(
    gm: &CSiftColDeltaGranMap,
    attno: Option<i16>,
    want_grp: bool,
    off: u16,
    end: u16,
    mut body: impl FnMut(&CSiftColDeltaPatch) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    // SAFETY: `gm` is a live granule delta map for the current granule.
    unsafe {
        let mut it = cd_patch_iter_empty();
        if let Some(a) = attno {
            sift_col_delta_patches_of(&mut it, Some(gm), a);
        } else {
            sift_col_delta_patches_all(&mut it, ptr::from_ref(gm));
        }
        loop {
            let pt = cd_patch_next(&mut it);
            if pt.is_null() {
                break;
            }
            let pd = &*pt;
            let is_grp = (pd.flags & SIFT_CDCOL_GROUP_REPLACE) != 0;
            if is_grp != want_grp || pd.row_ordinal < off || pd.row_ordinal >= end {
                continue;
            }
            body(pd)?;
        }
        Ok(())
    }
}

impl Pull {
    pub(crate) fn poison_group_patches(&mut self) {
        let gm = self.granule.changes;
        if gm.is_null() {
            return;
        }
        let n = self.granule.n;
        // SAFETY: `gm` is live and `granule.poison` covers `n` rows.
        unsafe {
            let poison_sl = opt_slice_mut(self.granule.poison, (n as usize).div_ceil(64) + 1);
            let mut it = cd_patch_iter_empty();
            sift_col_delta_patches_all(&mut it, gm);
            loop {
                let pt = cd_patch_next(&mut it);
                if pt.is_null() {
                    break;
                }
                let de = &*pt;
                if u32::from(de.row_ordinal) >= n {
                    continue;
                }
                let mut touches = false;
                for gr in self.groups.iter() {
                    let sg = &gr.spec;
                    if sg.image != 0 {
                        continue;
                    }
                    let gl = sg.leaf as i16;
                    if (de.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 || (gl >= 0 && de.attnum == gl + 1) {
                        touches = true;
                        break;
                    }
                    for c in 0..sg.nchild.max(0) as usize {
                        let cl = sg.child[c].leaf as i16;
                        if cl >= 0 && de.attnum == cl + 1 {
                            touches = true;
                            break;
                        }
                    }
                    if touches {
                        break;
                    }
                }
                if touches {
                    let r = usize::from(de.row_ordinal);
                    if let Some(w) = poison_sl.get_mut(r >> 6) {
                        *w |= 1u64 << (r & 63);
                    }
                }
            }
        }
    }

    pub(crate) fn child_can_dict(&self, leaf: c_int) -> bool {
        if leaf < 0 || self.granule.view.hdr.is_null() {
            return false;
        }
        // SAFETY: `granule.view.hdr` is live for the open granule and followed by `hdr.nchunks` chunk refs.
        unsafe {
            let hdr = &*self.granule.view.hdr;
            if (leaf + 1) as u16 >= hdr.nchunks {
                return false;
            }
            let hsz = core::mem::size_of_val(hdr);
            let nch = usize::from(hdr.nchunks);
            let raw = opt_slice(
                self.granule.view.hdr.cast::<u8>(),
                hsz + nch * core::mem::size_of::<sift_pg_base::abi::sift_types::SiftChunkRef>(),
            );
            let flags = opt_slice(raw[hsz..].as_ptr().cast::<sift_pg_base::abi::sift_types::SiftChunkRef>(), nch)
                [(leaf + 1) as usize]
                .flags;
            if (flags & crate::leaf::pg::SIFT_CHUNK_HAS_OVERFLOW) != 0 {
                return false;
            }
            let gm = self.granule.changes;
            if !gm.is_null() {
                let mut it = cd_patch_iter_empty();
                sift_col_delta_patches_of(&mut it, gm.as_ref(), (leaf + 1) as i16);
                if !cd_patch_next(&mut it).is_null() {
                    return false;
                }
            }
        }
        true
    }

    fn own_valid(&mut self, idx: usize, cnt: u16) -> Result<(), SiftError> {
        let pv = self.columns[idx].valid;
        let v = &mut self.vec[idx];
        // SAFETY: `pv` holds `VEC_WORDS` u64s and `v.valid` covers `cnt` rows when `!all_valid`.
        unsafe {
            if v.all_valid {
                opt_slice_mut(pv, VEC_WORDS).fill(u64::MAX);
            } else {
                let words = usize::from(cnt).div_ceil(64);
                copy_opt(v.valid_mut_ptr(), pv, words);
            }
        }
        // SAFETY: `pv` lives in `cx`.
        *v = CSiftVec::from_parts(CSiftVecParts { valid: pv, all_valid: false, ..v.parts() })?;
        Ok(())
    }

    fn put_patch(&mut self, idx: usize, j: u16, isnull: bool, tag: u8, cell: &CSiftCell) -> Result<(), SiftError> {
        unsafe {
            let ju = usize::from(j);
            let cs = self.columns[idx].spec;
            let (v_type, v_data, v_valid) =
                (self.vec[idx].ty(), self.vec[idx].data_mut_ptr(), self.vec[idx].valid_mut_ptr());
            if cs.jtype {
                let _ = self.granule_tags(idx)?;
                let tag_idx = usize::from(self.granule.slice_off) + ju;
                opt_slice_mut(self.columns[idx].xtag, tag_idx + 1)[tag_idx] = tag;
                set_valid_bit(opt_slice_mut(v_valid, VEC_WORDS), ju, !isnull);
                return Ok(());
            }
            self.put_nan(idx, u32::from(j), isnull, tag)?;
            let has_nan = !self.columns[idx].nan.is_null();
            if tag != 0 && tag != SIFT_COLTAG_JNULL && !(has_nan && tag == SIFT_COLTAG_UNSURE) {
                self.unholdable()?;
            }
            let is_bools = !self.columns[idx].bools.is_null();
            let v_bytes = opt_slice_mut(v_data, sift_vec::VEC_LEN * crate::sink::cells::vec_cell_size(v_type));
            self.put_cell(v_type, v_bytes, u32::from(j), cell, is_bools)?;
            set_valid_bit(opt_slice_mut(v_valid, VEC_WORDS), ju, !isnull);
            Ok(())
        }
    }

    pub(crate) fn patch_col(&mut self, idx: usize, off: u16, cnt: u16) -> Result<(), SiftError> {
        let gm = self.granule.changes;
        if gm.is_null() {
            return Ok(());
        }
        let leaf = self.columns[idx].spec.leaf;
        let end = off.saturating_add(cnt);
        // SAFETY: `gm` is live for the current granule; group patches are applied before single-column patches.
        unsafe {
            for_each_cd_patch(&*gm, None, true, off, end, |pd| {
                let j = pd.row_ordinal - off;
                let want_leaf = leaf as u16;
                walk_group_root_cells(pd, &mut |leaf_idx, cl| {
                    if leaf_idx != want_leaf {
                        return Ok(());
                    }
                    if self.vec[idx].all_valid || self.vec[idx].valid_mut_ptr() != self.columns[idx].valid {
                        self.own_valid(idx, cnt)?;
                    }
                    self.put_patch(idx, j, cl.isnull, cl.tag, cl)
                })
            })?;
            for_each_cd_patch(&*gm, Some((leaf + 1) as i16), false, off, end, |pd| {
                if self.vec[idx].all_valid || self.vec[idx].valid_mut_ptr() != self.columns[idx].valid {
                    self.own_valid(idx, cnt)?;
                }
                let isnull = (pd.flags & SIFT_CDCOL_IS_NULL) != 0;
                let tag = if (pd.flags & SIFT_CDCOL_HAS_TAG) != 0 { pd.tag } else { 0 };
                let cell = CSiftCell {
                    isnull,
                    tag,
                    i: pd.val_bits as i64,
                    f: f64::from_bits(pd.val_bits),
                    s: ptr::with_exposed_provenance::<c_char>(pd.val_bits as usize),
                    slen: u32::from(pd.vlen),
                    xp: ptr::null(),
                    xplen: 0,
                };
                self.put_patch(idx, pd.row_ordinal - off, isnull, tag, &cell)
            })
        }
    }

    pub(crate) fn patch_mask(&mut self, midx: usize, off: u16, cnt: u16) -> Result<(), SiftError> {
        let gm = self.granule.changes;
        if gm.is_null() {
            return Ok(());
        }
        let leaf = self.masks[midx].spec.leaf;
        let mb = self.masks[midx].bits;
        let end = off.saturating_add(cnt);
        // SAFETY: `gm` is live and `mb` holds `VEC_WORDS` u64s.
        unsafe {
            for_each_cd_patch(&*gm, Some((leaf + 1) as i16), false, off, end, |pd| {
                let j = usize::from(pd.row_ordinal - off);
                let isnull = (pd.flags & SIFT_CDCOL_IS_NULL) != 0;
                let tag = if (pd.flags & SIFT_CDCOL_HAS_TAG) != 0 { pd.tag } else { 0 };
                set_valid_bit(opt_slice_mut(mb, VEC_WORDS), j, key_row_present(isnull, tag));
                Ok(())
            })?;
            for_each_cd_patch(&*gm, None, true, off, end, |pd| {
                let j = usize::from(pd.row_ordinal - off);
                walk_group_root_cells(pd, &mut |leaf_idx, cl| {
                    if c_int::from(leaf_idx) == leaf {
                        set_valid_bit(opt_slice_mut(mb, VEC_WORDS), j, key_row_present(cl.isnull, cl.tag));
                    }
                    Ok(())
                })
            })
        }
    }
}
