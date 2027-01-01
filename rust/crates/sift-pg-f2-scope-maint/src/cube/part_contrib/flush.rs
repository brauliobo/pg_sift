use super::*;
use crate::cube::abi::Section;
use crate::cube::common::pg_bytes;
use crate::cube::out::ScopeOut;
use crate::f2::cube::pool::sift_scpool_close;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::record_bytes;
pub(super) unsafe fn pcw_pools_fields(p: *mut c_void) -> (*mut c_void, *mut c_void, *mut c_void, *mut c_void) {
    let (mut blob, mut dir, mut sort) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    let mut budget = ptr::null_mut();
    unsafe { sift_f2a_pcw_pools_fields(&mut *p.cast(), &mut blob, &mut dir, &mut sort, &mut budget) };
    (blob, dir, sort, budget)
}
pub(crate) unsafe fn sift_rs_f2a_pcw_copy_key_filtered(
    w: *mut SiftPartContribWriterC,
    dst_ord: u32,
    src: &SiftScopeMetaC,
    src_root: *const SiftScopeL2RootC,
    src_ord: u32,
    skip_parts: &[u64],
    cur: Option<&mut ContribCursor<'_>>,
    skip_single_part: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !src.is_part_aligned() || src_root.is_null() {
            return Ok(());
        }
        sift_f2a_phase_visit_pcontrib(6);
        let (dir, span) = match cur {
            Some(cur) => (cur.dir, cur.advance(src_ord)?),
            None => {
                let dir = ContribDir::open(src)?;
                (dir, dir.key_range(src_ord)?)
            }
        };
        if span.is_empty() {
            if skip_single_part {
                return Ok(());
            }
            let mut pid = 0u64;
            sift_rs_f2a_pcontrib_single_part_id(src, src_root.as_ref(), &mut pid)?;
            if pid == 0 {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope part contrib: missing partition id for single-part key",
                ));
            }
            if skip_parts.binary_search(&pid).is_ok() {
                return Ok(());
            }
            let (mut blob, mut ok) = (Vec::new(), false);
            sift_rs_f2a_pcontrib_encode_l2(src, &*src_root, src_ord, &mut blob, &mut ok)?;
            if !ok {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope part contrib: failed to encode single-part L2 cube",
                ));
            }
            return sift_rs_f2a_pcw_add_bytes(&mut *w, dst_ord, pid, blob.as_ptr().cast(), blob.len() as u32);
        }
        for i in span {
            let cube = dir.entry(i)?;
            if skip_parts.binary_search(&cube.part_id).is_err() {
                sift_rs_f2a_pcw_copy_section(&mut *w, dst_ord, cube.part_id, dir.cubes, cube.off, cube.len)?;
            }
        }
        Ok(())
    }
}
unsafe fn pcw_sorted_at(sorted: Section<'_>, i: u32) -> Result<SiftScopePartContribEntryC, sift_host::SiftError> {
    sorted.read_nth(0, i)
}
unsafe fn pcw_key_span(sorted: Section<'_>, n: u32, start: u32, multi: &mut bool) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let first = pcw_sorted_at(sorted, start)?;
        *multi = false;
        let mut end = start + 1;
        for i in start + 1..n {
            let e = pcw_sorted_at(sorted, i)?;
            if e.key_ord != first.key_ord {
                break;
            }
            if e.part_id != first.part_id {
                *multi = true;
            }
            end = i + 1;
        }
        Ok(end)
    }
}
unsafe fn pcw_merge_group(
    dst: &mut crate::cube::abi::SiftScopePoolC,
    src_sec: Section<'_>,
    sorted: Section<'_>,
    g_lo: u32,
    g_hi: u32,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    merge_cx: &HostMemCtx,
    out_entry: &mut SiftScopePartContribEntryC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(merge_cx.as_ptr());
        let first = pcw_sorted_at(sorted, g_lo)?;
        let off = (*dst).len;
        let mut all: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let mut months: SiftScopeMonthTableC = FromZeros::new_zeroed();
        let mut excl: *mut SiftKeyExclC = ptr::null_mut();
        let st = scube_init_inner(&raw mut all, shape);
        if !st.is_ok() {
            drop(_mcxt);
            sift_f2a_mcxt_reset(merge_cx.as_ptr());
            return st;
        }
        sift_f2a_phase_visit_pcontrib(7);
        sift_smonth_init(&raw mut months);
        let (all, months) = (&mut all, &mut months);
        for i in g_lo..g_hi {
            let e = match pcw_sorted_at(sorted, i) {
                Ok(v) => v,
                Err(e) => {
                    drop(_mcxt);
                    sift_f2a_mcxt_reset(merge_cx.as_ptr());
                    return Err(e);
                }
            };
            let bytes = match src_sec.view(e.cube_off, u64::from(e.cube_len)) {
                Ok(bytes) => bytes,
                Err(e) => {
                    drop(_mcxt);
                    sift_f2a_mcxt_reset(merge_cx.as_ptr());
                    return Err(e);
                }
            };
            let mut ok = false;
            let st = sift_rs_f2a_pcontrib_fold_blob(
                bytes.as_ptr().cast(),
                e.cube_len,
                shape,
                has_time,
                dual_excl,
                all,
                months,
                ptr::null_mut(),
                &mut excl,
                &mut ok,
            );
            drop(bytes);
            if !st.is_ok() || !ok {
                drop(_mcxt);
                sift_f2a_mcxt_reset(merge_cx.as_ptr());
                return if !st.is_ok() {
                    st
                } else {
                    Err(crate::err_of(SiftStatus::ErrInvariant, "scope part contrib: damaged contribution blob"))
                };
            }
        }
        let mut blob = Vec::new();
        let st = crate::cube::part_contrib_codec::sift_rs_f2a_pcontrib_encode_state_with_days(
            all,
            months,
            core::ptr::null_mut(),
            &mut excl,
            &mut blob,
        )
        .and_then(|()| (*dst).append(&blob));
        drop(_mcxt);
        sift_f2a_mcxt_reset(merge_cx.as_ptr());
        st?;
        *out_entry = SiftScopePartContribEntryC {
            key_ord: first.key_ord,
            cube_len: blob.len() as u32,
            part_id: first.part_id,
            cube_off: off,
        };
        Ok(())
    }
}
unsafe fn pcw_append_dir_and_seal(
    blob: &mut SiftScopePoolC,
    dir: &mut SiftScopePoolC,
    nentries: u32,
) -> Result<Section<'static>, sift_host::SiftError> {
    let hdr = SiftScopePartContribHdrC { magic: SIFT_PART_CONTRIB_MAGIC, nentries, dir_off: blob.len };
    let dir_sec = unsafe { sift_f2a_scpool_section(dir) };
    sift_f2a_scpool_append_section(blob, dir_sec, 0, dir_sec.len())?;
    blob.append(record_bytes(core::slice::from_ref(&hdr)))?;
    blob.seal()?;
    Ok(unsafe { sift_f2a_scpool_section(blob) })
}

