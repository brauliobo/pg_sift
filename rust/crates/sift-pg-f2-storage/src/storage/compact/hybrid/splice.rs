use crate::storage::lookup::raw_map::CDerivedListHdr;
use sift_pg_base::pg::PgSlice;
pub unsafe fn sift_derived_list_decode(
    section: &[u8],
    ncols: c_int,
    h: &mut CDerivedListHdr,
    dict: &mut [CPartDict; 2],
) -> Result<(), &'static CStr> {
    unsafe {
        let why = (crate::host::bindings().preagg.sift_derived_list_decode)(
            section.as_ptr().cast(),
            section.len() as u64,
            ncols,
            ptr::from_mut(h).cast(),
            dict.as_mut_ptr().cast(),
        );
        if why.is_null() { Ok(()) } else { Err(CStr::from_ptr(why)) }
    }
}
use crate::f2::consts::{SIFT_PAG_HAS_DISTINCT, SIFT_PAG_HAS_FLOAT, SIFT_PAG_HAS_MULTIKEY};
use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::abi::base::{
    CColIn, CDictEnc, CGranuleDesc, CPartBuf, CPartDict, pg_free, sift_f2d_part_buf_append_try,
};
use crate::f2::storage::abi::consts::{SIFT_GDESC_PREAGG_SKIP, SIFT_PMEAS_F4};
use crate::f2::storage::abi::structs::CSiftHybridOutGran;
use crate::f2::storage::common::corrupt_err;

use crate::f2::storage::compact::xform::ops::pg_dup_slice;
use crate::f2::storage::granule::enc_str::sift_dict_find;
use crate::f2::storage::preagg::rollup::{SiftPreaggSecGranCellsArgs, sift_preagg_sec_gran_cells};
use crate::f2::storage::preagg::types::SiftPreaggCubeDesc;
use crate::guard::{opt_slice, opt_slice_mut};
pub use crate::host::SiftPreaggSketchSpec as CSiftPreaggSketchSpec;
use crate::host::{SiftPreaggSecHdr, SiftPreaggSketchSpec};
pub use crate::storage::preagg::types::SiftPreaggCubeDesc as CSiftPreaggCubeDesc;
use crate::storage::preagg::v2_wire::CPreaggPart;
use core::ffi::{CStr, c_int};
use core::ptr;

use sift_f2_compact::hybrid_ops::{merge_derived_dicts, serialize_derived_dict};
use sift_f2_compact::hybrid_splice::{
    PreaggBudgetState, SpliceCellErr, SpliceCubeInfo, SpliceRemapCtx, assemble_derived_list_wire, splice_cells_in_place,
};
use sift_f2_preagg::wire::cube::detect_wire_layout;
use sift_f2_preagg::wire::{SIFT_PCUBE_ELEMENTS, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_SKETCHES, WireLayout};
use sift_host::SiftError;
#[inline]
fn fx_hash_slice(bytes: &[u8]) -> usize {
    use core::hash::Hasher;
    let mut h = sift_abi::hash::FxHasher::default();
    h.write_usize(bytes.len());
    h.write(bytes);
    h.finish() as usize
}

