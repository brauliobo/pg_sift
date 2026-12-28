use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;
use crate::f2::storage::abi::structs::CSiftManifestRead;
use crate::f2::storage::root::cache::{CShmIndexMeta, CSiftPlanSnapshot, F2CacheEnv};
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::tail::prims::sift_f2s3_tail_mcxt_alloc_in_try;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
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
pub(super) unsafe fn sift_f2s3_cache_env(rel: *mut HostRel, out: &mut F2CacheEnv) {
    let mut c = leaf::RootCacheEnv::default();
    unsafe {
        crate::f2::storage::common::pg_rs_call(rel, |eb| leaf::f2r_cache_env(rel, &mut c, eb));
        *out = F2CacheEnv {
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
        };
    }
}
pub(super) use leaf::f2r_cache_init as sift_f2s3_cache_init_cx_try;
pub(super) fn sift_f2s3_cache_counted_note(hit: bool) -> bool {
    unsafe { leaf::f2r_cache_note(hit) }
}
pub(super) unsafe fn sift_f2s3_cache_read_dir_try(
    rel: *mut HostRel,
    meta: &mut CShmIndexMeta,
    mr: *mut CSiftManifestRead,
    scopes: *mut *mut CSiftManifestScopeRef,
    nscopes: *mut c_int,
    keep_struct: bool,
    sread: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if keep_struct {
            crate::f2::manifest::mf::rt_read::struct_read_push_inner(
                rel,
                &mut *sread.cast(),
                false,
            )?;
        }
        leaf::f2r_read_leaf_dir();
        let mut page = sift_f2_manifest::wire::SiftColMetaPageData::default();
        let mut sc_ptr = ptr::null_mut();
        let mut ns: c_int = 0;
        let want_scopes = !scopes.is_null();
        let r = crate::f2::manifest::mf::rt_read::read_range_guarded(
            rel,
            ptr::null(),
            ptr::null(),
            false,
            &mut page,
            if want_scopes {
                &mut sc_ptr
            } else {
                ptr::null_mut()
            },
            if want_scopes {
                &mut ns
            } else {
                ptr::null_mut()
            },
        )?;
        ptr::copy_nonoverlapping((&raw const r), mr, 1);
        *meta = crate::f2::storage::root::rel::meta_api::sift_col_meta_shm(rel, &page);
        if want_scopes {
            *scopes = sc_ptr.cast();
            sift_pg_base::guard::write_opt(nscopes, ns);
        }
        Ok(())
    }
}
pub(super) unsafe fn sift_f2s3_cache_struct_end(sread: *mut c_void) {
    unsafe { crate::f2::manifest::mf::rt_read::struct_read_end_inner(&*sread.cast()) };
}
pub(super) unsafe fn sift_f2s3_cache_meta_shm_try(
    rel: *mut HostRel,
    out: *mut CShmIndexMeta,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
        *out = crate::f2::storage::root::rel::meta_api::sift_col_meta_shm(rel, &m);
        Ok(())
    }
}
pub(super) fn sift_f2s3_cache_scope_map_sizeof() -> usize {
    unsafe { leaf::f2r_scope_map_size() }
}
pub(super) unsafe fn sift_f2s3_cache_scope_map_key(
    m: *const c_void,
    loaded: &mut bool,
    ord: &mut u16,
    meta_gen: &mut u64,
) {
    let mut c = leaf::RootScopeMapKey::default();
    unsafe {
        leaf::f2r_scope_map_key(m, &mut c);
        *loaded = c.loaded;
        *ord = c.ord;
        *meta_gen = c.meta_gen;
    }
}
pub(super) struct SiftF2s3CacheScopeMapReadArgs {
    pub(super) m: *const c_void,
    pub(super) ord: c_int,
    pub(super) meta_gen: u64,
    pub(super) schema_hash: *mut u32,
    pub(super) out: *mut c_void,
    pub(super) dims_out: *mut c_void,
    pub(super) has_bb: *mut bool,
    pub(super) bb_out: *mut c_void,
}
pub(super) unsafe fn sift_f2s3_cache_scope_map_read(
    SiftF2s3CacheScopeMapReadArgs {
        m,
        ord,
        meta_gen,
        schema_hash,
        out,
        dims_out,
        has_bb,
        bb_out,
    }: SiftF2s3CacheScopeMapReadArgs,
) -> bool {
    unsafe {
        let mut c = leaf::RootReadScopeMap::default();
        pg_global::call(|eb| {
            leaf::f2r_read_scope_map(m, ord, meta_gen, out, dims_out, bb_out, &mut c, eb)
        });
        if c.found {
            *schema_hash = c.schema_hash;
            sift_pg_base::guard::write_opt(has_bb, c.has_bins);
        }
        c.found
    }
}
pub(super) struct SiftF2s3CacheScopeMapWriteArgs {
    pub(super) dst: *mut u8,
    pub(super) ord: c_int,
    pub(super) meta_gen: u64,
    pub(super) schema_hash: u32,
    pub(super) maps: *const c_void,
    pub(super) dims: *const c_void,
    pub(super) has_bb: bool,
    pub(super) bb: *const c_void,
}
pub(super) unsafe fn sift_f2s3_cache_scope_map_write(
    SiftF2s3CacheScopeMapWriteArgs {
        dst,
        ord,
        meta_gen,
        schema_hash,
        maps,
        dims,
        has_bb,
        bb,
    }: SiftF2s3CacheScopeMapWriteArgs,
) {
    unsafe {
        leaf::f2r_write_scope_map(
            dst.cast(),
            ord,
            meta_gen,
            schema_hash,
            maps.cast(),
            dims.cast(),
            has_bb,
            bb.cast(),
        )
    };
}
pub(super) struct SiftF2s3CachePreaggGetArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(super) pa: *const PlanPreaggHdr,
    pub(super) part_gen: u64,
    pub(super) header_blk: u32,
    pub(super) schema_hash: u32,
    pub(super) nphys: c_int,
    pub(super) ncubes: &'a0 mut c_int,
    pub(super) cubes: &'a1 mut *const c_void,
    pub(super) phys: &'a2 mut *const i16,
    pub(super) cov_loaded: &'a3 mut u64,
    pub(super) cov: &'a4 mut *const f64,
}
pub(super) unsafe fn sift_f2s3_cache_preagg_get(
    SiftF2s3CachePreaggGetArgs {
        pa,
        part_gen,
        header_blk,
        schema_hash,
        nphys,
        ncubes,
        cubes,
        phys,
        cov_loaded,
        cov,
    }: SiftF2s3CachePreaggGetArgs<'_, '_, '_, '_, '_>,
) -> bool {
    if pa.is_null() {
        return false;
    }
    let p = unsafe { &*pa };
    if p.part_gen != part_gen
        || p.header_blk != header_blk
        || p.schema_hash != schema_hash
        || (!p.phys.is_null() && p.nphys != nphys)
    {
        return false;
    }
    {
        *ncubes = p.ncubes;
        *cubes = p.cubes.cast();
        *phys = p.phys;
        *cov_loaded = p.cov_loaded;
        *cov = p.cov.as_ptr();
    }
    true
}
pub(super) struct SiftF2s3CachePreaggPutTryArgs<'a0> {
    pub(super) s: *mut CSiftPlanSnapshot,
    pub(super) part_gen: u64,
    pub(super) header_blk: u32,
    pub(super) schema_hash: u32,
    pub(super) ncubes: c_int,
    pub(super) cubes: *const c_void,
    pub(super) phys: *const i16,
    pub(super) nphys: c_int,
    pub(super) cov_loaded: u64,
    pub(super) cov: *const f64,
    pub(super) err: &'a0 mut SiftErrBuf,
}
pub(super) unsafe fn sift_f2s3_cache_preagg_put_try(
    SiftF2s3CachePreaggPutTryArgs {
        s,
        part_gen,
        header_blk,
        schema_hash,
        ncubes,
        cubes,
        phys,
        nphys,
        cov_loaded,
        cov,
        err,
    }: SiftF2s3CachePreaggPutTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let sc = leaf::f2r_cube_size();
        let cube_sz = sc;
        let old = (*s).preagg.cast::<PlanPreaggHdr>();
        let nc = ncubes.clamp(0, SIFT_PREAGG_MAX_CUBES as c_int);
        let total = size_of::<PlanPreaggHdr>() + (nc as usize) * cube_sz;
        let mut raw = ptr::null_mut();
        sift_pg_base::try_status!(crate::guard::run_ffi(err, || {
            sift_f2s3_tail_mcxt_alloc_in_try((*s).cx.cast(), total, true, &mut raw)
        }));
        let pa = raw.cast::<PlanPreaggHdr>();
        (*pa).part_gen = part_gen;
        (*pa).header_blk = header_blk;
        (*pa).schema_hash = schema_hash;
        (*pa).ncubes = nc;
        (*pa).cov_loaded = cov_loaded;
        if nc > 0 && !cubes.is_null() {
            let dst = raw.cast::<u8>().add(size_of::<PlanPreaggHdr>());
            ptr::copy_nonoverlapping(cubes.cast::<u8>(), dst, (nc as usize) * cube_sz);
            (*pa).cubes = dst;
        }
        if !cov.is_null() {
            ptr::copy_nonoverlapping(cov, (*pa).cov.as_mut_ptr(), SIFT_PREAGG_MAX_CUBES);
        }
        if !phys.is_null() && nphys > 0 {
            let mut prow = ptr::null_mut();
            let st2 = crate::guard::run_ffi(err, || {
                sift_f2s3_tail_mcxt_alloc_in_try(
                    (*s).cx.cast(),
                    (nphys as usize) * size_of::<i16>(),
                    false,
                    &mut prow,
                )
            });
            if st2 != SiftStatus::Ok {
                pg_free(raw);
                return st2;
            }
            ptr::copy_nonoverlapping(phys, prow.cast::<i16>(), nphys as usize);
            (*pa).nphys = nphys;
            (*pa).phys = prow.cast();
        }
        (*s).preagg = raw;
        if !old.is_null() {
            sift_f2s3_cache_preagg_free(old.cast());
        }
        SiftStatus::Ok
    }
}
pub(super) unsafe fn sift_f2s3_cache_preagg_set_cov(
    pa: *mut PlanPreaggHdr,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    cube: c_int,
    cov: f64,
) {
    if pa.is_null() {
        return;
    }
    let p = unsafe { &mut *pa };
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
pub(super) unsafe fn sift_f2s3_cache_preagg_free(pa: *mut PlanPreaggHdr) {
    if !pa.is_null() {
        let p = pa;
        unsafe {
            if !(*p).phys.is_null() {
                pg_free((*p).phys);
            }
            pg_free(pa);
        }
    }
}