pub unsafe fn sift_rs_f2a_pcw_finish(
    w: &mut SiftPartContribWriterC,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    drop_single_part: bool,
) -> Result<Section<'static>, sift_host::SiftError> {
    unsafe {
        let wr = &mut *w;
        if !wr.inited || wr.nentries == 0 {
            return Ok(Section::EMPTY);
        }
        sift_f2a_phase_visit_pcontrib(8);
        let (old_cx, old_p) = (wr.own_cx, wr.p);
        let (old_blob, old_dir, old_sort, sort_budget) = pcw_pools_fields(old_p);
        let mut ost = sift_f2_cube::pcontrib_order::PcontribOrderState::from_pad(wr.pad);
        let plan = ost.finish_plan(wr.nentries, drop_single_part);
        if plan == sift_f2_cube::pcontrib_order::PcontribFinishPlan::ZeroCopyInPlace {
            (*old_dir.cast::<crate::cube::abi::SiftScopePoolC>()).seal()?;
            let st = pcw_append_dir_and_seal(&mut *old_blob.cast(), &mut *old_dir.cast(), wr.nentries);
            sift_scpool_close(old_dir.cast());
            ost.set_dir_inited(false);
            wr.pad = ost.to_pad();
            return st;
        }
        let used_sorted_dir = plan == sift_f2_cube::pcontrib_order::PcontribFinishPlan::SortedCompact;
        let sorted = if used_sorted_dir {
            (*old_dir.cast::<crate::cube::abi::SiftScopePoolC>()).seal()?;
            sift_f2a_scpool_section(old_dir.cast())
        } else {
            sift_f2a_scsort_finish(old_sort)?
        };
        let n = (sorted.len() / (size_of::<SiftScopePartContribEntryC>() as u64)) as u32;
        let pool_sec = sift_f2a_scpool_section(old_blob.cast());
        let (mut dst_cx, mut dst_p) = (ptr::null_mut(), ptr::null_mut());
        sift_f2a_pcw_pools_create(
            sift_pg_base::pg::context(wr.cx),
            wr.pool_inline,
            sort_budget.cast::<SiftScopePoolBudgetC>(),
            &mut dst_cx,
            &mut dst_p,
        )?;
        let (dst_blob, dst_dir, _dst_sort, _dst_budget) = pcw_pools_fields(dst_p);
        (*dst_blob.cast::<SiftScopePoolC>()).borrow_source = (*old_blob.cast::<SiftScopePoolC>()).borrow_source;
        let out_dir = if used_sorted_dir { dst_dir } else { old_dir };
        let out_dir_cx = if used_sorted_dir { dst_cx } else { old_cx };
        sift_f2a_scpool_init(out_dir, sift_pg_base::pg::context(out_dir_cx), wr.pool_inline)?;
        sift_f2a_scpool_attach_budget(&mut *out_dir.cast(), sort_budget);
        let mut merge_cx = ptr::null_mut();
        sift_f2a_allocset_exact_create(
            sift_pg_base::pg::context(old_cx),
            c"scope pcontrib merge".as_ptr(),
            &mut merge_cx,
        )?;
        let (mut out_n, mut i) = (0u32, 0u32);
        while i != n {
            let mut multi = false;
            let end = pcw_key_span(sorted, n, i, &mut multi)?;
            if drop_single_part && !multi {
                i = end;
            }
            while i != end {
                let mut e = pcw_sorted_at(sorted, i)?;
                let mut next = i + 1;
                for idx in i + 1..end {
                    let en = pcw_sorted_at(sorted, idx)?;
                    if en.part_id != e.part_id {
                        break;
                    }
                    next = idx + 1;
                }
                if next == i + 1 {
                    let off = (*dst_blob.cast::<crate::cube::abi::SiftScopePoolC>()).len;
                    pool_take(
                        &mut *dst_blob.cast::<crate::cube::abi::SiftScopePoolC>(),
                        pool_sec,
                        e.cube_off,
                        u64::from(e.cube_len),
                    )?;
                    e.cube_off = off;
                } else {
                    pcw_merge_group(
                        &mut *dst_blob.cast(),
                        pool_sec,
                        sorted,
                        i,
                        next,
                        shape,
                        has_time,
                        dual_excl,
                        sift_pg_base::pg::context(merge_cx),
                        &mut e,
                    )?;
                }
                (*out_dir.cast::<crate::cube::abi::SiftScopePoolC>())
                    .append(record_bytes(core::slice::from_ref(&e)))?;
                out_n += 1;
                i = next;
            }
        }
        sift_scpool_close(old_blob.cast());
        if used_sorted_dir {
            sift_scpool_close(old_dir.cast());
        }
        sift_f2a_scsort_close(old_sort)?;
        wr.p = dst_p;
        wr.own_cx = dst_cx;
        wr.pad = [0; 3];
        let sec = if out_n > 0 {
            pcw_append_dir_and_seal(&mut *dst_blob.cast(), &mut *out_dir.cast(), out_n)?
        } else {
            Section::EMPTY
        };
        sift_scpool_close(out_dir.cast());
        sift_f2a_mcxt_delete(old_cx);
        Ok(sec)
    }
}
pub unsafe fn sift_rs_f2a_sbld_pcontrib_flush_key(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let super::fold::SbldPcontribInfo {
            track,
            shape,
            time_leaf: _,
            flags: _,
            run_cx,
            acc_cx: _,
            l1pool_limit,
            pool_budget,
            pcw,
            ..
        } = super::fold::sbld_pcontrib_info(&mut *b);
        let kr = &mut *k;
        let has_excl = !kr.excl.is_null() && { (&*kr.excl).all.row_count > 0 };
        if !track || kr.open_part_id == 0 {
            return Ok(());
        }
        if kr.l2_all.row_count == 0 && !has_excl {
            return Ok(());
        }
        if !(&*pcw).inited {
            let plim = if sift_f2a_temp_file_limit() == 0 {
                l1pool_limit
            } else {
                l1pool_limit.min(u64::from(SIFT_SCOPE_SPILL_BLK))
            };
            sift_rs_f2a_pcw_init_budget(pcw, sift_pg_base::pg::context(run_cx), plim, pool_budget)?;
        }
        sift_smonth_sort(&kr.l2_months);
        if has_excl {
            sift_smonth_sort(&(&*kr.excl).months);
        }
        let mut buf = pg_bytes(1024)?;
        let (ex_all, ex_mo) = if has_excl {
            let ex = &*kr.excl;
            (ptr::from_ref(&ex.all), ptr::from_ref(&ex.months))
        } else {
            (ptr::null(), ptr::null())
        };
        sift_rs_f2a_pcontrib_encode(&kr.l2_all, &kr.l2_months, ptr::null(), ex_all, ex_mo, ptr::null(), &mut buf)?;
        let blob = buf.as_slice();
        sift_rs_f2a_pcw_add_bytes(&mut *pcw, kr.ord, kr.open_part_id, blob.as_ptr().cast(), blob.len() as u32)?;
        drop(buf);
        sift_scube_free(&mut kr.l2_all);
        scube_init_inner(&mut kr.l2_all, shape)?;
        sift_smonth_free(&mut kr.l2_months);
        sift_smonth_init(&mut kr.l2_months);
        if !kr.excl.is_null() {
            let ex = &mut *kr.excl;
            sift_scube_free(&mut ex.all);
            scube_init_inner(&mut ex.all, shape)?;
            sift_smonth_free(&mut ex.months);
            sift_smonth_init(&mut ex.months);
            if ex.days.n == 0 && kr.spill_file < 0 {
                sift_scube_free(&mut ex.all);
                sift_smonth_free(&mut ex.months);
                sift_sday_free(&mut ex.days);
                pfree(kr.excl);
                kr.excl = ptr::null_mut();
            }
        }
        kr.pcontrib_flushed = true;
        Ok(())
    }
}
