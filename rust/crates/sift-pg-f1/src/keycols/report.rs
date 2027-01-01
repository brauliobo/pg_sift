use crate::abi::bm::{
    SIFT_COL_FORMAT_PRESENCE, SIFT_COL_MAX_COLS, SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE, sift_r3_mcxt_current,
};
use crate::bm25::SiftSegEntry;

use crate::keycols::{
    KcHeap, SIFT_COL_AUTO_ADD_PCT, SIFT_COL_AUTO_KEEP_PCT, SIFT_CSET_BLOOM, SIFT_CSET_PLIST, SIFT_CSET_PRES,
    SIFT_CSET_RUNS, append_name, key_shaped_impl, set_chosen, sift_catalog_write_ok, sift_col_format_minor,
    sift_r3_kc_leaf_name, sift_r3_kc_try_lock_heap,
};
use crate::pagg::types::SiftCPaggSpecC;
use crate::pg::mcxt::host_mcxt_reset;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::core_exports::column_directory;
use crate::seg::prune::pre_census;
use crate::seg::sets::SETS;
use crate::table::col::setsum::sift_cset_pres_leaf_ok;

use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
fn try_lock_for_report(index: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE)
            || !sift_catalog_write_ok()
        {
            return Ok(false);
        }
        Ok(sift_r3_kc_try_lock_heap(index)?)
    }
}
pub fn sift_rs_col_auto_keys_merge(index: &HostRel, in_segs: &[SiftSegEntry]) -> Result<bool, SiftError> {
    unsafe {
        if !try_lock_for_report(index)? {
            return Ok(false);
        }
        let rel = crate::keycols::key_columns(index)?;
        let key_schema = rel.schema;
        let pagg = rel.aggregates()?;
        if !crate::col::am::tramps::sift_col_options_key_columns(index.as_ptr()).is_null() && !pagg.keyauto {
            return Ok(false);
        }
        let mut units = 0u32;
        let mut cubed = [0u32; SIFT_COL_MAX_COLS];
        let minor = sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
        {
            let mut cx = sift_pg_base::pg::PgMemCtx::growing(
                sift_pg_base::pg::context(sift_pg_base::pg::mcxt::mcxt_current()),
                c"sift_col auto keys merge",
            )?;
            for entry in in_segs {
                let seg = cseg_open_impl(index, entry, cx.mcxt())?;
                units += (*seg).nsb;
                let census = pre_census(seg, rel.aggregates()?, minor, 0)?;
                for d in 0..(pagg.ndims as usize) {
                    if !pagg.dim[d].cal {
                        cubed[pagg.dim[d].leaf as usize] += census.dim[d];
                    }
                }
                cseg_close_impl(seg)?;
                cx.reset()?;
            }
        }
        let heap = KcHeap::open(index, false)?;
        let mut list = String::new();
        let (mut added, ncols) = (false, key_schema.ncols());
        for (c, &cubed_c) in cubed.iter().enumerate().take(ncols) {
            let d = &key_schema.cols()[c];
            if pagg.set[c] {
                append_name(&mut list, sift_r3_kc_leaf_name(index, d.attno));
            } else if units > 0
                && u64::from(cubed_c) * 100 < u64::from(units) * SIFT_COL_AUTO_ADD_PCT
                && key_shaped_impl(&heap, index, key_schema, d)?
            {
                append_name(&mut list, sift_r3_kc_leaf_name(index, d.attno));
                added = true;
            }
        }
        drop(heap);
        if added {
            set_chosen(index, &list)?;
        }
        Ok(added)
    }
}
pub unsafe fn sift_rs_col_pagg_rewrite(
    index: &HostRel,
    in_segs: &[SiftSegEntry],
    sr: &mut SiftCPaggSpecC,
) -> Result<(), SiftError> {
    unsafe {
        let rel = crate::keycols::key_columns(index)?;
        let key_schema = rel.schema;
        *sr = *rel.aggregates()?;
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE)
            || (!crate::col::am::tramps::sift_col_options_key_columns(index.as_ptr()).is_null() && !sr.keyauto)
        {
            return Ok(());
        }
        let dl_auto = super::kc_opt_flags(index).dl_auto;
        let cur = sift_r3_mcxt_current();
        let cx: *mut HostMemCtx = crate::common::allocset_create(cur.as_ref(), c"sift_col rewrite keys")?.into_raw();
        let (ncols, mut kept) = (key_schema.ncols(), false);
        let scan_res = (|| -> Result<(), SiftError> {
            for entry in in_segs {
                let seg = cseg_open_impl(index, entry, sift_pg_base::pg::context(cx))?;
                for l in 0..ncols {
                    let def = &key_schema.cols()[l];
                    if !sr.set[l] && !sr.hll[l] && sift_cset_pres_leaf_ok(Some(key_schema), def) {
                        if SETS.kinds(seg, l as i32)? != 0 {
                            sr.set[l] = true;
                            sr.pres[l] = true;
                            sr.lookup[l] |= dl_auto;
                            kept = true;
                        }
                    }
                }
                cseg_close_impl(seg)?;
                host_mcxt_reset(cx)?;
            }
            Ok(())
        })();
        pg_mcxt_delete(cx);
        scan_res?;
        if kept {
            sr.keyauto = true;
            sift_pg_base::pg::pg_try_call(|| {
                sift_pg_table::col::ktab::sift_ktab_spec(
                    &*ptr::from_ref(key_schema).cast(),
                    &mut *ptr::from_mut(sr).cast(),
                )
            })?;
        }
        Ok(())
    }
}
pub fn sift_rs_col_auto_keys_report(index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let rel = crate::keycols::key_columns(index)?;
        let key_schema = rel.schema;
        let spec = rel.aggregates()?;
        let cur = sift_r3_mcxt_current();
        let cx: *mut HostMemCtx = crate::common::allocset_create(cur.as_ref(), c"sift_col auto keys")?.into_raw();
        let snap = column_directory(index, false, false)?;
        let minor = sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
        let mut units = 0u32;
        let mut have = [0u32; SIFT_COL_MAX_COLS];
        let mut cubed = [0u32; SIFT_COL_MAX_COLS];
        let scan_res = (|| -> Result<(), SiftError> {
            for e in snap.columns() {
                if e.kind != SIFT_SEG_IMMUTABLE || (e.flags & SIFT_SEG_SCOPE) != 0 {
                    continue;
                }
                let seg = cseg_open_impl(index, e, sift_pg_base::pg::context(cx))?;
                let (nsb, ncols) = ((*seg).nsb, (*(*seg).schema).ncols());
                units += nsb;
                let census = pre_census(seg, rel.aggregates()?, minor, 0)?;
                for d in 0..(spec.ndims as usize) {
                    if !spec.dim[d].cal {
                        cubed[spec.dim[d].leaf as usize] += census.dim[d];
                    }
                }
                for (l, hslot) in have.iter_mut().enumerate().take(ncols) {
                    if !spec.pres[l] {
                        continue;
                    }
                    for u in 0..nsb {
                        let kind = SETS.blob(seg, l as i32, u)?.first().copied();
                        if let Some(SIFT_CSET_PRES | SIFT_CSET_PLIST | SIFT_CSET_RUNS | SIFT_CSET_BLOOM) = kind {
                            *hslot += 1;
                        }
                    }
                }
                cseg_close_impl(seg)?;
                host_mcxt_reset(cx)?;
            }
            Ok(())
        })();
        pg_mcxt_delete(cx);
        drop(snap);
        scan_res?;
        let (ncols, mut kept) = (key_schema.ncols(), String::new());
        let mut left = String::new();
        for l in 0..ncols {
            if !spec.pres[l] {
                continue;
            }
            let d = &key_schema.cols()[l];
            let name = sift_r3_kc_leaf_name(index, d.attno);
            if units > 0
                && (u64::from(cubed[l]) * 100 >= u64::from(units) * SIFT_COL_AUTO_KEEP_PCT
                    || u64::from(have[l]) * 100 < u64::from(units) * SIFT_COL_AUTO_KEEP_PCT)
            {
                append_name(&mut left, name);
            } else {
                append_name(&mut kept, name);
            }
        }
        if !left.is_empty() {
            set_chosen(index, &kept)?;
        }
        Ok(())
    }
}
