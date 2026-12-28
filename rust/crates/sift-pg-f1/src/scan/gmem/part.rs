use super::*;
use sift_abi::ffi::CRelFileLocator;
unsafe fn gkept_current(
    src: *mut crate::abi::src::SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    collid: u32,
    err: &mut SiftErrBuf,
) -> Result<*mut GOrdKept, SiftStatus> {
    unsafe {
        let k = gkept_find(src, leaf, gleaf, gval, collid);
        if k.is_null() {
            return Ok(ptr::null_mut());
        }
        let wtok: *const SiftCWbufTokenC = src_field(src, CS_OFF_WTOK);
        let mut same = true;
        for t in 0..(*k).ntok as usize {
            if (*(*k).tok.add(t)).fills != (*wtok.add(t)).fills {
                same = false;
                break;
            }
        }
        if same {
            gkept_stat_bump(0);
            return Ok(k);
        }
        if (*k).refs == 0 && gkept_extend(src, k, err)? {
            return Ok(k);
        }
        gkept_drop(k, err)?;
        Ok(ptr::null_mut())
    }
}
unsafe fn gkept_keep(k: *mut GOrdKept, err: &mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe {
        let parent = gkept_context(err)?;
        crate::leaf::write_buffer_hooks::MemoryContextSetParent((*k).cx, parent);
        for slot in &GKEPT {
            let e = slot.load(Ordering::Relaxed);
            if !e.is_null()
                && (*e).db == (*k).db
                && (*e).rel == (*k).rel
                && (*e).leaf == (*k).leaf
                && (*e).gleaf == (*k).gleaf
                && ((*k).gleaf < 0 || (*e).gval == (*k).gval)
                && (*e).collid == (*k).collid
                && ((*e).nfree > 0) == ((*k).nfree > 0)
            {
                gkept_drop(e, err)?;
            }
        }
        let mut slot_i = 0usize;
        for (i, slot) in GKEPT.iter().enumerate() {
            let e = slot.load(Ordering::Relaxed);
            if e.is_null() {
                slot_i = i;
                break;
            }
            let cur = GKEPT[slot_i].load(Ordering::Relaxed);
            if !cur.is_null() && (*e).used < (*cur).used {
                slot_i = i;
            }
        }
        let prev = GKEPT[slot_i].load(Ordering::Relaxed);
        if !prev.is_null() {
            gkept_drop(prev, err)?;
        }
        GKEPT[slot_i].store(k, Ordering::Relaxed);
        (*k).kept = true;
        Ok(())
    }
}
struct GkeptNewArgs<'a0> {
    src: *const crate::abi::src::SiftColSourceC,
    cx: *mut HostMemCtx,
    g: *mut ColGOrdMemC,
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    collid: u32,
    err: &'a0 mut SiftErrBuf,
}
unsafe fn gkept_new(
    GkeptNewArgs {
        src,
        cx,
        g,
        leaf,
        gleaf,
        gval,
        collid,
        err,
    }: GkeptNewArgs<'_>,
) -> Result<*mut GOrdKept, SiftStatus> {
    unsafe {
        let mut kp = ptr::null_mut();
        check_status(alloc_zero_in_try(cx, size_of::<GOrdKept>(), &mut kp, err))?;
        let (k, mut loc) = (kp as *mut GOrdKept, CRelFileLocator::default());
        rel_locator_from_src(src, &mut loc);
        (*k).cx = cx;
        (*k).db = loc.db_oid;
        (*k).rel = loc.rel_number;
        (*k).leaf = leaf;
        (*k).gleaf = gleaf;
        (*k).gval = gval;
        (*k).collid = collid;
        (*k).g = g;
        (*k).nbuilt = (*g).n;
        Ok(k)
    }
}
struct GkeptStoreArgs<'a0> {
    src: *mut crate::abi::src::SiftColSourceC,
    cx: *mut HostMemCtx,
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    collid: u32,
    v: usize,
    err: &'a0 mut SiftErrBuf,
}
unsafe fn gkept_store(
    GkeptStoreArgs {
        src,
        cx,
        leaf,
        gleaf,
        gval,
        collid,
        v,
        err,
    }: GkeptStoreArgs<'_>,
) -> Result<(), SiftStatus> {
    unsafe {
        if !gkept_named(src) || mcxt_mem_allocated(cx) as usize > GKEPT_BYTES {
            return Ok(());
        }
        let g = *src_field_mut::<*mut ColGOrdMemC>(src, CS_OFF_GMEM).add(v);
        let k = gkept_new(GkeptNewArgs {
            src,
            cx,
            g,
            leaf,
            gleaf,
            gval,
            collid,
            err,
        })?;
        let (nmem, cb, cn, nwtok, tok) = copy_wbuf_cov_and_tokens(src, cx, err)?;
        (*k).ntok = nwtok;
        (*k).tok = tok;
        (*k).ncov = nmem;
        (*k).cb = cb;
        (*k).cn = cn;
        gkept_keep(k, err)?;
        *src_field_mut::<*mut ColGOrdMemC>(src, CS_OFF_GMEM).add(v) = gkept_use_impl(src, k, err)?;
        Ok(())
    }
}
pub(crate) unsafe fn gkept_find_free_impl(
    src: *const crate::abi::src::SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    tok: *const GFreeTokC,
    n: c_int,
) -> *mut GOrdKept {
    unsafe {
        if !src_field::<*const c_void>(src, CS_OFF_DVOV).is_null() {
            return ptr::null_mut();
        }
        let mut loc = CRelFileLocator::default();
        rel_locator_from_src(src, &mut loc);
        let want = core::slice::from_raw_parts(tok, n as usize);
        for slot in &GKEPT {
            let k = slot.load(Ordering::Relaxed);
            if !k.is_null()
                && (*k).nfree == n
                && (*k).db == loc.db_oid
                && (*k).rel == loc.rel_number
                && (*k).leaf == leaf
                && (*k).gleaf == gleaf
                && (gleaf < 0 || (*k).gval == gval)
                && core::slice::from_raw_parts((*k).ftok, n as usize) == want
            {
                return k;
            }
        }
        ptr::null_mut()
    }
}
pub(crate) struct GkeptStoreFreeImplArgs<'a0> {
    pub(crate) src: *mut crate::abi::src::SiftColSourceC,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) g: *mut ColGOrdMemC,
    pub(crate) leaf: c_int,
    pub(crate) gleaf: c_int,
    pub(crate) gval: i64,
    pub(crate) tok: *const GFreeTokC,
    pub(crate) n: c_int,
    pub(crate) v: c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn gkept_store_free_impl(
    GkeptStoreFreeImplArgs {
        src,
        cx,
        g,
        leaf,
        gleaf,
        gval,
        tok,
        n,
        v,
        err,
    }: GkeptStoreFreeImplArgs<'_>,
) -> Result<(), SiftStatus> {
    unsafe {
        let gfmem = src_field_mut::<*mut ColGOrdMemC>(src, CS_OFF_GFMEM);
        if mcxt_mem_allocated(cx) as usize > GKEPT_BYTES
            || !src_field::<*const c_void>(src, CS_OFF_DVOV).is_null()
        {
            *gfmem.add(v as usize) = g;
            return Ok(());
        }
        let k = gkept_new(GkeptNewArgs {
            src,
            cx,
            g,
            leaf,
            gleaf,
            gval,
            collid: 0,
            err,
        })?;
        (*k).nfree = n;
        let mut fp = ptr::null_mut();
        check_status(alloc_in_try(
            cx,
            n as usize * size_of::<GFreeTokC>(),
            &mut fp,
            err,
        ))?;
        (*k).ftok = fp as *mut GFreeTokC;
        ptr::copy_nonoverlapping(tok, (*k).ftok, n as usize);
        gkept_keep(k, err)?;
        *gfmem.add(v as usize) = gkept_use_impl(src, k, err)?;
        Ok(())
    }
}
#[inline]
unsafe fn gdirect_tok(src: *const crate::abi::src::SiftColSourceC) -> u64 {
    unsafe {
        let nwtok: c_int = src_field(src, CS_OFF_NWTOK);
        let wtok: *const SiftCWbufTokenC = src_field(src, CS_OFF_WTOK);
        sift_host_hash_bytes_ext(
            wtok as *const u8,
            (nwtok as usize) * size_of::<SiftCWbufTokenC>(),
            nwtok as u64,
        )
    }
}
unsafe fn gdirect_same(
    src: *const crate::abi::src::SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
) -> bool {
    let mut loc = CRelFileLocator::default();
    let tok = unsafe {
        rel_locator_from_src(src, &mut loc);
        gdirect_tok(src)
    };
    let gd = GDIRECT.with(Cell::get);
    gd.db == loc.db_oid
        && gd.rel == loc.rel_number
        && gd.leaf == leaf
        && gd.gleaf == gleaf
        && gd.tok == tok
}
unsafe fn gdirect_count(src: *const crate::abi::src::SiftColSourceC, leaf: c_int, gleaf: c_int) {
    unsafe {
        if !gdirect_same(src, leaf, gleaf) {
            let mut loc = CRelFileLocator::default();
            let tok = {
                rel_locator_from_src(src, &mut loc);
                gdirect_tok(src)
            };
            GDIRECT.with(|g| {
                g.set(GDirect {
                    db: loc.db_oid,
                    rel: loc.rel_number,
                    leaf,
                    gleaf,
                    tok,
                    n: 0,
                });
            });
        }
        GDIRECT.with(|g| {
            let mut cur = g.get();
            cur.n += 1;
            g.set(cur);
        });
    }
}
#[inline]
unsafe fn gpart_slot(p: *const GOrdPart, val: i64) -> usize {
    unsafe {
        let mut i = (((val as u64).wrapping_mul(11_400_714_819_323_198_485u64) >> 32) as u32
            & (*p).mask) as usize;
        while *(*p).gid.add(i) != 0 && *(*p).gval.add(i) != val {
            i = (i + 1) & (*p).mask as usize;
        }
        i
    }
}
#[inline]
fn gpart_isnull(v: &SiftCValsC, r: u32) -> bool {
    unsafe { bit_test(v.nulls, r) }
}
unsafe fn gpart_build(
    src: *mut crate::abi::src::SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
    err: &mut SiftErrBuf,
) -> Result<*mut GOrdPart, SiftStatus> {
    unsafe {
        let n = gord_mem_rows_impl(src) as usize;
        let mut cx = ptr::null_mut();
        check_status(cache_create_in_try(
            sift_host_current_mcxt(),
            c"sift cache write buffer groups".as_ptr(),
            &mut cx,
            err,
        ))?;
        let body = (|| -> Result<*mut GOrdPart, SiftStatus> {
            let mut slots = 1024u32;
            while (slots as usize) < 2 * n {
                slots *= 2;
            }
            let p = crate::common::alloc_zero_in_typed::<GOrdPart>(cx, 1, err)?;
            let row = crate::common::alloc_in_typed::<u32>(cx, n + 1, err)?;
            let cv = crate::common::alloc_zero_in_typed::<u32>(cx, n + 2, err)?;
            let cn = crate::common::alloc_zero_in_typed::<u32>(cx, n + 2, err)?;
            let (rowp, cvp, cnp) = (
                row.cast::<c_void>(),
                cv.cast::<c_void>(),
                cn.cast::<c_void>(),
            );
            let mut loc = CRelFileLocator::default();
            rel_locator_from_src(src, &mut loc);
            (*p).cx = cx;
            (*p).db = loc.db_oid;
            (*p).rel = loc.rel_number;
            (*p).leaf = leaf;
            (*p).gleaf = gleaf;
            (*p).mask = slots - 1;
            (*p).gval = crate::common::alloc_in_typed::<i64>(cx, slots as usize, err)?;
            (*p).gid = crate::common::alloc_zero_in_typed::<u32>(cx, slots as usize, err)?;
            let nmem: c_int = src_field(src, CS_OFF_NMEM);
            let mem: *const ColMemC = src_field(src, CS_OFF_MEM);
            let (mut ng, mut at) = (0u32, 0usize);
            for i in 0..nmem as usize {
                let b = &*(*mem.add(i)).b;
                let v = b.col.add(leaf as usize);
                let gv = b.col.add(gleaf as usize);
                for r in 0..b.nrows {
                    if cbatch_dead(b, r) {
                        *row.add(at) = u32::MAX;
                        at += 1;
                        continue;
                    }
                    if bit_test((*v).ovf, r)
                        || (*b.keys.add(r as usize) & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF
                        || bit_test((*gv).ovf, r)
                    {
                        return Ok(ptr::null_mut());
                    }
                    if gpart_isnull(&*(gv), r) {
                        *row.add(at) = u32::MAX;
                        at += 1;
                        continue;
                    }
                    let gkey = *(*gv).key.add(r as usize);
                    let s = gpart_slot(p, gkey);
                    if *(*p).gid.add(s) == 0 {
                        *(*p).gval.add(s) = gkey;
                        ng += 1;
                        *(*p).gid.add(s) = ng;
                    }
                    let gid = *(*p).gid.add(s) - 1;
                    *row.add(at) = gid;
                    if gpart_isnull(&*(v), r) {
                        *cn.add(gid as usize) += 1;
                    } else {
                        *cv.add(gid as usize) += 1;
                    }
                    at += 1;
                }
            }
            (*p).vs = crate::common::alloc_in_typed::<u32>(cx, ng as usize + 1, err)?;
            (*p).ns = crate::common::alloc_in_typed::<u32>(cx, ng as usize + 1, err)?;
            let (mut fv, mut fn_) = (0u32, 0u32);
            for g in 0..ng as usize {
                *(*p).vs.add(g) = fv;
                *(*p).ns.add(g) = fn_;
                fv += *cv.add(g);
                fn_ += *cn.add(g);
                *cv.add(g) = *(*p).vs.add(g);
                *cn.add(g) = *(*p).ns.add(g);
            }
            *(*p).vs.add(ng as usize) = fv;
            *(*p).ns.add(ng as usize) = fn_;
            (*p).pv = crate::common::alloc_in_typed::<GOrdPairC>(cx, fv as usize + 1, err)?;
            (*p).pn = crate::common::alloc_in_typed::<GOrdPairC>(cx, fn_ as usize + 1, err)?;
            at = 0;
            for i in 0..nmem as usize {
                let b = &*(*mem.add(i)).b;
                let v = b.col.add(leaf as usize);
                for r in 0..b.nrows {
                    let gid = *row.add(at);
                    at += 1;
                    if gid == u32::MAX {
                        continue;
                    }
                    let kr = *b.keys.add(r as usize);
                    if gpart_isnull(&*(v), r) {
                        let dst = *cn.add(gid as usize) as usize;
                        *cn.add(gid as usize) += 1;
                        *(*p).pn.add(dst) = GOrdPairC { key: 0, tid: kr };
                    } else {
                        let dst = *cv.add(gid as usize) as usize;
                        *cv.add(gid as usize) += 1;
                        *(*p).pv.add(dst) = GOrdPairC {
                            key: *(*v).key.add(r as usize),
                            tid: kr,
                        };
                    }
                }
            }
            let _ = pfree_try(rowp, err);
            let _ = pfree_try(cvp, err);
            let _ = pfree_try(cnp, err);
            let nwtok: c_int = src_field(src, CS_OFF_NWTOK);
            let tok = crate::common::alloc_in_typed::<SiftCWbufTokenC>(cx, nwtok as usize, err)?;
            (*p).ntok = nwtok;
            (*p).tok = tok;
            ptr::copy_nonoverlapping(
                src_field::<*const SiftCWbufTokenC>(src, CS_OFF_WTOK),
                (*p).tok,
                nwtok as usize,
            );
            let parent = gkept_context(err)?;
            sift_cache_adopt_in(cx, parent);
            Ok(p)
        })();
        match body {
            Ok(p) if !p.is_null() => Ok(p),
            Ok(_) => {
                sift_cache_delete_context(cx);
                Ok(ptr::null_mut())
            }
            Err(s) => {
                sift_cache_delete_context(cx);
                Err(s)
            }
        }
    }
}
unsafe fn gpart_get(
    src: *mut crate::abi::src::SiftColSourceC,
    leaf: c_int,
    gleaf: c_int,
    err: &mut SiftErrBuf,
) -> Result<*mut GOrdPart, SiftStatus> {
    unsafe {
        if !gkept_named(src) {
            return Ok(ptr::null_mut());
        }
        let p = GPART.load(Ordering::Relaxed);
        let mut loc = CRelFileLocator::default();
        rel_locator_from_src(src, &mut loc);
        let nwtok: c_int = src_field(src, CS_OFF_NWTOK);
        let wtok: *const SiftCWbufTokenC = src_field(src, CS_OFF_WTOK);
        if !p.is_null()
            && (*p).db == loc.db_oid
            && (*p).rel == loc.rel_number
            && (*p).leaf == leaf
            && (*p).gleaf == gleaf
            && (*p).ntok == nwtok
            && core::slice::from_raw_parts(
                (*p).tok as *const u8,
                nwtok as usize * size_of::<SiftCWbufTokenC>(),
            ) == core::slice::from_raw_parts(
                wtok as *const u8,
                nwtok as usize * size_of::<SiftCWbufTokenC>(),
            )
        {
            (*p).used = crate::host::sift_cache_tick();
            return Ok(p);
        }
        if !gdirect_same(src, leaf, gleaf)
            || GDIRECT.with(Cell::get).n < GPART_AFTER
            || gord_mem_rows_impl(src) > (GKEPT_BYTES / 64) as u64
        {
            return Ok(ptr::null_mut());
        }
        gpart_free(err)?;
        let np = gpart_build(src, leaf, gleaf, err)?;
        GPART.store(np, Ordering::Relaxed);
        if !np.is_null() {
            (*np).used = crate::host::sift_cache_tick();
        }
        Ok(np)
    }
}
struct GordMemPartArgs<'a0> {
    src: *mut crate::abi::src::SiftColSourceC,
    p: *const GOrdPart,
    leaf: c_int,
    gleaf: c_int,
    gval: i64,
    v: usize,
    mc: *mut HostMemCtx,
    err: &'a0 mut SiftErrBuf,
}
unsafe fn gord_mem_part(
    GordMemPartArgs {
        src,
        p,
        leaf,
        gleaf,
        gval,
        v,
        mc,
        err,
    }: GordMemPartArgs<'_>,
) -> Result<(), SiftStatus> {
    unsafe {
        let s = gpart_slot(p, gval);
        let (mut nv, mut nn, mut g) = (0u32, 0u32, 0usize);
        if *(*p).gid.add(s) != 0 {
            g = (*(*p).gid.add(s) - 1) as usize;
            nv = *(*p).vs.add(g + 1) - *(*p).vs.add(g);
            nn = *(*p).ns.add(g + 1) - *(*p).ns.add(g);
        }
        let (pv, pn) = alloc_pair_scratch(nv as usize, nn as usize, err)?;
        let pnp = pn.cast::<c_void>();
        if nv > 0 {
            ptr::copy_nonoverlapping((*p).pv.add(*(*p).vs.add(g) as usize), pv, nv as usize);
        }
        if nn > 0 {
            ptr::copy_nonoverlapping((*p).pn.add(*(*p).ns.add(g) as usize), pn, nn as usize);
        }
        let mem = {
            let __a = GordMemMakeImplArgs::new(pn, nn, err);
            gord_mem_make_impl(leaf, gleaf, gval, mc, pv, nv, __a)
        }?;
        *src_field_mut::<*mut ColGOrdMemC>(src, CS_OFF_GMEM).add(v) = mem;
        let _ = pfree_try(pnp, err);
        Ok(())
    }
}
pub(crate) struct GordMemImplArgs<'a0> {
    pub(crate) src: *mut crate::abi::src::SiftColSourceC,
    pub(crate) leaf: c_int,
    pub(crate) rows: u64,
    pub(crate) gleaf: c_int,
    pub(crate) gval: i64,
    pub(crate) v: c_int,
    pub(crate) collid: u32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn gord_mem_impl(
    GordMemImplArgs {
        src,
        leaf,
        rows,
        gleaf,
        gval,
        v,
        collid,
        err,
    }: GordMemImplArgs<'_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let vi = v as usize;
        let gmem = src_field_mut::<*mut ColGOrdMemC>(src, CS_OFF_GMEM);
        let g = *gmem.add(vi);
        let non_c = collid != 0 && !collate_is_c(collid);
        if gord_mem_rows_impl(src) > cgord_mem_cap(non_c, rows) {
            *gmem.add(vi) = ptr::null_mut();
            return Ok(false);
        }
        if !g.is_null()
            && (*g).leaf == leaf
            && (*g).gleaf == gleaf
            && (gleaf < 0 || (*g).gval == gval)
            && (!(*g).str_arr.is_null()) == (collid != 0)
        {
            return Ok(true);
        }
        let k = gkept_current(src, leaf, gleaf, gval, collid, err)?;
        if !k.is_null() {
            *gmem.add(vi) = gkept_use_impl(src, k, err)?;
            if mcxt_mem_allocated((*k).cx) as usize > GKEPT_BYTES {
                gkept_drop(k, err)?;
            }
            return Ok(true);
        }
        if !g.is_null() && !(*g).own.is_null() {
            sift_r3_mcxt_delete((*g).own);
            *gmem.add(vi) = ptr::null_mut();
        }
        let gcx = gorder_cx_impl(src, err)?;
        let mut cx = ptr::null_mut();
        check_status(allocset_create(
            gcx,
            c"sift cache write buffer order".as_ptr(),
            &mut cx,
            err,
        ))?;
        if collid == 0 && gleaf >= 0 {
            let part = gpart_get(src, leaf, gleaf, err)?;
            if !part.is_null() {
                gord_mem_part(GordMemPartArgs {
                    src,
                    p: part,
                    leaf,
                    gleaf,
                    gval,
                    v: vi,
                    mc: cx,
                    err,
                })?;
                (*(*gmem.add(vi))).own = cx;
                return Ok(true);
            }
        }
        let ok = if collid != 0 {
            gord_mem_text_impl(src, leaf, collid, vi, cx, err)?
        } else {
            gord_mem_num(src, leaf, gleaf, gval, vi, cx, err)?
        };
        if !ok {
            *gmem.add(vi) = ptr::null_mut();
            sift_r3_mcxt_delete(cx);
            return Ok(false);
        }
        gkept_stat_bump(2);
        if gleaf >= 0 && gkept_named(src) {
            gdirect_count(src, leaf, gleaf);
        }
        gkept_store(GkeptStoreArgs {
            src,
            cx,
            leaf,
            gleaf,
            gval,
            collid,
            v: vi,
            err,
        })?;
        Ok(true)
    }
}
