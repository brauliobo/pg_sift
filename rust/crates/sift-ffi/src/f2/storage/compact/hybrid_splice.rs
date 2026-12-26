//! FFI bridge for `sift-f2-compact::hybrid_splice_ops` + `hybrid_ops::cubes_read_str_codes`
//! backing `src/col/f2/compact/{hybrid_splice,hybrid_dict}.c`.

#[inline]
unsafe fn sift_derived_list_decode(
    section: *const c_void,
    len: u64,
    ncols: c_int,
    h: *mut [u8; 168],
    dict: *mut CPartDict,
) -> *const c_char {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_derived_list_decode(
            section,
            len,
            ncols,
            h.cast(),
            dict.cast(),
        )
    }
}
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::hybrid_ops::{merge_derived_dicts, serialize_derived_dict};
use sift_f2_compact::hybrid_splice_ops::{
    PreaggBudgetState, SpliceCellErr, SpliceCubeInfo, SpliceRemapCtx, assemble_derived_list_wire,
    splice_cells_in_place,
};
use sift_f2_preagg::wire::cube::detect_wire_layout;
use sift_f2_preagg::wire::{
    SIFT_PCUBE_ELEMENTS, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_SKETCHES, WireLayout,
};
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::SiftPartBuf;
use crate::f2_derived_compact_ffi::preagg_rollup::sift_preagg_sec_gran_cells;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2c_preagg_derived_ffi::preagg_soa_pack::{
    SiftPreaggSecHdr, SiftPreaggSketchSpec, sift_preagg_v2_assemble,
};
use crate::f2c_preagg_derived_ffi::preagg_v2_join::{
    sift_preagg_copy_sketches, sift_preagg_v2_cells_fit,
};
use crate::f2d_storage_ffi::abi::{
    CColIn, CDictEnc, CGranuleDesc, CPartBuf, CPartDict, CSecInput, pg_free,
    sift_f2d_part_buf_append_try,
};
use crate::f2d_storage_ffi::abi_structs::CSiftHybridOutGran;
use crate::f2d_storage_ffi::hybrid_dict_ffi::CSiftHybridDictPlan;
use crate::f2d_storage_ffi::hybrid_emit_ffi::CSiftHybridIn;
use crate::f2d_storage_ffi::xform_ops_ffi::pg_dup_slice;
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, invalid_err};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f2_gp_ffi::granule_enc_str_ffi::sift_dict_find;

use crate::f2::storage::abi::consts::SIFT_GDESC_PREAGG_SKIP;
const SIFT_PAG_HAS_FLOAT: u32 = 1 << 0;
const SIFT_PAG_HAS_DISTINCT: u32 = 1 << 1;
const SIFT_PAG_HAS_MULTIKEY: u32 = 1 << 2;
use crate::f2::storage::abi::consts::SIFT_PMEAS_F4;

#[repr(C)]
struct CPreaggPartPrefix {
    _part: *const c_void,
    hdr: SiftPreaggSecHdr,
    cube: [SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    sketches: [[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]; SIFT_PREAGG_MAX_CUBES],
}

#[repr(C)]
struct CDerivedListPartPrefix {
    _cx: *mut c_void,
    _source: *mut c_void,
    _part: *const c_void,
    hdr: [u8; 168],
    dict: [CPartDict; 2],
    preagg: *mut CPreaggPartPrefix,
}

/// C-ABI mirror of `SiftPreaggCubeDesc` (`src/col/f2/preagg/v2.h`, 152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggCubeDesc {
    pub ndims: u8,
    pub nmeasures: u8,
    pub ndistinct: u8,
    pub flags: u8,
    pub gran_dir_off: u32,
    pub cells_off: u64,
    pub dim_leaf: [u16; 16],
    pub dim_kind: [u8; 16],
    pub meas_kind: [u8; 16],
    pub meas_leaf: [u16; 16],
    pub dist_leaf: [u16; 8],
    pub max_groups_per_gran: u32,
    pub bin_meas: u8,
    pub nsketches: u8,
    pub enum_leaf: u16,
    pub bin_cut: [f64; 2],
}

