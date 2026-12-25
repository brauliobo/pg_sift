//! Live C-ABI cutover replacing `src/col/f2/preagg/v2_stage.c`, backed by
//! `sift-f2-preagg`.

use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_r3_memctx_delete;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_r3_memctx_switch;
use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::format::SIFT_CC_ALG_NONE;
use sift_abi::format::SIFT_CC_ALG_ZSTD;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::compact::pack_granule;
use sift_f2_preagg::wire::{PreaggCell, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, WireLayout};
use sift_host::SiftError;

use crate::c_host::{
    sift_host_colz_available, sift_host_colz_bound, sift_host_free, sift_host_lz4_compress,
    sift_host_lz4_decompress, sift_host_zstd_compress, sift_host_zstd_decompress,
};
use crate::f2_derived_compact_ffi::preagg_types::{SiftPreaggCubeDesc, SiftPreaggGroupHdr};
use crate::f2_derived_compact_ffi::{SiftPartBuf, part_buf_append, part_buf_free};
use crate::f2c_preagg_derived_ffi::preagg_plan::SiftPreaggPlan;
use crate::f2c_preagg_derived_ffi::preagg_soa_pack::{
    SiftPreaggGranNulls, sift_preagg_cube_nulls, sift_preagg_soa_gran_pack,
    sift_preagg_soa_should_use, sift_preagg_v2_assemble, sift_preagg_v2_assemble_packed,
};
use crate::f2c_preagg_derived_ffi::preagg_v2_join::sift_preagg_v2_bytes_fit;
use crate::ffi_guard;

use super::{err_from_buf, pg_alloc_cur, pg_alloc_in};

const SIFT_DERIVED_LEAF_BASE: u16 = 0xFF00;

/// C-ABI mirror of `SiftPreaggBudget` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPreaggBudget {
    pub data: u64,
    pub elem_data: u64,
    pub used: [u64; 2],
    pub used_exempt: u64,
    pub unfolded: u64,
    pub slack: u64,
    pub cap: u64,
}

const _: () = assert!(size_of::<CPreaggBudget>() == 64);

/// C-ABI mirror of `SiftPreaggBuild` (18104 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CPreaggBuild {
    pub cx: *mut c_void,
    pub gcx: *mut c_void,
    pub plan: SiftPreaggPlan,
    pub ng: u32,
    pub _pad0: u32,
    pub own: CPreaggBudget,
    pub budget: *mut CPreaggBudget,
    pub cells: [SiftPartBuf; SIFT_PREAGG_MAX_CUBES],
    pub first: [*mut u32; SIFT_PREAGG_MAX_CUBES],
    pub ncells: [u32; SIFT_PREAGG_MAX_CUBES],
    pub cube_elems: [u64; SIFT_PREAGG_MAX_CUBES],
    pub member_rows: u64,
    pub dist: SiftPartBuf,
    pub flags: u32,
    pub cube_flags: [u8; SIFT_PREAGG_MAX_CUBES],
    pub stage_alg: c_int,
    pub sealed: u32,
    pub _pad1: u32,
    pub staged: [SiftPartBuf; SIFT_PREAGG_MAX_CUBES],
    pub staged_at: [*mut u64; SIFT_PREAGG_MAX_CUBES],
    pub rank: *const *mut u32,
    pub rank_n: [u32; 2],
    pub rank_base: c_int,
    pub rank_dim: [[i8; SIFT_PREAGG_MAX_DIMS]; SIFT_PREAGG_MAX_CUBES],
    #[cfg(feature = "testing")]
    pub reverse_dims: bool,
    #[cfg(not(feature = "testing"))]
    pub _pad_testing: u8,
    pub _pad2: [u8; 3],
}

const _: () = assert!(size_of::<CPreaggBuild>() == 18104);

use crate::f2c_preagg_derived_ffi::preagg_api::engine_v2::sift_preagg_v2_grow;

#[inline]
pub(crate) fn build_cube_bytes(b: &CPreaggBuild, k: usize) -> u64 {
    u64::from(b.ncells[k]) * u64::from(b.plan.cube[k].cell_size())
}

