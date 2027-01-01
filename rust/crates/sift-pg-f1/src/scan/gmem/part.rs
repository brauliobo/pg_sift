use super::*;
use crate::leaf::pg;
use crate::scan::gorder::ColGOrdMemC;
use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::RelFields;
use std::hash::{DefaultHasher, Hash, Hasher};
unsafe fn gkept_current(src: &mut SiftColSourceC, of: MemKey, collid: u32) -> Result<Option<OrderPin>, SiftError> {
    unsafe {
        let Some(mut handle) = gkept_find(src, of, collid).and_then(|i| GKEPT.with(|slots| slots[i].get())) else {
            return Ok(None);
        };
        let k = handle.as_mut();
        let wtok = src.wtok.as_deref().unwrap_or_default();
        if k.tok.as_deref().is_some_and(|t| t.iter().map(|t| t.fills).eq(wtok.iter().map(|t| t.fills))) {
            gkept_stat_bump(0);
        } else if k.refs != 0 || !gkept_extend(src, k)? {
            gkept_drop(k);
            return Ok(None);
        }
        let pin = OrderPin::pin(k);
        if mcxt_mem_allocated(sift_pg_base::pg::context(k.cx)) as usize > GKEPT_BYTES {
            gkept_drop(k);
        }
        Ok(Some(pin))
    }
}
unsafe fn gkept_keep(mut k: PgBox<'static, GOrdKept>) -> Result<OrderPin, SiftError> {
    unsafe {
        let parent = gkept_context()?;
        crate::leaf::write_buffer_hooks::MemoryContextSetParent(k.cx, parent.as_ptr());
        let frees = |k: &GOrdKept| k.free.as_ref().is_some_and(|f| !f.is_empty());
        for i in 0..GKEPT_N {
            let Some(mut entry) = GKEPT.with(|slots| slots[i].get()) else { continue };
            let e = entry.as_mut();
            if (e.db, e.rel, e.leaf, e.gleaf, e.collid) == (k.db, k.rel, k.leaf, k.gleaf, k.collid)
                && (k.gleaf < 0 || e.gval == k.gval)
                && frees(e) == frees(&k)
            {
                gkept_drop(e);
            }
        }
        let (slot, prev) = GKEPT.with(|slots| {
            let age = |i: usize| slots[i].get().map(|p| p.as_ref().used);
            let i = (1..GKEPT_N).fold(0, |old, i| if age(i) < age(old) { i } else { old });
            (i, slots[i].take())
        });
        if let Some(mut prev) = prev {
            gkept_drop(prev.as_mut());
        }
        k.kept = true;
        // The slot owns the record until its context goes, which `gkept_drop` does after it left the slot.
        let k = k.leak();
        GKEPT.with(|slots| slots[slot].set(Some(NonNull::from(&mut *k))));
        Ok(OrderPin::pin(k))
    }
}
/// A record of the order `g`, which the context `cx` holds, that later statements can use.
unsafe fn gkept_new(
    src: &SiftColSourceC,
    cx: McxtRef<'static>,
    g: NonNull<core::cell::RefCell<ColGOrdMemC>>,
    of: MemKey,
    collid: u32,
) -> Result<PgBox<'static, GOrdKept>, SiftError> {
    unsafe {
        let loc = src.storage().locator();
        let kept = GOrdKept {
            cx: cx.as_ptr(),
            ext_cx: ptr::null_mut(),
            db: loc.db_oid,
            rel: loc.rel_number,
            tok: None,
            leaf: of.leaf,
            gleaf: of.gleaf,
            gval: of.gval,
            collid,
            g,
            covered: None,
            nbuilt: g.as_ref().borrow().n,
            free: None,
            used: 0,
            refs: 0,
            kept: false,
        };
        cx.boxed(kept)
    }
}
pub(in crate::scan) unsafe fn store_order(
    src: &SiftColSourceC,
    cx: McxtRef<'static>,
    order: BuiltOrder,
    of: MemKey,
    collid: u32,
    free: Option<&[GFreeTokC]>,
) -> Result<OrderPin, SiftError> {
    let cache = if free.is_some() { src.dvov.is_null() } else { gkept_named(src) };
    if !cache || mcxt_mem_allocated(cx) as usize > GKEPT_BYTES {
        return Ok(OrderPin::local(order));
    }
    unsafe {
        let mut k = gkept_new(src, cx, NonNull::from(order.leak()), of, collid)?;
        if let Some(tok) = free {
            k.free = Some(cx.copy_slice(tok)?);
        } else {
            copy_wbuf_cov_and_tokens(&mut k, src, cx)?;
        }
        gkept_keep(k)
    }
}
pub(in crate::scan) fn gkept_find_free_impl(src: &SiftColSourceC, of: MemKey, tok: &[GFreeTokC]) -> Option<OrderPin> {
    if !src.dvov.is_null() {
        return None;
    }
    let loc = src.storage().locator();
    kept_matching(|k| {
        (k.db, k.rel, k.leaf, k.gleaf) == (loc.db_oid, loc.rel_number, of.leaf, of.gleaf)
            && (of.gleaf < 0 || k.gval == of.gval)
            && k.free.as_deref() == Some(tok)
    })
    .and_then(|i| GKEPT.with(|slots| slots[i].get()))
    .map(|mut entry| unsafe { OrderPin::pin(entry.as_mut()) })
}
#[inline]
fn gdirect_tok(src: &SiftColSourceC) -> u64 {
    let mut hash = DefaultHasher::new();
    src.wtok.as_deref().unwrap_or_default().hash(&mut hash);
    hash.finish()
}
fn gdirect_same(src: &SiftColSourceC, of: MemKey) -> bool {
    let (loc, tok) = (src.storage().locator(), gdirect_tok(src));
    let gd = GDIRECT.with(Cell::get);
    (gd.db, gd.rel, gd.leaf, gd.gleaf, gd.tok) == (loc.db_oid, loc.rel_number, of.leaf, of.gleaf, tok)
}
fn gdirect_count(src: &SiftColSourceC, of: MemKey) {
    if !gdirect_same(src, of) {
        let (loc, tok) = (src.storage().locator(), gdirect_tok(src));
        let (leaf, gleaf) = (of.leaf, of.gleaf);
        GDIRECT.with(|g| g.set(GDirect { db: loc.db_oid, rel: loc.rel_number, leaf, gleaf, tok, n: 0 }));
    }
    GDIRECT.with(|g| {
        let mut cur = g.get();
        cur.n += 1;
        g.set(cur);
    });
}
/// The slot of the group `val`, empty when the group has no row.
fn gpart_slot(gid: &[u32], gval: &[i64], mask: u32, val: i64) -> usize {
    let mut i = (((val as u64).wrapping_mul(11_400_714_819_323_198_485u64) >> 32) as u32 & mask) as usize;
    while gid[i] != 0 && gval[i] != val {
        i = (i + 1) & mask as usize;
    }
    i
}
/// Partitions the buffered rows by group, in `cx`; `None` when a row cannot be ordered.
fn gpart_fill(
    src: &SiftColSourceC,
    cx: McxtRef<'static>,
    leaf: c_int,
    gleaf: c_int,
) -> Result<Option<PgBox<'static, GOrdPart>>, SiftError> {
    let n = gord_mem_rows_impl(src) as usize;
    let slots = (2 * n).next_power_of_two().max(1024) as u32;
    let mask = slots - 1;
    let mut gval = ctx_slice(cx, slots as usize, 0i64)?;
    let mut gid = ctx_slice(cx, slots as usize, 0u32)?;
    let mut row = vec![u32::MAX; n + 1];
    let (mut values, mut nulls) = (vec![0u32; n + 2], vec![0u32; n + 2]);
    let (mut ng, mut at) = (0u32, 0usize);
    for bv in order_batches(src) {
        let bcols = bv.cols();
        let (v, gv) = (&bcols[leaf as usize], &bcols[gleaf as usize]);
        for (r, &kr) in (0u32..).zip(bv.tids()) {
            at += 1;
            if bv.dead(r) {
                continue;
            }
            if v.ovf.get(r) || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF || gv.ovf.get(r) {
                return Ok(None);
            }
            if gv.nulls.get(r) {
                continue;
            }
            let gkey = bv.column_keys(gleaf as usize)[r as usize];
            let s = gpart_slot(&gid, &gval, mask, gkey);
            if gid[s] == 0 {
                gval[s] = gkey;
                ng += 1;
                gid[s] = ng;
            }
            let group = gid[s] - 1;
            row[at - 1] = group;
            if v.nulls.get(r) {
                nulls[group as usize] += 1;
            } else {
                values[group as usize] += 1;
            }
        }
    }
    let mut vs = ctx_slice(cx, ng as usize + 1, 0u32)?;
    let mut ns = ctx_slice(cx, ng as usize + 1, 0u32)?;
    let (mut fv, mut fn_) = (0u32, 0u32);
    for g in 0..ng as usize {
        (vs[g], ns[g]) = (fv, fn_);
        fv += values[g];
        fn_ += nulls[g];
        (values[g], nulls[g]) = (vs[g], ns[g]);
    }
    (vs[ng as usize], ns[ng as usize]) = (fv, fn_);
    let mut pv = ctx_slice(cx, fv as usize + 1, GOrdPairC { key: 0, tid: 0 })?;
    let mut pn = ctx_slice(cx, fn_ as usize + 1, 0u64)?;
    let mut at = 0;
    for bv in order_batches(src) {
        let v = &bv.cols()[leaf as usize];
        for (r, &kr) in (0u32..).zip(bv.tids()) {
            let group = row[at];
            at += 1;
            if group == u32::MAX {
                continue;
            }
            if v.nulls.get(r) {
                let dst = &mut nulls[group as usize];
                pn[*dst as usize] = kr;
                *dst += 1;
            } else {
                let dst = &mut values[group as usize];
                pv[*dst as usize] = GOrdPairC { key: bv.column_keys(leaf as usize)[r as usize], tid: kr };
                *dst += 1;
            }
        }
    }
    let loc = src.storage().locator();
    let tok = cx.copy_slice(src.wtok.as_deref().unwrap_or_default())?;
    let (db, rel, used) = (loc.db_oid, loc.rel_number, 0);
    let cx_ptr = cx.as_ptr();
    let part = GOrdPart { cx: cx_ptr, used, db, rel, tok, leaf, gleaf, mask, gval, gid, vs, ns, pv, pn };
    Ok(Some(cx.boxed(part)?))
}
unsafe fn gpart_build(
    src: &SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
) -> Result<Option<PgBox<'static, GOrdPart>>, SiftError> {
    unsafe {
        let cx = pg::cache_create_context_in(sift_host_current_mcxt(), c"sift cache write buffer groups".as_ptr())?;
        let built = gpart_fill(src, sift_pg_base::pg::context(cx), leaf, gleaf).and_then(|part| {
            if part.is_some() {
                sift_cache_adopt_in(cx, gkept_context()?.as_ptr());
            }
            Ok(part)
        });
        if !matches!(built, Ok(Some(_))) {
            sift_cache_delete_context(cx);
        }
        built
    }
}
/// The partition of the buffered rows by group, built when the same pair is asked often enough.
unsafe fn gpart_order(src: &SiftColSourceC, of: MemKey, cx: McxtRef<'static>) -> Result<Option<BuiltOrder>, SiftError> {
    unsafe {
        if !gkept_named(src) {
            return Ok(None);
        }
        let loc = src.storage().locator();
        let wtok = src.wtok.as_deref().unwrap_or_default();
        if let Some(mut part) = GPART.with(Cell::get)
            && let p = part.as_mut()
            && (p.db, p.rel, p.leaf, p.gleaf) == (loc.db_oid, loc.rel_number, of.leaf, of.gleaf)
            && *p.tok == *wtok
        {
            p.used = crate::host::sift_cache_tick();
            return gord_mem_part(p, of, cx).map(Some);
        }
        if !gdirect_same(src, of)
            || GDIRECT.with(Cell::get).n < GPART_AFTER
            || gord_mem_rows_impl(src) > (GKEPT_BYTES / 64) as u64
        {
            return Ok(None);
        }
        gpart_free();
        let Some(mut part) = gpart_build(src, of.leaf, of.gleaf)? else { return Ok(None) };
        part.used = crate::host::sift_cache_tick();
        let part = part.leak();
        GPART.with(|slot| slot.set(Some(NonNull::from(&mut *part))));
        gord_mem_part(part, of, cx).map(Some)
    }
}
fn gord_mem_part(p: &GOrdPart, of: MemKey, cx: McxtRef<'static>) -> Result<BuiltOrder, SiftError> {
    let s = gpart_slot(&p.gid, &p.gval, p.mask, of.gval);
    let (values, nulls) = match p.gid[s] {
        0 => (&[][..], &[][..]),
        id => {
            let g = id as usize - 1;
            (&p.pv[p.vs[g] as usize..p.vs[g + 1] as usize], &p.pn[p.ns[g] as usize..p.ns[g + 1] as usize])
        }
    };
    let mut sorted = PgVec::with_capacity_in(cx, nulls.len())?;
    sorted.extend_from_slice(nulls)?;
    sorted.sort_unstable();
    ColGOrdMemC::build(cx, of, values, sorted.iter().copied(), None)
}
pub(crate) unsafe fn gord_mem_impl(
    src: &mut SiftColSourceC,
    of: MemKey,
    rows: u64,
    v: c_int,
    collid: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let MemKey { leaf, gleaf, gval } = of;
        let vi = v as usize;
        let non_c = collid != 0 && !collate_is_c(collid);
        if gord_mem_rows_impl(src) > cgord_mem_cap(non_c, rows) {
            src.gmem[vi] = None;
            return Ok(false);
        }
        if let Some(g) = src.gmem[vi].as_ref().map(|cell| cell.borrow())
            && (g.leaf, g.gleaf) == (leaf, gleaf)
            && (gleaf < 0 || g.gval == gval)
            && g.text.is_some() == (collid != 0)
        {
            return Ok(true);
        }
        if let Some(pin) = gkept_current(src, of, collid)? {
            src.gmem[vi] = Some(pin);
            return Ok(true);
        }
        if let Some(cx) = src.gmem[vi].as_ref().map(|cell| cell.borrow().own).filter(|cx| !cx.is_null()) {
            src.gmem[vi] = None;
            sift_r3_mcxt_delete(cx);
        }
        let gcx = gorder_cx_impl(src)?;
        let cx = sift_pg_base::pg::context(allocset_create(Some(&*gcx), c"sift cache write buffer order")?.into_raw());
        if collid == 0
            && gleaf >= 0
            && let Some(mut order) = gpart_order(src, of, cx)?
        {
            order.get_mut().own = cx.as_ptr();
            src.gmem[vi] = Some(OrderPin::local(order));
            return Ok(true);
        }
        let order = if collid != 0 { gord_mem_text_impl(src, leaf, collid, cx)? } else { gord_mem_num(src, of, cx)? };
        let Some(order) = order else {
            src.gmem[vi] = None;
            sift_r3_mcxt_delete(cx.as_ptr());
            return Ok(false);
        };
        gkept_stat_bump(2);
        if gleaf >= 0 && gkept_named(src) {
            gdirect_count(src, of);
        }
        src.gmem[vi] = Some(store_order(src, cx, order, of, collid, None)?);
        Ok(true)
    }
}
