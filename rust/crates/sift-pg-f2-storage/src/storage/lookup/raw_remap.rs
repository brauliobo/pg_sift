use crate::c::sift_host_free;
use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::common::part_buf_free;
use crate::f2::storage::lookup::build_read::{CDerivedLookupEntry, sift_derived_cache_probe};
use crate::f2::storage::lookup::codecs::CLookupRawCubePart;
use crate::f2::storage::preagg::rollup::{SiftPreaggSecGranCellsArgs, sift_preagg_sec_gran_cells};
use crate::f2::storage::preagg::types::SiftPreaggGroupHdr;
use crate::f2::storage::preagg::v2_read::section::PreaggSection;
use crate::f2::storage::preagg::v2_wire::CPreaggPart;
use crate::host::SiftDerivedListPart;
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_preagg::wire::{SIFT_PCUBE_NULL_GROUPS, SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_DIMS};
use sift_pg_base::pg::frame::global as pg_global;
use std::collections::HashMap;
const OFF_DSTR_LEN: usize = 0;
const OFF_DSTR_DATA: usize = 8;
const OFF_CACHE_ENTITY_IDX: usize = 400;
use crate::f2::storage::lookup::raw_map::{
    CRawCubeMap, cube_has_lookup_out_dim, match_raw_cube, same_payload_impl, sort_cells_vec,
};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedLookupKey {
    pub attribute: *const c_char,
    pub keys: [*const c_char; 2],
    pub attribute_len: u32,
    pub lengths: [u32; 2],
    pub _pad: u32,
}
impl CDerivedLookupKey {
    pub fn components(&self) -> impl Iterator<Item = (*const c_char, u32)> {
        core::iter::once((self.attribute, self.attribute_len))
            .chain(self.keys.into_iter().zip(self.lengths))
            .take_while(|(data, _)| !data.is_null())
    }
    pub fn has_keys(&self, second: bool) -> bool {
        !self.keys[0].is_null() && (!second || !self.keys[1].is_null())
    }
}
const _: () = assert!(size_of::<CDerivedLookupKey>() == 40);
use super::build_read::{LookupRefs, SiftDerivedListBuild, dict_intern, remember_ref};
use sift_pg_base::pg::pg_try_call;
const _: () = assert!(size_of::<CDerivedLookupEntry>() == 80);
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct RemapGroupKey {
    null_mask: u16,
    keys: [i64; SIFT_PREAGG_MAX_DIMS],
}
pub(super) unsafe fn sift_lookup_raw_remap_granule(
    b: &mut SiftDerivedListBuild,
    src: &SiftDerivedListPart,
    g: u32,
    slot: u32,
    gd: &CGranuleDesc,
    refs: &mut LookupRefs,
    dependent_out: &mut bool,
) -> bool {
    if b.pa.is_null() || b.cache.is_null() {
        return false;
    }
    unsafe {
        let Some(rcp) = (crate::host::bindings().preagg.sift_derived_list_raw_cube)(src).as_ref() else {
            return false;
        };
        let Some(rpa) = rcp.preagg.as_ref() else {
            return false;
        };
        if rpa.hdr.ncubes == 0 || g >= rpa.hdr.ngranules {
            return false;
        }
        if let Some(rc) = b.raw_cube.as_mut() {
            let _ = super::codecs::sift_lookup_raw_copy_granule(Some(rc), src, g, slot, gd);
        }
        pg_global::result_out(false, |ok| {
            *ok = lookup_raw_remap_inner(b, rcp, rpa, src, g, slot, gd, refs, dependent_out)?;
            Ok(())
        })
    }
}

