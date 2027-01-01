use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{sift_host_current_mcxt, sift_r3_mcxt_delete};
use crate::common::allocset_create;
use crate::core::SiftColBatchC;
use crate::execution_kernels::sift_cache_delete_context;
use crate::host::sift_cache_adopt_in;
use crate::leaf::pg;
use crate::scan::gorder::{MemKey, ctx_slice, gord_mem_text_impl, gorder_cx_impl};
use crate::scan::{
    ColGOrdMemC, GFreeTokC, GOrdPairC, SIFT_CPOINT_TID_MAXOFF, cgord_mem_cap, collate_is_c, gkept_fail_hook_try,
    gkept_register, gkept_stat_bump,
};
use crate::wbuf::{SiftCWbufTokenC, cache_create_context_try, mcxt_mem_allocated};
use core::cell::{Cell, RefCell};
use core::ffi::c_int;
use core::ptr::{self, NonNull};
use sift_abi::HostMemCtx;
use sift_host::SiftError;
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
    g: NonNull<core::cell::RefCell<ColGOrdMemC>>,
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
sift_pg_base::pg_backend_local! {
    static GKEPT_CXT: Cell<*mut HostMemCtx> = const { Cell::new(ptr::null_mut()) };
    static GKEPT: [Cell<Option<NonNull<GOrdKept>>>; GKEPT_N] = const { [const { Cell::new(None) }; GKEPT_N] };
    static GPART: Cell<Option<NonNull<GOrdPart>>> = const { Cell::new(None) };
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
pub(crate) fn order_batches(src: &SiftColSourceC) -> impl Iterator<Item = crate::abi::F1BatchView<'_>> {
    src.mem.iter().map(|m| m.b).chain(src.gb.iter().copied()).map(|batch| {
        // SAFETY: the source pins all its batches through the order.
        unsafe { crate::abi::F1BatchView::from_ref(batch.as_ref()) }
    })
}
pub(crate) fn gord_mem_rows_impl(src: &SiftColSourceC) -> u64 {
    order_batches(src).map(|batch| u64::from(batch.raw().nrows)).sum()
}
/// Collects the values and the NULL rows of the group `of.gval` past the `covered` rows of each batch, or returns false
/// when a row cannot be ordered.
fn gord_collect(
    src: &SiftColSourceC,
    of: MemKey,
    covered: Option<&[u32]>,
    values: &mut PgVec<'_, GOrdPairC>,
    nulls: &mut PgVec<'_, u64>,
) -> Result<bool, SiftError> {
    for (i, bv) in order_batches(src).enumerate() {
        let bcols = bv.cols();
        let v = &bcols[of.leaf as usize];
        let tids = bv.tids();
        let start = covered.map_or(0, |c| c[i]);
        for r in start..(bv.rows() as u32) {
            if bv.dead(r) {
                continue;
            }
            let kr = tids[r as usize];
            if v.ovf.get(r) || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                return Ok(false);
            }
            if of.gleaf >= 0 {
                let gv = &bcols[of.gleaf as usize];
                if gv.ovf.get(r) {
                    return Ok(false);
                }
                if gv.nulls.get(r) || bv.column_keys(of.gleaf as usize)[r as usize] != of.gval {
                    continue;
                }
            }
            if v.nulls.get(r) {
                nulls.push(kr)?;
            } else {
                values.push(GOrdPairC { key: bv.column_keys(of.leaf as usize)[r as usize], tid: kr })?;
            }
        }
    }
    Ok(true)
}
/// What a kept order remembers of the buffered rows it was built over.
unsafe fn copy_wbuf_cov_and_tokens(
    k: &mut GOrdKept,
    src: &SiftColSourceC,
    cx: McxtRef<'static>,
) -> Result<(), SiftError> {
    unsafe {
        let mems = &src.mem;
        let mut batches = ctx_slice(cx, mems.len(), ptr::null())?;
        let mut rows = ctx_slice(cx, mems.len(), 0)?;
        for (i, mem) in mems.iter().enumerate() {
            (batches[i], rows[i]) = (mem.b.as_ptr().cast_const(), mem.b.as_ref().nrows);
        }
        k.tok = Some(cx.copy_slice(src.wtok.as_deref().unwrap_or_default())?);
        k.covered = Some((batches, rows));
        Ok(())
    }
}
fn gord_mem_num(src: &SiftColSourceC, of: MemKey, cx: McxtRef<'static>) -> Result<Option<BuiltOrder>, SiftError> {
    let mut values = PgVec::with_capacity_in(cx, gord_mem_rows_impl(src) as usize)?;
    let mut nulls = PgVec::new_in(cx);
    if !gord_collect(src, of, None, &mut values, &mut nulls)? {
        return Ok(None);
    }
    nulls.sort_unstable();
    ColGOrdMemC::build(cx, of, &values, nulls.iter().copied(), None).map(Some)
}
fn kept_matching(matches: impl Fn(&GOrdKept) -> bool) -> Option<usize> {
    GKEPT.with(|slots| slots.iter().position(|slot| slot.get().is_some_and(|p| matches(unsafe { p.as_ref() }))))
}
fn gkept_victim() -> Option<(usize, u64)> {
    GKEPT.with(|slots| {
        slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                let entry = unsafe { slot.get()?.as_ref() };
                (entry.refs == 0).then_some((i, entry.used))
            })
            .min_by_key(|&(_, used)| used)
    })
}
fn gkept_unslot(k: &GOrdKept) {
    GKEPT.with(|slots| {
        for slot in slots {
            if slot.get() == Some(NonNull::from(k)) {
                slot.set(None);
            }
        }
    });
}
fn gpart_used() -> u64 {
    GPART.with(Cell::get).map_or(u64::MAX, |p| unsafe { p.as_ref().used })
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
    if let Some(p) = GPART.with(Cell::take) {
        unsafe { sift_cache_delete_context(p.as_ref().cx) };
    }
}
fn gkept_context() -> Result<McxtRef<'static>, SiftError> {
    unsafe {
        let mut cxt = GKEPT_CXT.with(Cell::get);
        if cxt.is_null() {
            cxt = cache_create_context_try(c"sift cache write buffer orders")?.as_ptr();
            GKEPT_CXT.with(|slot| slot.set(cxt));
            gkept_register();
        }
        Ok(sift_pg_base::pg::context(cxt))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gkept_oldest() -> u64 {
    gkept_victim().map_or(u64::MAX, |(_, used)| used).min(gpart_used())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gkept_evict_pick(evicted: *mut bool) -> *mut HostMemCtx {
    unsafe {
        let victim = gkept_victim();
        if let Some(p) = GPART.with(Cell::get)
            && victim.is_none_or(|(_, used)| p.as_ref().used < used)
        {
            GPART.with(Cell::take);
            *evicted = true;
            return p.as_ref().cx;
        }
        *evicted = victim.is_some();
        let Some(mut victim) = victim.and_then(|(i, _)| GKEPT.with(|slots| slots.get(i).and_then(Cell::take))) else {
            return ptr::null_mut();
        };
        let k = victim.as_mut();
        k.kept = false;
        gkept_stat_bump(3);
        if k.refs == 0 { k.cx } else { ptr::null_mut() }
    }
}
pub(super) type BuiltOrder = sift_pg_base::pg::PgBox<'static, RefCell<ColGOrdMemC>>;
#[derive(Debug)]
pub(crate) struct OrderPin {
    order: NonNull<RefCell<ColGOrdMemC>>,
    kept: Option<NonNull<GOrdKept>>,
}
impl OrderPin {
    fn local(order: BuiltOrder) -> Self {
        Self { order: NonNull::from(order.leak()), kept: None }
    }
    fn pin(k: &mut GOrdKept) -> Self {
        k.refs += 1;
        k.used = crate::host::sift_cache_tick();
        Self { order: k.g, kept: Some(NonNull::from(k)) }
    }
}
impl core::ops::Deref for OrderPin {
    type Target = RefCell<ColGOrdMemC>;
    fn deref(&self) -> &Self::Target {
        // SAFETY: the scan owns the local context or pins the cache entry until drop.
        unsafe { self.order.as_ref() }
    }
}
impl Drop for OrderPin {
    fn drop(&mut self) {
        if let Some(mut entry) = self.kept {
            let k = unsafe { entry.as_mut() };
            k.refs -= 1;
            if k.refs == 0 && !k.kept {
                unsafe { sift_r3_mcxt_delete(k.cx) };
            }
        }
    }
}
fn gkept_named(src: &SiftColSourceC) -> bool {
    src.wtok.as_ref().is_some_and(|tokens| !tokens.is_empty()) && !src.mem.is_empty() && src.gb.is_empty()
}
fn gkept_find(src: &SiftColSourceC, of: MemKey, collid: u32) -> Option<usize> {
    if !gkept_named(src) {
        return None;
    }
    let loc = src.storage().locator();
    let wtok = src.wtok.as_deref().unwrap_or_default();
    kept_matching(|k| {
        k.free.as_ref().is_none_or(|f| f.is_empty())
            && (k.db, k.rel, k.leaf, k.gleaf, k.collid) == (loc.db_oid, loc.rel_number, of.leaf, of.gleaf, collid)
            && (of.gleaf < 0 || k.gval == of.gval)
            && k.tok.as_deref().is_some_and(|t| t.iter().map(|t| t.serial).eq(wtok.iter().map(|t| t.serial)))
    })
}
unsafe fn gkept_extend_in(
    src: &mut SiftColSourceC,
    k: &mut GOrdKept,
    ncx: McxtRef<'static>,
) -> Result<bool, SiftError> {
    unsafe {
        let handle = k.g;
        let g = &mut *handle.as_ref().borrow_mut();
        let Some((batches, rows)) = &k.covered else { return Ok(false) };
        if g.text.is_some() {
            return Ok(false);
        }
        let mems = &src.mem;
        let mut cov = vec![0u32; mems.len().max(1)];
        let mut fresh = 0u64;
        for (cov, mem) in cov.iter_mut().zip(mems) {
            let b = mem.b.as_ref();
            *cov = batches.iter().position(|&was| ptr::eq(was, mem.b.as_ptr())).map_or(0, |j| rows[j]);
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
        let tmp = allocset_create(cur.as_ref(), c"sift write buffer order extension scratch")?.into_raw();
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
