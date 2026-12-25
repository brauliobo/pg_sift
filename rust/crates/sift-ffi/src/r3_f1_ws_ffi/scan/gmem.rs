//! `src/col/f1/scan/gmem.c` live Rust implementation.

use crate::r3_f1_ws_ffi::scan::source::src_field;
use crate::r3_f1_ws_ffi::scan::source::src_field_mut;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};
use sift_abi::ffi::CRelFileLocator;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_hash_bytes_ext;
use crate::flip2_f1::{SiftCValsC, SiftColBatchC};
use crate::r3_aex_ffi::{sift_cache_delete_context, sift_host_mcxt_register_cb};
use crate::r3_f1_ws_ffi::abi::{
    r3_a_allocset_create as r3_b_allocset_create_try, sift_host_current_mcxt as r3_c_current_mcxt,
    sift_r3_mcxt_delete, sift_r3_mcxt_switch as r3_b_mcxt_switch,
};
use crate::r3_f1_ws_ffi::scan::gorder::{gmem_ranges_impl, gord_mem_text_impl, gorder_cx_impl};
use crate::r3_f1_ws_ffi::scan::{
    CS_OFF_DVOV, CS_OFF_GB, CS_OFF_GFMEM, CS_OFF_GMEM, CS_OFF_MEM, CS_OFF_NGB, CS_OFF_NMEM,
    CS_OFF_NWTOK, CS_OFF_WTOK, ColGOrdMemC, ColMemC, GFreeTokC, GOrdPairC, SIFT_CPOINT_TID_MAXOFF,
    alloc_in_try as r3_b_alloc_in_try, alloc_zero_in_try as r3_b_alloc_zero_in_try, bit_test,
    check_status, pfree_try as r3_b_pfree_try, r3_c_cache_create_in_try, r3_c_cbatch_dead,
    r3_c_cgord_mem_cap, r3_c_collate_is_c, r3_c_gkept_fail_hook_try, r3_c_gkept_register,
    r3_c_gkept_stat_bump, r3_c_mcxt_parent, r3_c_rel_locator_from_src, sift_cache_adopt_in,
};
use crate::r3_f1_ws_ffi::wbuf::{
    SiftCWbufTokenC, r3_b_cache_create_context_try, r3_b_cache_tick, r3_b_mcxt_mem_allocated,
    r3_b_mcxt_set_parent,
};

const GKEPT_N: usize = 8;
const GKEPT_BYTES: usize = 16 << 20;
const GPART_AFTER: c_int = 3;

#[repr(C)]
#[derive(Debug)]
pub struct GOrdKept {
    cx: *mut HostMemCtx,
    ext_cx: *mut HostMemCtx,
    db: u32,
    rel: u32,
    ntok: c_int,
    tok: *mut SiftCWbufTokenC,
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    collid: u32,
    g: *mut ColGOrdMemC,
    ncov: c_int,
    cb: *mut *const SiftColBatchC,
    cn: *mut u32,
    nbuilt: u32,
    nfree: c_int,
    ftok: *mut GFreeTokC,
    used: u64,
    refs: c_int,
    kept: bool,
}

struct GOrdPart {
    cx: *mut HostMemCtx,
    used: u64,
    db: u32,
    rel: u32,
    ntok: c_int,
    tok: *mut SiftCWbufTokenC,
    leaf: c_int,
    gleaf: c_int,
    mask: u32,
    gval: *mut i64,
    gid: *mut u32,
    vs: *mut u32,
    ns: *mut u32,
    pv: *mut GOrdPairC,
    pn: *mut GOrdPairC,
}

#[derive(Copy, Clone)]
struct GDirect {
    db: u32,
    rel: u32,
    leaf: c_int,
    gleaf: c_int,
    tok: u64,
    n: c_int,
}