unsafe fn lookup_raw_remap_inner(
    b: &mut SiftDerivedListBuild,
    rcp: &CLookupRawCubePart,
    rpa: &CPreaggPart,
    src: &SiftDerivedListPart,
    g: u32,
    slot: u32,
    gd: &CGranuleDesc,
    refs: &mut LookupRefs,
    dependent_out: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let cache = b.cache;
        let out_pa = b.pa;
        let opa = &mut *out_pa;
        let n_raw = rcp.hdr.n_raw;
        let ncubes = opa.plan.ncubes.max(0) as usize;
        let nrcubes = usize::from(rpa.hdr.ncubes);
        let n_out = src.hdr.n_out;
        let lk_key1 = src.hdr.lk_key_attnum[1];
        let base_ncols = opa.plan.ncols - c_int::from(n_out);
        let mut out_cells: Vec<Vec<u8>> = vec![Vec::new(); ncubes];
        let mut out_ncells: Vec<u32> = vec![0; ncubes];
        let mut out_flags: Vec<u8> = vec![0; ncubes];
        let mut cached_cells: Vec<Option<(Vec<u8>, u32)>> = vec![None; nrcubes];
        let mut any_dep = false;
        let mut ok = true;
        for k in 0..ncubes {
            if !ok {
                break;
            }
            let out_cd = opa.plan.cube[k];
            let csize = out_cd.cell_size();
            if out_cd.ndistinct > 0 || out_cd.nsketches > 0 {
                ok = false;
                break;
            }
            if !cube_has_lookup_out_dim(&out_cd, base_ncols, n_out) {
                let Some(spa) = src.preagg.as_ref() else {
                    ok = false;
                    break;
                };
                if src.source.is_null() || k >= usize::from(spa.hdr.ncubes) || g >= spa.hdr.ngranules {
                    ok = false;
                    break;
                }
                let scd = &spa.cube[k];
                if scd.ndims != out_cd.ndims
                    || scd.cell_size() != out_cd.cell_size()
                    || !same_payload_impl(&out_cd, scd)
                {
                    ok = false;
                    break;
                }
                for d in 0..usize::from(out_cd.ndims) {
                    if scd.dim_kind[d] != out_cd.dim_kind[d] || scd.dim_leaf[d] != out_cd.dim_leaf[d] {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
                let gran = PreaggSection::new(sift_pg_base::pg::held(src.source), &*spa)
                    .granule(k as c_int, g, false, None)?;
                let nbytes = (gran.ncells as usize) * csize;
                if nbytes > 0 && !gran.cells.is_null() {
                    let cs = sift_pg_base::guard::opt_slice(gran.cells.cast::<u8>(), nbytes);
                    out_cells[k] = cs.to_vec();
                }
                if !gran.cells.is_null() {
                    {
                        sift_host_free(gran.cells)
                    };
                }
                out_ncells[k] = gran.ncells;
                out_flags[k] = scd.flags & SIFT_PCUBE_NULL_GROUPS;
                continue;
            }
            let mut m =
                CRawCubeMap { fk_dim: -1, raw_dim: [-1, -1], bypass_dim: -1, out_to_raw: [-1; SIFT_PREAGG_MAX_DIMS] };
            let Some(rk) = match_raw_cube(&out_cd, &src.hdr, base_ncols, rpa, &mut m) else {
                ok = false;
                break;
            };
            let raw_cd = &rpa.cube[rk];
            let rsize = raw_cd.cell_size();
            if cached_cells[rk].is_none() {
                let mut rbuf = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
                let mut rnc = 0u32;
                let ok_sec = {
                    sift_preagg_sec_gran_cells(SiftPreaggSecGranCellsArgs {
                        sec: rcp.pa_sec.cast(),
                        slen: u64::from(rcp.hdr.preagg_len),
                        layout: rpa.wire_layout,
                        cubes: rpa.cube.as_ptr(),
                        k: rk as c_int,
                        g,
                        cells: &mut rbuf,
                        ncells_ref: &mut rnc,
                    })
                };
                if !ok_sec {
                    {
                        part_buf_free(&mut rbuf)
                    };
                    ok = false;
                    break;
                }
                let vec = if rbuf.len > 0 && !rbuf.data.is_null() {
                    { sift_pg_base::guard::opt_slice(rbuf.data, rbuf.len as usize) }.to_vec()
                } else {
                    Vec::new()
                };
                {
                    part_buf_free(&mut rbuf)
                };
                cached_cells[rk] = Some((vec, rnc));
            }
            let Some((ref raw_bytes, raw_ncells)) = cached_cells[rk] else {
                ok = false;
                break;
            };
            if raw_ncells == 0 {
                continue;
            }
            let has_eidx = !{ cache.byte_add(OFF_CACHE_ENTITY_IDX).cast::<*const c_void>().read() }.is_null();
            if has_eidx {
                let mut fks = Vec::with_capacity(raw_ncells as usize);
                for ci in 0..(raw_ncells as usize) {
                    let in_cell = raw_bytes.as_ptr().add(ci * rsize).cast::<SiftPreaggGroupHdr>().read_unaligned();
                    let fk_null = (in_cell.dim_null_mask & (1u16 << m.fk_dim)) != 0;
                    let bypass = m.bypass_dim >= 0
                        && (in_cell.dim_null_mask & (1u16 << m.bypass_dim)) == 0
                        && in_cell.keys[m.bypass_dim as usize] != 0;
                    if !bypass && !fk_null {
                        fks.push(in_cell.keys[m.fk_dim as usize]);
                    }
                }
                pg_try_call(|| {
                    (crate::host::bindings().preagg.sift_derived_cache_prefetch_fks)(
                        cache.cast(),
                        fks.as_mut_ptr(),
                        fks.len() as c_int,
                        (crate::host::bindings().preagg.sift_f2c_current_mem_ctx)(),
                    )
                })?;
            }
            let mut ht: HashMap<RemapGroupKey, u32> = HashMap::with_capacity(raw_ncells as usize);
            let mut cells = vec![0u8; (raw_ncells as usize) * csize];
            let mut nc = 0u32;
            for ci in 0..(raw_ncells as usize) {
                let in_slice = &raw_bytes[ci * rsize..(ci + 1) * rsize];
                let in_cell = in_slice.as_ptr().cast::<SiftPreaggGroupHdr>().read_unaligned();
                let fk = in_cell.keys[m.fk_dim as usize];
                let fk_null = (in_cell.dim_null_mask & (1u16 << m.fk_dim)) != 0;
                let bypass = m.bypass_dim >= 0
                    && (in_cell.dim_null_mask & (1u16 << m.bypass_dim)) == 0
                    && in_cell.keys[m.bypass_dim as usize] != 0;
                let mut raw_p = [ptr::null::<c_char>(); 2];
                let mut raw_len = [0u32; 2];
                let mut out_p = [ptr::null::<c_char>(); 2];
                let mut out_len = [0u32; 2];
                for i in 0..usize::from(n_raw).min(2) {
                    let rd = m.raw_dim[i];
                    if rd >= 0 && (in_cell.dim_null_mask & (1u16 << rd)) == 0 {
                        let code = in_cell.keys[rd as usize] as u32;
                        let dict = &rcp.dict[i];
                        let (dn, doff, dbytes) = (dict.n, dict.off, dict.bytes);
                        if code >= dn {
                            ok = false;
                            break;
                        }
                        {
                            let o0 = *doff.add(code as usize);
                            let o1 = *doff.add((code + 1) as usize);
                            raw_p[i] = dbytes.add(o0 as usize);
                            raw_len[i] = o1 - o0;
                        }
                    }
                }
                if !ok {
                    break;
                }
                if bypass {
                    for i in 0..usize::from(n_out).min(2) {
                        out_p[i] = raw_p[i];
                        out_len[i] = raw_len[i];
                    }
                } else {
                    any_dep = true;
                    let mut attr_ptr = ptr::null();
                    if !fk_null {
                        let ent_ok = pg_try_call(|| {
                            (crate::host::bindings().preagg.sift_derived_cache_entity)(cache, fk, &mut attr_ptr)
                        })?;
                        if !ent_ok {
                            ok = false;
                            break;
                        }
                    }
                    let mut lkey = CDerivedLookupKey {
                        attribute: ptr::null(),
                        keys: [raw_p[0], raw_p[1]],
                        attribute_len: 0,
                        lengths: [raw_len[0], raw_len[1]],
                        _pad: 0,
                    };
                    if !attr_ptr.is_null() {
                        {
                            let ap = attr_ptr.cast::<u8>();
                            lkey.attribute_len = ap.add(OFF_DSTR_LEN).cast::<u32>().read_unaligned();
                            lkey.attribute = ap.add(OFF_DSTR_DATA).cast::<c_char>();
                        }
                    }
                    let mut scratch = CDerivedLookupEntry::default();
                    let entry = if !lkey.attribute.is_null() && lkey.has_keys(lk_key1 != 0) {
                        pg_try_call(|| sift_derived_cache_probe(cache, &lkey, &mut scratch))?.as_ref()
                    } else {
                        None
                    };
                    if let Some(e) = entry {
                        if e.invalid {
                            ok = false;
                            break;
                        }
                        for i in 0..usize::from(n_out).min(2) {
                            if let Some(hdr) = e.out[i].as_ref() {
                                out_len[i] = hdr.len;
                                out_p[i] = e.out[i].add(1).cast();
                            }
                        }
                    }
                    if !refs.deduper.is_null() && refs.complete && !fk_null && lkey.has_keys(lk_key1 != 0) {
                        pg_try_call(|| remember_ref(b, slot, refs, fk, &lkey, entry))?;
                    }
                }
                let mut gkey = RemapGroupKey { null_mask: 0, keys: [0; SIFT_PREAGG_MAX_DIMS] };
                for d in 0..usize::from(out_cd.ndims) {
                    let src_d = m.out_to_raw[d];
                    if src_d >= 0 {
                        if (in_cell.dim_null_mask & (1u16 << src_d)) != 0 {
                            gkey.null_mask |= 1u16 << d;
                        } else {
                            gkey.keys[d] = in_cell.keys[src_d as usize];
                        }
                    } else {
                        let oi = (-1 - i32::from(src_d)) as usize;
                        if out_p[oi].is_null() {
                            gkey.null_mask |= 1u16 << d;
                        } else {
                            let bytes = crate::guard::opt_slice(out_p[oi].cast(), out_len[oi] as usize);
                            let Some(code) = pg_try_call(|| dict_intern(b, oi, bytes))? else {
                                ok = false;
                                break;
                            };
                            gkey.keys[d] = i64::from(code);
                        }
                    }
                }
                if !ok {
                    break;
                }
                if gkey.null_mask != 0 {
                    out_flags[k] |= SIFT_PCUBE_NULL_GROUPS;
                }
                if let Some(&existing_idx) = ht.get(&gkey) {
                    let dst = { cells.as_mut_ptr().add((existing_idx as usize) * csize).cast::<SiftPreaggGroupHdr>() };
                    if (out_cd.flags & SIFT_PCUBE_PER_FACT) != 0
                        || !{
                            (crate::host::bindings().preagg.sift_preagg_cell_merge)(
                                &out_cd,
                                dst.cast(),
                                in_slice.as_ptr().cast(),
                            )
                        }
                    {
                        ok = false;
                        break;
                    }
                } else {
                    let pos = (nc as usize) * csize;
                    cells[pos..(pos + csize)].copy_from_slice(&in_slice[..csize]);
                    let dst_ptr = cells.as_mut_ptr().add(pos).cast::<SiftPreaggGroupHdr>();
                    let mut dst = dst_ptr.read_unaligned();
                    dst.dim_null_mask = gkey.null_mask;
                    dst.keys = gkey.keys;
                    dst_ptr.write_unaligned(dst);
                    ht.insert(gkey, nc);
                    nc += 1;
                }
            }
            if ok {
                sort_cells_vec(&mut cells, nc as usize, csize);
            }
            out_cells[k] = cells;
            out_ncells[k] = nc;
        }
        if ok {
            for k in 0..ncubes {
                if !ok {
                    break;
                }
                let mut put_ok = false;
                {
                    crate::f2::storage::preagg::v2_join::sift_rs_preagg_v2_put_granule_cells(
                        out_pa,
                        k as c_int,
                        slot,
                        out_cells[k].as_ptr().cast(),
                        out_ncells[k],
                        out_flags[k],
                        gd,
                        &mut put_ok,
                    )
                }?;
                ok &= put_ok;
            }
        }
        if ok {
            *dependent_out = any_dep;
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.intermediate_cube_remaps += 1;
            }
        }
        Ok(ok)
    }
}