#[inline]
unsafe fn encode_dcode_loop<'a>(
    col: &CColIn,
    codes: &mut [u32],
    mut lookup: impl FnMut(&'a [u8]) -> Option<u32>,
) -> bool {
    let n = codes.len();
    let (ptrs, lens, nulls) = unsafe {
        (opt_slice(col.s, n), opt_slice(col.slen, n), sift_pg_base::guard::some_slice(col.isnull.cast::<u8>(), n))
    };
    let mut last: Option<(&'a [u8], u32)> = None;
    for r in 0..n {
        if nulls.is_some_and(|m| m[r] != 0) {
            codes[r] = 0;
            continue;
        }
        // SAFETY: `ptrs[r]` points to `lens[r]` valid string bytes owned by `CColIn`.
        let s = unsafe { opt_slice(ptrs[r].cast::<u8>(), lens[r] as usize) };
        if let Some((ls, lc)) = last
            && ls == s
        {
            codes[r] = lc;
            continue;
        }
        let Some(code) = lookup(s) else {
            return false;
        };
        last = Some((s, code));
        codes[r] = code;
    }
    true
}

pub unsafe fn sift_hybrid_encode_col_dcodes<'a>(
    d: &CDictEnc,
    col: &CColIn,
    n: usize,
) -> Result<Option<sift_pg_base::pg::PgSlice<'a, u32>>, SiftError> {
    use sift_pg_base::pg::{McxtOps, McxtRef};
    unsafe {
        let cx = McxtRef::from_raw(crate::storage::abi::base::sift_f2d_current_mcxt());
        let mut codes = cx.zeroed_slice(n.max(1))?;
        if n == 0 {
            return Ok(Some(codes));
        }
        let nd = d.n as usize;
        let ok = if nd > 0 && n >= nd && nd <= 65_536 {
            type DcodeMap<'a> = std::collections::HashMap<&'a [u8], u32, sift_abi::hash::FxBuildHasher>;
            let (dps, dls) = (opt_slice(d.p, nd), opt_slice(d.len, nd));
            let mut map = DcodeMap::with_capacity_and_hasher(nd, Default::default());
            for i in 0..nd {
                let s = opt_slice(dps[i].cast::<u8>(), dls[i] as usize);
                map.insert(s, i as u32);
            }
            encode_dcode_loop(col, &mut codes, |s| map.get(s).copied())
        } else {
            let mut dm_cache: [Option<(&[u8], u32)>; 64] = [None; 64];
            encode_dcode_loop(col, &mut codes, |s| {
                let slot = fx_hash_slice(s) & 63;
                if let Some((cs, cc)) = dm_cache[slot]
                    && cs == s
                {
                    return Some(cc);
                }
                let code = sift_dict_find(&*ptr::from_ref(d).cast(), s);
                if code == u32::MAX {
                    return None;
                }
                dm_cache[slot] = Some((s, code));
                Some(code)
            })
        };
        Ok(ok.then_some(codes))
    }
}
pub fn sift_hybrid_same_cubes(a: Option<&CPreaggPart>, b: Option<&CPreaggPart>) -> bool {
    let (Some(pa), Some(pb)) = (a, b) else { return false };
    if pa.hdr.ncubes != pb.hdr.ncubes {
        return false;
    }
    let nc = usize::from(pa.hdr.ncubes).min(SIFT_PREAGG_MAX_CUBES);
    for k in 0..nc {
        if !unsafe { (crate::host::bindings().preagg.sift_preagg_same_cube)(&pa.cube[k], &pb.cube[k]) } {
            return false;
        }
        let nsk = usize::from(pa.cube[k].nsketches).min(SIFT_PREAGG_MAX_SKETCHES);
        if (0..nsk).any(|s| {
            let (u, v) = (pa.sketches[k][s], pb.sketches[k][s]);
            u.leaf != v.leaf || u.kind != v.kind || u.k != v.k || u.pad != v.pad
        }) {
            return false;
        }
    }
    true
}
fn wire_layout_code(sec: &[u8]) -> u32 {
    match detect_wire_layout(sec) {
        Ok(WireLayout::LegacyV2) => 1,
        Ok(WireLayout::LegacyRc8) => 2,
        Ok(WireLayout::Compact) => 3,
        Ok(WireLayout::Soa) => 4,
        Err(_) => 0,
    }
}

