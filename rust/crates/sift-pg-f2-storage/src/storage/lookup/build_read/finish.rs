use super::derive::{derive_granule, derive_granule_ok, refs_init};
#[cfg(feature = "testing")]
use super::sift_test_lookup_reverse_dims;
use super::{
    ACCESS_SHARE_LOCK, CLookupCacheMeta, DERIVED_ELEMENT_BYTES, DERIVED_ROW_SLACK, LookupRefs, MemoryContextDelete,
    MemoryContextReset, NO_LOCK, SEC_LOOKUP_RAW_CUBE, SiftDerivedListBuild, commit_granule_refs, dep_bytes,
    mark_dependent, sift_derived_list_skip_granule,
};
use crate::c::sift_host_free;
use crate::f2::storage::granule::part::write_abi::CSecInput;
use crate::f2::storage::lookup::codecs::{
    finish_lookup_dicts, sift_lookup_raw_abort, sift_lookup_raw_add, sift_lookup_raw_finish, sift_lookup_raw_used,
};
use crate::f2::storage::lookup::deps_writer::{
    sift_deps_writer_close, sift_deps_writer_finish, sift_deps_writer_mark_candidate,
};
use crate::f2::storage::preagg::v2_add::{
    SiftRsPreaggV2AddSelectedArgs, sift_rs_preagg_v2_add_selected, sift_rs_preagg_v2_grow,
    sift_rs_preagg_v2_remap_images,
};
use crate::f2::storage::preagg::v2_stage::{sift_preagg_v2_rank_leaves, sift_rs_preagg_v2_finish_ng};
use crate::guard::opt_slice;
use crate::host::{SiftColIn, SiftDictEnc, SiftPreaggPlan, SiftRows};
use core::ffi::{CStr, c_int, c_void};
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;

