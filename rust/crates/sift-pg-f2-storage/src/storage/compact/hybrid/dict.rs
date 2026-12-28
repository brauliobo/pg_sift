use crate::f2::storage::abi::base::{
    CDictEnc, CPartBuf, SIFT_CELL_INT, SIFT_CELL_STR, pg_alloc, sift_f2d_part_buf_append_try,
};
use crate::f2::storage::abi::consts::SIFT_PAG_ENUM_SLOTS;
use crate::f2::storage::abi::structs::{CSiftHybridOutGran, CSiftPartSpec, CSiftRowBuf};
use crate::f2::storage::common::{corrupt_err, invalid_err, oom_err};
use crate::f2::storage::compact::dict::CPartDict;
use crate::f2::storage::compact::hybrid::emit::CSiftHybridIn;
use crate::f2::storage::compact::runner::hybrid::dict_api::hyb_adopt_codecs_try;
use crate::f2::storage::compact::runner::hybrid::point_api::{
    HybPointColCollectTryArgs, HybPointColPutTryArgs, hyb_point_col_collect_try,
    hyb_point_col_put_try,
};
use crate::f2::storage::compact::xform::ops::pg_dup_slice;
use crate::f2::storage::part::point_dir::{CPointCol, CPointDir};
use crate::f2::storage::preagg::types::SiftPreaggCubeDesc;
use crate::guard::opt_slice;
use crate::host::SiftPreaggSketchSpec;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_compact::hybrid_codecs::{UnionDictOutcome, build_union_str_dict};
use sift_f2_compact::hybrid_emit::{ExcRaw, point_leaf_has_exception};
use sift_f2_compact::hybrid_ops::{assemble_point_dir_wire, cubes_read_str_codes};
use sift_f2_part::point_dir::{
    SIFT_POINT_MAX_COLS, SIFT_POINT_MAX_COMP, SIFT_POINT_MIN_ROWS, SIFT_POINT_ROW_BITS,
};
use sift_f2_preagg::wire::{SIFT_PCUBE_ELEM_ENUM, SIFT_PREAGG_MAX_SKETCHES};
use sift_host::SiftError;
/// C-ABI mirror of `SiftHybEpochInfo` (`epoch.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybEpochInfo {
    pub epoch_id: i64,
    pub rb: *mut CSiftRowBuf,
    pub has_pass: bool,
    pub has_rew: bool,
    pub cross_granule: bool,
    pub _pad: [u8; 5],
}
/// C-ABI mirror of `SiftHybEpochs` (`epoch.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybEpochs {
    pub items: *mut CSiftHybEpochInfo,
    pub nbuckets: c_int,
    pub cap: c_int,
    pub ht: *mut c_int,
    pub ht_cap: c_int,
    pub _pad: c_int,
}
/// C-ABI mirror of `SiftHybridDictPlan` (`hybrid.h`, 88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridDictPlan {
    pub dicts: *mut *mut CDictEnc,
    pub codecs: *mut c_void,
    pub fsst_raw: *mut *const c_void,
    pub fsst_rawlen: *mut u32,
    pub is_zstd: *mut bool,
    pub code_map: *mut *mut u32,
    pub map_n: *mut u32,
    pub map_identity: *mut bool,
    pub col_remap_needed: *mut bool,
    pub dominant: c_int,
    pub nparts: c_int,
    pub ncols: c_int,
}
const _: () = assert!(core::mem::size_of::<CSiftHybEpochInfo>() == 24);
const _: () = assert!(core::mem::size_of::<CSiftHybEpochs>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftHybridDictPlan>() == 88);
use crate::f2::storage::build::delta_hooks::{
    sift_f2d_part_dict_load_str_try, sift_f2d_rowbuf_values,
};
use crate::f2::storage::build::pruning_hooks::sift_f2d_part_dict_max;
struct BuildColDictInnerArgs<'a0, 'a1, 'a2> {
    rel: *mut HostRel,
    cins: &'a0 [CSiftHybridIn],
    dp: *mut CSiftHybridDictPlan,
    c: c_int,
    eitems: &'a1 [CSiftHybEpochInfo],
    est_nn: u64,
    need_pass_dict: bool,
    need_codes: bool,
    php: &'a2 [bool],
}
fn build_col_dict_inner(
    BuildColDictInnerArgs {
        rel,
        cins,
        dp,
        c,
        eitems,
        est_nn,
        need_pass_dict,
        need_codes,
        php,
    }: BuildColDictInnerArgs<'_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let np = cins.len();
        let col = c as usize;
        let mut loaded_dicts: Vec<Option<CPartDict>> = Vec::with_capacity(np);
        let mut eb = SiftErrBuf::default();
        for hin in cins {
            let mut dptr = ptr::null();
            let st = sift_f2d_part_dict_load_str_try(rel, hin.part, c, &mut dptr, &mut eb);
            sift_pg_base::pg::error::check_status(st, &eb)?;
            loaded_dicts.push((!dptr.is_null()).then(|| *dptr));
        }
        let mut part_slices: Vec<Option<Vec<&[u8]>>> = Vec::with_capacity(np);
        for dopt in &loaded_dicts {
            if let Some(d) = dopt {
                let n = d.n as usize;
                let offs = opt_slice(d.off, n + 1);
                let total_b = offs.last().copied().unwrap_or(0) as usize;
                let bytes = opt_slice(d.bytes.cast::<u8>(), total_b);
                let mut v = Vec::with_capacity(n);
                for i in 0..n {
                    v.push(&bytes[offs[i] as usize..offs[i + 1] as usize]);
                }
                part_slices.push(Some(v));
            } else {
                part_slices.push(None);
            }
        }
        let mut rew_strs: Vec<&[u8]> = Vec::new();
        for ei in eitems {
            if ei.rb.is_null() {
                continue;
            }
            let nv = sift_f2d_rowbuf_values(ei.rb.cast(), c) as usize;
            if nv == 0 {
                continue;
            }
            let rb = &*ei.rb;
            let (nulls, ptrs, lens) = (
                opt_slice((*rb.isnull.add(col)).cast::<u8>(), nv),
                opt_slice(*rb.s.add(col), nv),
                opt_slice(*rb.slen.add(col), nv),
            );
            for i in 0..nv {
                if nulls[i] != 0 {
                    continue;
                }
                if lens[i] <= 1024 {
                    rew_strs.push(opt_slice(ptrs[i].cast::<u8>(), lens[i] as usize));
                } else if need_codes {
                    return Ok(false);
                }
            }
        }
        let dmax = sift_f2d_part_dict_max(est_nn.max(1).min(u64::from(u32::MAX)) as u32);
        match build_union_str_dict(
            &part_slices,
            &rew_strs,
            php,
            dmax as usize,
            need_pass_dict,
            need_codes,
        ) {
            Err(_) => Err(corrupt_err(
                "The strings of a dictionary are not in ascending order.",
            )),
            Ok(UnionDictOutcome::Reject) => Ok(false),
            Ok(UnionDictOutcome::Skip) => Ok(true),
            Ok(UnionDictOutcome::Built {
                arena: built_arena,
                offsets,
                lens,
                part_maps,
            }) => {
                let nd = offsets.len();
                let arena = pg_dup_slice(&built_arena)?;
                let ptrs_buf = pg_alloc(
                    ptr::null_mut(),
                    nd.max(1) * core::mem::size_of::<*const c_char>(),
                    false,
                )
                .cast::<*const c_char>();
                let lens_buf = pg_dup_slice(&lens)?;
                let enc_p = pg_alloc(ptr::null_mut(), core::mem::size_of::<CDictEnc>(), true)
                    .cast::<CDictEnc>();
                if ptrs_buf.is_null() || enc_p.is_null() {
                    return Err(oom_err());
                }
                for (i, &off) in offsets.iter().enumerate() {
                    *ptrs_buf.add(i) = arena.add(off as usize).cast();
                }
                (*enc_p).n = nd as u32;
                (*enc_p).p = ptrs_buf;
                (*enc_p).len = lens_buf;
                let dplan = &mut *dp;
                *dplan.dicts.add(col) = enc_p;
                let ncp = dplan.ncols as usize;
                for (p, pm) in part_maps.iter().enumerate().take(np) {
                    if let Some((cm, is_id)) = pm {
                        let idx = p * ncp + col;
                        *dplan.code_map.add(idx) = pg_dup_slice(cm)?;
                        *dplan.map_n.add(idx) = cm.len() as u32;
                        *dplan.map_identity.add(idx) = *is_id;
                        if !*is_id {
                            *dplan.col_remap_needed.add(col) = true;
                        }
                    }
                }
                Ok(true)
            }
        }
    }
}
fn preagg_cubes_need_col(
    cubes: *const SiftPreaggCubeDesc,
    sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    ncubes: usize,
    col: u16,
) -> bool {
    if ncubes == 0 || cubes.is_null() || sketches.is_null() {
        return false;
    }
    let (cs, sks) = unsafe { (opt_slice(cubes, ncubes), opt_slice(sketches, ncubes)) };
    let mut flags = Vec::with_capacity(ncubes);
    let mut enum_leaves = Vec::with_capacity(ncubes);
    let mut dims_own: Vec<Vec<(u16, u8)>> = Vec::with_capacity(ncubes);
    let mut dists_own: Vec<Vec<u16>> = Vec::with_capacity(ncubes);
    let mut sks_own: Vec<Vec<(u16, u16)>> = Vec::with_capacity(ncubes);
    for (k, cd) in cs.iter().enumerate() {
        flags.push(cd.flags);
        enum_leaves.push(cd.enum_leaf);
        let nd = usize::from(cd.ndims).min(16);
        dims_own.push((0..nd).map(|d| (cd.dim_leaf[d], cd.dim_kind[d])).collect());
        let ndist = usize::from(cd.ndistinct).min(8);
        dists_own.push(cd.dist_leaf[..ndist].to_vec());
        let nsk = usize::from(cd.nsketches).min(SIFT_PREAGG_MAX_SKETCHES);
        sks_own.push(sks[k][..nsk].iter().map(|s| (s.leaf, s.kind)).collect());
    }
    let dims_r: Vec<&[(u16, u8)]> = dims_own.iter().map(Vec::as_slice).collect();
    let dists_r: Vec<&[u16]> = dists_own.iter().map(Vec::as_slice).collect();
    let sks_r: Vec<&[(u16, u16)]> = sks_own.iter().map(Vec::as_slice).collect();
    cubes_read_str_codes(&flags, &enum_leaves, &dims_r, &dists_r, &sks_r, col)
}
pub(crate) struct SiftRsHybBuildDictPlanFullArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) in_parts: *const CSiftHybridIn,
    pub(crate) ngens: c_int,
    pub(crate) spec: *const CSiftPartSpec,
    pub(crate) dp: *mut CSiftHybridDictPlan,
    pub(crate) he: *const CSiftHybEpochs,
    pub(crate) dom_has_pass: bool,
    pub(crate) part_has_pass: *const bool,
    pub(crate) has_preagg: bool,
    pub(crate) pa_cubes: *const SiftPreaggCubeDesc,
    pub(crate) pa_sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    pub(crate) pa_ncubes: c_int,
    pub(crate) der_cubes: *const SiftPreaggCubeDesc,
    pub(crate) der_sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    pub(crate) der_ncubes: c_int,
    pub(crate) ok_out: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_hyb_build_dict_plan_full(
    SiftRsHybBuildDictPlanFullArgs {
        rel,
        in_parts,
        ngens,
        spec,
        dp,
        he,
        dom_has_pass,
        part_has_pass,
        has_preagg,
        pa_cubes,
        pa_sketches,
        pa_ncubes,
        der_cubes,
        der_sketches,
        der_ncubes,
        ok_out,
        err,
    }: SiftRsHybBuildDictPlanFullArgs<'_>,
) -> SiftStatus {
    let _f = || {
        if spec.is_null() || dp.is_null() || he.is_null() || ok_out.is_null() {
            return Err(invalid_err("null build_dict_plan_full arg"));
        }
        unsafe { *ok_out = false };
        let sp = unsafe { &*spec };
        let nc = sp.ncols.max(0) as usize;
        let np = ngens.max(0) as usize;
        let (kinds, cins, php, epochs) = unsafe {
            (
                opt_slice(sp.kinds, nc),
                opt_slice(in_parts, np),
                opt_slice(part_has_pass, np),
                &*he,
            )
        };
        let eitems = unsafe { opt_slice(epochs.items, epochs.nbuckets.max(0) as usize) };
        let nc1 = nc.max(1);
        let npnc = (np * nc).max(1);
        unsafe {
            let dplan = &mut *dp;
            dplan.dicts = pg_alloc(
                ptr::null_mut(),
                nc1 * core::mem::size_of::<*mut CDictEnc>(),
                true,
            )
            .cast();
            dplan.code_map = pg_alloc(
                ptr::null_mut(),
                npnc * core::mem::size_of::<*mut u32>(),
                true,
            )
            .cast();
            dplan.map_n = pg_alloc(ptr::null_mut(), npnc * 4, true).cast();
            dplan.map_identity = pg_alloc(ptr::null_mut(), npnc, true).cast();
            dplan.col_remap_needed = pg_alloc(ptr::null_mut(), nc1, true).cast();
            dplan.fsst_raw = pg_alloc(
                ptr::null_mut(),
                nc1 * core::mem::size_of::<*const c_void>(),
                true,
            )
            .cast();
            dplan.fsst_rawlen = pg_alloc(ptr::null_mut(), nc1 * 4, true).cast();
            dplan.is_zstd = pg_alloc(ptr::null_mut(), nc1, true).cast();
            if dplan.dicts.is_null()
                || dplan.code_map.is_null()
                || dplan.map_n.is_null()
                || dplan.map_identity.is_null()
                || dplan.col_remap_needed.is_null()
                || dplan.fsst_raw.is_null()
                || dplan.fsst_rawlen.is_null()
                || dplan.is_zstd.is_null()
            {
                return Err(oom_err());
            }
        }
        let dom = unsafe { (*dp).dominant } as usize;
        let total_rows: u64 = cins.iter().map(|h| h.d.nrows).sum();
        let any_part_has_pass = dom_has_pass || php.iter().any(|&b| b);
        let pa_nc = if has_preagg {
            pa_ncubes.max(0) as usize
        } else {
            0
        };
        let der_nc = der_ncubes.max(0) as usize;
        let mut eb = SiftErrBuf::default();
        for (c, &kind) in kinds.iter().enumerate() {
            if kind != (SIFT_CELL_STR as i32) {
                continue;
            }
            let need_codes = preagg_cubes_need_col(pa_cubes, pa_sketches, pa_nc, c as u16)
                || preagg_cubes_need_col(der_cubes, der_sketches, der_nc, c as u16);
            let mut dom_d = ptr::null();
            let st = unsafe {
                sift_f2d_part_dict_load_str_try(
                    rel,
                    cins[dom].part,
                    c as c_int,
                    &mut dom_d,
                    &mut eb,
                )
            };
            sift_pg_base::pg::error::check_status(st, &eb)?;
            if dom_d.is_null() && any_part_has_pass {
                if need_codes {
                    return Ok(());
                }
                continue;
            }
            let mut need_pass = need_codes;
            for p in 0..np {
                if need_pass {
                    break;
                }
                if !php[p] {
                    continue;
                }
                let mut pd = ptr::null();
                let st = unsafe {
                    sift_f2d_part_dict_load_str_try(rel, cins[p].part, c as c_int, &mut pd, &mut eb)
                };
                sift_pg_base::pg::error::check_status(st, &eb)?;
                if !pd.is_null() {
                    need_pass = true;
                }
            }
            if !build_col_dict_inner(BuildColDictInnerArgs {
                rel,
                cins,
                dp,
                c: c as c_int,
                eitems,
                est_nn: total_rows,
                need_pass_dict: need_pass,
                need_codes,
                php,
            })? {
                return Ok(());
            }
        }
        if has_preagg && pa_nc > 0 && !pa_cubes.is_null() {
            let pcs = unsafe { opt_slice(pa_cubes, pa_nc) };
            for cd in pcs {
                if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
                    let dict_p = unsafe { *(*dp).dicts.add(usize::from(cd.enum_leaf)) };
                    if dict_p.is_null() || unsafe { (*dict_p).n } > SIFT_PAG_ENUM_SLOTS {
                        return Ok(());
                    }
                }
            }
        }
        let dom_rows = cins[dom].d.nrows;
        if dom_rows.saturating_mul(4) >= total_rows || dom_rows >= 500_000 || any_part_has_pass {
            unsafe { hyb_adopt_codecs_try(rel, cins[dom].part, dp, nc as c_int)? };
        }
        unsafe { *ok_out = true };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub(crate) struct SiftRsHybRebuildPointDirFullArgs<'a0> {
    pub(crate) hx_opaque: *const c_void,
    pub(crate) in_parts: *const CSiftHybridIn,
    pub(crate) ngens: c_int,
    pub(crate) spec: *const CSiftPartSpec,
    pub(crate) pd: *const CPointDir,
    pub(crate) grans: *const CSiftHybridOutGran,
    pub(crate) ng: u32,
    pub(crate) nrows: u64,
    pub(crate) part_bytes: u64,
    pub(crate) rew_dicts: *mut c_void,
    pub(crate) pcx: *mut sift_abi::HostMemCtx,
    pub(crate) body: *mut c_void,
    pub(crate) body_data: *const *const u8,
    pub(crate) body_len: &'a0 c_int,
    pub(crate) out_buf: *mut CPartBuf,
    pub(crate) ok_out: *mut bool,
}
pub(crate) unsafe fn sift_rs_hyb_rebuild_point_dir_full(
    SiftRsHybRebuildPointDirFullArgs {
        hx_opaque,
        in_parts,
        ngens,
        spec,
        pd,
        grans,
        ng,
        nrows,
        part_bytes,
        rew_dicts,
        pcx,
        body,
        body_data,
        body_len,
        out_buf,
        ok_out,
    }: SiftRsHybRebuildPointDirFullArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        if spec.is_null() || pd.is_null() || out_buf.is_null() || ok_out.is_null() {
            return Err(invalid_err("null rebuild_point_dir_full arg"));
        }
        *ok_out = false;
        if nrows < SIFT_POINT_MIN_ROWS as u64
            || nrows > u64::from(u32::MAX)
            || ng == 0
            || u64::from(ng) > (1u64 << (32 - SIFT_POINT_ROW_BITS))
        {
            return Ok(());
        }
        let sp = &*spec;
        let nc = sp.ncols.max(0) as usize;
        let (kinds, pdr, cins, cgrs) = (
            opt_slice(sp.kinds, nc),
            &*pd,
            opt_slice(in_parts, ngens.max(0) as usize),
            opt_slice(grans, ng as usize),
        );
        let in_excs: Vec<&[ExcRaw]> = cins
            .iter()
            .map(|h| opt_slice(h.excs, h.nexcs.max(0) as usize))
            .collect();
        let out_excs: Vec<(bool, u16, u32, &[ExcRaw])> = cgrs
            .iter()
            .map(|og| {
                let ex = opt_slice(og.excs.cast::<ExcRaw>(), og.nexcs.max(0) as usize);
                (og.is_pass, og.src_part, og.src_g, ex)
            })
            .collect();
        let mut kept: Vec<[u8; 32]> = Vec::new();
        let mut spent = 8u64;
        let mut want = vec![false; nc.max(1)];
        let nr = nrows as usize;
        let mut raw_h = vec![0u64; nr];
        let mut raw_r = vec![0u32; nr];
        let mut eb = SiftErrBuf::default();
        let pcols = usize::from(pdr.hdr.ncols).min(SIFT_POINT_MAX_COLS);
        for k in 0..pcols {
            if kept.len() >= SIFT_POINT_MAX_COLS {
                break;
            }
            let src = &pdr.cols[k];
            let nl = usize::from(src.nleaves);
            if nl == 0 || nl > SIFT_POINT_MAX_COMP {
                continue;
            }
            let valid = (0..nl).all(|i| {
                let leaf = usize::from(src.leaves[i]);
                leaf < nc
                    && (kinds[leaf] == (SIFT_CELL_INT as i32)
                        || kinds[leaf] == (SIFT_CELL_STR as i32))
                    && !point_leaf_has_exception(&in_excs, &out_excs, leaf as u16)
            });
            if !valid {
                continue;
            }
            want.fill(false);
            for i in 0..nl {
                want[usize::from(src.leaves[i])] = true;
            }
            let mut nseen = 0u32;
            hyb_point_col_collect_try(HybPointColCollectTryArgs {
                hx_p: hx_opaque.cast(),
                grans,
                ng,
                rew_dicts_p: rew_dicts,
                pcx_p: pcx,
                src,
                want: want.as_mut_ptr(),
                raw_h: raw_h.as_mut_ptr(),
                raw_r: raw_r.as_mut_ptr(),
                nseen_out: &mut nseen,
            })?;
            if nseen > 0 && kept.len() < SIFT_POINT_MAX_COLS {
                let mut col_out = CPointCol::default();
                let mut col_kept = false;
                hyb_point_col_put_try(HybPointColPutTryArgs {
                    raw_h: raw_h.as_ptr(),
                    raw_r: raw_r.as_ptr(),
                    nseen,
                    part_bytes,
                    spent_inout: &mut spent,
                    body_p: body,
                    src,
                    col_out: &mut col_out,
                    kept_out: &mut col_kept,
                })?;
                if col_kept {
                    let mut raw_col = [0u8; 32];
                    ptr::copy_nonoverlapping(
                        ptr::from_ref(&col_out).cast::<u8>(),
                        raw_col.as_mut_ptr(),
                        32,
                    );
                    kept.push(raw_col);
                }
            }
        }
        if kept.is_empty() {
            return Ok(());
        }
        let (bd, bl) = (*body_data, (*body_len).max(0) as usize);
        let body_sl = opt_slice(bd, bl);
        let wire = assemble_point_dir_wire(&kept, body_sl);
        let st = sift_f2d_part_buf_append_try(out_buf, wire.as_ptr(), wire.len() as u64, &mut eb);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        *ok_out = true;
        Ok(())
    }
}