static GKEPT_CXT: AtomicPtr<HostMemCtx> = AtomicPtr::new(ptr::null_mut());
static GKEPT: [AtomicPtr<GOrdKept>; GKEPT_N] = [
    AtomicPtr::new(ptr::null_mut()),
    AtomicPtr::new(ptr::null_mut()),
    AtomicPtr::new(ptr::null_mut()),
    AtomicPtr::new(ptr::null_mut()),
    AtomicPtr::new(ptr::null_mut()),
    AtomicPtr::new(ptr::null_mut()),
    AtomicPtr::new(ptr::null_mut()),
    AtomicPtr::new(ptr::null_mut()),
];
static GPART: AtomicPtr<GOrdPart> = AtomicPtr::new(ptr::null_mut());
thread_local! {
    static GDIRECT: Cell<GDirect> = const {
        Cell::new(GDirect {
            db: 0,
            rel: 0,
            leaf: 0,
            gleaf: 0,
            tok: 0,
            n: 0,
        })
    };
}

#[inline]
pub(crate) unsafe fn gord_mem_batch(src: *const c_void, i: c_int) -> *const SiftColBatchC {
    // SAFETY: `src` is valid and `i < nmem + ngb`.
    unsafe {
        let nmem: c_int = src_field(src, CS_OFF_NMEM);
        if i < nmem {
            (*src_field::<*const ColMemC>(src, CS_OFF_MEM).add(i as usize)).b
        } else {
            *src_field::<*const *mut SiftColBatchC>(src, CS_OFF_GB).add((i - nmem) as usize)
        }
    }
}

pub(crate) unsafe fn gord_mem_rows_impl(src: *const c_void) -> u64 {
    // SAFETY: `src` is valid.
    unsafe {
        let total = src_field::<c_int>(src, CS_OFF_NMEM) + src_field::<c_int>(src, CS_OFF_NGB);
        let mut n = 0u64;
        for i in 0..total {
            n += (*gord_mem_batch(src, i)).nrows as u64;
        }
        n
    }
}

unsafe fn gord_collect(
    src: *mut c_void,
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    cov: *const u32,
    pv: *mut GOrdPairC,
    nv: &mut u32,
    pn: *mut GOrdPairC,
    nn: &mut u32,
) -> bool {
    // SAFETY: Pointers are valid.
    unsafe {
        *nv = 0;
        *nn = 0;
        let total = src_field::<c_int>(src, CS_OFF_NMEM) + src_field::<c_int>(src, CS_OFF_NGB);
        for i in 0..total {
            let b = &*gord_mem_batch(src, i);
            let v = &*b.col.add(leaf as usize);
            let start = if !cov.is_null() {
                *cov.add(i as usize)
            } else {
                0
            };
            for r in start..b.nrows {
                if r3_c_cbatch_dead(b, r) {
                    continue;
                }
                let kr = *b.keys.add(r as usize);
                if bit_test(v.ovf, r) || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                    return false;
                }
                if gleaf >= 0 {
                    let gv = &*b.col.add(gleaf as usize);
                    if bit_test(gv.ovf, r) {
                        return false;
                    }
                    if bit_test(gv.nulls, r) || *gv.key.add(r as usize) != gval {
                        continue;
                    }
                }
                if bit_test(v.nulls, r) {
                    *pn.add(*nn as usize) = GOrdPairC { key: 0, tid: kr };
                    *nn += 1;
                } else {
                    *pv.add(*nv as usize) = GOrdPairC {
                        key: *v.key.add(r as usize),
                        tid: kr,
                    };
                    *nv += 1;
                }
            }
        }
        true
    }
}