/// C-ABI mirror of `SiftPreaggSketchSpec` (`src/col/f2/preagg/v2.h`, 8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggSketchSpec {
    pub leaf: u16,
    pub kind: u16,
    pub k: u16,
    pub pad: u16,
}

const _: () = assert!(core::mem::size_of::<CSiftPreaggCubeDesc>() == 152);
const _: () = assert!(core::mem::size_of::<CSiftPreaggSketchSpec>() == 8);

/// Encodes string column values into union dictionary codes (`sift_hybrid_encode_col_dcodes`).
///
/// # Safety
/// `dict` and `sl` must be non-null; `out_ptr` writable.
pub(crate) unsafe extern "C" fn sift_rs_hyb_encode_col_dcodes(
    dict: *const CDictEnc,
    sl: *const CColIn,
    nv: c_int,
    out_ptr: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if dict.is_null() || sl.is_null() || out_ptr.is_null() {
            return Err(invalid_err("null encode_col_dcodes arg"));
        }
        let n = nv.max(0) as usize;
        // SAFETY: `sl` is non-null.
        let col = unsafe { &*sl };
        let nulls = if col.isnull.is_null() {
            None
        } else {
            // SAFETY: `isnull` holds `n` bool bytes.
            Some(unsafe { opt_slice(col.isnull.cast::<u8>(), n) })
        };
        // SAFETY: `s` and `slen` hold `n` entries.
        let ptrs = unsafe { opt_slice(col.s, n) };
        // SAFETY: `slen` holds `n` entries.
        let lens = unsafe { opt_slice(col.slen, n) };
        let mut codes = vec![0u32; n.max(1)];
        for r in 0..n {
            if nulls.is_some_and(|m| m[r] != 0) {
                codes[r] = 0;
            } else {
                // SAFETY: looks up string in sorted `CDictEnc`.
                let code = unsafe { sift_dict_find(dict.cast(), ptrs[r], lens[r]) };
                if code == u32::MAX {
                    // SAFETY: `out_ptr` non-null.
                    unsafe { *out_ptr = ptr::null_mut() };
                    return Ok(());
                }
                codes[r] = code;
            }
        }
        // SAFETY: allocates `codes` in PG MemoryContext.
        unsafe { *out_ptr = pg_dup_slice(&codes)? };
        Ok(())
    })
}