fn splice_one_gran_cells(
    sec_sl: &[u8],
    cubes: &[SiftPreaggCubeDesc],
    k: usize,
    granule: u32,
    cells: &mut SiftPartBuf,
    dist: &mut SiftPartBuf,
    remap: Option<&SpliceRemapCtx<'_>>,
) -> Result<(), SiftError> {
    unsafe {
        let (sec, slen) = (sec_sl.as_ptr(), sec_sl.len() as u64);
        let layout = wire_layout_code(sec_sl);
        if layout == 0 || slen < 32 {
            return Err(corrupt_err("the cells of a granule"));
        }
        let cd = &cubes[k];
        let csize = cd.cell_size();
        let (cbase, mut ncells) = (cells.len as usize, 0u32);
        let ok = sift_preagg_sec_gran_cells(SiftPreaggSecGranCellsArgs {
            sec,
            slen,
            layout,
            cubes: cubes.as_ptr(),
            k: k as c_int,
            g: granule,
            cells,
            ncells_ref: &mut ncells,
        });
        if !ok {
            return Err(corrupt_err("the cells of a granule"));
        }
        let nc = ncells as usize;
        if nc == 0 {
            return Ok(());
        }
        for ci in 0..nc {
            let grp = cells.data.add(cbase + ci * csize).cast();
            if !(crate::host::bindings().preagg.sift_preagg_copy_sketches)(cd, grp, sec.cast(), slen, dist) {
                return Err(corrupt_err("a sketch of a preagg cell"));
            }
        }
        let dist_off = u64::from_le_bytes(sec_sl[24..32].try_into().unwrap_or([0; 8]));
        let cube_info = SpliceCubeInfo {
            cell_size: csize,
            ndims: usize::from(cd.ndims).min(16),
            dim_kind: &cd.dim_kind,
            dim_leaf: &cd.dim_leaf,
            ndist_refs: cd.cell_ndist(),
            bin_meas: cd.bin_meas,
            dist_leaf: &cd.dist_leaf,
        };
        let cells_sl = opt_slice_mut(cells.data.add(cbase), nc * csize);
        let mut dist_append = Vec::new();
        splice_cells_in_place(
            cells_sl,
            nc,
            &cube_info,
            sec_sl,
            dist_off as usize,
            dist.len as usize,
            &mut dist_append,
            remap,
        )
        .map_err(|e| match e {
            SpliceCellErr::MissingDerivedCode => corrupt_err("A derived list cell names a missing dictionary entry."),
            SpliceCellErr::MissingDictCode { code, map_n, .. } => {
                corrupt_err(format!("A dictionary code {code} is past the {map_n} strings of its dictionary."))
            }
            SpliceCellErr::InvalidDistRange => corrupt_err("a set of distinct values"),
            SpliceCellErr::MissingDistListCode => {
                corrupt_err("A pre-aggregate distinct list names a missing dictionary entry.")
            }
            SpliceCellErr::MissingDistBitmapCode => {
                corrupt_err("A pre-aggregate distinct bitmap names a missing dictionary entry.")
            }
        })?;
        if !dist_append.is_empty() {
            sift_f2d_part_buf_append_try(
                ptr::from_mut(dist).cast::<CPartBuf>(),
                dist_append.as_ptr(),
                dist_append.len() as u64,
            )?;
        }
        Ok(())
    }
}
fn init_preagg_bufs(nc: usize, ng: usize) -> (Vec<SiftPartBuf>, SiftPartBuf, Vec<Vec<u32>>) {
    let z = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
    (vec![z; nc], z, (0..nc).map(|_| vec![0u32; ng + 1]).collect())
}
fn free_preagg_bufs(cells: &mut [SiftPartBuf], dist: &mut SiftPartBuf) {
    unsafe {
        for c in cells {
            if !c.data.is_null() {
                pg_free(c.data);
            }
        }
        if !dist.data.is_null() {
            pg_free(dist.data);
        }
    }
}
unsafe fn assemble_preagg_bufs<'a>(
    cubes: &[SiftPreaggCubeDesc],
    sketches: &[[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]],
    ng: u32,
    flags: u32,
    first_vecs: &mut [Vec<u32>],
    cells: &[SiftPartBuf],
    dist: &SiftPartBuf,
) -> Option<PgSlice<'a, u8>> {
    let mut first_ptrs: Vec<*mut u32> = first_vecs.iter_mut().map(Vec::as_mut_ptr).collect();
    let mut plen = 0u64;
    let out = unsafe {
        (crate::host::bindings().preagg.sift_preagg_v2_assemble)(
            cubes.len() as c_int,
            cubes.as_ptr(),
            sketches.as_ptr(),
            ng,
            flags,
            first_ptrs.as_mut_ptr(),
            cells.as_ptr(),
            dist,
            &mut plen,
        )
    };
    unsafe { PgSlice::from_raw(ptr::slice_from_raw_parts_mut(out.cast(), plen as usize)) }
}
pub unsafe fn sift_hybrid_splice_preagg<'a>(
    h: &crate::f2::storage::abi::structs::CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    dirs: &mut [CGranuleDesc],
) -> Option<PgSlice<'a, u8>> {
    unsafe {
        let plan = &h.pa_plan;
        sift_pg_base::pg::entry::run(h.rel.as_ptr(), || {
            let nc = (plan.ncubes.max(0) as usize).min(SIFT_PREAGG_MAX_CUBES);
            let ng_u = grans.len();
            let ng = ng_u as u32;
            let (cins, cgrs) = (h.in_parts.as_slice(), grans);
            let mut cubes = plan.cube[..nc].to_vec();
            let mut flags = 0u32;
            for c in &cubes {
                if c.ndims > 1 {
                    flags |= SIFT_PAG_HAS_MULTIKEY;
                }
                if c.ndistinct > 0 {
                    flags |= SIFT_PAG_HAS_DISTINCT;
                }
                for m in 0..usize::from(c.nmeasures).min(16) {
                    if c.meas_kind[m] >= SIFT_PMEAS_F4 {
                        flags |= SIFT_PAG_HAS_FLOAT;
                    }
                }
            }
            let mut budget = PreaggBudgetState::new(h.slack);
            for (g, og) in cgrs.iter().enumerate() {
                budget.add_granule(u64::from(dirs[g].data_len), u32::from(dirs[g].nrows), plan.ncols.max(0) as usize);
                if og.is_pass {
                    if let Some(pp) = cins[usize::from(og.src_part)].pp {
                        flags |= (*pp).hdr.flags;
                    }
                } else if !og.rew_pa_sec.is_null() {
                    flags |= (*og.rew_pa_sec.cast::<SiftPreaggSecHdr>()).flags;
                }
            }
            let (mut cells, mut dist, mut first_vecs) = init_preagg_bufs(nc, ng_u);
            let dom = h.dp.dominant as usize;
            let res = (|| -> Result<Option<PgSlice<'a, u8>>, SiftError> {
                for k in 0..nc {
                    let csize = cubes[k].cell_size() as u64;
                    let elements = (cubes[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
                    let explicit_cube = ((plan.exempt >> k) & 1) != 0;
                    for (g, og) in cgrs.iter().enumerate() {
                        let budgeted = !(og.is_pass && usize::from(og.src_part) == dom);
                        let at = cells[k].len;
                        let dat = dist.len;
                        first_vecs[k][g] = (at / csize) as u32;
                        if og.is_pass {
                            let sp = usize::from(og.src_part);
                            let hin = &cins[sp];
                            let pp = hin.pp.ok_or_else(|| SiftError::invariant("pass granule lacks preaggregates"))?;
                            let in_cubes = &pp.cube;
                            cubes[k].flags |= in_cubes[k].flags;
                            splice_one_gran_cells(
                                hin.pa_blob,
                                in_cubes,
                                k,
                                og.src_g,
                                &mut cells[k],
                                &mut dist,
                                Some(&SpliceRemapCtx { maps: h.dp.source(sp), derived_codes: [None, None] }),
                            )?;
                        } else if !og.rew_pa_sec.is_null() {
                            let rh = &*og.rew_pa_sec.cast::<SiftPreaggSecHdr>();
                            let rcd = og.rew_pa_sec.byte_add(rh.cubes_off as usize).cast::<SiftPreaggCubeDesc>();
                            cubes[k].flags |= (*rcd.add(k)).flags;
                            splice_one_gran_cells(
                                opt_slice(og.rew_pa_sec.cast(), og.rew_pa_len as usize),
                                opt_slice(rcd, nc),
                                k,
                                0,
                                &mut cells[k],
                                &mut dist,
                                None,
                            )?;
                        }
                        let bytes = (cells[k].len - at) + (dist.len - dat);
                        if bytes == 0 {
                            continue;
                        }
                        let cfit = (crate::host::bindings().preagg.sift_preagg_v2_cells_fit)(
                            nc as c_int,
                            cubes.as_ptr(),
                            ng,
                            cells.as_ptr(),
                            &dist,
                            cells[k].len / csize,
                        );
                        let bfit = !budgeted
                            || if explicit_cube { budget.exempt_fits(bytes) } else { budget.fits(elements, bytes) };
                        if !cfit || !bfit {
                            cells[k].len = at;
                            dist.len = dat;
                            dirs[g].flags |= SIFT_GDESC_PREAGG_SKIP;
                        } else {
                            budget.record_use(explicit_cube, elements, bytes);
                        }
                    }
                    first_vecs[k][ng_u] = (cells[k].len / csize) as u32;
                }
                Ok(assemble_preagg_bufs(&cubes, &plan.sketches[..nc], ng, flags, &mut first_vecs, &cells, &dist))
            })();
            free_preagg_bufs(&mut cells, &mut dist);
            Ok(res?)
        })
    }
}
pub(crate) unsafe fn sift_hybrid_lookup_splice<'a>(
    h: &crate::storage::abi::structs::CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    dict_budget: u64,
) -> Result<Option<PgSlice<'a, u8>>, SiftError> {
    unsafe {
        let (Some(derived), Some(view)) = (h.derived_cubes, h.derived) else { return Ok(None) };
        let (in_parts, dicts) = (&h.in_parts, &h.dp);
        let n_out = view.header.n_out;
        let np = in_parts.len();
        let ng_u = grans.len();
        let ng = ng_u as u32;
        let nc = usize::from(derived.hdr.ncubes);
        let (cins, cgrs) = (in_parts, grans);
        let ncols = dicts.ncols();
        struct SrcEntry<'b> {
            sec: &'b [u8],
            cube: &'b [SiftPreaggCubeDesc],
            dicts: [CPartDict; 2],
            maps: [Option<Vec<u32>>; 2],
        }
        let nsrc = np + ng_u;
        let mut sources: Vec<SrcEntry<'_>> = (0..nsrc)
            .map(|_| SrcEntry {
                sec: &[],
                cube: &[],
                dicts: sift_pg_base::zero::FromZeros::new_zeroed(),
                maps: [None, None],
            })
            .collect();
        for (g, og) in cgrs.iter().enumerate() {
            let sidx = if og.is_pass { usize::from(og.src_part) } else { np + g };
            if og.is_pass && sources[sidx].cube.is_empty() {
                let hin = &cins[usize::from(og.src_part)];
                if let Some(list) = hin.derived.as_ref() {
                    sources[sidx].sec = hin.derived_pa;
                    sources[sidx].cube = &(*list.preagg).cube;
                    sources[sidx].dicts = list.dict;
                }
            } else if !og.is_pass && !og.derived_sec.is_null() {
                let mut dhdr = CDerivedListHdr::default();
                let mut dds = sift_pg_base::zero::FromZeros::new_zeroed();
                let bytes = opt_slice(og.derived_sec.cast(), og.derived_len as usize);
                sift_derived_list_decode(bytes, ncols as c_int, &mut dhdr, &mut dds)
                    .map_err(|_| corrupt_err("the rewritten derived list section is invalid"))?;
                let pa = &bytes[dhdr.preagg_off as usize..][..dhdr.preagg_len as usize];
                let cubes_off = (*pa.as_ptr().cast::<SiftPreaggSecHdr>()).cubes_off as usize;
                sources[sidx].sec = pa;
                sources[sidx].cube = opt_slice(pa[cubes_off..].as_ptr().cast(), nc);
                sources[sidx].dicts = dds;
            }
        }
        let mut dict_wires: Vec<Vec<u8>> = Vec::with_capacity(usize::from(n_out).min(2));
        for leaf in 0..usize::from(n_out).min(2) {
            let mut src_vecs: Vec<Vec<&[u8]>> = Vec::with_capacity(nsrc);
            for s in &sources {
                let d = &s.dicts[leaf];
                let n = d.n as usize;
                if n == 0 || d.off.is_null() || d.bytes.is_null() {
                    src_vecs.push(Vec::new());
                } else {
                    let offs = opt_slice(d.off, n + 1);
                    let tot = offs.last().copied().unwrap_or(0) as usize;
                    let bytes = opt_slice(d.bytes.cast::<u8>(), tot);
                    let mut v = Vec::with_capacity(n);
                    for i in 0..n {
                        v.push(&bytes[offs[i] as usize..offs[i + 1] as usize]);
                    }
                    src_vecs.push(v);
                }
            }
            let Some((wire, maps)) = merge_derived_dicts(&src_vecs, dict_budget) else {
                return Ok(None);
            };
            for (p, m) in maps.into_iter().enumerate() {
                sources[p].maps[leaf] = Some(m);
            }
            dict_wires.push(wire);
        }
        let mut cubes: Vec<SiftPreaggCubeDesc> = derived.cube[..nc].to_vec();
        let (mut cells, mut dist, mut first_vecs) = init_preagg_bufs(nc, ng_u);
        let mut flags = 0u32;
        let mut fit_ok = true;
        let pa_res = (|| -> Result<Option<PgSlice<'a, u8>>, SiftError> {
            'outer: for k in 0..nc {
                let csize = cubes[k].cell_size() as u64;
                for (g, og) in cgrs.iter().enumerate() {
                    first_vecs[k][g] = (cells[k].len / csize) as u32;
                    let sidx = if og.is_pass { usize::from(og.src_part) } else { np + g };
                    let s = &sources[sidx];
                    if s.cube.is_empty() {
                        continue;
                    }
                    cubes[k].flags |= s.cube[k].flags;
                    flags |= (*s.sec.as_ptr().cast::<SiftPreaggSecHdr>()).flags;
                    let gran = if og.is_pass { og.src_g } else { 0 };
                    let remap = SpliceRemapCtx {
                        maps: if og.is_pass { dicts.source(sidx) } else { &[] },
                        derived_codes: [s.maps[0].as_deref(), s.maps[1].as_deref()],
                    };
                    splice_one_gran_cells(s.sec, s.cube, k, gran, &mut cells[k], &mut dist, Some(&remap))?;
                    if !(crate::host::bindings().preagg.sift_preagg_v2_cells_fit)(
                        nc as c_int,
                        cubes.as_ptr(),
                        ng,
                        cells.as_ptr(),
                        &dist,
                        cells[k].len / csize,
                    ) {
                        fit_ok = false;
                        break 'outer;
                    }
                }
                first_vecs[k][ng_u] = (cells[k].len / csize) as u32;
            }
            if !fit_ok {
                return Ok(None);
            }
            Ok(assemble_preagg_bufs(&cubes, &derived.sketches[..nc], ng, flags, &mut first_vecs, &cells, &dist))
        })();
        free_preagg_bufs(&mut cells, &mut dist);
        let Some(pa) = pa_res? else { return Ok(None) };
        assemble_list(
            &view.header,
            if view.where_str.is_null() { None } else { Some(CStr::from_ptr(view.where_str)) },
            &dict_wires,
            &pa,
        )
    }
}
fn assemble_list<'a>(
    hdr: &CDerivedListHdr,
    condition: Option<&CStr>,
    dicts: &[Vec<u8>],
    pa: &[u8],
) -> Result<Option<PgSlice<'a, u8>>, SiftError> {
    let refs: Vec<_> = dicts.iter().map(Vec::as_slice).collect();
    let header = unsafe { *ptr::from_ref(hdr).cast::<[u8; 168]>() };
    let Some(wire) = assemble_derived_list_wire(header, condition.map(CStr::to_bytes), &refs, pa) else {
        return Ok(None);
    };
    pg_dup_slice(&wire)
}
pub unsafe fn sift_derived_list_assemble<'a>(
    hdr: &CDerivedListHdr,
    condition: Option<&CStr>,
    dicts: [Option<&CDictEnc>; 2],
    pa: &[u8],
) -> Result<Option<PgSlice<'a, u8>>, SiftError> {
    unsafe {
        let nd = usize::from(hdr.n_out).min(2);
        let mut dict_wires: Vec<Vec<u8>> = Vec::with_capacity(nd);
        for enc in dicts.into_iter().take(nd) {
            let Some(enc) = enc else {
                dict_wires.push(Vec::new());
                continue;
            };
            let n = enc.n as usize;
            let (ps, ls) = (opt_slice(enc.p, n), opt_slice(enc.len, n));
            let mut strs = Vec::with_capacity(n);
            for i in 0..n {
                strs.push(opt_slice(ps[i].cast::<u8>(), ls[i] as usize));
            }
            let Some(wire) = serialize_derived_dict(&strs) else {
                return Ok(None);
            };
            dict_wires.push(wire);
        }
        assemble_list(hdr, condition, &dict_wires, pa)
    }
}
