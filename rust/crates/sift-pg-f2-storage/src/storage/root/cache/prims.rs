use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;
use crate::f2::storage::abi::structs::CSiftManifestRead;
use crate::f2::storage::root::cache::{CShmIndexMeta, CSiftPlanSnapshot, F2CacheEnv};
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::tail::prims::sift_f2s3_tail_mcxt_alloc_in_try;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::handles::{SiftF2ScopeLayout, SiftScopeBaseBins, SiftScopeMapMeasures};
use sift_pg_base::pg::frame::global as pg_global;
#[repr(C)]
pub(crate) struct PlanPreaggHdr {
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    ncubes: c_int,
    nphys: c_int,
    cov_loaded: u64,
    phys: *mut i16,
    cubes: *mut u8,
    cov: [f64; SIFT_PREAGG_MAX_CUBES],
}
#[derive(Copy, Clone, Debug)]
pub struct PlanPreaggView<'a> {
    pub ncubes: c_int,
    pub cubes: &'a [u8],
    pub phys: &'a [i16],
    pub cov_loaded: u64,
    pub cov: &'a [f64; SIFT_PREAGG_MAX_CUBES],
}
pub(super) unsafe fn cache_env(rel: &HostRel) -> F2CacheEnv {
    let mut c = leaf::RootCacheEnv::default();
    unsafe {
        crate::f2::storage::common::pg_rs_call(rel.as_ptr(), |eb| leaf::f2r_cache_env(rel.as_ptr(), &mut c, eb));
    }
    F2CacheEnv {
        locator: crate::f2::storage::abi::base::CRelFileLocator {
            spc_oid: c.spc_oid,
            db_oid: c.db_oid,
            rel_number: c.rel_number,
        },
        is_unique: c.is_unique,
        stress: c.stress,
        inval: c.inval,
        cid: c.cid,
        memo_cx: c.memo_cx,
        plan_id: c.plan_id,
    }
}
pub(super) use leaf::f2r_cache_init as sift_f2s3_cache_init_cx_try;
pub(super) use leaf::f2r_cache_note;
pub(super) unsafe fn sift_f2s3_cache_read_dir_try(
    rel: &HostRel,
    meta: &mut CShmIndexMeta,
    mr: &mut CSiftManifestRead,
    scopes: Option<&mut Vec<CSiftManifestScopeRef>>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        leaf::f2r_read_leaf_dir();
        let mut page = sift_f2_manifest::wire::SiftColMetaPageData::default();
        let mut sc_ptr = ptr::null_mut();
        let mut ns: c_int = 0;
        let want_scopes = scopes.is_some();
        let r = crate::f2::manifest::mf::rt_read::read_range_guarded(
            rel,
            ptr::null(),
            ptr::null(),
            false,
            &mut page,
            if want_scopes { &mut sc_ptr } else { ptr::null_mut() },
            if want_scopes { &mut ns } else { ptr::null_mut() },
        )?;
        *mr = r;
        *meta = crate::f2::storage::root::rel::meta_api::sift_col_meta_shm(rel.as_ptr(), &page);
        if let Some(scopes) = scopes {
            scopes.extend_from_slice(sift_pg_base::guard::opt_slice(sc_ptr.cast(), ns as usize));
            sift_pg_base::guard::free_opt(sc_ptr);
        }
        Ok(())
    }
}
pub(crate) fn cache_meta_shm(rel: &HostRel) -> Result<CShmIndexMeta, sift_host::SiftError> {
    unsafe {
        let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
        Ok(crate::f2::storage::root::rel::meta_api::sift_col_meta_shm(rel.as_ptr(), &m))
    }
}
pub(super) use leaf::f2r_scope_map_size;
pub(super) unsafe fn cache_scope_map_key(m: &[u8]) -> leaf::RootScopeMapKey {
    let mut c = leaf::RootScopeMapKey::default();
    unsafe { leaf::f2r_scope_map_key(m.as_ptr().cast(), &mut c) };
    c
}

pub(super) unsafe fn sift_f2s3_cache_scope_map_read(
    m: &[u8],
    ord: c_int,
    meta_gen: u64,
    schema_hash: &mut u32,
    out: &mut SiftScopeMapMeasures,
    dims_out: &mut SiftF2ScopeLayout,
    has_bb: Option<&mut bool>,
    bb_out: Option<&mut SiftScopeBaseBins>,
) -> bool {
    unsafe {
        let mut c = leaf::RootReadScopeMap::default();
        let bb_ptr = bb_out.map_or(ptr::null_mut(), |b| ptr::from_mut(b).cast());
        pg_global::call(|eb| {
            leaf::f2r_read_scope_map(
                m.as_ptr().cast(),
                ord,
                meta_gen,
                ptr::from_mut(out).cast(),
                ptr::from_mut(dims_out).cast(),
                bb_ptr,
                &mut c,
                eb,
            )
        });
        if c.found {
            *schema_hash = c.schema_hash;
            if let Some(hb) = has_bb {
                *hb = c.has_bins;
            }
        }
        c.found
    }
}