pub(crate) unsafe fn gord_mem_make_impl(
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    mc: *mut HostMemCtx,
    pv: *mut GOrdPairC,
    nv: u32,
    pn: *mut GOrdPairC,
    nn: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut ColGOrdMemC, SiftStatus> {
    // SAFETY: Pointers are valid.
    unsafe {
        if nn > 1 {
            core::slice::from_raw_parts_mut(pn, nn as usize).sort_unstable();
        }
        let g = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<ColGOrdMemC>(mc, 1, err)?;
        (*g).leaf = leaf;
        (*g).gleaf = gleaf;
        (*g).gval = gval;
        (*g).n = nv + nn;
        (*g).nvals = nv;
        (*g).key = crate::r3_f1_ws_ffi::alloc_in_typed::<i64>(mc, (*g).n as usize + 1, err)?;
        (*g).tid = crate::r3_f1_ws_ffi::alloc_in_typed::<u64>(mc, (*g).n as usize + 1, err)?;
        gmem_ranges_impl(g, mc, pv, nv, err)?;
        for i in 0..nn as usize {
            *(*g).key.add(nv as usize + i) = 0;
            *(*g).tid.add(nv as usize + i) = (*pn.add(i)).tid;
        }
        Ok(g)
    }
}

pub(crate) unsafe fn alloc_pair_scratch(
    nv: usize,
    nn: usize,
    err: *mut SiftErrBuf,
) -> Result<(*mut GOrdPairC, *mut GOrdPairC), SiftStatus> {
    // SAFETY: allocates temporary `GOrdPairC` arrays via `palloc_typed`.
    unsafe {
        let pv = crate::r3_f1_ws_ffi::palloc_typed::<GOrdPairC>(nv + 1, err)?;
        let pn = crate::r3_f1_ws_ffi::palloc_typed::<GOrdPairC>(nn + 1, err)?;
        Ok((pv, pn))
    }
}

pub(crate) unsafe fn copy_wbuf_cov_and_tokens(
    src: *const c_void,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<
    (
        c_int,
        *mut *const SiftColBatchC,
        *mut u32,
        c_int,
        *mut SiftCWbufTokenC,
    ),
    SiftStatus,
> {
    // SAFETY: `src` and `cx` are valid.
    unsafe {
        let nmem: c_int = src_field(src, CS_OFF_NMEM);
        let mem: *const ColMemC = src_field(src, CS_OFF_MEM);
        let nwtok: c_int = src_field(src, CS_OFF_NWTOK);
        let ncb =
            crate::r3_f1_ws_ffi::alloc_in_typed::<*const SiftColBatchC>(cx, nmem as usize, err)?;
        let ncn = crate::r3_f1_ws_ffi::alloc_in_typed::<u32>(cx, nmem as usize, err)?;
        let ntok = crate::r3_f1_ws_ffi::alloc_in_typed::<SiftCWbufTokenC>(cx, nwtok as usize, err)?;
        for i in 0..nmem as usize {
            let b = (*mem.add(i)).b;
            *ncb.add(i) = b;
            *ncn.add(i) = (*b).nrows;
        }
        ptr::copy_nonoverlapping(
            src_field::<*const SiftCWbufTokenC>(src, CS_OFF_WTOK),
            ntok,
            nwtok as usize,
        );
        Ok((nmem, ncb, ncn, nwtok, ntok))
    }
}

unsafe fn gord_mem_num(
    src: *mut c_void,
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    v: usize,
    mc: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        let n = gord_mem_rows_impl(src) as usize;
        let (pv, pn) = alloc_pair_scratch(n, n, err)?;
        let (pvp, pnp) = (pv.cast::<c_void>(), pn.cast::<c_void>());
        let mut nv = 0u32;
        let mut nn = 0u32;
        if !gord_collect(
            src,
            leaf,
            gleaf,
            gval,
            ptr::null(),
            pv,
            &mut nv,
            pn,
            &mut nn,
        ) {
            let _ = r3_b_pfree_try(pvp, err);
            let _ = r3_b_pfree_try(pnp, err);
            return Ok(false);
        }
        let g = gord_mem_make_impl(leaf, gleaf, gval, mc, pv, nv, pn, nn, err)?;
        *src_field_mut::<*mut ColGOrdMemC>(src, CS_OFF_GMEM).add(v) = g;
        let _ = r3_b_pfree_try(pnp, err);
        Ok(true)
    }
}

fn gkept_victim() -> *mut GOrdKept {
    let mut victim: *mut GOrdKept = ptr::null_mut();
    for slot in &GKEPT {
        let k = slot.load(Ordering::Relaxed);
        if !k.is_null() {
            // SAFETY: Non-null cache slot points to a live `GOrdKept`.
            unsafe {
                if (*k).refs == 0 && (victim.is_null() || (*k).used < (*victim).used) {
                    victim = k;
                }
            }
        }
    }
    victim
}

fn gpart_used() -> u64 {
    let p = GPART.load(Ordering::Relaxed);
    if p.is_null() {
        u64::MAX
    } else {
        // SAFETY: Non-null `GPART` points to a live `GOrdPart`.
        unsafe { (*p).used }
    }
}

unsafe fn gkept_drop(k: *mut GOrdKept, _err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `k` is a live `GOrdKept`.
    unsafe {
        for slot in &GKEPT {
            if slot.load(Ordering::Relaxed) == k {
                slot.store(ptr::null_mut(), Ordering::Relaxed);
            }
        }
        (*k).kept = false;
        r3_c_gkept_stat_bump(3);
        if (*k).refs == 0 {
            sift_cache_delete_context((*k).cx.cast());
        }
        Ok(())
    }
}

unsafe fn gpart_free(_err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: Single-threaded PG backend.
    unsafe {
        let p = GPART.swap(ptr::null_mut(), Ordering::Relaxed);
        if !p.is_null() {
            sift_cache_delete_context((*p).cx.cast());
        }
        Ok(())
    }
}

unsafe fn gkept_context(err: *mut SiftErrBuf) -> Result<*mut HostMemCtx, SiftStatus> {
    // SAFETY: Single-threaded PG backend.
    unsafe {
        let mut cxt = GKEPT_CXT.load(Ordering::Relaxed);
        if cxt.is_null() {
            check_status(r3_b_cache_create_context_try(
                c"sift cache write buffer orders".as_ptr(),
                &mut cxt,
                err,
            ))?;
            GKEPT_CXT.store(cxt, Ordering::Relaxed);
            r3_c_gkept_register();
        }
        Ok(cxt)
    }
}

/// # Safety
/// Called by the cache eviction callback from C.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gkept_oldest() -> u64 {
    let victim = gkept_victim();
    // SAFETY: `victim` is null or valid.
    let v_used = if victim.is_null() {
        u64::MAX
    } else {
        // SAFETY: `victim` is valid and non-null per caller contract.
        unsafe { (*victim).used }
    };
    v_used.min(gpart_used())
}

