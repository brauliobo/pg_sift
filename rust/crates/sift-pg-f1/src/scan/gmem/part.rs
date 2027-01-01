use super::*;
use crate::leaf::pg;
use crate::scan::gorder::ColGOrdMemC;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::RelFields;
use std::hash::{DefaultHasher, Hash, Hasher};
unsafe fn gkept_current<'a>(
    src: &mut SiftColSourceC,
    of: MemKey,
    collid: u32,
) -> Result<Option<&'a mut GOrdKept>, SiftError> {
    unsafe {
        let Some(k) = gkept_find(src, of, collid) else { return Ok(None) };
        let wtok = opt_slice(src.wtok, src.nwtok as usize);
        if k.tok.as_deref().is_some_and(|t| t.iter().map(|t| t.fills).eq(wtok.iter().map(|t| t.fills))) {
            gkept_stat_bump(0);
            return Ok(Some(k));
        }
        if k.refs == 0 && gkept_extend(src, k)? {
            return Ok(Some(k));
        }
        gkept_drop(k);
        Ok(None)
    }
}
unsafe fn gkept_keep<'a>(mut k: PgBox<'static, GOrdKept>) -> Result<&'a mut GOrdKept, SiftError> {
    unsafe {
        let parent = gkept_context()?;
        crate::leaf::write_buffer_hooks::MemoryContextSetParent(k.cx, parent.as_ptr());
        let frees = |k: &GOrdKept| k.free.as_ref().is_some_and(|f| !f.is_empty());
        for e in GKEPT.iter().filter_map(kept_in) {
            if (e.db, e.rel, e.leaf, e.gleaf, e.collid) == (k.db, k.rel, k.leaf, k.gleaf, k.collid)
                && (k.gleaf < 0 || e.gval == k.gval)
                && frees(e) == frees(&k)
            {
                gkept_drop(e);
            }
        }
        let slot = GKEPT
            .iter()
            .find(|slot| slot.load(Ordering::Relaxed).is_null())
            .or_else(|| GKEPT.iter().min_by_key(|slot| kept_in(slot).map_or(0, |e| e.used)))
            .unwrap_or(&GKEPT[0]);
        if let Some(prev) = kept_in(slot) {
            gkept_drop(prev);
        }
        k.kept = true;
        // The slot owns the record until its context goes, which `gkept_drop` does after it left the slot.
        let k = k.into_raw();
        slot.store(k, Ordering::Relaxed);
        Ok(&mut *k)
    }
}
/// A record of the order `g`, which the context `cx` holds, that later statements can use.
unsafe fn gkept_new(
    src: &SiftColSourceC,
    cx: McxtRef<'static>,
    g: NonNull<ColGOrdMemC>,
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
            nbuilt: g.as_ref().n,
            free: None,
            used: 0,
            refs: 0,
            kept: false,
        };
        cx.boxed(kept)
    }
}
unsafe fn gkept_store(
    src: &mut SiftColSourceC,
    cx: McxtRef<'static>,
    of: MemKey,
    collid: u32,
    v: usize,
) -> Result<(), SiftError> {
    unsafe {
        let Some(g) = NonNull::new(src.gmem[v]) else { return Ok(()) };
        if !gkept_named(src) || mcxt_mem_allocated(cx) as usize > GKEPT_BYTES {
            return Ok(());
        }
        let mut k = gkept_new(src, cx, g, of, collid)?;
        copy_wbuf_cov_and_tokens(&mut k, src, cx)?;
        let k = gkept_keep(k)?;
        src.gmem[v] = gkept_use_impl(src, k)?.as_ptr();
        Ok(())
    }
}
pub(crate) unsafe fn gkept_find_free_impl<'a>(
    src: &SiftColSourceC,
    of: MemKey,
    tok: &[GFreeTokC],
) -> Option<&'a mut GOrdKept> {
    if !src.dvov.is_null() {
        return None;
    }
    let loc = src.storage().locator();
    GKEPT.iter().filter_map(kept_in).find(|k| {
        (k.db, k.rel, k.leaf, k.gleaf) == (loc.db_oid, loc.rel_number, of.leaf, of.gleaf)
            && (of.gleaf < 0 || k.gval == of.gval)
            && k.free.as_deref() == Some(tok)
    })
}
pub(crate) unsafe fn gkept_store_free_impl(
    src: &mut SiftColSourceC,
    cx: McxtRef<'static>,
    g: PgBox<'static, ColGOrdMemC>,
    of: MemKey,
    tok: &[GFreeTokC],
    v: usize,
) -> Result<(), SiftError> {
    unsafe {
        if mcxt_mem_allocated(cx) as usize > GKEPT_BYTES || !src.dvov.is_null() {
            src.gfmem[v] = g.into_raw();
            return Ok(());
        }
        let g = NonNull::new_unchecked(g.into_raw());
        let mut k = gkept_new(src, cx, g, of, 0)?;
        k.free = Some(cx.copy_slice(tok)?);
        let k = gkept_keep(k)?;
        src.gfmem[v] = gkept_use_impl(src, k)?.as_ptr();
        Ok(())
    }
}
#[inline]
unsafe fn gdirect_tok(src: &SiftColSourceC) -> u64 {
    unsafe {
        let mut hash = DefaultHasher::new();
        opt_slice(src.wtok, src.nwtok as usize).hash(&mut hash);
        hash.finish()
    }
}
unsafe fn gdirect_same(src: &SiftColSourceC, of: MemKey) -> bool {
    let (loc, tok) = unsafe { (src.storage().locator(), gdirect_tok(src)) };
    let gd = GDIRECT.with(Cell::get);
    (gd.db, gd.rel, gd.leaf, gd.gleaf, gd.tok) == (loc.db_oid, loc.rel_number, of.leaf, of.gleaf, tok)
}
unsafe fn gdirect_count(src: &SiftColSourceC, of: MemKey) {
    unsafe {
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
unsafe fn gpart_fill(
    src: &SiftColSourceC,
    cx: McxtRef<'static>,
    leaf: c_int,
    gleaf: c_int,
) -> Result<Option<PgBox<'static, GOrdPart>>, SiftError> {
    unsafe {
        let n = gord_mem_rows_impl(src) as usize;
        let slots = (2 * n).next_power_of_two().max(1024) as u32;
        let mask = slots - 1;
        let mut gval = ctx_slice(cx, slots as usize, 0i64)?;
        let mut gid = ctx_slice(cx, slots as usize, 0u32)?;
        let mut row = vec![u32::MAX; n + 1];
        let (mut values, mut nulls) = (vec![0u32; n + 2], vec![0u32; n + 2]);
        let sv = crate::abi::F1SourceView::from_ref(src);
        let (mut ng, mut at) = (0u32, 0usize);
        for cm in sv.mems() {
            let bv = crate::abi::F1BatchView::from_ref(&*cm.b);
            let b = bv.raw();
            let bcols = bv.cols();
            let (v, gv) = (&bcols[leaf as usize], &bcols[gleaf as usize]);
            for (r, &kr) in (0u32..).zip(bv.tids()) {
                at += 1;
                if cbatch_dead(b, r) {
                    continue;
                }
                if bit_test(v.ovf, r) || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF || bit_test(gv.ovf, r) {
                    return Ok(None);
                }
                if bit_test(gv.nulls, r) {
                    continue;
                }
                let gkey = *gv.key.add(r as usize);
                let s = gpart_slot(&gid, &gval, mask, gkey);
                if gid[s] == 0 {
                    gval[s] = gkey;
                    ng += 1;
                    gid[s] = ng;
                }
                let group = gid[s] - 1;
                row[at - 1] = group;
                if bit_test(v.nulls, r) {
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
        for cm in sv.mems() {
            let bv = crate::abi::F1BatchView::from_ref(&*cm.b);
            let v = &bv.cols()[leaf as usize];
            for (r, &kr) in (0u32..).zip(bv.tids()) {
                let group = row[at];
                at += 1;
                if group == u32::MAX {
                    continue;
                }
                if bit_test(v.nulls, r) {
                    let dst = &mut nulls[group as usize];
                    pn[*dst as usize] = kr;
                    *dst += 1;
                } else {
                    let dst = &mut values[group as usize];
                    pv[*dst as usize] = GOrdPairC { key: *v.key.add(r as usize), tid: kr };
                    *dst += 1;
                }
            }
        }
        let loc = src.storage().locator();
        let tok = cx.copy_slice(opt_slice(src.wtok, src.nwtok.max(0) as usize))?;
        let (db, rel, used) = (loc.db_oid, loc.rel_number, 0);
        let cx_ptr = cx.as_ptr();
        let part = GOrdPart { cx: cx_ptr, used, db, rel, tok, leaf, gleaf, mask, gval, gid, vs, ns, pv, pn };
        Ok(Some(cx.boxed(part)?))
    }
}
unsafe fn gpart_build<'a>(
    src: &SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
) -> Result<Option<&'a mut GOrdPart>, SiftError> {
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
        // The partition goes with its context, which `gpart_free` deletes.
        Ok(built?.map(|part| &mut *part.into_raw()))
    }
}
/// The partition of the buffered rows by group, built when the same pair is asked often enough.
unsafe fn gpart_get<'a>(src: &SiftColSourceC, of: MemKey) -> Result<Option<&'a GOrdPart>, SiftError> {
    unsafe {
        if !gkept_named(src) {
            return Ok(None);
        }
        let loc = src.storage().locator();
        let wtok = opt_slice(src.wtok, src.nwtok as usize);
        if let Some(p) = GPART.load(Ordering::Relaxed).as_mut()
            && (p.db, p.rel, p.leaf, p.gleaf) == (loc.db_oid, loc.rel_number, of.leaf, of.gleaf)
            && *p.tok == *wtok
        {
            p.used = crate::host::sift_cache_tick();
            return Ok(Some(p));
        }
        if !gdirect_same(src, of)
            || GDIRECT.with(Cell::get).n < GPART_AFTER
            || gord_mem_rows_impl(src) > (GKEPT_BYTES / 64) as u64
        {
            return Ok(None);
        }
        gpart_free();
        let Some(part) = gpart_build(src, of.leaf, of.gleaf)? else { return Ok(None) };
        GPART.store(part, Ordering::Relaxed);
        part.used = crate::host::sift_cache_tick();
        Ok(Some(part))
    }
}
unsafe fn gord_mem_part(
    src: &mut SiftColSourceC,
    p: &GOrdPart,
    of: MemKey,
    v: usize,
    cx: McxtRef<'static>,
) -> Result<(), SiftError> {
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
    src.gmem[v] = ColGOrdMemC::build(cx, of, values, sorted.iter().copied(), None)?.into_raw();
    Ok(())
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
            src.gmem[vi] = ptr::null_mut();
            return Ok(false);
        }
        if let Some(g) = src.gmem[vi].as_ref()
            && (g.leaf, g.gleaf) == (leaf, gleaf)
            && (gleaf < 0 || g.gval == gval)
            && g.text.is_some() == (collid != 0)
        {
            return Ok(true);
        }
        if let Some(k) = gkept_current(src, of, collid)? {
            src.gmem[vi] = gkept_use_impl(src, k)?.as_ptr();
            if mcxt_mem_allocated(sift_pg_base::pg::context(k.cx)) as usize > GKEPT_BYTES {
                gkept_drop(k);
            }
            return Ok(true);
        }
        if let Some(g) = src.gmem[vi].as_ref().filter(|g| !g.own.is_null()) {
            sift_r3_mcxt_delete(g.own);
            src.gmem[vi] = ptr::null_mut();
        }
        let gcx = gorder_cx_impl(src)?;
        let cx = sift_pg_base::pg::context(allocset_create(gcx.as_ptr(), c"sift cache write buffer order")?);
        if collid == 0
            && gleaf >= 0
            && let Some(part) = gpart_get(src, of)?
        {
            gord_mem_part(src, part, of, vi, cx)?;
            if let Some(g) = src.gmem[vi].as_mut() {
                g.own = cx.as_ptr();
            }
            return Ok(true);
        }
        let ok =
            if collid != 0 { gord_mem_text_impl(src, leaf, collid, vi, cx)? } else { gord_mem_num(src, of, vi, cx)? };
        if !ok {
            src.gmem[vi] = ptr::null_mut();
            sift_r3_mcxt_delete(cx.as_ptr());
            return Ok(false);
        }
        gkept_stat_bump(2);
        if gleaf >= 0 && gkept_named(src) {
            gdirect_count(src, of);
        }
        gkept_store(src, cx, of, collid, vi)?;
        Ok(true)
    }
}