/// Direct C-ABI export of `sift_hybrid_same_cubes` (`hybrid.c`).
///
/// # Safety
/// `a` and `b` may be null or valid `SiftPreaggPart` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_same_cubes(a: *const c_void, b: *const c_void) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    // SAFETY: `a` and `b` are valid `SiftPreaggPart` pointers.
    let (pa, pb) = unsafe {
        (
            &*a.cast::<CPreaggPartPrefix>(),
            &*b.cast::<CPreaggPartPrefix>(),
        )
    };
    if pa.hdr.ncubes != pb.hdr.ncubes {
        return false;
    }
    let nc = usize::from(pa.hdr.ncubes).min(SIFT_PREAGG_MAX_CUBES);
    for k in 0..nc {
        // SAFETY: `pa.cube[k]` and `pb.cube[k]` are valid `SiftPreaggCubeDesc`.
        if !unsafe {
            crate::f2c_preagg_derived_ffi::preagg_v2_join::sift_preagg_same_cube(
                &pa.cube[k],
                &pb.cube[k],
            )
        } {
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

#[allow(clippy::too_many_arguments)]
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
    // SAFETY: `sec` holds `slen` bytes; `cubes[k]` is valid.
    let sec_sl = unsafe { opt_slice(sec, slen as usize) };
    let layout = wire_layout_code(sec_sl);
    if layout == 0 || slen < 32 {
        return Err(corrupt_err("the cells of a granule"));
    }
    // SAFETY: `cubes` holds at least `k + 1` entries.
    let cd = unsafe { &*cubes.add(k) };
    let csize = cd.cell_size() as usize;
    let cbase = cells.len as usize;
    let mut ncells = 0u32;
    // SAFETY: pure Rust extraction in `f2_derived_compact_ffi`.
    let ok = unsafe {
        sift_preagg_sec_gran_cells(
            sec,
            slen,
            layout,
            cubes,
            k as c_int,
            granule,
            cells,
            &mut ncells,
        )
    };
    if !ok {
        return Err(corrupt_err("the cells of a granule"));
    }
    let nc = ncells as usize;
    if nc == 0 {
        return Ok(());
    }
    for ci in 0..nc {
        // SAFETY: `cells.data + cbase + ci * csize` points to `SiftPreaggGroupHdr`.
        let grp = unsafe { cells.data.add(cbase + ci * csize).cast() };
        // SAFETY: pure Rust sketch copy in `f2c_preagg_derived_ffi`.
        if !unsafe { sift_preagg_copy_sketches(cd, grp, sec.cast(), slen, dist) } {
            return Err(corrupt_err("a sketch of a preagg cell"));
        }
    }
    let dist_off = u64::from_le_bytes(sec_sl[24..32].try_into().unwrap_or([0; 8]));
    let cube_info = SpliceCubeInfo {
        cell_size: csize,
        ndims: usize::from(cd.ndims).min(16),
        dim_kind: &cd.dim_kind,
        dim_leaf: &cd.dim_leaf,
        ndist_refs: cd.cell_ndist() as usize,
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
        // SAFETY: dict plan arrays hold `nparts * ncols` entries.
        let ptrs = unsafe { opt_slice(dplan.code_map.add(base), ncols) };
        // SAFETY: `map_n` holds `nparts * ncols` entries.
        let lens = unsafe { opt_slice(dplan.map_n.add(base), ncols) };
        // SAFETY: `map_identity` holds `nparts * ncols` entries.
        idents = unsafe { opt_slice(dplan.map_identity.add(base), ncols) };
        map_opts.reserve(ncols);
        for c in 0..ncols {
            map_opts.push(if ptrs[c].is_null() {
                None
            } else {
                // SAFETY: `ptrs[c]` holds `lens[c]` entries.
                Some(unsafe { opt_slice(ptrs[c], lens[c] as usize) })
            });
        }
    }
    let rctx = has_remap.then_some(SpliceRemapCtx {
        ncols: map_opts.len(),
        code_maps: &map_opts,
        map_identity: idents,
        derived_codes: der_codes,
    });
    // SAFETY: `cells.data + cbase` holds `nc * csize` mutable bytes.
    let cells_sl = unsafe { opt_slice_mut(cells.data.add(cbase), nc * csize) };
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
        // SAFETY: `SiftPartBuf` and `CPartBuf` share identical 24B layout.
        let st = unsafe {
            sift_f2d_part_buf_append_try(
                ptr::from_mut(dist).cast::<CPartBuf>(),
                dist_append.as_ptr().cast(),
                dist_append.len() as u64,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    Ok(())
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
    for c in cells {
        if !c.data.is_null() {
            // SAFETY: frees PG-allocated `SiftPartBuf` data.
            unsafe { pg_free(c.data.cast()) };
        }
    }
    if !dist.data.is_null() {
        // SAFETY: frees PG-allocated `SiftPartBuf` data.
        unsafe { pg_free(dist.data.cast()) };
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
    // SAFETY: pure Rust PAG2 assembler in `f2c_preagg_derived_ffi`.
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

/// # Safety
/// `hx`, `grans`, `dir`, and `len` must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_splice_preagg(
    hx: *const crate::f2d_storage_ffi::abi_structs::CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    dir: *mut CGranuleDesc,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: `hx` is valid; `pa_plan` field offsets verified against `SiftPreaggPlan`.
    unsafe {
        let h = &*hx;
        let pp = h.pa_plan.as_ptr();
        let ncubes = i32::from_ne_bytes([*pp.add(4), *pp.add(5), *pp.add(6), *pp.add(7)]);
        let ncols = i32::from_ne_bytes([*pp.add(8), *pp.add(9), *pp.add(10), *pp.add(11)]);
        let exempt = u64::from_ne_bytes([
            *pp.add(16),
            *pp.add(17),
            *pp.add(18),
            *pp.add(19),
            *pp.add(20),
            *pp.add(21),
            *pp.add(22),
            *pp.add(23),
        ]);
        let cubes = pp.add(32).cast::<SiftPreaggCubeDesc>();
        let sketches = pp
            .add(7328)
            .cast::<[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]>();
        crate::r3_f2_pc_ffi::pg_rs_call_out(h.rel, ptr::null_mut(), |out, eb| {
            sift_rs_hyb_splice_preagg_full(
                h.in_parts, h.ngens, &h.dp, cubes, sketches, ncubes, ncols, exempt, h.slack, grans,
                ng, dir, out, len, eb,
            )
        })
    }
}

/// Complete `sift_hybrid_splice_preagg` (`hybrid_splice.c`) calling Rust preagg primitives directly.
///
/// # Safety
/// All arrays match declared counts; `dir` has `ng` entries; `out_ptr`/`len_out` writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_hyb_splice_preagg_full(
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    dp: *const CSiftHybridDictPlan,
    plan_cubes: *const SiftPreaggCubeDesc,
    plan_sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    ncubes: c_int,
    plan_ncols: c_int,
    exempt_mask: u64,
    slack: u64,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    dir: *mut CGranuleDesc,
    out_ptr: *mut *mut c_void,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if dp.is_null() || out_ptr.is_null() || len_out.is_null() {
            return Err(invalid_err("null splice_preagg_full arg"));
        }
        let nc = (ncubes.max(0) as usize).min(SIFT_PREAGG_MAX_CUBES);
        let ng_u = ng as usize;
        // SAFETY: input arrays match declared counts.
        let cins = unsafe { opt_slice(in_parts, ngens.max(0) as usize) };
        // SAFETY: `grans` and `dir` hold `ng_u` entries.
        let cgrs = unsafe { opt_slice(grans, ng_u) };
        // SAFETY: `dir` holds `ng_u` mutable entries.
        let dirs = unsafe { opt_slice_mut(dir, ng_u) };
        // SAFETY: `dp` non-null; `plan_cubes` holds `nc` entries.
        let dplan = unsafe { &*dp };
        // SAFETY: `plan_cubes` holds `nc` entries.
        let mut cubes: Vec<SiftPreaggCubeDesc> = unsafe { opt_slice(plan_cubes, nc) }.to_vec();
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
        let mut budget = PreaggBudgetState::new(slack);
        for (g, og) in cgrs.iter().enumerate() {
            budget.add_granule(
                u64::from(dirs[g].data_len),
                u32::from(dirs[g].nrows),
                plan_ncols.max(0) as usize,
            );
            if og.is_pass {
                let pp = cins[usize::from(og.src_part)]
                    .pp
                    .cast::<CPreaggPartPrefix>();
                if !pp.is_null() {
                    // SAFETY: `pp` is valid `SiftPreaggPart`.
                    flags |= unsafe { (*pp).hdr.flags };
                }
            } else if !og.rew_pa_sec.is_null() {
                // SAFETY: `rew_pa_sec` starts with `SiftPreaggSecHdr`.
                flags |= unsafe { (*og.rew_pa_sec.cast::<SiftPreaggSecHdr>()).flags };
            }
        }

        let (mut cells, mut dist, mut first_vecs) = init_preagg_bufs(nc, ng_u);
        let dom = dplan.dominant as usize;
        let ncols = dplan.ncols.max(0) as usize;

        let res = (|| -> Result<(*mut c_void, u64), SiftError> {
            for k in 0..nc {
                let csize = u64::from(cubes[k].cell_size());
                let elements = (cubes[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
                let explicit_cube = ((exempt_mask >> k) & 1) != 0;
                for (g, og) in cgrs.iter().enumerate() {
                    let budgeted = !(og.is_pass && usize::from(og.src_part) == dom);
                    let at = cells[k].len;
                    let dat = dist.len;
                    first_vecs[k][g] = (at / csize) as u32;
                    if og.is_pass {
                        let sp = usize::from(og.src_part);
                        let hin = &cins[sp];
                        let pp = hin.pp.cast::<CPreaggPartPrefix>();
                        // SAFETY: `pp` valid for pass-through granule.
                        let in_cubes = unsafe { (*pp).cube.as_ptr() };
                        // SAFETY: `k < ncubes`.
                        cubes[k].flags |= unsafe { (*in_cubes.add(k)).flags };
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
                        // SAFETY: `rew_pa_sec` starts with `SiftPreaggSecHdr`.
                        let rh = unsafe { &*og.rew_pa_sec.cast::<SiftPreaggSecHdr>() };
                        // SAFETY: `rh.cubes_off` points to `SiftPreaggCubeDesc[]`.
                        let rcd = unsafe {
                            og.rew_pa_sec
                                .cast::<u8>()
                                .add(rh.cubes_off as usize)
                                .cast::<SiftPreaggCubeDesc>()
                        };
                        // SAFETY: `k < ncubes`.
                        cubes[k].flags |= unsafe { (*rcd.add(k)).flags };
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
                    // SAFETY: pure Rust size check in `f2c_preagg_derived_ffi`.
                    let cfit = unsafe {
                        sift_preagg_v2_cells_fit(
                            nc as c_int,
                            cubes.as_ptr(),
                            ng,
                            cells.as_ptr(),
                            &dist,
                            cells[k].len / csize,
                        )
                    };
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
            // SAFETY: assembles PAG2 section from populated cell buffers.
            Ok(unsafe {
                assemble_preagg_bufs(
                    &cubes,
                    plan_sketches,
                    ng,
                    flags,
                    &mut first_vecs,
                    &cells,
                    &dist,
                )
            })
        })();

        free_preagg_bufs(&mut cells, &mut dist);
        let (ptr_out, l_out) = res?;
        // SAFETY: output pointers validated non-null.
        unsafe {
            *out_ptr = ptr_out;
            *len_out = l_out;
        }
        Ok(())
    })
}

/// Complete `sift_hybrid_lookup_splice` (`hybrid_lookup.c`).
///
/// # Safety
/// All pointers match `hybrid_lookup.c` invariants; `out_ptr` and `len_out` writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_hyb_lookup_splice_full(
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    dp: *const CSiftHybridDictPlan,
    derived_hdr: *const [u8; 168],
    n_out: u16,
    where_str: *const c_char,
    derived_cubes: *const c_void,
    derived_sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    ncubes: c_int,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    dict_budget: u64,
    out_ptr: *mut *mut c_void,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if dp.is_null()
            || derived_hdr.is_null()
            || derived_cubes.is_null()
            || out_ptr.is_null()
            || len_out.is_null()
        {
            return Err(invalid_err("null lookup_splice_full arg"));
        }
        // SAFETY: zero-init outputs.
        unsafe {
            *out_ptr = ptr::null_mut();
            *len_out = 0;
        }
        let np = ngens.max(0) as usize;
        let ng_u = ng as usize;
        let nc = (ncubes.max(0) as usize).min(SIFT_PREAGG_MAX_CUBES);
        // SAFETY: input arrays match declared counts.
        let cins = unsafe { opt_slice(in_parts, np) };
        // SAFETY: `grans` holds `ng_u` entries.
        let cgrs = unsafe { opt_slice(grans, ng_u) };
        // SAFETY: `dp` is non-null.
        let dplan = unsafe { &*dp };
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
                // SAFETY: zero-init `CPartDict`.
                dicts: unsafe { core::mem::zeroed() },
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
                    // SAFETY: `dlp` is valid `SiftDerivedListPart`.
                    unsafe {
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
                // SAFETY: zero-init `CPartDict[2]`.
                let mut dds: [CPartDict; 2] = unsafe { core::mem::zeroed() };
                // SAFETY: pure C validator with no `ereport`.
                let why = unsafe {
                    sift_derived_list_decode(
                        og.derived_sec,
                        og.derived_len,
                        ncols as c_int,
                        &mut dhdr,
                        dds.as_mut_ptr(),
                    )
                };
                if !why.is_null() {
                    return Err(corrupt_err("the rewritten derived list section is invalid"));
                }
                let pa_off =
                    u32::from_le_bytes(dhdr[156..160].try_into().unwrap_or([0; 4])) as usize;
                let pa_len = u32::from_le_bytes(dhdr[160..164].try_into().unwrap_or([0; 4]));
                // SAFETY: validated `pa_off` within `og.derived_sec`.
                let pa = unsafe { og.derived_sec.cast::<u8>().add(pa_off) };
                // SAFETY: `pa` starts with `SiftPreaggSecHdr`.
                let cubes_off = unsafe { (*pa.cast::<SiftPreaggSecHdr>()).cubes_off } as usize;
                sources[sidx].sec = pa;
                sources[sidx].len = u64::from(pa_len);
                sources[sidx].part = -1;
                // SAFETY: `pa + cubes_off` points to `SiftPreaggCubeDesc[]`.
                sources[sidx].cube = unsafe { pa.add(cubes_off).cast() };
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
                    // SAFETY: `d.off` holds `n + 1` offsets.
                    let offs = unsafe { opt_slice(d.off, n + 1) };
                    let tot = offs.last().copied().unwrap_or(0) as usize;
                    // SAFETY: `d.bytes` holds `tot` bytes.
                    let bytes = unsafe { opt_slice(d.bytes.cast::<u8>(), tot) };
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

        // SAFETY: `derived_cubes` points to `SiftPreaggCubeDesc[nc]`.
        let mut cubes: Vec<SiftPreaggCubeDesc> =
            unsafe { opt_slice(derived_cubes.cast::<SiftPreaggCubeDesc>(), nc) }.to_vec();
        let (mut cells, mut dist, mut first_vecs) = init_preagg_bufs(nc, ng_u);
        let mut flags = 0u32;
        let mut fit_ok = true;

        let pa_res = (|| -> Result<Option<(*mut c_void, u64)>, SiftError> {
            'outer: for k in 0..nc {
                let csize = u64::from(cubes[k].cell_size());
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
                    // SAFETY: `s.cube[k]` and `s.sec` header are valid.
                    unsafe {
                        cubes[k].flags |= (*s.cube.add(k)).flags;
                        flags |= (*s.sec.cast::<SiftPreaggSecHdr>()).flags;
                    }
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
                    // SAFETY: pure Rust cell fit check.
                    if !unsafe {
                        sift_preagg_v2_cells_fit(
                            nc as c_int,
                            cubes.as_ptr(),
                            ng,
                            cells.as_ptr(),
                            &dist,
                            cells[k].len / csize,
                        )
                    } {
                        fit_ok = false;
                        break 'outer;
                    }
                }
                first_vecs[k][ng_u] = (cells[k].len / csize) as u32;
            }
            if !fit_ok {
                return Ok(None);
            }
            // SAFETY: assembles PAG2 section from populated cell buffers.
            let (pa, plen) = unsafe {
                assemble_preagg_bufs(
                    &cubes,
                    derived_sketches,
                    ng,
                    flags,
                    &mut first_vecs,
                    &cells,
                    &dist,
                )
            };
            Ok((!pa.is_null()).then_some((pa, plen)))
        })();

        free_preagg_bufs(&mut cells, &mut dist);
        let Some((pa_ptr, pa_len)) = pa_res? else {
            return Ok(());
        };
        // SAFETY: `pa_ptr` holds `pa_len` bytes.
        let pa_sl = unsafe { opt_slice(pa_ptr.cast::<u8>(), pa_len as usize) };
        let where_sl = if where_str.is_null() {
            None
        } else {
            // SAFETY: C string valid for call duration.
            Some(unsafe { CStr::from_ptr(where_str) }.to_bytes())
        };
        let dw_refs: Vec<&[u8]> = dict_wires.iter().map(Vec::as_slice).collect();
        // SAFETY: `derived_hdr` non-null.
        let wire_opt =
            assemble_derived_list_wire(unsafe { *derived_hdr }, where_sl, &dw_refs, pa_sl);
        // SAFETY: frees temporary assembled PAG2 buffer.
        unsafe { pg_free(pa_ptr) };
        if let Some(wire) = wire_opt {
            // SAFETY: allocates copy in caller PG MemoryContext.
            unsafe {
                *out_ptr = pg_dup_slice(&wire)?.cast();
                *len_out = wire.len() as u64;
            }
        }
        Ok(())
    })
}

/// Complete `sift_derived_list_assemble` (`hybrid_lookup.c`).
///
/// # Safety
/// `hdr`, `derived_dicts` (`n_out` pointers), `pa` (`pa_len` bytes), and `sec_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_hyb_derived_list_assemble(
    hdr: *const [u8; 168],
    n_out: u16,
    where_str: *const c_char,
    derived_dicts: *const *const CDictEnc,
    pa: *const c_void,
    pa_len: u64,
    sec_out: *mut CSecInput,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if hdr.is_null() || sec_out.is_null() || ok_out.is_null() {
            return Err(invalid_err("null derived_list_assemble arg"));
        }
        // SAFETY: `ok_out` non-null.
        unsafe { *ok_out = false };
        let nd = usize::from(n_out).min(2);
        // SAFETY: `derived_dicts` holds `nd` entries.
        let dptrs = unsafe { opt_slice(derived_dicts, nd) };
        let mut dict_wires: Vec<Vec<u8>> = Vec::with_capacity(nd);
        for &dp in dptrs {
            if dp.is_null() {
                dict_wires.push(Vec::new());
                continue;
            }
            // SAFETY: `dp` is non-null `CDictEnc`.
            let enc = unsafe { &*dp };
            let n = enc.n as usize;
            // SAFETY: `enc.p` and `enc.len` hold `n` entries.
            let (ps, ls) = unsafe { (opt_slice(enc.p, n), opt_slice(enc.len, n)) };
            let mut strs = Vec::with_capacity(n);
            for i in 0..n {
                // SAFETY: `ps[i]` holds `ls[i]` bytes.
                strs.push(unsafe { opt_slice(ps[i].cast::<u8>(), ls[i] as usize) });
            }
            let Some(wire) = serialize_derived_dict(&strs) else {
                return Ok(());
            };
            dict_wires.push(wire);
        }
        let where_sl = if where_str.is_null() {
            None
        } else {
            // SAFETY: C string valid for call duration.
            Some(unsafe { CStr::from_ptr(where_str) }.to_bytes())
        };
        // SAFETY: `pa` holds `pa_len` bytes.
        let pa_sl = unsafe { opt_slice(pa.cast::<u8>(), pa_len as usize) };
        let dw_refs: Vec<&[u8]> = dict_wires.iter().map(Vec::as_slice).collect();
        // SAFETY: `hdr` non-null.
        let Some(wire) = assemble_derived_list_wire(unsafe { *hdr }, where_sl, &dw_refs, pa_sl)
        else {
            return Ok(());
        };
        // SAFETY: allocates copy in PG MemoryContext and fills `sec_out`.
        unsafe {
            (*sec_out).data = pg_dup_slice(&wire)?.cast();
            (*sec_out).len = wire.len() as u64;
            *ok_out = true;
        }
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_derived_list_assemble` in `hybrid_lookup.c`.
///
/// # Safety
/// `derived_dicts`, `pa` (`pa_len` bytes), and `sec_out` must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_assemble(
    hdr: crate::f2d_storage_ffi::abi_structs::CSiftDerivedListHdr,
    where_str: *const c_char,
    derived_dicts: *const *const CDictEnc,
    pa: *const c_void,
    pa_len: u64,
    sec_out: *mut CSecInput,
) -> bool {
    let mut ok = false;
    // `n_out` (`uint16`) sits at byte offset 110 in `SiftDerivedListHdr`, i.e., `_mid[102..104]`.
    let n_out = u16::from_le_bytes([hdr._mid[102], hdr._mid[103]]);
    // SAFETY: `CSiftDerivedListHdr` is 168 bytes `#[repr(C)]`; calls `sift_rs_hyb_derived_list_assemble` via `pg_rs_call`.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_hyb_derived_list_assemble(
                (&raw const hdr).cast::<[u8; 168]>(),
                n_out,
                where_str,
                derived_dicts,
                pa,
                pa_len,
                sec_out,
                &mut ok,
                eb,
            )
        });
    }
    ok
}