/// # Safety
/// Called by the cache eviction callback from C; returns the context to delete in C (or NULL).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gkept_evict_pick(evicted: *mut bool) -> *mut HostMemCtx {
    // SAFETY: Single-threaded PG backend.
    unsafe {
        let victim = gkept_victim();
        let p = GPART.load(Ordering::Relaxed);
        if !p.is_null() && (victim.is_null() || (*p).used < (*victim).used) {
            GPART.store(ptr::null_mut(), Ordering::Relaxed);
            *evicted = true;
            return (*p).cx;
        }
        if !victim.is_null() {
            for slot in &GKEPT {
                if slot.load(Ordering::Relaxed) == victim {
                    slot.store(ptr::null_mut(), Ordering::Relaxed);
                }
            }
            (*victim).kept = false;
            r3_c_gkept_stat_bump(3);
            *evicted = true;
            return if (*victim).refs == 0 {
                (*victim).cx
            } else {
                ptr::null_mut()
            };
        }
        *evicted = false;
        ptr::null_mut()
    }
}

unsafe extern "C" fn gkept_cb_release(arg: *mut c_void) {
    // SAFETY: `arg` is a valid `GOrdKept`.
    unsafe {
        let k = arg as *mut GOrdKept;
        (*k).refs -= 1;
        if (*k).refs == 0 && !(*k).kept {
            sift_r3_mcxt_delete((*k).cx);
        }
    }
}

pub(crate) unsafe fn gkept_use_impl(
    src: *mut c_void,
    k: *mut GOrdKept,
    err: *mut SiftErrBuf,
) -> Result<*mut ColGOrdMemC, SiftStatus> {
    // SAFETY: `src` and `k` are valid.
    unsafe {
        let gcx = gorder_cx_impl(src, err)?;
        check_status(sift_host_mcxt_register_cb(
            gcx,
            gkept_cb_release,
            k as *mut c_void,
            err,
        ))?;
        (*k).refs += 1;
        (*k).used = r3_b_cache_tick();
        Ok((*k).g)
    }
}

unsafe fn gkept_named(src: *const c_void) -> bool {
    // SAFETY: `src` is valid.
    unsafe {
        !src_field::<*const SiftCWbufTokenC>(src, CS_OFF_WTOK).is_null()
            && src_field::<c_int>(src, CS_OFF_NWTOK) > 0
            && src_field::<c_int>(src, CS_OFF_NMEM) > 0
            && src_field::<c_int>(src, CS_OFF_NGB) == 0
    }
}