#[inline]
unsafe fn tail_cells(b: &CPreaggBuild, k: usize, i: u32) -> *mut u8 {
    // SAFETY: `b.first[k]` holds `b.ng + 1` entries and `i >= first[k][sealed]`.
    let base_cell = unsafe { *b.first[k].add(b.sealed as usize) };
    let off = u64::from(i - base_cell) * u64::from(b.plan.cube[k].cell_size());
    // SAFETY: `off` lies inside `b.cells[k].data`.
    unsafe { b.cells[k].data.add(off as usize) }
}

fn colz_compress_run(alg: c_int, src: &[u8]) -> Result<Vec<u8>, SiftError> {
    // SAFETY: non-throwing bound query.
    let bound = unsafe { sift_host_colz_bound(alg as u8, src.len()) };
    let mut dst = vec![0u8; bound.max(1)];
    let mut out_len = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    let st = if alg == c_int::from(SIFT_CC_ALG_ZSTD) {
        // SAFETY: `src` and `dst` are valid slices.
        unsafe {
            sift_host_zstd_compress(
                src.as_ptr(),
                src.len(),
                1,
                dst.as_mut_ptr(),
                dst.len(),
                &mut out_len,
                &mut eb,
            )
        }
    } else {
        // SAFETY: `src` and `dst` are valid slices.
        unsafe {
            sift_host_lz4_compress(
                src.as_ptr(),
                src.len(),
                dst.as_mut_ptr(),
                dst.len(),
                &mut out_len,
                &mut eb,
            )
        }
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    dst.truncate(out_len);
    Ok(dst)
}

fn colz_decompress_into(alg: c_int, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let st = if alg == c_int::from(SIFT_CC_ALG_ZSTD) {
        // SAFETY: `src` and `dst` are valid slices.
        unsafe {
            sift_host_zstd_decompress(
                src.as_ptr(),
                src.len(),
                dst.as_mut_ptr(),
                dst.len(),
                &mut eb,
            )
        }
    } else {
        // SAFETY: `src` and `dst` are valid slices.
        unsafe {
            sift_host_lz4_decompress(
                src.as_ptr(),
                src.len(),
                dst.as_mut_ptr(),
                dst.len(),
                &mut eb,
            )
        }
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

fn part_buf_reserve_cur(buf: &mut SiftPartBuf, need: u64) -> Result<(), SiftError> {
    if need <= buf.cap {
        return Ok(());
    }
    let mut ncap = if buf.cap == 0 { 64u64 } else { buf.cap };
    while ncap < need {
        ncap = ncap.saturating_mul(2);
    }
    let raw = pg_alloc_cur(ncap as usize, false)?;
    if !buf.data.is_null() {
        if buf.len > 0 {
            // SAFETY: `buf.data` holds `buf.len` readable bytes.
            unsafe { ptr::copy_nonoverlapping(buf.data, raw, buf.len as usize) };
        }
        // SAFETY: `buf.data` was allocated in PG memory context.
        unsafe { sift_host_free(buf.data.cast()) };
    }
    buf.data = raw;
    buf.cap = ncap;
    Ok(())
}

pub(crate) fn stage_run_impl(
    alg: c_int,
    staged: &mut SiftPartBuf,
    cells: &[u8],
) -> Result<(), SiftError> {
    let comp = colz_compress_run(alg, cells)?;
    // SAFETY: `staged` is a valid `SiftPartBuf`.
    if !unsafe { part_buf_append(staged, &comp) } {
        return Err(SiftError::Oom {
            msg: "out of memory".to_owned(),
            hint: String::new(),
        });
    }
    Ok(())
}

pub(crate) fn build_seal_impl(b: &mut CPreaggBuild, ng: u32) -> Result<(), SiftError> {
    if b.stage_alg == c_int::from(SIFT_CC_ALG_NONE) || ng <= b.sealed {
        return Ok(());
    }
    // SAFETY: non-throwing MemoryContext switch.
    let old = unsafe { sift_r3_memctx_switch(b.cx) };
    let res = (|| -> Result<(), SiftError> {
        let nc = b.plan.ncubes.max(0) as usize;
        for k in 0..nc {
            let csize = u64::from(b.plan.cube[k].cell_size());
            if b.staged_at[k].is_null() {
                let n = (b.ng as usize) + 1;
                b.staged_at[k] = pg_alloc_in(b.cx, n * size_of::<u64>(), true)?.cast::<u64>();
            }
            for g in b.sealed..ng {
                // SAFETY: `g + 1 <= ng <= b.ng`.
                let (f0, f1) = unsafe {
                    (
                        *b.first[k].add(g as usize),
                        *b.first[k].add((g + 1) as usize),
                    )
                };
                let bytes = u64::from(f1 - f0) * csize;
                if bytes > 0 {
                    // SAFETY: `tail_cells` points to `bytes` readable bytes.
                    let slice_b =
                        unsafe { slice::from_raw_parts(tail_cells(b, k, f0), bytes as usize) };
                    stage_run_impl(b.stage_alg, &mut b.staged[k], slice_b)?;
                }
                // SAFETY: `g + 1 <= b.ng` within `b.staged_at[k]`.
                unsafe { b.staged_at[k].add((g + 1) as usize).write(b.staged[k].len) };
            }
            // SAFETY: frees `b.cells[k]`.
            unsafe { part_buf_free(&mut b.cells[k]) };
        }
        b.sealed = ng;
        Ok(())
    })();
    // SAFETY: restores caller MemoryContext.
    unsafe {
        let _ = sift_r3_memctx_switch(old);
    }
    res
}

pub(crate) fn build_granule_cells_impl(
    b: &CPreaggBuild,
    k: usize,
    g: u32,
    scratch: &mut SiftPartBuf,
) -> Result<*mut u8, SiftError> {
    // SAFETY: `g + 1 <= b.ng` within `b.first[k]`.
    let (f0, f1) = unsafe {
        (
            *b.first[k].add(g as usize),
            *b.first[k].add((g + 1) as usize),
        )
    };
    let bytes = u64::from(f1 - f0) * u64::from(b.plan.cube[k].cell_size());
    if g >= b.sealed {
        // SAFETY: `g >= b.sealed`, so cells reside in `b.cells[k]`.
        return Ok(unsafe { tail_cells(b, k, f0) });
    }
    scratch.len = 0;
    part_buf_reserve_cur(scratch, bytes)?;
    // SAFETY: `g + 1 <= b.sealed` within `b.staged_at[k]`.
    let (a0, a1) = unsafe {
        (
            *b.staged_at[k].add(g as usize),
            *b.staged_at[k].add((g + 1) as usize),
        )
    };
    // SAFETY: `[a0, a1)` lies inside `b.staged[k].data`.
    let comp =
        unsafe { slice::from_raw_parts(b.staged[k].data.add(a0 as usize), (a1 - a0) as usize) };
    // SAFETY: `scratch.data` has `bytes` writable bytes.
    let dst = unsafe { slice::from_raw_parts_mut(scratch.data, bytes as usize) };
    colz_decompress_into(b.stage_alg, comp, dst)?;
    scratch.len = bytes;
    Ok(scratch.data)
}

fn sort_aos_cells(cells: &mut [u8], n: usize, csize: usize) {
    super::lookup_raw_map::sort_cells_vec(cells, n, csize);
}

fn rank_granule(b: &CPreaggBuild, k: usize, cells: &mut [u8], n: usize) {
    let cd = &b.plan.cube[k];
    let csize = cd.cell_size() as usize;
    for c in 0..n {
        // SAFETY: `c * csize` aligned cell header inside `cells`.
        let gh = unsafe {
            &mut *cells
                .as_mut_ptr()
                .add(c * csize)
                .cast::<SiftPreaggGroupHdr>()
        };
        for d in 0..usize::from(cd.ndims) {
            let ri = b.rank_dim[k][d];
            if ri < 0 || (gh.dim_null_mask & (1u16 << d)) != 0 {
                continue;
            }
            let riu = ri as usize;
            let code = gh.keys[d] as usize;
            // SAFETY: `b.rank[riu]` holds `b.rank_n[riu]` entries.
            let mapped = unsafe { *(*b.rank.add(riu)).add(code) };
            gh.keys[d] = i64::from(mapped);
        }
    }
    sort_aos_cells(cells, n, csize);
}

#[cfg(feature = "testing")]
fn reverse_granule(cd: &SiftPreaggCubeDesc, cells: &mut [u8], n: usize) {
    let csize = cd.cell_size() as usize;
    let nd = usize::from(cd.ndims);
    for c in 0..n {
        // SAFETY: cell header inside `cells`.
        let gh = unsafe {
            &mut *cells
                .as_mut_ptr()
                .add(c * csize)
                .cast::<SiftPreaggGroupHdr>()
        };
        let mut mask = 0u16;
        for d in 0..(nd / 2) {
            gh.keys.swap(d, nd - 1 - d);
        }
        for d in 0..nd {
            mask |= ((gh.dim_null_mask >> d) & 1) << (nd - 1 - d);
        }
        gh.dim_null_mask = mask;
    }
    sort_aos_cells(cells, n, csize);
}

#[cfg(feature = "testing")]
fn reverse_cube_desc(cd: &mut SiftPreaggCubeDesc) {
    let nd = usize::from(cd.ndims);
    for d in 0..(nd / 2) {
        cd.dim_leaf.swap(d, nd - 1 - d);
        cd.dim_kind.swap(d, nd - 1 - d);
    }
}

fn compact_gran_pack(
    cd: &SiftPreaggCubeDesc,
    cells: &[u8],
    n: usize,
    out: &mut SiftPartBuf,
) -> Result<(), SiftError> {
    if n == 0 {
        return Ok(());
    }
    let r_cd = cd.to_rust();
    let csize = cd.cell_size() as usize;
    let mut parsed = Vec::with_capacity(n);
    for i in 0..n {
        let cell = PreaggCell::decode_aos(
            &r_cd,
            WireLayout::Compact,
            &cells[i * csize..(i + 1) * csize],
        )?;
        parsed.push(cell);
    }
    let mut wire = Vec::new();
    pack_granule(&r_cd, &parsed, &mut wire);
    // SAFETY: `out` is a valid `SiftPartBuf`.
    if !unsafe { part_buf_append(out, &wire) } {
        return Err(SiftError::Oom {
            msg: "out of memory".to_owned(),
            hint: String::new(),
        });
    }
    Ok(())
}

/* ---- Direct & SIFT_RS_CALL Entrypoints ---- */

/// Selects the best available compression algorithm for staging preagg granules.
///
/// # Safety
/// `b` must be valid writable `CPreaggBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_stage_granules(b: *mut CPreaggBuild) {
    // SAFETY: `b` is valid and `sift_host_colz_available` is non-throwing.
    unsafe {
        (*b).stage_alg = if sift_host_colz_available(SIFT_CC_ALG_ZSTD) {
            c_int::from(SIFT_CC_ALG_ZSTD)
        } else if sift_host_colz_available(SIFT_CC_ALG_LZ4) {
            c_int::from(SIFT_CC_ALG_LZ4)
        } else {
            c_int::from(SIFT_CC_ALG_NONE)
        };
    }
}

/// Registers derived dictionary rank maps for finish-time remapping.
///
/// # Safety
/// `b` must be valid; `rank` and `nrank` hold `n` entries (up to 2).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_rank_leaves(
    b: *mut CPreaggBuild,
    base: c_int,
    n: c_int,
    rank: *const *mut u32,
    nrank: *const u32,
) {
    // SAFETY: `b` is valid writable `CPreaggBuild`.
    let bld = unsafe { &mut *b };
    bld.rank = rank;
    bld.rank_base = base;
    let nu = (n.max(0) as usize).min(2);
    for i in 0..nu {
        // SAFETY: `i < n` within `nrank`.
        bld.rank_n[i] = unsafe { *nrank.add(i) };
    }
    let nc = bld.plan.ncubes.max(0) as usize;
    for k in 0..nc {
        let cd = &mut bld.plan.cube[k];
        for d in 0..usize::from(cd.ndims) {
            let idx = i32::from(cd.dim_leaf[d]) - base;
            if idx >= 0 && idx < n {
                bld.rank_dim[k][d] = idx as i8;
                cd.dim_leaf[d] = SIFT_DERIVED_LEAF_BASE + (idx as u16);
            } else {
                bld.rank_dim[k][d] = -1;
            }
        }
    }
}

/// Checks whether the build plus `extra` bytes in cube `grown` fits PAG2 limits.
///
/// # Safety
/// `b` and `dist` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_build_fits(
    b: *const CPreaggBuild,
    ng: u32,
    dist: *const SiftPartBuf,
    grown: c_int,
    extra: u64,
    ncells: u64,
) -> bool {
    // SAFETY: `b` and `dist` are valid per caller contract.
    let (bld, d) = unsafe { (&*b, &*dist) };
    let nc = bld.plan.ncubes.max(0) as usize;
    let mut bytes = [0u64; SIFT_PREAGG_MAX_CUBES];
    for (k, slot) in bytes.iter_mut().enumerate().take(nc) {
        *slot = build_cube_bytes(bld, k) + if k as c_int == grown { extra } else { 0 };
    }
    // SAFETY: pure Rust helper in `f2c_preagg_derived_ffi::preagg_v2_join`.
    unsafe {
        sift_preagg_v2_bytes_fit(
            bld.plan.ncubes,
            bld.plan.cube.as_ptr(),
            ng,
            bytes.as_ptr(),
            d.len,
            ncells,
        )
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_build_stage_run`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_build_stage_run(
    alg: c_int,
    staged: *mut SiftPartBuf,
    _scratch: *mut SiftPartBuf,
    cells: *const c_char,
    bytes: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `cells` holds `bytes` readable bytes; `staged` is writable.
        let (src, stg) = unsafe {
            (
                slice::from_raw_parts(cells.cast::<u8>(), bytes as usize),
                &mut *staged,
            )
        };
        stage_run_impl(alg, stg, src)
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_build_seal`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_build_seal(
    b: *mut CPreaggBuild,
    ng: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` is valid writable `CPreaggBuild`.
        build_seal_impl(unsafe { &mut *b }, ng)
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_build_granule_cells`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_build_granule_cells(
    b: *const CPreaggBuild,
    k: c_int,
    g: u32,
    scratch: *mut SiftPartBuf,
    out_ptr: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` and `scratch` are valid.
        let p = build_granule_cells_impl(unsafe { &*b }, k as usize, g, unsafe { &mut *scratch })?;
        // SAFETY: `out_ptr` is writable.
        unsafe { out_ptr.write(p.cast::<c_char>()) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_v2_finish_ng`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_v2_finish_ng(
    b: *mut CPreaggBuild,
    ng: u32,
    len_out: *mut u64,
    out_sec: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` is valid writable `CPreaggBuild`; `sift_preagg_v2_grow` is in Rust too.
        unsafe { sift_preagg_v2_grow(b, ng) };
        // SAFETY: `b` is valid.
        let bld = unsafe { &mut *b };
        let nc = bld.plan.ncubes.max(0) as usize;
        let mut cube = [bld.plan.cube[0]; SIFT_PREAGG_MAX_CUBES];
        cube[..nc].copy_from_slice(&bld.plan.cube[..nc]);
        for (dst, &flag) in cube.iter_mut().zip(&bld.cube_flags).take(nc) {
            dst.flags |= flag;
        }
        #[cfg(feature = "testing")]
        let rev = bld.reverse_dims;
        #[cfg(not(feature = "testing"))]
        let rev = false;

        let sec = if bld.sealed == 0 && bld.rank.is_null() && !rev {
            // SAFETY: pure Rust helper in `f2c_preagg_derived_ffi::preagg_soa_pack`.
            unsafe {
                sift_preagg_v2_assemble(
                    bld.plan.ncubes,
                    cube.as_ptr(),
                    bld.plan.sketches.as_ptr().cast(),
                    ng,
                    bld.flags,
                    bld.first.as_ptr().cast(),
                    bld.cells.as_ptr(),
                    &bld.dist,
                    len_out,
                )
            }
        } else {
            let mut packed = [SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            }; SIFT_PREAGG_MAX_CUBES];
            let mut wdir: [*mut u32; SIFT_PREAGG_MAX_CUBES] =
                [ptr::null_mut(); SIFT_PREAGG_MAX_CUBES];
            let nulls_n = nc * (ng as usize);
            let nulls = pg_alloc_cur(nulls_n * size_of::<SiftPreaggGranNulls>(), true)?
                .cast::<SiftPreaggGranNulls>();
            // SAFETY: pure Rust helper.
            let use_soa =
                unsafe { sift_preagg_soa_should_use(bld.plan.ncubes, ng, bld.first.as_ptr()) };
            let mut scratch = SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            for k in 0..nc {
                #[cfg(feature = "testing")]
                if rev {
                    reverse_cube_desc(&mut cube[k]);
                }
                let wd = pg_alloc_cur(((ng as usize) + 1) * size_of::<u32>(), false)?.cast::<u32>();
                wdir[k] = wd;
                // SAFETY: `wd` holds `ng + 1` writable entries.
                unsafe { wd.write(0) };
                let csize = cube[k].cell_size() as usize;
                for g in 0..ng {
                    // SAFETY: `g + 1 <= ng` within `bld.first[k]`.
                    let n = unsafe {
                        *bld.first[k].add((g + 1) as usize) - *bld.first[k].add(g as usize)
                    };
                    if n > 0 {
                        let cells_ptr = build_granule_cells_impl(bld, k, g, &mut scratch)?;
                        // SAFETY: `cells_ptr` holds `n * csize` bytes.
                        let cells_s =
                            unsafe { slice::from_raw_parts_mut(cells_ptr, (n as usize) * csize) };
                        if !bld.rank.is_null() {
                            rank_granule(bld, k, cells_s, n as usize);
                        }
                        #[cfg(feature = "testing")]
                        if rev {
                            reverse_granule(&cube[k], cells_s, n as usize);
                        }
                        // SAFETY: `k * ng + g < nulls_n`.
                        let gn_ptr = unsafe { nulls.add(k * (ng as usize) + (g as usize)) };
                        // SAFETY: pure Rust helper.
                        unsafe {
                            sift_preagg_cube_nulls(&cube[k], cells_ptr.cast(), n, gn_ptr);
                        }
                        if use_soa {
                            // SAFETY: pure Rust helper.
                            unsafe {
                                sift_preagg_soa_gran_pack(
                                    &cube[k],
                                    cells_ptr.cast(),
                                    n,
                                    &mut packed[k],
                                );
                            }
                        } else {
                            compact_gran_pack(&cube[k], cells_s, n as usize, &mut packed[k])?;
                        }
                    }
                    // SAFETY: `g + 1 <= ng` within `wd`.
                    unsafe { wd.add((g + 1) as usize).write(packed[k].len as u32) };
                }
            }
            // SAFETY: frees `scratch`.
            unsafe { part_buf_free(&mut scratch) };
            // SAFETY: pure Rust helper; takes ownership and frees `packed`, `wdir`, `nulls`.
            unsafe {
                sift_preagg_v2_assemble_packed(
                    bld.plan.ncubes,
                    cube.as_ptr(),
                    bld.plan.sketches.as_ptr().cast(),
                    ng,
                    bld.flags,
                    use_soa,
                    wdir.as_ptr().cast(),
                    packed.as_mut_ptr(),
                    nulls,
                    &bld.dist,
                    len_out,
                )
            }
        };

        for k in 0..nc {
            if bld.cells[k].cap > (1u64 << 20) {
                // SAFETY: frees large cell buffer.
                unsafe { part_buf_free(&mut bld.cells[k]) };
            }
            // SAFETY: frees staged buffer.
            unsafe { part_buf_free(&mut bld.staged[k]) };
            if !bld.first[k].is_null()
                && ((bld.ng as usize) + 1) * size_of::<u32>() > (1usize << 20)
            {
                // SAFETY: frees large granule directory.
                unsafe { sift_host_free(bld.first[k].cast()) };
            }
        }
        if bld.dist.cap > (1u64 << 20) {
            // SAFETY: frees large dist buffer.
            unsafe { part_buf_free(&mut bld.dist) };
        }
        // SAFETY: deletes granule scratch MemoryContext.
        unsafe { sift_r3_memctx_delete(bld.gcx) };
        let _ = Ordering::Equal;
        // SAFETY: `out_sec` is writable.
        unsafe { out_sec.write(sec) };
        Ok(())
    })
}
