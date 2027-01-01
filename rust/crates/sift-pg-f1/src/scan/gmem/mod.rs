use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{sift_host_current_mcxt, sift_r3_mcxt_delete};
use crate::common::allocset_create;
use crate::core::SiftColBatchC;
use crate::execution_kernels::{sift_cache_delete_context, sift_host_mcxt_register_cb};
use crate::host::sift_cache_adopt_in;
use crate::leaf::pg;
use crate::scan::gorder::{MemKey, ctx_slice, gord_mem_text_impl, gorder_cx_impl};
use crate::scan::{
    ColGOrdMemC, GFreeTokC, GOrdPairC, SIFT_CPOINT_TID_MAXOFF, bit_test, cbatch_dead, cgord_mem_cap, collate_is_c,
    gkept_fail_hook_try, gkept_register, gkept_stat_bump,
};
use crate::wbuf::{SiftCWbufTokenC, cache_create_context_try, mcxt_mem_allocated};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicPtr, Ordering};
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice, PgVec, RelFields};
const GKEPT_N: usize = 8;
const GKEPT_BYTES: usize = 16 << 20;
const GPART_AFTER: c_int = 3;
#[derive(Debug)]
pub struct GOrdKept {
    cx: *mut HostMemCtx,
    ext_cx: *mut HostMemCtx,
    db: u32,
    rel: u32,
    tok: Option<PgSlice<'static, SiftCWbufTokenC>>,
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    collid: u32,
    g: NonNull<ColGOrdMemC>,
    /// The buffered batches the order covers, and how many rows of each.
    covered: Option<(PgSlice<'static, *const SiftColBatchC>, PgSlice<'static, u32>)>,
    nbuilt: u32,
    /// The segments without an order that the rows of a segment order are of.
    free: Option<PgSlice<'static, GFreeTokC>>,
    used: u64,
    refs: c_int,
    kept: bool,
}
struct GOrdPart {
    cx: *mut HostMemCtx,
    used: u64,
    db: u32,
    rel: u32,
    tok: PgSlice<'static, SiftCWbufTokenC>,
    leaf: c_int,
    gleaf: c_int,
    mask: u32,
    gval: PgSlice<'static, i64>,
    gid: PgSlice<'static, u32>,
    vs: PgSlice<'static, u32>,
    ns: PgSlice<'static, u32>,
    pv: PgSlice<'static, GOrdPairC>,
    pn: PgSlice<'static, u64>,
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
sift_pg_base::pg_backend_local! {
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
pub(crate) unsafe fn gord_mem_batch(src: &SiftColSourceC, i: c_int) -> &SiftColBatchC {
    unsafe {
        let nmem: c_int = src.nmem;
        &*if i < nmem { (*src.mem.add(i as usize)).b } else { *src.gb.add((i - nmem) as usize) }
    }
}
pub(crate) unsafe fn gord_mem_rows_impl(src: &SiftColSourceC) -> u64 {
    // SAFETY: the source holds `nmem` and `ngb` batches.
    (0..src.nmem + src.ngb).map(|i| u64::from(unsafe { gord_mem_batch(src, i) }.nrows)).sum()
}
/// Collects the values and the NULL rows of the group `of.gval` past the `covered` rows of each batch, or returns false
/// when a row cannot be ordered.
unsafe fn gord_collect(
    src: &SiftColSourceC,
    of: MemKey,
    covered: Option<&[u32]>,
    values: &mut PgVec<'_, GOrdPairC>,
    nulls: &mut PgVec<'_, u64>,
) -> Result<bool, SiftError> {
    unsafe {
        for i in 0..src.nmem + src.ngb {
            let bv = crate::abi::F1BatchView::from_ref(gord_mem_batch(src, i));
            let b = bv.raw();
            let bcols = bv.cols();
            let v = &bcols[of.leaf as usize];
            let tids = bv.tids();
            let start = covered.map_or(0, |c| c[i as usize]);
            for r in start..(bv.rows() as u32) {
                if cbatch_dead(b, r) {
                    continue;
                }
                let kr = tids[r as usize];
                if bit_test(v.ovf, r) || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                    return Ok(false);
                }
                if of.gleaf >= 0 {
                    let gv = &bcols[of.gleaf as usize];
                    if bit_test(gv.ovf, r) {
                        return Ok(false);
                    }
                    if bit_test(gv.nulls, r) || *gv.key.add(r as usize) != of.gval {
                        continue;
                    }
                }
                if bit_test(v.nulls, r) {
                    nulls.push(kr)?;
                } else {
                    values.push(GOrdPairC { key: *v.key.add(r as usize), tid: kr })?;
                }
            }
        }
        Ok(true)
    }
}
/// What a kept order remembers of the buffered rows it was built over.
unsafe fn copy_wbuf_cov_and_tokens(
    k: &mut GOrdKept,
    src: &SiftColSourceC,
    cx: McxtRef<'static>,
) -> Result<(), SiftError> {
    unsafe {
        let mems = opt_slice(src.mem, src.nmem as usize);
        let mut batches = ctx_slice(cx, mems.len(), ptr::null())?;
        let mut rows = ctx_slice(cx, mems.len(), 0)?;
        for (i, mem) in mems.iter().enumerate() {
            (batches[i], rows[i]) = (mem.b.cast_const(), (*mem.b).nrows);
        }
        k.tok = Some(cx.copy_slice(opt_slice(src.wtok, src.nwtok.max(0) as usize))?);
        k.covered = Some((batches, rows));
        Ok(())
    }
}
unsafe fn gord_mem_num(
    src: &mut SiftColSourceC,
    of: MemKey,
    v: usize,
    cx: McxtRef<'static>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut values = PgVec::with_capacity_in(cx, gord_mem_rows_impl(src) as usize)?;
        let mut nulls = PgVec::new_in(cx);
        if !gord_collect(src, of, None, &mut values, &mut nulls)? {
            return Ok(false);
        }
        nulls.sort_unstable();
        src.gmem[v] = ColGOrdMemC::build(cx, of, &values, nulls.iter().copied(), None)?.into_raw();
        Ok(true)
    }
}
/// The kept order in a slot. The caller holds no other borrow of it.
fn kept_in<'a>(slot: &AtomicPtr<GOrdKept>) -> Option<&'a mut GOrdKept> {
    // SAFETY: a slot holds a kept order until the drop of its context, which clears the slot first.
    unsafe { slot.load(Ordering::Relaxed).as_mut() }
}
fn gkept_victim<'a>() -> Option<&'a mut GOrdKept> {
    GKEPT.iter().filter_map(kept_in).filter(|k| k.refs == 0).min_by_key(|k| k.used)
}
fn gkept_unslot(k: &GOrdKept) {
    for slot in &GKEPT {
        if ptr::eq(slot.load(Ordering::Relaxed), k) {
            slot.store(ptr::null_mut(), Ordering::Relaxed);
        }
    }
}
fn gpart_used() -> u64 {
    let p = GPART.load(Ordering::Relaxed);
    if p.is_null() { u64::MAX } else { unsafe { (*p).used } }
}
unsafe fn gkept_drop(k: &mut GOrdKept) {
    gkept_unslot(k);
    k.kept = false;
    gkept_stat_bump(3);
    if k.refs == 0 {
        // SAFETY: no source uses the order, and no slot holds it.
        unsafe { sift_cache_delete_context(k.cx) };
    }
}
unsafe fn gpart_free() {
    unsafe {
        let p = GPART.swap(ptr::null_mut(), Ordering::Relaxed);
        if !p.is_null() {
            sift_cache_delete_context((*p).cx);
        }
    }
}
fn gkept_context() -> Result<McxtRef<'static>, SiftError> {
    unsafe {
        let mut cxt = GKEPT_CXT.load(Ordering::Relaxed);
        if cxt.is_null() {
            cxt = cache_create_context_try(c"sift cache write buffer orders")?.as_ptr();
            GKEPT_CXT.store(cxt, Ordering::Relaxed);
            gkept_register();
        }
        Ok(sift_pg_base::pg::context(cxt))
    }
}
pub unsafe extern "C" fn sift_rs_gkept_oldest() -> u64 {
    gkept_victim().map_or(u64::MAX, |k| k.used).min(gpart_used())
}
pub unsafe extern "C" fn sift_rs_gkept_evict_pick(evicted: *mut bool) -> *mut HostMemCtx {
    unsafe {
        let victim = gkept_victim();
        let p = GPART.load(Ordering::Relaxed);
        if !p.is_null() && victim.as_ref().is_none_or(|k| (*p).used < k.used) {
            GPART.store(ptr::null_mut(), Ordering::Relaxed);
            *evicted = true;
            return (*p).cx;
        }
        *evicted = victim.is_some();
        let Some(k) = victim else { return ptr::null_mut() };
        gkept_unslot(k);
        k.kept = false;
        gkept_stat_bump(3);
        if k.refs == 0 { k.cx } else { ptr::null_mut() }
    }
}
unsafe extern "C" fn gkept_cb_release(arg: *mut c_void) {
    unsafe {
        let k = arg as *mut GOrdKept;
        (*k).refs -= 1;
        if (*k).refs == 0 && !(*k).kept {
            sift_r3_mcxt_delete((*k).cx);
        }
    }
}
pub(crate) unsafe fn gkept_use_impl(
    src: &mut SiftColSourceC,
    k: &mut GOrdKept,
) -> Result<NonNull<ColGOrdMemC>, SiftError> {
    unsafe {
        let gcx = gorder_cx_impl(src)?;
        host_result!(sift_host_mcxt_register_cb(gcx.as_ptr(), gkept_cb_release, ptr::from_mut(k).cast()))?;
        k.refs += 1;
        k.used = crate::host::sift_cache_tick();
        Ok(k.g)
    }
}
fn gkept_named(src: &SiftColSourceC) -> bool {
    !src.wtok.is_null() && src.nwtok > 0 && src.nmem > 0 && src.ngb == 0
}
unsafe fn gkept_find<'a>(src: &SiftColSourceC, of: MemKey, collid: u32) -> Option<&'a mut GOrdKept> {
    unsafe {
        if !gkept_named(src) {
            return None;
        }
        let loc = src.storage().locator();
        let wtok = opt_slice(src.wtok, src.nwtok as usize);
        GKEPT.iter().filter_map(kept_in).find(|k| {
            k.free.as_ref().is_none_or(|f| f.is_empty())
                && (k.db, k.rel, k.leaf, k.gleaf, k.collid) == (loc.db_oid, loc.rel_number, of.leaf, of.gleaf, collid)
                && (of.gleaf < 0 || k.gval == of.gval)
                && k.tok.as_deref().is_some_and(|t| t.iter().map(|t| t.serial).eq(wtok.iter().map(|t| t.serial)))
        })
    }
}
unsafe fn gkept_extend_in(
    src: &mut SiftColSourceC,
    k: &mut GOrdKept,
    ncx: McxtRef<'static>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut g = k.g;
        let g = g.as_mut();
        let Some((batches, rows)) = &k.covered else { return Ok(false) };
        if g.text.is_some() {
            return Ok(false);
        }
        let mems = opt_slice(src.mem, src.nmem as usize);
        let mut cov = vec![0u32; mems.len().max(1)];
        let mut fresh = 0u64;
        for (cov, mem) in cov.iter_mut().zip(mems) {
            let b = &*mem.b;
            *cov = batches.iter().position(|&was| ptr::eq(was, mem.b)).map_or(0, |j| rows[j]);
            if *cov > b.nrows {
                return Ok(false);
            }
            fresh += u64::from(b.nrows - *cov);
        }
        if fresh == 0 || u64::from(g.n) + fresh > 2 * u64::from(k.nbuilt) + 1024 {
            return Ok(fresh == 0);
        }
        let scratch = McxtRef::from_raw(sift_host_current_mcxt());
        let mut values = PgVec::new_in(scratch);
        let mut nulls = PgVec::new_in(scratch);
        let of = MemKey { leaf: k.leaf, gleaf: k.gleaf, gval: k.gval };
        if !gord_collect(src, of, Some(&cov), &mut values, &mut nulls)? {
            return Ok(false);
        }
        let nb = g.nb as usize;
        let mut add = vec![0u32; nb + 1];
        for p in values.iter() {
            if p.key < g.kmin {
                return Ok(false);
            }
            let Some(d) = g.bucket(p.key) else { return Ok(false) };
            add[d] += 1;
        }
        let (nvals, nv) = (g.nvals as usize, values.len());
        let nnull = (g.n - g.nvals) as usize;
        let newn = g.n as usize + nv + nulls.len();
        let mut bstart = ctx_slice(ncx, nb + 2, 0u32)?;
        let mut bdone = ctx_slice(ncx, nb + 1, false)?;
        let mut raw = ctx_slice(ncx, nvals + nv + 1, GOrdPairC { key: 0, tid: 0 })?;
        let mut key = ctx_slice(ncx, newn + 1, 0i64)?;
        let mut tid = ctx_slice(ncx, newn + 1, 0u64)?;
        let mut pos = vec![0u32; nb + 1];
        for b in 0..nb {
            let old = g.bstart[b] as usize..g.bstart[b + 1] as usize;
            let (start, len) = (bstart[b] as usize, old.len());
            bstart[b + 1] = bstart[b] + len as u32 + add[b];
            pos[b] = (start + len) as u32;
            raw[start..start + len].copy_from_slice(&g.raw[old.clone()]);
            if add[b] == 0 && g.bdone[b] {
                key[start..start + len].copy_from_slice(&g.key[old.clone()]);
                tid[start..start + len].copy_from_slice(&g.tid[old]);
                bdone[b] = true;
            }
        }
        for &p in values.iter() {
            let Some(d) = g.bucket(p.key) else { return Ok(false) };
            raw[pos[d] as usize] = p;
            pos[d] += 1;
        }
        let first_null = nvals + nv;
        tid[first_null..first_null + nnull].copy_from_slice(&g.tid[nvals..nvals + nnull]);
        tid[first_null + nnull..newn].copy_from_slice(&nulls);
        tid[first_null..newn].sort_unstable();
        host_result!(gkept_fail_hook_try())?;
        copy_wbuf_cov_and_tokens(k, src, ncx)?;
        (g.key, g.tid, g.raw, g.bstart, g.bdone) = (key, tid, raw, bstart, bdone);
        g.nvals = first_null as u32;
        g.n = newn as u32;
        sift_cache_adopt_in(ncx.as_ptr(), k.cx);
        if !k.ext_cx.is_null() {
            sift_cache_delete_context(k.ext_cx);
        }
        k.ext_cx = ncx.as_ptr();
        gkept_stat_bump(1);
        Ok(true)
    }
}
unsafe fn gkept_extend(src: &mut SiftColSourceC, k: &mut GOrdKept) -> Result<bool, SiftError> {
    unsafe {
        let cur = sift_host_current_mcxt();
        let ncx = pg::cache_create_context_in(cur, c"sift cache write buffer order extension".as_ptr())?;
        let tmp = allocset_create(cur.as_ref(), c"sift write buffer order extension scratch")?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp);
        let res = gkept_extend_in(src, k, sift_pg_base::pg::context(ncx));
        drop(_old_mcxt);
        sift_r3_mcxt_delete(tmp);
        if pg::reader_parent(ncx.cast()) as *mut HostMemCtx != k.cx {
            sift_cache_delete_context(ncx);
        }
        res
    }
}
mod part;
pub(crate) use part::*;