unsafe fn gkept_find(
    src: *const c_void,
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    collid: u32,
) -> *mut GOrdKept {
    // SAFETY: `src` is valid.
    unsafe {
        if !gkept_named(src) {
            return ptr::null_mut();
        }
        let mut loc = CRelFileLocator::default();
        r3_c_rel_locator_from_src(src, &mut loc);
        let nwtok: c_int = src_field(src, CS_OFF_NWTOK);
        let wtok: *const SiftCWbufTokenC = src_field(src, CS_OFF_WTOK);
        for slot in &GKEPT {
            let k = slot.load(Ordering::Relaxed);
            if k.is_null()
                || (*k).nfree > 0
                || (*k).db != loc.db_oid
                || (*k).rel != loc.rel_number
                || (*k).leaf != leaf
                || (*k).gleaf != gleaf
                || (gleaf >= 0 && (*k).gval != gval)
                || (*k).collid != collid
                || (*k).ntok != nwtok
            {
                continue;
            }
            let mut eq = true;
            for t in 0..(*k).ntok as usize {
                if (*(*k).tok.add(t)).serial != (*wtok.add(t)).serial {
                    eq = false;
                    break;
                }
            }
            if eq {
                return k;
            }
        }
        ptr::null_mut()
    }
}

unsafe fn gkept_extend_in(
    src: *mut c_void,
    k: *mut GOrdKept,
    ncx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src`, `k`, `ncx` are valid.
    unsafe {
        let g = (*k).g;
        if !(*g).ent.is_null() || !(*g).str_arr.is_null() {
            return Ok(false);
        }
        let nmem: c_int = src_field(src, CS_OFF_NMEM);
        let mem: *const ColMemC = src_field(src, CS_OFF_MEM);
        let cov = crate::r3_f1_ws_ffi::palloc0_typed::<u32>(nmem.max(1) as usize, err)?;
        let mut fresh = 0u64;
        for i in 0..nmem as usize {
            let b = (*mem.add(i)).b;
            for j in 0..(*k).ncov as usize {
                if *(*k).cb.add(j) == b {
                    *cov.add(i) = *(*k).cn.add(j);
                    break;
                }
            }
            if *cov.add(i) > (*b).nrows {
                return Ok(false);
            }
            fresh += ((*b).nrows - *cov.add(i)) as u64;
        }
        if fresh == 0 || (*g).n as u64 + fresh > 2 * (*k).nbuilt as u64 + 1024 {
            return Ok(fresh == 0);
        }
        let (pv, pn) = alloc_pair_scratch(fresh as usize, fresh as usize, err)?;
        let mut nv = 0u32;
        let mut nn = 0u32;
        if !gord_collect(
            src,
            (*k).leaf,
            (*k).gleaf,
            (*k).gval,
            cov,
            pv,
            &mut nv,
            pn,
            &mut nn,
        ) {
            return Ok(false);
        }
        let nb = (*g).nb as usize;
        let add = crate::r3_f1_ws_ffi::palloc0_typed::<u32>(nb + 1, err)?;
        for i in 0..nv as usize {
            let key = (*pv.add(i)).key;
            if key < (*g).kmin {
                return Ok(false);
            }
            let d = ((key as u64).wrapping_sub((*g).kmin as u64)) >> (*g).shift;
            if nb == 0 || d >= nb as u64 {
                return Ok(false);
            }
            *add.add(d as usize) += 1;
        }
        let nnull = (*g).n - (*g).nvals;
        let newn = (*g).n + nv + nn;
        let nbstart = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<u32>(ncx, nb + 2, err)?;
        let nbdone = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<bool>(ncx, nb + 1, err)?;
        let nraw = crate::r3_f1_ws_ffi::alloc_in_typed::<GOrdPairC>(
            ncx,
            (*g).nvals as usize + nv as usize + 1,
            err,
        )?;
        let nkey = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<i64>(ncx, newn as usize + 1, err)?;
        let ntid = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<u64>(ncx, newn as usize + 1, err)?;
        let pos = crate::r3_f1_ws_ffi::palloc_typed::<u32>(nb + 1, err)?;
        for b in 0..nb {
            let old_len = (*(*g).bstart.add(b + 1) - *(*g).bstart.add(b)) as usize;
            let start = *nbstart.add(b) as usize;
            *nbstart.add(b + 1) = *nbstart.add(b) + old_len as u32 + *add.add(b);
            *pos.add(b) = start as u32 + old_len as u32;
            let old_start = *(*g).bstart.add(b) as usize;
            if old_len > 0 {
                ptr::copy_nonoverlapping((*g).raw.add(old_start), nraw.add(start), old_len);
            }
            if *add.add(b) == 0 && *(*g).bdone.add(b) {
                if old_len > 0 {
                    ptr::copy_nonoverlapping((*g).key.add(old_start), nkey.add(start), old_len);
                    ptr::copy_nonoverlapping((*g).tid.add(old_start), ntid.add(start), old_len);
                }
                *nbdone.add(b) = true;
            }
        }
        for i in 0..nv as usize {
            let p = *pv.add(i);
            let d = (((p.key as u64).wrapping_sub((*g).kmin as u64)) >> (*g).shift) as usize;
            let dst = *pos.add(d) as usize;
            *pos.add(d) += 1;
            *nraw.add(dst) = p;
        }
        let nulls =
            crate::r3_f1_ws_ffi::palloc_typed::<u64>(nnull as usize + nn as usize + 1, err)?;
        if nnull > 0 {
            ptr::copy_nonoverlapping((*g).tid.add((*g).nvals as usize), nulls, nnull as usize);
        }
        for i in 0..nn as usize {
            *nulls.add(nnull as usize + i) = (*pn.add(i)).tid;
        }
        let tot_null = nnull as usize + nn as usize;
        core::slice::from_raw_parts_mut(nulls, tot_null).sort_unstable();
        if tot_null > 0 {
            ptr::copy_nonoverlapping(nulls, ntid.add((*g).nvals as usize + nv as usize), tot_null);
        }
        check_status(r3_c_gkept_fail_hook_try(err))?;
        let (_, ncb, ncn, _nwtok, ntok) = copy_wbuf_cov_and_tokens(src, ncx, err)?;
        let _ = r3_b_pfree_try((*g).key as *mut c_void, err);
        let _ = r3_b_pfree_try((*g).tid as *mut c_void, err);
        let _ = r3_b_pfree_try((*g).raw as *mut c_void, err);
        let _ = r3_b_pfree_try((*g).bstart as *mut c_void, err);
        let _ = r3_b_pfree_try((*g).bdone as *mut c_void, err);
        let _ = r3_b_pfree_try((*k).cb as *mut c_void, err);
        let _ = r3_b_pfree_try((*k).cn as *mut c_void, err);
        let _ = r3_b_pfree_try((*k).tok as *mut c_void, err);
        (*g).key = nkey;
        (*g).tid = ntid;
        (*g).raw = nraw;
        (*g).bstart = nbstart;
        (*g).bdone = nbdone;
        (*g).nvals += nv;
        (*g).n = newn;
        (*k).cb = ncb;
        (*k).cn = ncn;
        (*k).ncov = nmem;
        (*k).tok = ntok;
        sift_cache_adopt_in(ncx, (*k).cx);
        if !(*k).ext_cx.is_null() {
            sift_cache_delete_context((*k).ext_cx.cast());
        }
        (*k).ext_cx = ncx;
        r3_c_gkept_stat_bump(1);
        Ok(true)
    }
}

unsafe fn gkept_extend(
    src: *mut c_void,
    k: *mut GOrdKept,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` and `k` are valid.
    unsafe {
        let cur = r3_c_current_mcxt();
        let mut ncx = ptr::null_mut();
        let mut tmp = ptr::null_mut();
        check_status(r3_c_cache_create_in_try(
            cur,
            c"sift cache write buffer order extension".as_ptr(),
            &mut ncx,
            err,
        ))?;
        check_status(r3_b_allocset_create_try(
            cur,
            c"sift write buffer order extension scratch".as_ptr(),
            &mut tmp,
            err,
        ))?;
        let old = r3_b_mcxt_switch(tmp);
        let res = gkept_extend_in(src, k, ncx, err);
        r3_b_mcxt_switch(old);
        sift_r3_mcxt_delete(tmp);
        if r3_c_mcxt_parent(ncx) != (*k).cx {
            sift_cache_delete_context((ncx).cast());
        }
        res
    }
}

mod part;
pub(crate) use part::*;
