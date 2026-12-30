use crate::c::{
    sift_host_colz_available, sift_host_colz_bound, sift_host_free, sift_host_lz4_compress,
    sift_host_lz4_decompress, sift_host_zstd_compress, sift_host_zstd_decompress,
};
use crate::f2::storage::abi::SIFT_DERIVED_LEAF_BASE;
use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::common::{part_buf_append, part_buf_free};
use crate::f2::storage::common::{pg_alloc_cur, pg_alloc_in};
use crate::f2::storage::preagg::types::{SiftPreaggCubeDesc, SiftPreaggGroupHdr};
use crate::host::{
    SiftPreaggGranNulls, sift_preagg_cube_nulls, sift_preagg_soa_gran_pack,
    sift_preagg_soa_should_use, sift_preagg_v2_assemble, sift_preagg_v2_assemble_packed,
};
use crate::host::{SiftPreaggPlan, sift_preagg_v2_bytes_fit};
use crate::host::{sift_r3_memctx_delete, sift_r3_memctx_switch};
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD};
use sift_f2_preagg::compact::pack_granule;
use sift_f2_preagg::merge_plan::{choose_stage_alg, should_seal_unsealed};
use sift_f2_preagg::wire::{PreaggCell, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, WireLayout};
use sift_host::SiftError;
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
    pub cx: *mut sift_abi::HostMemCtx,
    pub gcx: *mut sift_abi::HostMemCtx,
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
use crate::host::sift_preagg_v2_grow;
#[inline]
pub fn build_cube_bytes(b: &CPreaggBuild, k: usize) -> u64 {
    u64::from(b.ncells[k]) * b.plan.cube[k].cell_size() as u64
}
#[inline]
fn tail_cells(b: &CPreaggBuild, k: usize, i: u32) -> *mut u8 {
    unsafe {
        let base_cell = *b.first[k].add(b.sealed as usize);
        let off = u64::from(i - base_cell) * b.plan.cube[k].cell_size() as u64;
        b.cells[k].data.add(off as usize)
    }
}
fn colz_compress_run(alg: c_int, src: &[u8]) -> Result<Vec<u8>, SiftError> {
    unsafe {
        let bound = sift_host_colz_bound(alg as u8, src.len());
        let mut dst = vec![0u8; bound.max(1)];
        let mut out_len = 0usize;
        let mut eb = SiftErrBuf::default();
        let st = if alg == c_int::from(SIFT_CC_ALG_ZSTD) {
            sift_host_zstd_compress(
                src.as_ptr(),
                src.len(),
                1,
                dst.as_mut_ptr(),
                dst.len(),
                &mut out_len,
                &mut eb,
            )
        } else {
            sift_host_lz4_compress(
                src.as_ptr(),
                src.len(),
                dst.as_mut_ptr(),
                dst.len(),
                &mut out_len,
                &mut eb,
            )
        };
        sift_pg_base::pg::error::check_status(st, &eb)?;
        dst.truncate(out_len);
        Ok(dst)
    }
}
fn colz_decompress_into(alg: c_int, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let st = if alg == c_int::from(SIFT_CC_ALG_ZSTD) {
            sift_host_zstd_decompress(
                src.as_ptr(),
                src.len(),
                dst.as_mut_ptr(),
                dst.len(),
                &mut eb,
            )
        } else {
            sift_host_lz4_decompress(
                src.as_ptr(),
                src.len(),
                dst.as_mut_ptr(),
                dst.len(),
                &mut eb,
            )
        };
        sift_pg_base::pg::error::check_status(st, &eb)?;
        Ok(())
    }
}
fn part_buf_reserve_cur(buf: &mut SiftPartBuf, need: u64) -> Result<(), SiftError> {
    unsafe {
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
                sift_pg_base::guard::copy_opt(buf.data, raw, buf.len as usize);
            }
            sift_host_free(buf.data);
        }
        buf.data = raw;
        buf.cap = ncap;
        Ok(())
    }
}
pub(crate) fn stage_run_impl(
    alg: c_int,
    staged: &mut SiftPartBuf,
    cells: &[u8],
) -> Result<(), SiftError> {
    let comp = colz_compress_run(alg, cells)?;
    if !unsafe { part_buf_append(staged, &comp) } {
        return Err(SiftError::oom("out of memory", String::new()));
    }
    Ok(())
}
pub(crate) fn build_seal_impl(b: &mut CPreaggBuild, ng: u32) -> Result<(), SiftError> {
    unsafe {
        if b.stage_alg == c_int::from(SIFT_CC_ALG_NONE) || ng <= b.sealed {
            return Ok(());
        }
        let nc = b.plan.ncubes.max(0) as usize;
        let mut unsealed_bytes = 0u64;
        for k in 0..nc {
            let csize = b.plan.cube[k].cell_size() as u64;
            let f0 = *b.first[k].add(b.sealed as usize);
            let f1 = *b.first[k].add(ng as usize);
            unsealed_bytes = unsealed_bytes.saturating_add(u64::from(f1 - f0) * csize);
        }
        let budget_cap = if b.budget.is_null() {
            0
        } else {
            (*b.budget).cap
        };
        if !should_seal_unsealed(b.stage_alg as u8, ng, b.sealed, unsealed_bytes, budget_cap) {
            return Ok(());
        }
        let old = sift_r3_memctx_switch(b.cx);
        let res = (|| -> Result<(), SiftError> {
            for k in 0..nc {
                let csize = b.plan.cube[k].cell_size() as u64;
                if b.staged_at[k].is_null() {
                    let n = (b.ng as usize) + 1;
                    b.staged_at[k] = pg_alloc_in(b.cx, n * size_of::<u64>(), true)?.cast::<u64>();
                }
                for g in b.sealed..ng {
                    let (f0, f1) = (
                        *b.first[k].add(g as usize),
                        *b.first[k].add((g + 1) as usize),
                    );
                    let bytes = u64::from(f1 - f0) * csize;
                    if bytes > 0 {
                        let slice_b =
                            sift_pg_base::guard::opt_slice(tail_cells(b, k, f0), bytes as usize);
                        stage_run_impl(b.stage_alg, &mut b.staged[k], slice_b)?;
                    }
                    b.staged_at[k].add((g + 1) as usize).write(b.staged[k].len);
                }
                let sealed_base = *b.first[k].add(b.sealed as usize);
                let sealed_end = *b.first[k].add(ng as usize);
                let sealed_bytes = u64::from(sealed_end - sealed_base) * csize;
                let rem = b.cells[k].len.saturating_sub(sealed_bytes) as usize;
                if rem > 0 {
                    ptr::copy(
                        b.cells[k].data.add(sealed_bytes as usize),
                        b.cells[k].data,
                        rem,
                    );
                    b.cells[k].len = rem as u64;
                } else if b.cells[k].cap > (1u64 << 20) {
                    part_buf_free(&mut b.cells[k]);
                } else {
                    b.cells[k].len = 0;
                }
            }
            b.sealed = ng;
            Ok(())
        })();
        let _ = sift_r3_memctx_switch(old);
        res
    }
}
pub(crate) fn build_granule_cells_impl(
    b: &CPreaggBuild,
    k: usize,
    g: u32,
    scratch: &mut SiftPartBuf,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let (f0, f1) = (
            *b.first[k].add(g as usize),
            *b.first[k].add((g + 1) as usize),
        );
        let bytes = u64::from(f1 - f0) * b.plan.cube[k].cell_size() as u64;
        if g >= b.sealed {
            return Ok(tail_cells(b, k, f0));
        }
        scratch.len = 0;
        part_buf_reserve_cur(scratch, bytes)?;
        let (a0, a1) = (
            *b.staged_at[k].add(g as usize),
            *b.staged_at[k].add((g + 1) as usize),
        );
        let comp =
            sift_pg_base::guard::opt_slice(b.staged[k].data.add(a0 as usize), (a1 - a0) as usize);
        let dst = sift_pg_base::guard::opt_slice_mut(scratch.data, bytes as usize);
        colz_decompress_into(b.stage_alg, comp, dst)?;
        scratch.len = bytes;
        Ok(scratch.data)
    }
}
fn sort_aos_cells(cells: &mut [u8], n: usize, csize: usize) {
    crate::f2::storage::lookup::raw_map::sort_cells_vec(cells, n, csize);
}
fn rank_granule(b: &CPreaggBuild, k: usize, cells: &mut [u8], n: usize) {
    unsafe {
        let cd = &b.plan.cube[k];
        let csize = cd.cell_size();
        for c in 0..n {
            let gh = &mut *cells
                .as_mut_ptr()
                .add(c * csize)
                .cast::<SiftPreaggGroupHdr>();
            for d in 0..usize::from(cd.ndims) {
                let ri = b.rank_dim[k][d];
                if ri < 0 || (gh.dim_null_mask & (1u16 << d)) != 0 {
                    continue;
                }
                let riu = ri as usize;
                let code = gh.keys[d] as usize;
                let mapped = *(*b.rank.add(riu)).add(code);
                gh.keys[d] = i64::from(mapped);
            }
        }
        sort_aos_cells(cells, n, csize);
    }
}
#[cfg(feature = "testing")]
fn reverse_granule(cd: &SiftPreaggCubeDesc, cells: &mut [u8], n: usize) {
    let csize = cd.cell_size();
    let nd = usize::from(cd.ndims);
    for c in 0..n {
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
    parsed: &mut Vec<PreaggCell>,
    wire: &mut Vec<u8>,
    out: &mut SiftPartBuf,
) -> Result<(), SiftError> {
    if n == 0 {
        return Ok(());
    }
    let csize = cd.cell_size();
    parsed.clear();
    if parsed.capacity() < n {
        parsed.reserve(n - parsed.capacity());
    }
    for i in 0..n {
        let cell =
            PreaggCell::decode_aos(cd, WireLayout::Compact, &cells[i * csize..(i + 1) * csize])?;
        parsed.push(cell);
    }
    wire.clear();
    pack_granule(cd, parsed, wire);
    if !unsafe { part_buf_append(out, wire) } {
        return Err(SiftError::oom("out of memory", String::new()));
    }
    Ok(())
}
/* ---- Direct & SIFT_RS_CALL Entrypoints ---- */
pub unsafe fn sift_preagg_v2_stage_granules(b: *mut CPreaggBuild) {
    unsafe {
        (*b).stage_alg = c_int::from(choose_stage_alg(
            sift_host_colz_available(SIFT_CC_ALG_LZ4),
            sift_host_colz_available(SIFT_CC_ALG_ZSTD),
        ));
    }
}
pub(crate) unsafe fn sift_preagg_v2_rank_leaves(
    bld: &mut CPreaggBuild,
    base: c_int,
    n: c_int,
    rank: *const *mut u32,
    nrank: *const u32,
) {
    unsafe {
        bld.rank = rank;
        bld.rank_base = base;
        let nu = (n.max(0) as usize).min(2);
        for i in 0..nu {
            bld.rank_n[i] = *nrank.add(i);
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
}
pub unsafe fn sift_preagg_build_fits(
    b: &CPreaggBuild,
    ng: u32,
    dist: *const SiftPartBuf,
    grown: c_int,
    extra: u64,
    ncells: u64,
) -> bool {
    unsafe {
        let (bld, d) = (b, &*dist);
        let nc = bld.plan.ncubes.max(0) as usize;
        let mut bytes = [0u64; SIFT_PREAGG_MAX_CUBES];
        for (k, slot) in bytes.iter_mut().enumerate().take(nc) {
            *slot = build_cube_bytes(bld, k) + if k as i32 == grown { extra } else { 0 };
        }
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
pub unsafe fn sift_rs_preagg_v2_finish_ng(
    b: *mut CPreaggBuild,
    ng: u32,
    len_out: *mut u64,
    out_sec: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_preagg_v2_grow(b, ng);
        let bld = &mut *b;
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
            sift_preagg_v2_assemble(
                bld.plan.ncubes,
                cube.as_ptr(),
                bld.plan.sketches.as_ptr(),
                ng,
                bld.flags,
                bld.first.as_ptr(),
                bld.cells.as_ptr(),
                &bld.dist,
                len_out,
            )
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
            let use_soa = sift_preagg_soa_should_use(bld.plan.ncubes, ng, bld.first.as_ptr());
            let mut scratch = SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let mut parsed_scratch: Vec<PreaggCell> = Vec::new();
            let mut wire_scratch: Vec<u8> = Vec::new();
            for k in 0..nc {
                #[cfg(feature = "testing")]
                if rev {
                    reverse_cube_desc(&mut cube[k]);
                }
                let wd = pg_alloc_cur(((ng as usize) + 1) * size_of::<u32>(), false)?.cast::<u32>();
                wdir[k] = wd;
                wd.write(0);
                let csize = cube[k].cell_size();
                for g in 0..ng {
                    let n = *bld.first[k].add((g + 1) as usize) - *bld.first[k].add(g as usize);
                    if n > 0 {
                        let cells_ptr = build_granule_cells_impl(bld, k, g, &mut scratch)?;
                        let cells_s =
                            sift_pg_base::guard::opt_slice_mut(cells_ptr, (n as usize) * csize);
                        if !bld.rank.is_null() {
                            rank_granule(bld, k, cells_s, n as usize);
                        }
                        #[cfg(feature = "testing")]
                        if rev {
                            reverse_granule(&cube[k], cells_s, n as usize);
                        }
                        let gn_ptr = nulls.add(k * (ng as usize) + (g as usize));
                        sift_preagg_cube_nulls(&cube[k], cells_ptr.cast(), n, gn_ptr);
                        if use_soa {
                            sift_preagg_soa_gran_pack(
                                &cube[k],
                                cells_ptr.cast(),
                                n,
                                &mut packed[k],
                            );
                        } else {
                            compact_gran_pack(
                                &cube[k],
                                cells_s,
                                n as usize,
                                &mut parsed_scratch,
                                &mut wire_scratch,
                                &mut packed[k],
                            )?;
                        }
                    }
                    wd.add((g + 1) as usize).write(packed[k].len as u32);
                }
            }
            part_buf_free(&mut scratch);
            sift_preagg_v2_assemble_packed(
                bld.plan.ncubes,
                cube.as_ptr(),
                bld.plan.sketches.as_ptr(),
                ng,
                bld.flags,
                use_soa,
                wdir.as_ptr(),
                packed.as_mut_ptr(),
                nulls,
                &bld.dist,
                len_out,
            )
        };
        for k in 0..nc {
            if bld.cells[k].cap > (1u64 << 20) {
                part_buf_free(&mut bld.cells[k]);
            }
            part_buf_free(&mut bld.staged[k]);
            if !bld.first[k].is_null()
                && ((bld.ng as usize) + 1) * size_of::<u32>() > (1usize << 20)
            {
                sift_host_free(bld.first[k]);
            }
        }
        if bld.dist.cap > (1u64 << 20) {
            part_buf_free(&mut bld.dist);
        }
        sift_r3_memctx_delete(bld.gcx);
        let _ = Ordering::Equal;
        out_sec.write(sec);
        Ok(())
    }
}
