use super::bridge::{agg_in_vec_parts, morsel_next_impl};
use super::source::{Cursor, HeapVet, JoinSrc, SrcCols, src_col_width};
use crate::preagg::ord::f2_table_datum_err;
use crate::scan::fill::{SIFT_VEC_ALIGN, text_view_at};
use crate::source::pred::CColView;
use crate::stats::vis::VetPage;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_STRVIEW};
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::heap::{sift_down, sift_up};
use sift_abi::pg::{INVALID_BLOCK_NUMBER, NUMERICOID};
use sift_f2_agg::scan::source_batch::set_bit;
use sift_f2_agg::scan::source_merge::{compare_sort_keys, slice_bitmask_words};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_base::pg::mem::{alloc_typed_in, palloc_aligned_in_checked};
use sift_pg_f2_storage::manifest::core_ext_vis::{sift_rs_vis_f2_desc, sift_vis_f2_begin};
use sift_pg_f2_storage::storage::abi::structs::CSiftF2Store;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{pg_list_len, pg_list_nth};
use sift_vec::{VEC_LEN, VEC_WORDS};
#[inline]
fn elem_or<T: Copy>(p: &[T], d: T) -> T {
    p.last().copied().unwrap_or(d)
}
crate::scan::pg_safe_fns! {
    join_src_ncols(s: &JoinSrc) -> usize => {
    // SAFETY: `s.store` (when non-null) or `s.leaf`/`s.mask_leaf` are valid for the join source.
    {
        if !s.store.is_null() {
            (*s.store).ncols.max(0) as usize
        } else {
            opt_slice(s.leaf, s.in_r.ncols.max(0) as usize)
                .iter()
                .chain(opt_slice(s.mask_leaf, s.in_r.nmasks.max(0) as usize))
                .copied()
                .max()
                .map_or(0, |m| (m + 1).max(0) as usize)
        }
    }
    };
}
crate::scan::pg_safe_fns! {
    vet_row(v: &mut HeapVet, c: &mut Cursor) -> Result<bool, SiftError> => {
    {
        let bv = crate::views::ScanBatchView::from_ref(&c.b, 0);
        let addr = bv.tid(c.row as usize).unwrap_or(0);
        let blk = (addr >> 16) as u32;
        if blk != c.vm_blk && (bv.part().is_none() || c.guard.part_gen != bv.part_gen()) {
            sift_rs_vis_f2_desc(&mut c.guard, c.b.part.cast::<sift_f2_manifest::wire::SiftPartDesc>().as_ref())?;
        }
        let page = VetPage { blk: &mut c.vm_blk, visible: &mut c.vm_visible };
        crate::stats::vis::vet_row(&mut v.vet, &mut c.guard, page, addr)
    }
    };
}
crate::scan::pg_safe_fns! {
    cursor_advance(c: &mut Cursor) -> Result<bool, SiftError> => {
    {
        loop {
            let bv = crate::views::ScanBatchView::from_ref(&c.b, 0);
            c.row += 1;
            while (c.row as usize) < bv.n() {
                if bv.is_live(c.row as usize) {
                    return Ok(true);
                }
                c.row += 1;
            }
            let more = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_f2_storage::storage::store::scan::sift_f2_store_part_next(
                    sift_pg_base::pg::borrow::PgRef::from_raw(c.part.cast()),
                    &mut *(&raw mut c.b).cast(),
                )
            })?;
            if !more {
                return Ok(false);
            }
            c.row = -1;
        }
    }
    };
}
crate::scan::pg_safe_fns! {
    cur_before(st: &CSiftF2Store, a: &Cursor, b: &Cursor) -> bool => {
    {
        let nk = st.nkey.max(0) as usize;
        let (ar, br) = (a.row as usize, b.row as usize);
        let left = crate::views::ScanBatchView::from_ref(&a.b, st.ncols.max(0) as usize);
        let right = crate::views::ScanBatchView::from_ref(&b.b, st.ncols.max(0) as usize);
        let mut an = [false; SIFT_KEY_ORDER_MAX];
        let mut bn = [false; SIFT_KEY_ORDER_MAX];
        let mut av = [0i64; SIFT_KEY_ORDER_MAX];
        let mut bv = [0i64; SIFT_KEY_ORDER_MAX];
        for k in 0..nk {
            let kc = st.key_cols[k] as usize;
            if let (Some(x), Some(y)) = (left.column(kc), right.column(kc)) {
                an[k] = elem_or(sift_pg_base::guard::opt_slice(x.isnull, ar + 1), true);
                bn[k] = elem_or(sift_pg_base::guard::opt_slice(y.isnull, br + 1), true);
                if !an[k] {
                    av[k] = elem_or(sift_pg_base::guard::opt_slice(x.i, ar + 1), 0);
                }
                if !bn[k] {
                    bv[k] = elem_or(sift_pg_base::guard::opt_slice(y.i, br + 1), 0);
                }
            }
        }
        compare_sort_keys(&st.spec.sort_flags[..nk], &an[..nk], &av[..nk], &bn[..nk], &bv[..nk]) < 0
    }
    };
}
crate::scan::pg_safe_fns! {
    cursor_start(s: &mut JoinSrc, part: ptr::NonNull<sift_abi::handles::SiftPart>) -> Result<(), SiftError> => {
    {
        let c_ptr = alloc_typed_in::<Cursor>(s.run_cx, 1, true)?;

        let c = &mut *c_ptr;
        c.part = part.as_ptr().cast();
        c.row = -1;
        c.vm_blk = INVALID_BLOCK_NUMBER;
        if let Some(vet) = s.vet.as_ref() {
            sift_vis_f2_begin(&mut c.guard, s.rel.as_ref(), vet.manifest_ver);
        }
        if cursor_advance(c)? {
            s.nheap += 1;
            *s.heap_of.add(s.nheap as usize - 1) = c_ptr;
            sift_up(opt_slice_mut(s.heap_of, s.nheap as usize), |&a, &b| cur_before(&*s.store, &*a, &*b));
        }
        Ok(())
    }
    };
}
fn run_refill(s: &mut JoinSrc) -> Result<bool, SiftError> {
    unsafe {
        let cur_len = pg_list_len(s.run.cast::<sift_abi::PgList>().as_ref());
        if s.next_part == cur_len {
            host_mcxt_reset(s.run_cx)?;
            s.run = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_base::pg::borrow::PgRefOpt::as_ptr(
                    sift_pg_f2_storage::storage::store::scan::sift_f2_store_scan_next_run(
                        &mut *s.scan.cast(),
                        s.sorted,
                    ),
                )
            })?
            .cast();
            s.next_part = 0;
            let nlen = pg_list_len(s.run.cast::<sift_abi::PgList>().as_ref());
            s.heap_of = alloc_typed_in::<*mut Cursor>(s.run_cx, nlen.max(1) as usize, false)?;
            if s.run.is_null() {
                return Ok(false);
            }
        }
        let rlen = pg_list_len(s.run.cast::<sift_abi::PgList>().as_ref());
        loop {
            let idx = s.next_part;
            s.next_part += 1;
            let part = pg_list_nth(s.run.cast::<sift_abi::PgList>().as_ref(), idx).as_ptr();
            cursor_start(
                s,
                ptr::NonNull::new(part.cast()).ok_or_else(|| SiftError::invariant("missing part in scan run"))?,
            )?;
            if !(s.sorted && s.next_part < rlen) {
                break;
            }
        }
        Ok(true)
    }
}
crate::scan::pg_safe_fns! {
    merge_top(s: &mut JoinSrc) -> Result<Option<ptr::NonNull<Cursor>>, SiftError> => {
    {
        while s.nheap == 0 {
            if !run_refill(s)? {
                return Ok(None);
            }
        }
        ptr::NonNull::new(*s.heap_of).map(Some).ok_or_else(|| SiftError::invariant("missing scan heap head"))
    }
    };
}
crate::scan::pg_safe_fns! {
    merge_pop(s: &mut JoinSrc) -> Result<(), SiftError> => {
    {
        let heap = opt_slice_mut(s.heap_of, s.nheap as usize);
        let Some(&top) = heap.first() else {
            return Ok(());
        };
        if !cursor_advance(&mut *top)? {
            s.nheap -= 1;
            heap[0] = heap[s.nheap as usize];
        }
        sift_down(&mut heap[..s.nheap as usize], 0, |&a, &b| cur_before(&*s.store, &*a, &*b));
        Ok(())
    }
    };
}
fn put_col(
    s: &JoinSrc,
    o: &mut SrcCols,
    i: usize,
    leaf: usize,
    cv: &CColView,
    r: usize,
    n: usize,
) -> Result<(), SiftError> {
    unsafe {
        let ic = &s.in_r.col[i];
        let store = &*s.store;
        let schema = &*store.schema;
        let defs: *const SiftColDef = schema.cols_ptr().cast();
        if ic.r#type == SVEC_DATUM {
            let datum = f2_table_datum_err(
                &*defs.add(leaf).cast(),
                ic.typid,
                s.typlen[i],
                s.bare[i],
                cv,
                r as i32,
                o.cx.as_ref(),
            )?;
            let ok = datum.is_some();
            let d = datum.unwrap_or(0);
            if ok {
                set_bit(opt_slice_mut(o.valid[i], o.words), n, true);
            }
            ptr::write_unaligned(o.data[i].cast::<u64>().add(n), d as u64);
            return Ok(());
        }
        let valid = !elem_or(sift_pg_base::guard::opt_slice(cv.isnull, r + 1), true);
        let tag = elem_or(sift_pg_base::guard::opt_slice(cv.tag, r + 1), 0);
        if !valid && tag != 0 {
            if ic.typid != NUMERICOID || tag != SIFT_COLTAG_UNSURE {
                let name = opt_slice(defs, leaf + 1)
                    .last()
                    .and_then(|d| d.name())
                    .map_or(ptr::null(), core::ffi::CStr::as_ptr);
                return sift_pg_base::pg::error::pg_try(|eb| {
                    leaf::primitives::Ereport { arg0: name.cast_mut(), ..Default::default() }.call(eb)
                });
            }
            set_bit(opt_slice_mut(o.nan[i], o.words), n, true);
            o.has_nan[i] = true;
        }
        if valid {
            set_bit(opt_slice_mut(o.valid[i], o.words), n, true);
        }
        match ic.r#type {
            SVEC_I32 => {
                let v = if valid { elem_or(sift_pg_base::guard::opt_slice(cv.i, r + 1), 0) as i32 } else { 0 };
                ptr::write_unaligned(o.data[i].cast::<i32>().add(n), v);
            }
            SVEC_BOOL => {
                let dst: *mut u8 = o.data[i].cast();
                if let Some(slot) = opt_slice_mut(dst, n + 1).last_mut() {
                    *slot = u8::from(valid && elem_or(sift_pg_base::guard::opt_slice(cv.i, r + 1), 0) != 0);
                }
            }
            SVEC_F64 => {
                let v = if valid { elem_or(sift_pg_base::guard::opt_slice(cv.f, r + 1), 0.0) } else { 0.0 };
                ptr::write_unaligned(o.data[i].cast::<f64>().add(n), v);
            }
            SVEC_STRVIEW => {
                let mut sv = if valid { text_view_at(cv, r, s.in_r.is_table) } else { CSiftStrView::empty() };
                if sv.len > 12 {
                    let own = palloc_aligned_in_checked(o.cx, sv.len as usize, 1, false)?.cast::<c_char>();

                    sift_pg_base::guard::copy_opt(sv.u.ptr, own, sv.len as usize);
                    sv.u.ptr = own;
                }
                let dst: *mut CSiftStrView = o.data[i].cast();
                if let Some(slot) = opt_slice_mut(dst, n + 1).last_mut() {
                    *slot = sv;
                }
            }
            _ => {
                let v = if valid { elem_or(sift_pg_base::guard::opt_slice(cv.i, r + 1), 0) } else { 0 };
                ptr::write_unaligned(o.data[i].cast::<i64>().add(n), v);
            }
        }
        Ok(())
    }
}
crate::scan::pg_safe_fns! {
    put_mask(o: &mut SrcCols, m: usize, cv: &CColView, r: usize, n: usize) => {
    {
        if !elem_or(sift_pg_base::guard::opt_slice(cv.isnull, r + 1), true) {
            set_bit(opt_slice_mut(o.mvalid[m], o.words), n, true);
            if elem_or(sift_pg_base::guard::opt_slice(cv.i, r + 1), 0) != 0 {
                set_bit(opt_slice_mut(o.mbits[m], o.words), n, true);
            }
        }
    }
    };
}
crate::scan::pg_safe_fns! {
    put_row_cols(s: &JoinSrc, dst: &mut SrcCols, views: crate::views::ColumnViews<'_>, r: usize, n: usize,) -> Result<(), SiftError> => {
    {
        for (i, &lf) in opt_slice(s.leaf, s.in_r.ncols.max(0) as usize).iter().enumerate() {
            if let Some(cv) = views.get(lf as usize).map(|v| &*v.as_ptr()) {
                put_col(s, dst, i, lf as usize, cv, r, n)?;
            }
        }
        for (m, &lf) in opt_slice(s.mask_leaf, s.in_r.nmasks.max(0) as usize).iter().enumerate() {
            if let Some(cv) = views.get(lf as usize).map(|v| &*v.as_ptr()) {
                put_mask(dst, m, cv, r, n);
            }
        }
        Ok(())
    }
    };
}
crate::scan::pg_safe_fns! {
    batch_start(s: &mut JoinSrc) -> Result<(), SiftError> => {
    {
        host_mcxt_reset(s.out.cx)?;
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            sift_pg_base::guard::opt_slice_mut(s.out.valid[i], VEC_WORDS).fill(0);
            sift_pg_base::guard::opt_slice_mut(s.out.nan[i], VEC_WORDS).fill(0);
            s.out.has_nan[i] = false;
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            sift_pg_base::guard::opt_slice_mut(s.out.mbits[m], VEC_WORDS).fill(0);
            sift_pg_base::guard::opt_slice_mut(s.out.mvalid[m], VEC_WORDS).fill(0);
        }
        Ok(())
    }
    };
}
crate::scan::pg_safe_fns! {
    finish_out_vec(s: &mut JoinSrc, i: usize, n: usize) -> Result<(), SiftError> => {
    let parts = agg_in_vec_parts(
        &s.in_r.col[i],
        sift_pg_agg_exec::CSiftVecParts {
            data: s.out.data[i].cast(),
            valid: s.out.valid[i],
            nan: if s.out.has_nan[i] { s.out.nan[i] } else { ptr::null() },
            ..Default::default()
        },
        n as u16,
        s.typlen[i],
        s.typbyval[i],
    );
    // SAFETY: `s.out` buffers are allocated for `VEC_LEN` rows of `s.in_r.col[i]`.
    s.vec[i] = { sift_pg_agg_exec::CSiftVec::from_parts(parts) }?;
    Ok(())
    };
}
crate::scan::pg_safe_fns! {
    pub(super) batch_fill(s: &mut JoinSrc) -> Result<c_int, SiftError> => {
    {
        let mut n = 0usize;
        batch_start(s)?;
        loop {
            if n >= VEC_LEN {
                break;
            }
            let Some(mut cursor) = merge_top(s)? else { break };
            let c = cursor.as_mut();
            let keep = match s.vet.as_mut() {
                Some(v) => vet_row(v, c)?,
                None => true,
            };
            if keep {
                let r = c.row as usize;
                let out_ptr = &raw mut s.out;
                put_row_cols(s, &mut *out_ptr, c.b.columns(join_src_ncols(s)), r, n)?;
                s.tag[n] = elem_or(sift_pg_base::guard::opt_slice(c.b.tid, r + 1), 0);
                n += 1;
            }
            merge_pop(s)?;
        }
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            finish_out_vec(s, i, n)?;
        }
        Ok(n as c_int)
    }
    };
}
fn fill_granule(s: &mut JoinSrc, b: &sift_pg_f2_storage::host::CF2Batch) -> Result<(), SiftError> {
    unsafe {
        let bv = crate::views::ScanBatchView::from_cf2(b, join_src_ncols(s));
        let bn = bv.n();
        let words = bn.div_ceil(64).max(1);
        s.gran.words = words;
        let gcx = s.gran.cx;
        s.par_tag = alloc_typed_in::<u64>(gcx, bn.max(1), false)?;
        let bm_bytes = words * size_of::<u64>();
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            let w = src_col_width(s.in_r.col[i].r#type);
            s.gran.data[i] = palloc_aligned_in_checked(gcx, bn.max(1) * w, SIFT_VEC_ALIGN, true)?.cast();
            s.gran.valid[i] = palloc_aligned_in_checked(gcx, bm_bytes, 8, true)?.cast();
            s.gran.nan[i] = palloc_aligned_in_checked(gcx, bm_bytes, 8, true)?.cast();
            s.gran.has_nan[i] = false;
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            s.gran.mbits[m] = palloc_aligned_in_checked(gcx, bm_bytes, 8, true)?.cast();
            s.gran.mvalid[m] = palloc_aligned_in_checked(gcx, bm_bytes, 8, true)?.cast();
        }
        let mut n = 0usize;
        let gran_ptr = &raw mut s.gran;
        let par_tag = opt_slice_mut(s.par_tag, bn);
        for r in 0..bn {
            if !bv.is_live(r) {
                continue;
            }
            put_row_cols(s, &mut *gran_ptr, bv.views(), r, n)?;
            if let Some(slot) = par_tag.get_mut(n) {
                *slot = bv.tid(r).unwrap_or(0);
            }
            n += 1;
        }
        s.par_nrows = n as c_int;
        s.par_pos = 0;
        Ok(())
    }
}
pub(super) fn par_batch_fill(s: &mut JoinSrc) -> Result<c_int, SiftError> {
    unsafe {
        while s.par_pos >= s.par_nrows {
            let Some((pref, g)) = morsel_next_impl(&mut s.par_cur, &*s.par) else { return Ok(0) };
            s.par_nrows = 0;
            s.par_pos = 0;
            host_mcxt_reset(s.gran.cx)?;
            sift_pg_base::pg::pg_try_call(|| {
                sift_pg_f2_storage::storage::store::scan::sift_f2_store_scan_morsel(
                    &mut *s.scan.cast(),
                    &*ptr::from_ref(pref).cast(),
                    g,
                    1,
                    |batch| fill_granule(s, batch),
                )
            })?;
        }
        batch_start(s)?;
        let p0 = s.par_pos as usize;
        let n = VEC_LEN.min((s.par_nrows as usize) - p0);
        let src_words = (p0 + n).div_ceil(64);
        let dst_words = n.div_ceil(64);
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            let w = src_col_width(s.in_r.col[i].r#type);
            sift_pg_base::guard::copy_opt(s.gran.data[i].cast::<u8>().add(p0 * w), s.out.data[i].cast::<u8>(), n * w);
            let _ = slice_bitmask_words(
                opt_slice(s.gran.valid[i], src_words),
                p0,
                n,
                opt_slice_mut(s.out.valid[i], dst_words),
            );
            if s.gran.has_nan[i]
                && slice_bitmask_words(
                    opt_slice(s.gran.nan[i], src_words),
                    p0,
                    n,
                    opt_slice_mut(s.out.nan[i], dst_words),
                )
            {
                s.out.has_nan[i] = true;
            }
            finish_out_vec(s, i, n)?;
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            let _ = slice_bitmask_words(
                opt_slice(s.gran.mvalid[m], src_words),
                p0,
                n,
                opt_slice_mut(s.out.mvalid[m], dst_words),
            );
            let _ = slice_bitmask_words(
                opt_slice(s.gran.mbits[m], src_words),
                p0,
                n,
                opt_slice_mut(s.out.mbits[m], dst_words),
            );
        }
        sift_pg_base::guard::copy_opt(s.par_tag.add(p0), s.tag.as_mut_ptr(), n);
        s.par_pos += n as c_int;
        Ok(n as c_int)
    }
}