use core::ptr;
use sift_f2_part::lookup::cache::assemble_derived_list_section;
use sift_f2_part::lookup::dict::raw_cube_within_limit;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_add(
    b_ptr: *mut SiftDerivedListBuild,
    g: u32,
    cols: *const SiftColIn,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    bytes: u64,
    selected: *const bool,
) -> bool {
    let Some(b) = (unsafe { b_ptr.as_mut() }) else {
        return false;
    };
    unsafe {
        if b.skip {
            return false;
        }
        let mut meta: CLookupCacheMeta = FromZeros::new_zeroed();
        (crate::host::bindings().preagg.sift_host_lookup_cache_meta)(b.cache, &raw mut meta);
        let ncols = b.ncols as usize;
        let nr = nrows.max(0) as usize;
        let cols_sl = opt_slice(cols, ncols);
        let sel_opt = sift_pg_base::guard::some_slice(selected, nr);
        if !derive_granule_ok(&meta, cols_sl, nrows, sel_opt) {
            sift_lookup_raw_abort(b.raw_cube.as_mut());
            sift_derived_list_skip_granule(b, g);
            return false;
        }
        let n_out = usize::from(b.h.n_out);
        let n = ncols + n_out;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(b.granule);
        let all = callback_result(alloc_typed::<SiftColIn>(n, true));
        let adict = callback_result(alloc_typed::<*const SiftDictEnc>(n, true));
        sift_pg_base::guard::copy_opt(cols, all, ncols);
        if !dicts.is_null() {
            sift_pg_base::guard::copy_opt(dicts, adict, ncols);
        }
        let mut refs = <LookupRefs as FromZeros>::new_zeroed();
        if !b.deps_writer.is_null() {
            refs_init(&mut refs, sift_pg_base::pg::McxtRef::from_raw(b.granule));
        }
        let mut dependent = false;
        let adict_sl = opt_slice(adict.cast::<Option<&SiftDictEnc>>(), n);
        let out_sl = &mut crate::f2::storage::common::raw_slice_mut(all, n)[ncols..ncols + n_out];
        let derived = derive_granule(b, &meta, g, cols_sl, adict_sl, nrows, sel_opt, out_sl, &mut dependent, &mut refs);
        (crate::host::bindings().preagg.sift_host_lookup_cache_reset_scratch)(b.cache);
        if derived {
            commit_granule_refs(b, g, &mut refs, &mut dependent);
        } else {
            sift_deps_writer_mark_candidate(b.deps_writer.as_mut(), g);
        }
        if dependent || !derived {
            mark_dependent(b, g);
        }
        if !derived {
            b.skip |= !b.explicit_plan;
            sift_lookup_raw_abort(b.raw_cube.as_mut());
            sift_derived_list_skip_granule(b, g);
            drop(_mcxt);
            MemoryContextReset(b.granule);
            return false;
        }
        if !b.skip && b.pa.is_null() {
            let mut plan = <SiftPreaggPlan as FromZeros>::new_zeroed();
            let mut rows = <SiftRows as FromZeros>::new_zeroed();
            rows.ncols = n as i32;
            rows.nrows = nrows;
            rows.cols = all;
            let month = (crate::host::bindings().preagg.sift_host_lookup_schema_date_col)(b.schema, b.ncols, cols);
            rows.preagg_decl = b.decl.cast();
            if (crate::host::bindings().preagg.sift_pag_plan_derived)(
                &rows,
                adict,
                &mut plan,
                meta.fk,
                month,
                c_int::from(b.h.n_out),
                meta.raw.as_ptr(),
                b.row_card,
            ) {
                let _cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(b.cx);
                b.budget.slack = DERIVED_ROW_SLACK;
                b.pa = (crate::host::bindings().preagg.sift_preagg_v2_begin)(&plan, 1, Some(&mut b.budget));
                drop(_cx_mcxt);
            }
        }
        let mut complete = false;
        if !b.pa.is_null() && !b.skip {
            let offs = sift_pg_base::guard::some_slice(cols_sl[meta.group as usize].eoff, nrows as usize + 1).unwrap();
            let nelems = (offs[nrows as usize] - offs[0]) as u64;
            let gbytes = bytes.max(nelems * DERIVED_ELEMENT_BYTES);
            b.base_bytes += bytes;
            let pa = b.pa;
            pg_global::result(|| sift_rs_preagg_v2_grow(&mut *pa, g + 1));
            pg_global::result(|| {
                sift_rs_preagg_v2_add_selected(SiftRsPreaggV2AddSelectedArgs {
                    b: pa,
                    g,
                    cols: all,
                    nrows,
                    dicts: adict,
                    selected,
                    granule_bytes: gbytes,
                    out_all: &mut complete,
                })
            });
            if let Some(rc) = b.raw_cube.as_mut() {
                if complete {
                    let _ = sift_lookup_raw_add(Some(rc), g, cols_sl, adict_sl, nrows, sel_opt, gbytes);
                    if sift_lookup_raw_used(Some(rc)) > b.raw_cap {
                        sift_lookup_raw_abort(Some(rc));
                    }
                } else {
                    sift_lookup_raw_abort(Some(rc));
                }
            }
        }
        drop(_mcxt);
        MemoryContextReset(b.granule);
        complete
    }
}
fn close_build(b: Option<&mut SiftDerivedListBuild>, lock: c_int) {
    let Some(b) = b else {
        return;
    };
    let cx = b.cx;
    unsafe {
        if !b.deps_writer.is_null() {
            sift_deps_writer_close(b.deps_writer.as_mut());
        }
        if b.owns_cache {
            (crate::host::bindings().preagg.sift_derived_cache_close)(b.cache, lock);
        }
        MemoryContextDelete(cx);
    }
}
pub fn sift_derived_list_abort(b: Option<&mut SiftDerivedListBuild>) {
    close_build(b, ACCESS_SHARE_LOCK);
}
pub fn sift_derived_list_set_deps_out(
    b: Option<&mut SiftDerivedListBuild>,
    deps_sec: &mut CSecInput,
    raw_sec: Option<&mut CSecInput>,
    deps_has_refs: &mut bool,
) {
    if let Some(b) = b {
        b.deps_sec_out = deps_sec;
        b.raw_sec_out = raw_sec.map_or(ptr::null_mut(), ptr::from_mut);
        b.deps_has_refs_out = deps_has_refs;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_finish(
    b_ptr: *mut SiftDerivedListBuild,
    ng: u32,
    images: *const *const SiftDictEnc,
    len: *mut u64,
) -> *mut c_void {
    unsafe {
        let Some(b) = b_ptr.as_mut() else {
            return ptr::null_mut();
        };
        let (deps_sec, raw_sec, deps_has_refs) = (b.deps_sec_out, b.raw_sec_out, b.deps_has_refs_out);
        if !deps_sec.is_null() {
            deps_sec.write(CSecInput::default());
        }
        if !raw_sec.is_null() {
            raw_sec.write(CSecInput::default());
        }
        if !deps_has_refs.is_null() {
            deps_has_refs.write(false);
        }
        let mut out_data: *mut u8 = ptr::null_mut();
        let mut out_len: u64 = 0;
        let images = sift_pg_base::guard::some_slice(images.cast::<Option<&SiftDictEnc>>(), b.ncols as usize);
        let can_finish = if !b.skip && !b.pa.is_null() && ng > 0 {
            if let Some(images) = images {
                let mut ok = false;
                pg_global::result(|| sift_rs_preagg_v2_remap_images(&mut *b.pa, ng, images, &mut ok));
                ok
            } else {
                true
            }
        } else {
            false
        };
        if can_finish {
            let n_out = usize::from(b.h.n_out);
            let dicts = finish_lookup_dicts(&*sift_pg_base::pg::mcxt_current(), b.dict.map(|p| p.as_ref()));
            let (Some(ranks), Some(dicts_sl)) = (dicts.ranks.get(..n_out), dicts.wires.get(..n_out)) else {
                crate::storage::common::raise_sift_err(sift_host::SiftError::invariant("invalid lookup output count"))
            };
            sift_preagg_v2_rank_leaves(&mut *b.pa, b.ncols, n_out as i32);
            #[cfg(feature = "testing")]
            if sift_test_lookup_reverse_dims && b.explicit_plan {
                (crate::host::bindings().preagg.sift_test_lookup_reverse_cubes)(b.pa.cast(), ng);
            }
            let section = pg_global::result_out(None, |out| {
                *out = sift_rs_preagg_v2_finish_ng(&mut *b.pa, ng, ranks)?;
                Ok(())
            });
            if let Some(pa_sl) = section {
                let emit_dep = !b.dependent.is_null() && b.ndependent > 0 && b.ndependent < ng;
                if !deps_sec.is_null() && !b.deps_writer.is_null() {
                    sift_deps_writer_finish(b.deps_writer, ng, &raw mut b.rdep, deps_sec, deps_has_refs);
                    b.deps_writer = ptr::null_mut();
                }
                if !raw_sec.is_null()
                    && let Some(rc) = b.raw_cube.as_ref()
                    && let Some(data) = sift_lookup_raw_finish(rc, ng, images)
                    && raw_cube_within_limit(data.len() as u64, pa_sl.len() as u64, b.base_bytes)
                {
                    raw_sec.write(CSecInput {
                        tag: SEC_LOOKUP_RAW_CUBE,
                        len: data.len() as u64,
                        data: data.leak().as_ptr().cast(),
                        ..CSecInput::default()
                    });
                }
                let mut meta: CLookupCacheMeta = FromZeros::new_zeroed();
                (crate::host::bindings().preagg.sift_host_lookup_cache_meta)(b.cache, &raw mut meta);
                let (sec_p, sec_l) = {
                    let hb = &*(&raw const b.h).cast::<[u8; 168]>();
                    let ws =
                        if meta.where_str.is_null() { None } else { Some(CStr::from_ptr(meta.where_str).to_bytes()) };
                    let dep_sl = if emit_dep { Some(opt_slice(b.dependent, dep_bytes(ng) as usize)) } else { None };
                    let sec = assemble_derived_list_section(hb, ws, dicts_sl, dep_sl, pa_sl);
                    let size = sec.len() as u64;
                    let data = crate::host::HostBytes::copy(&sec);
                    drop(sec);
                    let p = callback_result(data.map(|bytes| bytes.leak().as_mut_ptr()));
                    (p, size)
                };
                out_data = sec_p;
                out_len = sec_l;
                sift_host_free(pa_sl.as_mut_ptr());
            }
        }
        if !out_data.is_null() {
            let mut meta: CLookupCacheMeta = FromZeros::new_zeroed();
            (crate::host::bindings().preagg.sift_host_lookup_cache_meta)(b.cache, &raw mut meta);
            *meta.published = true;
        }
        close_build(Some(b), if !out_data.is_null() { NO_LOCK } else { ACCESS_SHARE_LOCK });
        len.write(out_len);
        out_data.cast()
    }
}
