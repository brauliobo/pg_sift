use sift_pg_base::pg::frame::global as pg_global;
#[inline]
pub unsafe fn sift_derived_list_decode(
    section: *const c_void,
    len: u64,
    ncols: c_int,
    h: *mut [u8; 168],
    dict: *mut CPartDict,
) -> *const c_char {
    unsafe { crate::host::sift_derived_list_decode(section, len, ncols, h.cast(), dict.cast()) }
}
use crate::f2::consts::{SIFT_PAG_HAS_DISTINCT, SIFT_PAG_HAS_FLOAT, SIFT_PAG_HAS_MULTIKEY};
use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::abi::base::{
    CColIn, CCrcSecInput, CDictEnc, CGranuleDesc, CPartBuf, CPartDict, pg_alloc, pg_free,
    sift_f2d_part_buf_append_try,
};
use crate::f2::storage::abi::consts::{SIFT_GDESC_PREAGG_SKIP, SIFT_PMEAS_F4};
use crate::f2::storage::abi::structs::CSiftHybridOutGran;
use crate::f2::storage::common::{corrupt_err, invalid_err, oom_err};
use crate::f2::storage::compact::hybrid::dict::CSiftHybridDictPlan;
use crate::f2::storage::compact::hybrid::emit::CSiftHybridIn;
use crate::f2::storage::compact::xform::ops::pg_dup_slice;
use crate::f2::storage::granule::enc_str::sift_dict_find;
use crate::f2::storage::preagg::rollup::{SiftPreaggSecGranCellsArgs, sift_preagg_sec_gran_cells};
use crate::f2::storage::preagg::types::SiftPreaggCubeDesc;
use crate::guard::{opt_slice, opt_slice_mut};
pub use crate::host::SiftPreaggSketchSpec as CSiftPreaggSketchSpec;
use crate::host::{
    SiftPreaggSecHdr, SiftPreaggSketchSpec, sift_preagg_copy_sketches, sift_preagg_v2_assemble,
    sift_preagg_v2_cells_fit,
};
pub use crate::storage::preagg::types::SiftPreaggCubeDesc as CSiftPreaggCubeDesc;
use crate::storage::preagg::v2_wire::CPreaggPart;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::hybrid_ops::{merge_derived_dicts, serialize_derived_dict};
use sift_f2_compact::hybrid_splice::{
    PreaggBudgetState, SpliceCellErr, SpliceCubeInfo, SpliceRemapCtx, assemble_derived_list_wire,
    splice_cells_in_place,
};
use sift_f2_preagg::wire::cube::detect_wire_layout;
use sift_f2_preagg::wire::{
    SIFT_PCUBE_ELEMENTS, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_SKETCHES, WireLayout,
};
use sift_host::SiftError;
#[repr(C)]
struct CDerivedListPartPrefix {
    _cx: *mut sift_abi::HostMemCtx,
    _source: *mut c_void,
    _part: *const sift_pg_col::host::types::CSiftPart,
    hdr: [u8; 168],
    dict: [CPartDict; 2],
    preagg: *mut CPreaggPart,
}
#[derive(Default)]
struct DcodeFxHasher {
    hash: u64,
}

impl DcodeFxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl core::hash::Hasher for DcodeFxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            self.add(w);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.add(u64::from(w));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let w = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.add(u64::from(w));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
}

#[inline]
fn fx_hash_slice(bytes: &[u8]) -> usize {
    use core::hash::Hasher;
    let mut h = DcodeFxHasher::default();
    h.write_usize(bytes.len());
    h.write(bytes);
    h.finish() as usize
}

