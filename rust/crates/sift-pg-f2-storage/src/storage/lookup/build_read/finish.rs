use super::derive::{derive_granule, derive_granule_ok, refs_init};
use super::{
    ACCESS_SHARE_LOCK, CLookupCacheMeta, DERIVED_ELEMENT_BYTES, DERIVED_ROW_SLACK, LookupRefs,
    MemoryContextDelete, MemoryContextReset, MemoryContextSwitchTo, NO_LOCK, SEC_LOOKUP_RAW_CUBE,
    SiftDerivedListBuild, commit_granule_refs, dep_bytes, mark_dependent, sift_derived_cache_close,
    sift_derived_list_skip_granule, sift_host_lookup_cache_meta,
    sift_host_lookup_cache_reset_scratch, sift_host_lookup_schema_date_col, sift_preagg_v2_begin,
};
#[cfg(feature = "testing")]
use super::{sift_test_lookup_reverse_cubes, sift_test_lookup_reverse_dims};
use crate::c::sift_host_free;
use crate::f2::storage::common::host_alloc_bytes;
use crate::f2::storage::granule::part::write_abi::CSecInput;
use crate::f2::storage::lookup::codecs::{
    finish_lookup_dicts, sift_lookup_raw_abort, sift_lookup_raw_add, sift_lookup_raw_finish,
    sift_lookup_raw_used,
};
use crate::f2::storage::lookup::deps_writer::{
    sift_deps_writer_close, sift_deps_writer_finish, sift_deps_writer_mark_candidate,
};
use crate::f2::storage::preagg::v2_add::{
    SiftRsPreaggV2AddSelectedArgs, sift_rs_preagg_v2_add_selected, sift_rs_preagg_v2_grow,
    sift_rs_preagg_v2_remap_images,
};
use crate::f2::storage::preagg::v2_stage::{
    sift_preagg_v2_rank_leaves, sift_rs_preagg_v2_finish_ng,
};
use crate::guard::opt_slice;
use crate::host::{SiftColIn, SiftDictEnc, SiftPreaggPlan, SiftRows, sift_pag_plan_derived};
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_part::lookup::cache::assemble_derived_list_section;
use sift_f2_part::lookup::dict::raw_cube_within_limit;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_add(
    b: *mut SiftDerivedListBuild,
    g: u32,
    cols: *const SiftColIn,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    bytes: u64,
    selected: *const bool,
) -> bool {
    if b.is_null() {
        return false;
    }
    unsafe {
        if (*b).skip {
            return false;
        }
        let mut meta: CLookupCacheMeta = FromZeros::new_zeroed();
        sift_host_lookup_cache_meta((*b).cache, &raw mut meta);
        if !derive_granule_ok(&meta, cols, nrows, selected) {
            sift_lookup_raw_abort((*b).raw_cube);
            sift_derived_list_skip_granule(b, g);
            return false;
        }
        let ncols = (*b).ncols as usize;
        let n = ncols + usize::from((*b).h.n_out);
        let old = MemoryContextSwitchTo((*b).granule);
        let all = host_alloc_bytes(n * size_of::<SiftColIn>(), true).cast::<SiftColIn>();
        let adict = host_alloc_bytes(n * size_of::<*const SiftDictEnc>(), true)
            .cast::<*const SiftDictEnc>();
        sift_pg_base::guard::copy_opt(cols, all, ncols);
        if !dicts.is_null() {
            sift_pg_base::guard::copy_opt(dicts, adict, ncols);
        }
        let mut refs = <LookupRefs as FromZeros>::new_zeroed();
        if !(*b).deps_writer.is_null() {
            refs_init(&mut refs, (*b).granule);
        }
        let mut dependent = false;
        let derived = derive_granule(
            b,
            &meta,
            g,
            cols,
            adict,
            nrows,
            selected,
            all.add(ncols),
            &mut dependent,
            &mut refs,
        );
        sift_host_lookup_cache_reset_scratch((*b).cache);
        if derived {
            commit_granule_refs(b, g, &mut refs, &mut dependent);
        } else if !(*b).deps_writer.is_null() {
            sift_deps_writer_mark_candidate((*b).deps_writer, g);
        }
        if dependent || !derived {
            mark_dependent(b, g);
        }
        if !derived {
            (*b).skip |= !(*b).explicit_plan;
            sift_lookup_raw_abort((*b).raw_cube);
            sift_derived_list_skip_granule(b, g);
            MemoryContextSwitchTo(old);
            MemoryContextReset((*b).granule);
            return false;
        }
        if !(*b).skip && (*b).pa.is_null() {
            let mut plan = <SiftPreaggPlan as FromZeros>::new_zeroed();
            let mut rows = <SiftRows as FromZeros>::new_zeroed();
            rows.ncols = n as i32;
            rows.nrows = nrows;
            rows.cols = all;
            let month = sift_host_lookup_schema_date_col((*b).schema, (*b).ncols, cols);
            set_rows_preagg_decl(&mut rows, (*b).decl);
            if sift_pag_plan_derived(
                &rows,
                adict,
                &mut plan,
                meta.fk,
                month,
                c_int::from((*b).h.n_out),
                meta.raw.as_ptr(),
                (*b).row_card,
            ) {
                MemoryContextSwitchTo((*b).cx);
                (*b).budget.slack = DERIVED_ROW_SLACK;
                (*b).pa = sift_preagg_v2_begin(&plan, 1, &raw mut (*b).budget);
                MemoryContextSwitchTo((*b).granule);
            }
        }
        let mut complete = false;
        if !(*b).pa.is_null() && !(*b).skip {
            let off = (*cols.add(meta.group as usize)).eoff;
            let nelems = (*off.add(nrows as usize) - *off) as u64;
            let gbytes = bytes.max(nelems * DERIVED_ELEMENT_BYTES);
            (*b).base_bytes += bytes;
            let pa = (*b).pa;
            pg_global::result(|| sift_rs_preagg_v2_grow(pa, g + 1));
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
            if !(*b).raw_cube.is_null() {
                if complete {
                    let _ =
                        sift_lookup_raw_add((*b).raw_cube, g, cols, adict, nrows, selected, gbytes);
                    if sift_lookup_raw_used((*b).raw_cube) > (*b).raw_cap {
                        sift_lookup_raw_abort((*b).raw_cube);
                    }
                } else {
                    sift_lookup_raw_abort((*b).raw_cube);
                }
            }
        }
        MemoryContextSwitchTo(old);
        MemoryContextReset((*b).granule);
        complete
    }
}
#[inline]
unsafe fn set_rows_preagg_decl(rows: &mut SiftRows, decl: *const c_void) {
    rows.preagg_decl = decl.cast();
}
unsafe fn close_build(b: *mut SiftDerivedListBuild, lock: c_int) {
    if b.is_null() {
        return;
    }
    unsafe {
        if !(*b).deps_writer.is_null() {
            sift_deps_writer_close((*b).deps_writer);
        }
        if (*b).owns_cache {
            sift_derived_cache_close((*b).cache, lock);
        }
        MemoryContextDelete((*b).cx);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_abort(b: *mut SiftDerivedListBuild) {
    unsafe { close_build(b, ACCESS_SHARE_LOCK) };
}
pub unsafe fn sift_derived_list_set_deps_out(
    b: *mut SiftDerivedListBuild,
    deps_sec: &mut CSecInput,
    raw_sec: *mut CSecInput,
    deps_has_refs: &mut bool,
) {
    if !b.is_null() {
        unsafe {
            (*b).deps_sec_out = deps_sec;
            (*b).raw_sec_out = raw_sec;
            (*b).deps_has_refs_out = deps_has_refs;
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_finish(
    b: *mut SiftDerivedListBuild,
    ng: u32,
    images: *const *const SiftDictEnc,
    len: *mut u64,
) -> *mut c_void {
    unsafe {
        let (deps_sec, raw_sec, deps_has_refs) = if b.is_null() {
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        } else {
            ((*b).deps_sec_out, (*b).raw_sec_out, (*b).deps_has_refs_out)
        };
        if !deps_sec.is_null() {
            deps_sec.write(CSecInput::default());
        }
        if !raw_sec.is_null() {
            raw_sec.write(CSecInput::default());
        }
        if !deps_has_refs.is_null() {
            deps_has_refs.write(false);
        }
        if b.is_null() {
            return ptr::null_mut();
        }
        let mut out_data: *mut u8 = ptr::null_mut();
        let mut out_len: u64 = 0;
        let can_finish = if !(*b).skip && !(*b).pa.is_null() && ng > 0 {
            if images.is_null() {
                true
            } else {
                let mut ok = false;
                let pa = (*b).pa;
                let ncols = (*b).ncols;
                pg_global::result(|| {
                    sift_rs_preagg_v2_remap_images(&mut *pa, ng, images, ncols, &mut ok)
                });
                ok
            }
        } else {
            false
        };
        if can_finish {
            let n_out = usize::from((*b).h.n_out);
            let (dwire, dlen, mut rank, nrank) = finish_lookup_dicts(&(*b).dict, n_out);
            sift_preagg_v2_rank_leaves(
                &mut *(*b).pa,
                (*b).ncols,
                n_out as i32,
                rank.as_mut_ptr(),
                nrank.as_ptr(),
            );
            #[cfg(feature = "testing")]
            if sift_test_lookup_reverse_dims && (*b).explicit_plan {
                sift_test_lookup_reverse_cubes((*b).pa, ng);
            }
            let mut pa_ptr = ptr::null_mut();
            let mut pa_len: u64 = 0;
            let pa = (*b).pa;
            pg_global::result(|| sift_rs_preagg_v2_finish_ng(pa, ng, &mut pa_len, &mut pa_ptr));
            for r in rank.iter().take(n_out) {
                if !r.is_null() {
                    sift_host_free(*r);
                }
            }
            if !pa_ptr.is_null() {
                let emit_dep =
                    !(*b).dependent.is_null() && (*b).ndependent > 0 && (*b).ndependent < ng;
                if !deps_sec.is_null() && !(*b).deps_writer.is_null() {
                    sift_deps_writer_finish(
                        (*b).deps_writer,
                        ng,
                        &raw mut (*b).rdep,
                        deps_sec,
                        deps_has_refs,
                    );
                    (*b).deps_writer = ptr::null_mut();
                }
                if !raw_sec.is_null() && !(*b).raw_cube.is_null() {
                    let mut rlen = 0u64;
                    let rdata = sift_lookup_raw_finish((*b).raw_cube, ng, images, &mut rlen);
                    if !rdata.is_null() {
                        if !raw_cube_within_limit(rlen, pa_len, (*b).base_bytes) {
                            sift_host_free(rdata);
                        } else {
                            raw_sec.write(CSecInput {
                                tag: SEC_LOOKUP_RAW_CUBE,
                                data: rdata.cast(),
                                len: rlen,
                                ..CSecInput::default()
                            });
                        }
                    }
                }
                let mut meta: CLookupCacheMeta = FromZeros::new_zeroed();
                sift_host_lookup_cache_meta((*b).cache, &raw mut meta);
                let (sec_p, sec_l) = {
                    let hb = &*(&raw const (*b).h).cast::<[u8; 168]>();
                    let ws = if meta.where_str.is_null() {
                        None
                    } else {
                        Some(CStr::from_ptr(meta.where_str).to_bytes())
                    };
                    let d0 = opt_slice(
                        dwire.first().copied().unwrap_or(ptr::null_mut()),
                        dlen.first().copied().unwrap_or(0) as usize,
                    );
                    let d1 = opt_slice(
                        dwire.get(1).copied().unwrap_or(ptr::null_mut()),
                        dlen.get(1).copied().unwrap_or(0) as usize,
                    );
                    let dicts_sl: &[&[u8]] = if (*b).h.n_out >= 2 { &[d0, d1] } else { &[d0] };
                    let dep_sl = if emit_dep {
                        Some(opt_slice((*b).dependent, dep_bytes(ng) as usize))
                    } else {
                        None
                    };
                    let pa_sl = opt_slice(pa_ptr.cast::<u8>(), pa_len as usize);
                    let sec = assemble_derived_list_section(hb, ws, dicts_sl, dep_sl, pa_sl);
                    let p = host_alloc_bytes(sec.len(), false);
                    if !sec.is_empty() && !p.is_null() {
                        sift_pg_base::guard::write_slice(p, sec.as_ref());
                    }
                    (p, sec.len() as u64)
                };
                out_data = sec_p;
                out_len = sec_l;
                sift_host_free(pa_ptr);
            }
            for d in dwire {
                sift_pg_base::guard::free_opt(d);
            }
        }
        if !out_data.is_null() {
            let mut meta: CLookupCacheMeta = FromZeros::new_zeroed();
            sift_host_lookup_cache_meta((*b).cache, &raw mut meta);
            *meta.published = true;
        }
        close_build(
            b,
            if !out_data.is_null() {
                NO_LOCK
            } else {
                ACCESS_SHARE_LOCK
            },
        );
        len.write(out_len);
        out_data.cast()
    }
}