pub(super) unsafe fn sift_f2s3_cache_scope_map_write(
    dst: &mut [u8],
    ord: c_int,
    meta_gen: u64,
    schema_hash: u32,
    maps: Option<&SiftScopeMapMeasures>,
    dims: Option<&SiftF2ScopeLayout>,
    has_bb: bool,
    bb: Option<&SiftScopeBaseBins>,
) {
    unsafe {
        leaf::f2r_write_scope_map(
            dst.as_mut_ptr().cast(),
            ord,
            meta_gen,
            schema_hash,
            maps.map_or(ptr::null(), |p| ptr::from_ref(p).cast()),
            dims.map_or(ptr::null(), |p| ptr::from_ref(p).cast()),
            has_bb,
            bb.map_or(ptr::null(), |p| ptr::from_ref(p).cast()),
        )
    };
}

pub(super) unsafe fn sift_f2s3_cache_preagg_get<'a>(
    pa: Option<&'a PlanPreaggHdr>,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    nphys: c_int,
) -> Option<PlanPreaggView<'a>> {
    let p = pa?;
    if p.part_gen != part_gen
        || p.header_blk != header_blk
        || p.schema_hash != schema_hash
        || (!p.phys.is_null() && p.nphys != nphys)
    {
        return None;
    }
    let cube_sz = unsafe { leaf::f2r_cube_size() };
    let nc = usize::try_from(p.ncubes).unwrap_or(0);
    let np = if p.phys.is_null() { 0 } else { usize::try_from(p.nphys).unwrap_or(0) };
    Some(PlanPreaggView {
        ncubes: p.ncubes,
        cubes: unsafe { crate::guard::opt_slice(p.cubes, nc * cube_sz) },
        phys: unsafe { crate::guard::opt_slice(p.phys, np) },
        cov_loaded: p.cov_loaded,
        cov: &p.cov,
    })
}

pub(super) unsafe fn sift_f2s3_cache_preagg_put_try(
    sr: &mut CSiftPlanSnapshot,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    ncubes: c_int,
    cubes: &[u8],
    phys: &[i16],
    cov_loaded: u64,
    cov: Option<&[f64; SIFT_PREAGG_MAX_CUBES]>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cube_sz = leaf::f2r_cube_size();
        let old = sr.preagg.cast::<PlanPreaggHdr>();
        let nc = ncubes.clamp(0, SIFT_PREAGG_MAX_CUBES as c_int);
        let total = size_of::<PlanPreaggHdr>() + (nc as usize) * cube_sz;
        let raw = sift_f2s3_tail_mcxt_alloc_in_try(sr.cx.cast::<sift_abi::HostMemCtx>().as_ref(), total, true)?;
        let pa = &mut *raw.cast::<PlanPreaggHdr>();
        pa.part_gen = part_gen;
        pa.header_blk = header_blk;
        pa.schema_hash = schema_hash;
        pa.ncubes = nc;
        pa.cov_loaded = cov_loaded;
        let copy_bytes = (nc.max(0) as usize) * cube_sz;
        if copy_bytes > 0 && cubes.len() >= copy_bytes {
            let dst = raw.cast::<u8>().add(size_of::<PlanPreaggHdr>());
            sift_pg_base::guard::copy_opt(cubes.as_ptr(), dst, copy_bytes);
            pa.cubes = dst;
        }
        if let Some(c) = cov {
            pa.cov = *c;
        }
        if !phys.is_empty() {
            let prow = sift_f2s3_tail_mcxt_alloc_in_try(
                sr.cx.cast::<sift_abi::HostMemCtx>().as_ref(),
                size_of_val(phys),
                false,
            )
            .inspect_err(|_| pg_free(raw))?;
            sift_pg_base::guard::copy_opt(phys.as_ptr(), prow.cast::<i16>(), phys.len());
            pa.nphys = phys.len() as c_int;
            pa.phys = prow.cast();
        }
        sr.preagg = raw;
        if let Some(old_ref) = old.as_mut() {
            sift_f2s3_cache_preagg_free(old_ref);
        }
        Ok(())
    }
}
pub(super) fn sift_f2s3_cache_preagg_set_cov(
    pa: Option<&mut PlanPreaggHdr>,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    cube: c_int,
    cov: f64,
) {
    let Some(p) = pa else {
        return;
    };
    if p.part_gen == part_gen
        && p.header_blk == header_blk
        && p.schema_hash == schema_hash
        && cube >= 0
        && cube < p.ncubes
    {
        p.cov[cube as usize] = cov;
        p.cov_loaded |= 1u64 << (cube as u32);
    }
}
pub(super) unsafe fn sift_f2s3_cache_preagg_free(p: &mut PlanPreaggHdr) {
    unsafe {
        if !p.phys.is_null() {
            pg_free(p.phys);
        }
        pg_free(ptr::from_mut(p));
    }
}