pub(crate) unsafe fn sift_rs_hyb_encode_col_dcodes(
    dict: *const CDictEnc,
    sl: *const CColIn,
    nv: c_int,
    out_ptr: *mut *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        if dict.is_null() || sl.is_null() || out_ptr.is_null() {
            return Err(invalid_err("null encode_col_dcodes arg"));
        }
        let n = nv.max(0) as usize;
        let out_buf = pg_alloc(
            ptr::null_mut(),
            n.max(1) * core::mem::size_of::<u32>(),
            false,
        )
        .cast::<u32>();
        if out_buf.is_null() {
            return Err(oom_err());
        }
        let codes = opt_slice_mut(out_buf, n.max(1));
        if n == 0 {
            codes[0] = 0;
            *out_ptr = out_buf;
            return Ok(());
        }
        let col = &*sl;
        let nulls = if col.isnull.is_null() {
            None
        } else {
            Some(opt_slice(col.isnull.cast::<u8>(), n))
        };
        let (ptrs, lens) = (opt_slice(col.s, n), opt_slice(col.slen, n));
        let d = &*dict;
        let nd = d.n as usize;
        let mut last: Option<(&[u8], u32)> = None;
        if nd > 0 && n >= nd && nd <= 65_536 {
            type DcodeMap<'a> = std::collections::HashMap<
                &'a [u8],
                u32,
                core::hash::BuildHasherDefault<DcodeFxHasher>,
            >;
            let (dps, dls) = (opt_slice(d.p, nd), opt_slice(d.len, nd));
            let mut map = DcodeMap::with_capacity_and_hasher(nd, Default::default());
            for i in 0..nd {
                let s = opt_slice(dps[i].cast::<u8>(), dls[i] as usize);
                map.insert(s, i as u32);
            }
            for r in 0..n {
                if nulls.is_some_and(|m| m[r] != 0) {
                    codes[r] = 0;
                    continue;
                }
                let s = opt_slice(ptrs[r].cast::<u8>(), lens[r] as usize);
                if let Some((ls, lc)) = last
                    && ls == s
                {
                    codes[r] = lc;
                    continue;
                }
                let Some(&code) = map.get(s) else {
                    pg_free(out_buf);
                    *out_ptr = ptr::null_mut();
                    return Ok(());
                };
                last = Some((s, code));
                codes[r] = code;
            }
        } else {
            let mut dm_cache: [Option<(&[u8], u32)>; 64] = [None; 64];
            for r in 0..n {
                if nulls.is_some_and(|m| m[r] != 0) {
                    codes[r] = 0;
                    continue;
                }
                let s = opt_slice(ptrs[r].cast::<u8>(), lens[r] as usize);
                if let Some((ls, lc)) = last
                    && ls == s
                {
                    codes[r] = lc;
                    continue;
                }
                let slot = fx_hash_slice(s) & 63;
                if let Some((cs, cc)) = dm_cache[slot]
                    && cs == s
                {
                    last = Some((s, cc));
                    codes[r] = cc;
                    continue;
                }
                let code = sift_dict_find(dict.cast(), ptrs[r], lens[r]);
                if code == u32::MAX {
                    pg_free(out_buf);
                    *out_ptr = ptr::null_mut();
                    return Ok(());
                }
                dm_cache[slot] = Some((s, code));
                last = Some((s, code));
                codes[r] = code;
            }
        }
        *out_ptr = out_buf;
        Ok(())
    }
}
pub unsafe fn sift_hybrid_same_cubes(a: *const CPreaggPart, b: *const CPreaggPart) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    let (pa, pb) = unsafe { (&*a, &*b) };
    if pa.hdr.ncubes != pb.hdr.ncubes {
        return false;
    }
    let nc = usize::from(pa.hdr.ncubes).min(SIFT_PREAGG_MAX_CUBES);
    for k in 0..nc {
        if !unsafe { crate::host::sift_preagg_same_cube(&pa.cube[k], &pb.cube[k]) } {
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
    sec: *const u8,
    slen: u64,
    cubes: *const SiftPreaggCubeDesc,
    k: usize,
    granule: u32,
    cells: &mut SiftPartBuf,
    dist: &mut SiftPartBuf,
    has_remap: bool,
    dp: Option<(&CSiftHybridDictPlan, usize, usize)>,
    der_codes: [Option<&[u32]>; 2],
) -> Result<(), SiftError> {
    unsafe {
        let sec_sl = opt_slice(sec, slen as usize);
        let layout = wire_layout_code(sec_sl);
        if layout == 0 || slen < 32 {
            return Err(corrupt_err("the cells of a granule"));
        }
        let cd = &*cubes.add(k);
        let csize = cd.cell_size();
        let (cbase, mut ncells) = (cells.len as usize, 0u32);
        let ok = sift_preagg_sec_gran_cells(SiftPreaggSecGranCellsArgs {
            sec,
            slen,
            layout,
            cubes,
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
            if !sift_preagg_copy_sketches(cd, grp, sec.cast(), slen, dist) {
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
        let mut map_opts: Vec<Option<&[u32]>> = Vec::new();
        let mut idents: &[bool] = &[];
        if has_remap
            && let Some((dplan, part_idx, ncols)) = dp
            && !dplan.code_map.is_null()
            && !dplan.map_n.is_null()
            && !dplan.map_identity.is_null()
        {
            let base = part_idx * ncols;
            let (ptrs, lens) = (
                opt_slice(dplan.code_map.add(base), ncols),
                opt_slice(dplan.map_n.add(base), ncols),
            );
            idents = opt_slice(dplan.map_identity.add(base), ncols);
            map_opts.reserve(ncols);
            for c in 0..ncols {
                map_opts.push(if ptrs[c].is_null() {
                    None
                } else {
                    Some(opt_slice(ptrs[c], lens[c] as usize))
                });
            }
        }
        let rctx = has_remap.then_some(SpliceRemapCtx {
            ncols: map_opts.len(),
            code_maps: &map_opts,
            map_identity: idents,
            derived_codes: der_codes,
        });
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
            rctx.as_ref(),
        )
        .map_err(|e| match e {
            SpliceCellErr::MissingDerivedCode => {
                corrupt_err("A derived list cell names a missing dictionary entry.")
            }
            SpliceCellErr::MissingDictCode { code, map_n, .. } => corrupt_err(format!(
                "A dictionary code {code} is past the {map_n} strings of its dictionary."
            )),
            SpliceCellErr::InvalidDistRange => corrupt_err("a set of distinct values"),
            SpliceCellErr::MissingDistListCode => {
                corrupt_err("A pre-aggregate distinct list names a missing dictionary entry.")
            }
            SpliceCellErr::MissingDistBitmapCode => {
                corrupt_err("A pre-aggregate distinct bitmap names a missing dictionary entry.")
            }
        })?;
        if !dist_append.is_empty() {
            let mut eb = SiftErrBuf::default();
            let st = sift_f2d_part_buf_append_try(
                ptr::from_mut(dist).cast::<CPartBuf>(),
                dist_append.as_ptr(),
                dist_append.len() as u64,
                &mut eb,
            );
            sift_pg_base::pg::error::check_status(st, &eb)?;
        }
        Ok(())
    }
}
fn init_preagg_bufs(nc: usize, ng: usize) -> (Vec<SiftPartBuf>, SiftPartBuf, Vec<Vec<u32>>) {
    let z = SiftPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
    (
        vec![z; nc],
        z,
        (0..nc).map(|_| vec![0u32; ng + 1]).collect(),
    )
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
unsafe fn assemble_preagg_bufs(
    cubes: &[SiftPreaggCubeDesc],
    sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    ng: u32,
    flags: u32,
    first_vecs: &mut [Vec<u32>],
    cells: &[SiftPartBuf],
    dist: &SiftPartBuf,
) -> (*mut c_void, u64) {
    let mut first_ptrs: Vec<*mut u32> = first_vecs.iter_mut().map(Vec::as_mut_ptr).collect();
    let mut plen = 0u64;
    let out = unsafe {
        sift_preagg_v2_assemble(
            cubes.len() as c_int,
            cubes.as_ptr(),
            sketches,
            ng,
            flags,
            first_ptrs.as_mut_ptr(),
            cells.as_ptr(),
            dist,
            &mut plen,
        )
    };
    (out, plen)
}
pub unsafe fn sift_hybrid_splice_preagg(
    hx: *const crate::f2::storage::abi::structs::CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    dir: *mut CGranuleDesc,
    len: &mut u64,
) -> *mut c_void {
    unsafe {
        let h = &*hx;
        let plan = &h.pa_plan;
        let splice = |out: &mut *mut c_void, err: &mut sift_abi::SiftErrBuf| {
            let _f = || {
                let nc = (plan.ncubes.max(0) as usize).min(SIFT_PREAGG_MAX_CUBES);
                let ng_u = ng as usize;
                let (cins, cgrs, dirs) = (
                    opt_slice(h.in_parts, h.ngens.max(0) as usize),
                    opt_slice(grans, ng_u),
                    opt_slice_mut(dir, ng_u),
                );
                let dplan = &h.dp;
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
                    budget.add_granule(
                        u64::from(dirs[g].data_len),
                        u32::from(dirs[g].nrows),
                        plan.ncols.max(0) as usize,
                    );
                    if og.is_pass {
                        let pp = cins[usize::from(og.src_part)].pp.cast::<CPreaggPart>();
                        if !pp.is_null() {
                            flags |= (*pp).hdr.flags;
                        }
                    } else if !og.rew_pa_sec.is_null() {
                        flags |= (*og.rew_pa_sec.cast::<SiftPreaggSecHdr>()).flags;
                    }
                }
                let (mut cells, mut dist, mut first_vecs) = init_preagg_bufs(nc, ng_u);
                let dom = dplan.dominant as usize;
                let ncols = dplan.ncols.max(0) as usize;
                let res = (|| -> Result<(*mut c_void, u64), SiftError> {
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
                                let pp = hin.pp.cast::<CPreaggPart>();
                                let in_cubes = (*pp).cube.as_ptr();
                                cubes[k].flags |= (*in_cubes.add(k)).flags;
                                splice_one_gran_cells(
                                    hin.pa_blob.cast::<u8>(),
                                    hin.pa_len,
                                    in_cubes,
                                    k,
                                    og.src_g,
                                    &mut cells[k],
                                    &mut dist,
                                    true,
                                    Some((dplan, sp, ncols)),
                                    [None, None],
                                )?;
                            } else if !og.rew_pa_sec.is_null() {
                                let rh = &*og.rew_pa_sec.cast::<SiftPreaggSecHdr>();
                                let rcd = og
                                    .rew_pa_sec
                                    .byte_add(rh.cubes_off as usize)
                                    .cast::<SiftPreaggCubeDesc>();
                                cubes[k].flags |= (*rcd.add(k)).flags;
                                splice_one_gran_cells(
                                    og.rew_pa_sec.cast::<u8>(),
                                    og.rew_pa_len,
                                    rcd,
                                    k,
                                    0,
                                    &mut cells[k],
                                    &mut dist,
                                    false,
                                    None,
                                    [None, None],
                                )?;
                            }
                            let bytes = (cells[k].len - at) + (dist.len - dat);
                            if bytes == 0 {
                                continue;
                            }
                            let cfit = sift_preagg_v2_cells_fit(
                                nc as c_int,
                                cubes.as_ptr(),
                                ng,
                                cells.as_ptr(),
                                &dist,
                                cells[k].len / csize,
                            );
                            let bfit = !budgeted
                                || if explicit_cube {
                                    budget.exempt_fits(bytes)
                                } else {
                                    budget.fits(elements, bytes)
                                };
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
                    Ok(assemble_preagg_bufs(
                        &cubes,
                        plan.sketches.as_ptr(),
                        ng,
                        flags,
                        &mut first_vecs,
                        &cells,
                        &dist,
                    ))
                })();
                free_preagg_bufs(&mut cells, &mut dist);
                let (ptr_out, l_out) = res?;
                *out = ptr_out;
                *len = l_out;
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        crate::storage::common::pg_rs_call_out(h.rel, ptr::null_mut(), splice)
    }
}

pub(crate) unsafe fn sift_rs_hyb_lookup_splice_full(
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    dp: *const CSiftHybridDictPlan,
    derived_hdr: *const [u8; 168],
    n_out: u16,
    where_str: *const c_char,
    derived_cubes: *const SiftPreaggCubeDesc,
    derived_sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    ncubes: c_int,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    dict_budget: u64,
    out_ptr: *mut *mut c_void,
    len_out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if dp.is_null() || derived_hdr.is_null() || derived_cubes.is_null() || out_ptr.is_null()
            {
                return Err(invalid_err("null lookup_splice_full arg"));
            }
            *out_ptr = ptr::null_mut();
            *len_out = 0;
            let np = ngens.max(0) as usize;
            let ng_u = ng as usize;
            let nc = (ncubes.max(0) as usize).min(SIFT_PREAGG_MAX_CUBES);
            let (cins, cgrs, dplan) = (opt_slice(in_parts, np), opt_slice(grans, ng_u), &*dp);
            let ncols = dplan.ncols.max(0) as usize;
            struct SrcEntry {
                sec: *const u8,
                len: u64,
                part: i32,
                cube: *const SiftPreaggCubeDesc,
                dicts: [CPartDict; 2],
                maps: [Option<Vec<u32>>; 2],
            }
            let nsrc = np + ng_u;
            let mut sources: Vec<SrcEntry> = (0..nsrc)
                .map(|_| SrcEntry {
                    sec: ptr::null(),
                    len: 0,
                    part: -1,
                    cube: ptr::null(),
                    dicts: core::mem::zeroed(),
                    maps: [None, None],
                })
                .collect();
            for (g, og) in cgrs.iter().enumerate() {
                let sidx = if og.is_pass {
                    usize::from(og.src_part)
                } else {
                    np + g
                };
                if og.is_pass && sources[sidx].cube.is_null() {
                    let hin = &cins[usize::from(og.src_part)];
                    let dlp = hin.derived.cast::<CDerivedListPartPrefix>();
                    if !dlp.is_null() {
                        {
                            let dlpr = &*dlp;
                            let pa_len =
                                u32::from_le_bytes(dlpr.hdr[160..164].try_into().unwrap_or([0; 4]));
                            sources[sidx].sec = hin.derived_pa.cast::<u8>();
                            sources[sidx].len = u64::from(pa_len);
                            sources[sidx].part = i32::from(og.src_part);
                            sources[sidx].cube = (*dlpr.preagg).cube.as_ptr();
                            sources[sidx].dicts = dlpr.dict;
                        }
                    }
                } else if !og.is_pass && !og.derived_sec.is_null() {
                    let mut dhdr = [0u8; 168];
                    let mut dds: [CPartDict; 2] = core::mem::zeroed();
                    let why = sift_derived_list_decode(
                        og.derived_sec,
                        og.derived_len,
                        ncols as c_int,
                        &mut dhdr,
                        dds.as_mut_ptr(),
                    );
                    if !why.is_null() {
                        return Err(corrupt_err("the rewritten derived list section is invalid"));
                    }
                    let pa_off =
                        u32::from_le_bytes(dhdr[156..160].try_into().unwrap_or([0; 4])) as usize;
                    let pa_len = u32::from_le_bytes(dhdr[160..164].try_into().unwrap_or([0; 4]));
                    let pa = og.derived_sec.cast::<u8>().add(pa_off);
                    let cubes_off = (*pa.cast::<SiftPreaggSecHdr>()).cubes_off as usize;
                    sources[sidx].sec = pa;
                    sources[sidx].len = u64::from(pa_len);
                    sources[sidx].part = -1;
                    sources[sidx].cube = pa.add(cubes_off).cast();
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
                    return Ok(());
                };
                for (p, m) in maps.into_iter().enumerate() {
                    sources[p].maps[leaf] = Some(m);
                }
                dict_wires.push(wire);
            }
            let mut cubes: Vec<SiftPreaggCubeDesc> = opt_slice(derived_cubes, nc).to_vec();
            let (mut cells, mut dist, mut first_vecs) = init_preagg_bufs(nc, ng_u);
            let mut flags = 0u32;
            let mut fit_ok = true;
            let pa_res = (|| -> Result<Option<(*mut c_void, u64)>, SiftError> {
                'outer: for k in 0..nc {
                    let csize = cubes[k].cell_size() as u64;
                    for (g, og) in cgrs.iter().enumerate() {
                        first_vecs[k][g] = (cells[k].len / csize) as u32;
                        let sidx = if og.is_pass {
                            usize::from(og.src_part)
                        } else {
                            np + g
                        };
                        let s = &sources[sidx];
                        if s.cube.is_null() {
                            continue;
                        }
                        cubes[k].flags |= (*s.cube.add(k)).flags;
                        flags |= (*s.sec.cast::<SiftPreaggSecHdr>()).flags;
                        let gran = if og.is_pass { og.src_g } else { 0 };
                        let dp_arg = (s.part >= 0).then_some((dplan, s.part as usize, ncols));
                        let der_c = [s.maps[0].as_deref(), s.maps[1].as_deref()];
                        splice_one_gran_cells(
                            s.sec,
                            s.len,
                            s.cube,
                            k,
                            gran,
                            &mut cells[k],
                            &mut dist,
                            true,
                            dp_arg,
                            der_c,
                        )?;
                        if !sift_preagg_v2_cells_fit(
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
                let (pa, plen) = assemble_preagg_bufs(
                    &cubes,
                    derived_sketches,
                    ng,
                    flags,
                    &mut first_vecs,
                    &cells,
                    &dist,
                );
                Ok((!pa.is_null()).then_some((pa, plen)))
            })();
            free_preagg_bufs(&mut cells, &mut dist);
            let Some((pa_ptr, pa_len)) = pa_res? else {
                return Ok(());
            };
            let pa_sl = opt_slice(pa_ptr.cast::<u8>(), pa_len as usize);
            let where_sl = if where_str.is_null() {
                None
            } else {
                Some(CStr::from_ptr(where_str).to_bytes())
            };
            let dw_refs: Vec<&[u8]> = dict_wires.iter().map(Vec::as_slice).collect();
            let wire_opt = assemble_derived_list_wire(*derived_hdr, where_sl, &dw_refs, pa_sl);
            pg_free(pa_ptr);
            if let Some(wire) = wire_opt {
                *out_ptr = pg_dup_slice(&wire)?.cast();
                *len_out = wire.len() as u64;
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

pub unsafe fn sift_rs_hyb_derived_list_assemble(
    hdr: *const [u8; 168],
    n_out: u16,
    where_str: *const c_char,
    derived_dicts: *const *const CDictEnc,
    pa: *const c_void,
    pa_len: u64,
    sec_out: *mut CCrcSecInput,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if hdr.is_null() || sec_out.is_null() {
            return Err(invalid_err("null derived_list_assemble arg"));
        }
        *ok_out = false;
        let nd = usize::from(n_out).min(2);
        let dptrs = opt_slice(derived_dicts, nd);
        let mut dict_wires: Vec<Vec<u8>> = Vec::with_capacity(nd);
        for &dp in dptrs {
            if dp.is_null() {
                dict_wires.push(Vec::new());
                continue;
            }
            let enc = &*dp;
            let n = enc.n as usize;
            let (ps, ls) = (opt_slice(enc.p, n), opt_slice(enc.len, n));
            let mut strs = Vec::with_capacity(n);
            for i in 0..n {
                strs.push(opt_slice(ps[i].cast::<u8>(), ls[i] as usize));
            }
            let Some(wire) = serialize_derived_dict(&strs) else {
                return Ok(());
            };
            dict_wires.push(wire);
        }
        let where_sl = if where_str.is_null() {
            None
        } else {
            Some(CStr::from_ptr(where_str).to_bytes())
        };
        let pa_sl = opt_slice(pa.cast::<u8>(), pa_len as usize);
        let dw_refs: Vec<&[u8]> = dict_wires.iter().map(Vec::as_slice).collect();
        let Some(wire) = assemble_derived_list_wire(*hdr, where_sl, &dw_refs, pa_sl) else {
            return Ok(());
        };
        (*sec_out).data = pg_dup_slice(&wire)?.cast();
        (*sec_out).len = wire.len() as u64;
        *ok_out = true;
        Ok(())
    }
}
pub unsafe fn sift_derived_list_assemble(
    hdr: crate::f2::storage::abi::structs::CSiftDerivedListHdr,
    where_str: *const c_char,
    derived_dicts: *const *const CDictEnc,
    pa: *const c_void,
    pa_len: u64,
    sec_out: *mut CCrcSecInput,
) -> bool {
    let mut ok = false;
    let n_out = u16::from_le_bytes([hdr._mid[102], hdr._mid[103]]);
    unsafe {
        pg_global::result(|| {
            sift_rs_hyb_derived_list_assemble(
                (&raw const hdr).cast::<[u8; 168]>(),
                n_out,
                where_str,
                derived_dicts,
                pa,
                pa_len,
                sec_out,
                &mut ok,
            )
        });
    }
    ok
}
