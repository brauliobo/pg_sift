use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::CSiftManifestRead;
use crate::f2::storage::root::cache::{CShmIndexMeta, CSiftPlanSnapshot, F2CacheEnv};
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::tail::prims::sift_f2s3_tail_mcxt_alloc_in_try;

use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;

#[repr(C)]
struct PlanPreaggHdr {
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

pub(super) unsafe fn sift_f2s3_cache_env(rel: *mut c_void, out: *mut F2CacheEnv) {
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

pub(super) unsafe fn sift_f2s3_cache_init_cx_try(
    cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_cache_init(cx_out, err) }
}

pub(super) unsafe fn sift_f2s3_cache_counted_note(hit: bool) -> bool {
    unsafe { leaf::f2r_cache_note(hit) }
}

pub(super) unsafe fn sift_f2s3_cache_read_dir_try(
    rel: *mut c_void,
    meta: *mut CShmIndexMeta,
    mr: *mut CSiftManifestRead,
    scopes: *mut *mut CSiftManifestScopeRef,
    nscopes: *mut c_int,
    keep_struct: bool,
    sread: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            if keep_struct {
                crate::f2::manifest::mf_rt_read::struct_read_push_inner(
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
            let r = crate::f2::manifest::mf_rt_read::read_range_guarded(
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
            ptr::copy_nonoverlapping((&raw const r).cast::<CSiftManifestRead>(), mr, 1);
            if !meta.is_null() {
                *meta = crate::f2::storage::root::rel::meta_api::sift_col_meta_shm(rel, &page);
            }
            if want_scopes {
                *scopes = sc_ptr.cast();
                if !nscopes.is_null() {
                    *nscopes = ns;
                }
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_cache_struct_end(sread: *mut c_void) {
    unsafe {
        crate::f2::manifest::mf_rt_read::struct_read_end_inner(&*sread.cast());
    }
}

pub(super) unsafe fn sift_f2s3_cache_meta_shm_try(
    rel: *mut c_void,
    out: *mut CShmIndexMeta,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
            *out = crate::f2::storage::root::rel::meta_api::sift_col_meta_shm(rel, &m);
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_cache_scope_map_sizeof() -> usize {
    unsafe { leaf::f2r_scope_map_size() }
}

pub(super) unsafe fn sift_f2s3_cache_scope_map_key(
    m: *const c_void,
    loaded: *mut bool,
    ord: *mut u16,
    meta_gen: *mut u64,
) {
    let mut c = leaf::RootScopeMapKey::default();
    unsafe {
        leaf::f2r_scope_map_key(m, &mut c);
        *loaded = c.loaded;
        *ord = c.ord;
        *meta_gen = c.meta_gen;
    }
}

pub(super) unsafe fn sift_f2s3_cache_scope_map_read(
    m: *const c_void,
    ord: c_int,
    meta_gen: u64,
    schema_hash: *mut u32,
    out: *mut c_void,
    dims_out: *mut c_void,
    has_bb: *mut bool,
    bb_out: *mut c_void,
) -> bool {
    let mut c = leaf::RootReadScopeMap::default();
    unsafe {
        crate::f2::storage::common::pg_rs_call(ptr::null_mut(), |eb| {
            leaf::f2r_read_scope_map(m, ord, meta_gen, out, dims_out, bb_out, &mut c, eb)
        });
    }
    if c.found {
        unsafe { *schema_hash = c.schema_hash };
        if !has_bb.is_null() {
            unsafe { *has_bb = c.has_bins };
        }
    }
    c.found
}

pub(super) unsafe fn sift_f2s3_cache_scope_map_write(
    dst: *mut c_void,
    ord: c_int,
    meta_gen: u64,
    schema_hash: u32,
    maps: *const c_void,
    dims: *const c_void,
    has_bb: bool,
    bb: *const c_void,
) {
    unsafe { leaf::f2r_write_scope_map(dst, ord, meta_gen, schema_hash, maps, dims, has_bb, bb) };
}

pub(super) unsafe fn sift_f2s3_cache_preagg_get(
    pa: *const c_void,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    nphys: c_int,
    ncubes: *mut c_int,
    cubes: *mut *const c_void,
    phys: *mut *const i16,
    cov_loaded: *mut u64,
    cov: *mut *const f64,
) -> bool {
    if pa.is_null() {
        return false;
    }
    let p = unsafe { &*pa.cast::<PlanPreaggHdr>() };
    if p.part_gen != part_gen
        || p.header_blk != header_blk
        || p.schema_hash != schema_hash
        || (!p.phys.is_null() && p.nphys != nphys)
    {
        return false;
    }
    unsafe {
        *ncubes = p.ncubes;
        *cubes = p.cubes.cast();
        *phys = p.phys;
        *cov_loaded = p.cov_loaded;
        *cov = p.cov.as_ptr();
    }
    true
}

pub(super) unsafe fn sift_f2s3_cache_preagg_put_try(
    s: *mut CSiftPlanSnapshot,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    ncubes: c_int,
    cubes: *const c_void,
    phys: *const i16,
    nphys: c_int,
    cov_loaded: u64,
    cov: *const f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sc = leaf::f2r_cube_size();
        let cube_sz = sc;
        let old = (*s).preagg.cast::<PlanPreaggHdr>();
        let nc = ncubes.clamp(0, SIFT_PREAGG_MAX_CUBES as c_int);
        let total = size_of::<PlanPreaggHdr>() + (nc as usize) * cube_sz;
        let mut raw = ptr::null_mut();
        let st = sift_f2s3_tail_mcxt_alloc_in_try((*s).cx, total, true, &mut raw, err);
        if st != SiftStatus::Ok {
            return st;
        }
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
            let st2 = sift_f2s3_tail_mcxt_alloc_in_try(
                (*s).cx,
                (nphys as usize) * size_of::<i16>(),
                false,
                &mut prow,
                err,
            );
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
    pa: *mut c_void,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    cube: c_int,
    cov: f64,
) {
    if pa.is_null() {
        return;
    }
    let p = unsafe { &mut *pa.cast::<PlanPreaggHdr>() };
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

pub(super) unsafe fn sift_f2s3_cache_preagg_free(pa: *mut c_void) {
    if !pa.is_null() {
        let p = pa.cast::<PlanPreaggHdr>();
        unsafe {
            if !(*p).phys.is_null() {
                pg_free((*p).phys.cast());
            }
            pg_free(pa);
        }
    }
}
