use crate::abi::ws::{
    SiftAggGranCountsC, SiftCHeadEntC, SiftParPlanC, SiftSrcHistC, SiftSrcPresenceC, SiftSrcRollupC,
    SiftSrcRollupNeedC, SiftSrcUnitAggC, SiftSrcUnitC, SiftSrcVecC, SiftSrcZoneC, SiftStoreSchemaC, SiftStoreStatsC,
    SiftUnitZoneC,
};
use crate::abi::ws::{SiftF1IdxC, sift_rs_col_unit_dict_match, sift_rs_col_unit_hll, sift_rs_col_unit_seg_range};
use crate::core::ctest::SiftColPredC;
use crate::core::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::guard::opt_slice_mut;
use crate::leaf::pg;
use crate::reader::meta::{f1_idx_layout_impl, sift_rs_f1_idx_stats};
use crate::reader::ops::{
    sift_rs_f1_idx_filter_text, sift_rs_f1_idx_filter_types, sift_rs_f1_idx_read, sift_rs_f1_idx_seg_count,
    sift_rs_f1_idx_seg_elem_count, sift_rs_f1_idx_seg_hist, sift_rs_f1_idx_split, sift_rs_f1_idx_unit_agg,
    sift_rs_f1_idx_unit_except, sift_rs_f1_idx_unit_head, sift_rs_f1_idx_unit_hist, sift_rs_f1_idx_unit_keeps_except,
    sift_rs_f1_idx_unit_presence, sift_rs_f1_idx_unit_rollup, sift_rs_f1_idx_unit_rows, sift_rs_f1_idx_zone,
};
use crate::reader::{
    f1_idx_open_keys_impl, sift_rs_f1_idx_begin, sift_rs_f1_idx_close, sift_rs_f1_idx_elems, sift_rs_f1_idx_next,
    sift_rs_f1_idx_nsb, sift_rs_f1_idx_pruned, sift_rs_f1_idx_select, sift_rs_f1_idx_source_layout,
    sift_rs_f1_idx_super, sift_rs_f1_idx_tids, sift_rs_f1_idx_unit_seg, sift_rs_f1_idx_vet_needed,
    sift_rs_f1_idx_view_size,
};
use crate::scan::SiftColRangeC;
use crate::store::eng_tbl::{sift_f1_idx_key_leaf, sift_f1_idx_preagg};
use crate::store_run::batch::sift_rs_f1_granules;
use crate::store_run::open::sift_rs_f1_close;
use crate::store_run::par::{F1ParScanC, sift_rs_f1_par_plan_cb, sift_rs_f1_par_zones};
use crate::store_run::sel::{selection_len, srcsel_live_impl, srcsel_vet_impl};
use crate::store_run::zone::{check_zone_scan, f1_key_scan_impl};
use crate::store_run::{sift_rs_f1_leaf_holds, sift_rs_f1_schema, sift_rs_f1_stats};
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::SiftAggSource;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::{McxtOps, McxtRef};
pub unsafe extern "C" fn sift_f1_idx_layout(index: *mut HostRel) -> *mut SiftSrcLayoutC {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            *out = f1_idx_layout_impl(&*index)?.as_ptr();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f1_idx_stats(index: *mut HostRel, st: *mut SiftSrcStatsC) {
    unsafe { pg_result(index, || sift_rs_f1_idx_stats(&*index, &mut *st.cast())) };
}
pub(crate) unsafe extern "C" fn sift_b3_idx_open(
    heap: *mut HostRel,
    index: *mut HostRel,
    snapshot: *mut sift_abi::HostSnap,
    mcxt: *mut HostMemCtx,
    view: *const c_void,
) -> *mut c_void {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            *out = ptr::from_mut(f1_idx_open_keys_impl(
                &*heap,
                &*index,
                snapshot.as_ref(),
                McxtRef::from_raw(mcxt),
                sift_pg_base::pg::borrow::PgRef::from_raw(view.cast()),
                None,
            )?)
            .cast();
            Ok(())
        })
    }
}
macro_rules! b3_idx_tramp {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?) => $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub(crate) unsafe extern "C" fn $name($($arg: $ty),*) {
                // SAFETY: caller passes valid F1 reader handle and arguments.
                unsafe { pg_global::result(|| $body) };
            }
        )*
    };
    (ret $($name:ident($($arg:ident: $ty:ty),* $(,)?) -> ($ret:ty, $def:expr) => |$out:ident| $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub(crate) unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller passes valid F1 reader handle and arguments.
                unsafe { pg_global::result_out($def, |$out| $body) }
            }
        )*
    };
    (val $($name:ident($($arg:ident: $ty:ty),* $(,)?) -> ($ret:ty, $def:expr) => $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub(crate) unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller passes valid F1 reader handle and arguments.
                unsafe {
                    pg_global::result_out($def, |out| {
                        *out = $body?;
                        Ok(())
                    })
                }
            }
        )*
    };
}

b3_idx_tramp! {
    sift_b3_idx_view_export(impl_p: *mut c_void, buf: *mut c_void) => {
        let r = &*impl_p.cast::<SiftF1IdxC<'_>>();
        let bytes=crate::scan::view_mem::sift_col_view_size(r.cs());
        crate::scan::view_mem::sift_col_view_export(r.cs(),opt_slice_mut(buf.cast(),bytes));
        Ok(())
    };
    sift_b3_idx_close(impl_p: *mut c_void) => sift_rs_f1_idx_close(sift_pg_base::pg::PgBox::from_raw(impl_p.cast()).ok_or_else(|| sift_host::SiftError::invariant("missing index reader"))?);
    sift_b3_idx_begin(impl_p: *mut c_void, sb_lo: u32, sb_hi: u32, prune: *const SiftSrcPruneC, nprune: c_int) => sift_rs_f1_idx_begin(&mut *impl_p.cast(), sb_lo, sb_hi, crate::guard::opt_slice(prune,nprune.max(0) as usize));
    sift_b3_idx_zone(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int, z: *mut SiftSrcZoneC) => sift_rs_f1_idx_zone(&*impl_p.cast(), leaf, &mut *z.cast());
    sift_b3_idx_live(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, bits: *mut u64) => {
        let r = &*impl_p.cast::<SiftF1IdxC<'_>>();
        srcsel_live_impl(&r.sel, &r.unit, opt_slice_mut(bits.cast(), selection_len(&r.sel, &r.unit)))
    };
    sift_b3_idx_vet(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, bits: *mut u64) => {
        let r = &*impl_p.cast::<SiftF1IdxC<'_>>();
        srcsel_vet_impl(&r.sel, &r.unit, opt_slice_mut(bits.cast(), selection_len(&r.sel, &r.unit)))
    };
    sift_b3_idx_read(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int, vec: *mut SiftSrcVecC) => sift_rs_f1_idx_read(&mut *impl_p.cast(), leaf, &mut *vec.cast());
    sift_b3_idx_tids(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, rows: *const u32, n: c_int, tids: *mut CItemPointerData) => sift_rs_f1_idx_tids(&*impl_p.cast(),crate::guard::opt_slice(rows,n.max(0) as usize),crate::guard::opt_slice_mut(tids.cast(),n.max(0) as usize));
    sift_b3_idx_split(impl_p: *mut c_void, _unit: *const SiftSrcUnitC) => sift_rs_f1_idx_split(&mut *impl_p.cast());
}

b3_idx_tramp! { ret
    sift_b3_idx_next(impl_p: *mut c_void, unit: *mut SiftSrcUnitC) -> (bool, false) => |out| sift_rs_f1_idx_next(&mut *impl_p.cast(), &mut *unit.cast(), out);
    sift_b3_idx_vet_needed(impl_p: *mut c_void, _unit: *const SiftSrcUnitC) -> (bool, false) => |out| sift_rs_f1_idx_vet_needed(&*impl_p.cast(), out);
}

b3_idx_tramp! { val
    sift_b3_idx_filter_types(impl_p: *mut c_void, unit: *const SiftSrcUnitC, leaf: c_int, types: u32, bits: *mut u64, known: *mut bool) -> (bool, false) => {
        let r = &*impl_p.cast::<SiftF1IdxC<'_>>();
        sift_rs_f1_idx_filter_types(r, &*unit, leaf, types, opt_slice_mut(bits, selection_len(&r.sel, &r.unit)), &mut *known.cast())
    };
    sift_b3_idx_dict_match(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int, op: c_int, c: *const SiftColValueC, lut: *mut u64) -> (bool, false) => sift_rs_col_unit_dict_match(&(*impl_p.cast::<SiftF1IdxC<'_>>()).unit, leaf, op, &*c, |n| opt_slice_mut(lut,n));
    sift_b3_idx_filter_text(impl_p: *mut c_void, unit: *const SiftSrcUnitC, leaf: c_int, op: c_int, c: *const SiftColValueC, negate: bool, bits: *mut u64, left: *mut bool) -> (bool, false) => {
        let r = &*impl_p.cast::<SiftF1IdxC<'_>>();
        if r.sel.compact { Ok(false) } else { sift_rs_f1_idx_filter_text(r, &*unit, leaf, op, &*c, negate, opt_slice_mut(bits, selection_len(&r.sel, &r.unit)), &mut *left.cast()) }
    };
    sift_b3_idx_unit_head(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int, desc: bool, want: u32, ent: *mut SiftCHeadEntC) -> (bool, false) => sift_rs_f1_idx_unit_head(&*impl_p.cast(), leaf, desc, opt_slice_mut(ent.cast(), want as usize));
    sift_b3_idx_unit_rows(impl_p: *mut c_void, _unit: *const SiftSrcUnitC) -> (c_int, -1) => sift_rs_f1_idx_unit_rows(&mut *impl_p.cast());
    sift_b3_idx_unit_agg(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int, agg: *mut SiftSrcUnitAggC) -> (bool, false) => sift_rs_f1_idx_unit_agg(&mut *impl_p.cast(), leaf, &mut *agg.cast());
    sift_b3_idx_unit_hist(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, dim: c_int, need: *const SiftSrcRollupNeedC, h: *mut SiftSrcHistC) -> (bool, false) => sift_rs_f1_idx_unit_hist(&mut *impl_p.cast(), dim, &*need, &mut *h.cast());
    sift_b3_idx_unit_rollup(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, list: c_int, need: *const SiftSrcRollupNeedC, rollup: *mut SiftSrcRollupC) -> (bool, false) => sift_rs_f1_idx_unit_rollup(&mut *impl_p.cast(), list, need.as_ref(), &mut *rollup.cast());
    sift_b3_idx_unit_presence(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int, p: *mut SiftSrcPresenceC) -> (bool, false) => sift_rs_f1_idx_unit_presence(&mut *impl_p.cast(), leaf, &mut *p.cast());
    sift_b3_idx_unit_except(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int) -> (bool, false) => sift_rs_f1_idx_unit_except(&mut *impl_p.cast(), leaf);
    sift_b3_idx_unit_keeps_except(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int) -> (bool, false) => sift_rs_f1_idx_unit_keeps_except(&*impl_p.cast(), leaf);
    sift_b3_idx_unit_hll(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int, blob: *mut *const u8) -> (bool, false) => sift_rs_col_unit_hll(&(*impl_p.cast::<SiftF1IdxC<'_>>()).unit, leaf).map(|found| { blob.write(found.as_ref().map_or(core::ptr::null(), |bytes| bytes.as_ptr())); found.is_some() });
    sift_b3_idx_unit_bridge(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, bridge: *const c_void) -> (bool, false) => Ok::<bool, sift_host::SiftError>(crate::scan::filter::sift_col_unit_bridge_may(&(*impl_p.cast::<SiftF1IdxC<'_>>()).unit, bridge.cast::<sift_abi::handles::SiftTidBridge>().as_ref()));
    sift_b3_idx_seg_count(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int, op: c_int, c: *const SiftColValueC, rows: *mut u64) -> (bool, false) => sift_rs_f1_idx_seg_count(&*impl_p.cast(), leaf, op, &*c, &mut *rows.cast());
    sift_b3_idx_seg_elem_count(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, p: *const SiftColPredC, rows: *mut u64) -> (bool, false) => sift_rs_f1_idx_seg_elem_count(&*impl_p.cast(), &*p, &mut *rows.cast());
    sift_b3_idx_seg_range_count(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, leaf: c_int, range: *const SiftColRangeC, cx: *mut HostMemCtx, rows: *mut u64, read: *mut *mut c_void) -> (bool, false) => {
        let r = &*impl_p.cast::<SiftF1IdxC<'_>>();
        if r.sel.compact { Ok(false) } else {
            *read = ptr::null_mut();
            sift_rs_col_unit_seg_range(&r.unit, leaf, &*range, |sb| {
                *read = crate::leaf::pg::bitmap_insert(cx, (*read).cast(), i64::from(sb))?.cast();
                Ok(())
            }).map(|count| if let Some(n) = count { *rows = n; true } else { false })
        }
    };
    sift_b3_idx_seg_hist(impl_p: *mut c_void, _unit: *const SiftSrcUnitC, dim: c_int, h: *mut SiftSrcHistC) -> (bool, false) => sift_rs_f1_idx_seg_hist(&mut *impl_p.cast(), dim, &mut *h.cast());
}
macro_rules! b3_misc_tramp {
    (rel $($name:ident($($arg:ident: $ty:ty),* $(,)?) [rel = $rel:expr] => $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub(crate) unsafe extern "C" fn $name($($arg: $ty),*) {
                // SAFETY: caller passes valid relation and F1 zone scan pointers.
                unsafe { pg_result($rel, || $body) };
            }
        )*
    };
    (pub_out $($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) -> ($ret:ty, $def:expr) => |$ok:ident| $body:expr;)*) => {
        $(
            $(#[$attr])*
            pub unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller passes valid F1 store/schema query pointers.
                unsafe { pg_global::result_out($def, |$ok| $body) }
            }
        )*
    };
}

b3_idx_tramp! {
    sift_b3_par_morsel_begin(scan: *mut sift_abi::handles::SiftAggScan, view: *const u64, nview: u32) => pg::run(|err| pg::raw::fold_begin(scan.cast(), u64::from(nview), view.cast(), err));
    sift_b3_par_morsel(scan: *mut sift_abi::handles::SiftAggScan, into: *mut c_void, _ref_p: *const c_void, first: u32, n: u32) => pg::run(|err| pg::raw::fold_range(scan.cast(), u64::from(first), u64::from(n), into.cast(), err));
    sift_b3_par_unmatched(scan: *mut sift_abi::handles::SiftAggScan) => pg::run(|err| pg::raw::fold_unmatched(scan.cast(), err));
    sift_b3_par_end(scan: *mut sift_abi::handles::SiftAggScan) => pg::run(|err| pg::raw::fold_close(scan.cast(), err));
}

/// The arguments of the C fold driver.
struct FoldCall {
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut c_void,
    quals: *mut sift_abi::PgList,
    estate: *mut sift_abi::PgExecutorState,
    stats: *mut c_void,
    star: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    keys: *const c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
}
fn fold_run(call: FoldCall, rel: &HostRel, is_table: bool) -> Result<(), sift_host::SiftError> {
    let FoldCall { spec, g, quals, estate, stats, star, snap, keys, next_chunk, chunk_arg } = call;
    let mut args: [*mut c_void; 11] = [
        spec.cast_mut().cast(),
        g,
        rel.as_ptr().cast(),
        quals.cast(),
        estate.cast(),
        stats,
        star,
        snap.cast(),
        keys.cast_mut(),
        next_chunk.cast_mut(),
        chunk_arg,
    ];
    // SAFETY: the driver reads the eleven values in this order.
    pg::run(|err| unsafe { pg::raw::parallel_context(args.as_mut_ptr().cast(), is_table, err) })
}
b3_misc_tramp! { rel
    sift_b3_zone_scan_table(spec: *const sift_abi::handles::SiftAggSpec, g: *mut c_void, rel: *mut HostRel, quals: *const sift_abi::PgList, snap: *mut sift_abi::HostSnap, _skip: *const u64, nskip: c_int, stats: *mut c_void, star: *mut c_void, next_chunk: *const c_void, chunk_arg: *mut c_void) [rel = rel] => {
        check_zone_scan(&*rel, true, nskip, false)?;
        let (_, clauses, estate) = pg::estate(quals.cast());
        let (quals, keys) = (clauses, ptr::null());
        fold_run(FoldCall { spec, g, quals, estate, stats, star, snap, keys, next_chunk, chunk_arg }, &*rel, true)
    };
    sift_b3_zone_scan_run(spec: *const sift_abi::handles::SiftAggSpec, g: *mut c_void, _heap: *mut HostRel, index: *mut HostRel, keys: *const c_void, nkeys: c_int, snap: *mut sift_abi::HostSnap, _skip: *const u64, nskip: c_int, router: *const c_void, stats: *mut c_void, star: *mut c_void, next_chunk: *const c_void, chunk_arg: *mut c_void) [rel = index] => {
        check_zone_scan(&*index, false, nskip, !router.is_null())?;
        let scan = f1_key_scan_impl(&*index, sift_pg_base::guard::opt_slice(keys.cast(), nkeys.max(0) as usize),
            spec.cast::<sift_pg_base::abi::agg_types::CSiftAggSpec>().as_ref(), star.cast::<sift_abi::handles::SiftAggStarRun>().as_ref())?;
        let quals = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_col::fold_driver::sift_srcfold_scankey_quals((*index).as_ptr(), keys.cast_mut().cast(), nkeys)
        })?;
        let (estate, keys) = (ptr::null_mut(), ptr::from_ref(&scan).cast());
        fold_run(FoldCall { spec, g, quals, estate, stats, star, snap, keys, next_chunk, chunk_arg }, &*index, false)
    };
    sift_b3_zone_scan_arms(cohort: *mut c_void, arms: *const c_void, heap: *mut HostRel, index: *mut HostRel, keys: *const c_void, nkeys: c_int, snap: *mut sift_abi::HostSnap) [rel = index] => {
        let scan = if let Some(rel) = index.as_ref() {
            f1_key_scan_impl(rel, sift_pg_base::guard::opt_slice(keys.cast(), nkeys.max(0) as usize), None, None)?
        } else {
            sift_pg_base::zero::FromZeros::new_zeroed()
        };
        pg::parallel_scan(
            snap.cast(),
            ptr::from_ref(&scan).cast(),
            cohort.cast(),
            arms.cast(),
            index.cast(),
            heap,
            keys.cast_mut().cast(),
            i64::from(nkeys),
        )
    };
}

b3_misc_tramp! { pub_out
    #[unsafe(no_mangle)]
    sift_b3_f1_schema(relid: u32, is_table: bool, out: *mut SiftStoreSchemaC) -> (bool, false) => |ok| { out.write(sift_rs_f1_schema(relid, is_table)?); *ok = true; Ok(()) };
    #[unsafe(no_mangle)]
    sift_b3_f1_stats(relid: u32, is_table: bool, out: *mut SiftStoreStatsC) -> (bool, false) => |ok| { out.write(sift_rs_f1_stats(relid, is_table)?); *ok = true; Ok(()) };
    #[unsafe(no_mangle)]
    sift_b3_f1_leaf_holds(relid: u32, is_table: bool, att: c_int, cls: c_int) -> (bool, false) => |ok| { *ok = sift_rs_f1_leaf_holds(relid, is_table, att, cls)?; Ok(()) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_b3_par_begin(
    spec: *const sift_abi::handles::SiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *const c_void,
    nkeys: c_int,
    quals: *const sift_abi::PgList,
    snap: *mut sift_abi::HostSnap,
    stats: *mut c_void,
    star: *mut c_void,
    _rows: *mut c_void,
    emit: *const c_void,
    emit_arg: *mut c_void,
) -> *mut c_void {
    // SAFETY: caller passes valid parallel agg scan arguments.
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            if index.is_null() == quals.is_null() {
                return Err(crate::common::invariant_err(
                    "a parallel scan of Format 1 reads a sift_col index by its scan keys or a sift_table by its quals",
                ));
            }
            let agg = &*spec.cast::<sift_pg_base::abi::agg_types::CSiftAggSpec>();
            agg.check_counts()?;
            let cx = crate::common::allocset_create(None, c"sift f1 parallel scan")?;
            let key_scan = if let Some(rel) = index.as_ref() {
                f1_key_scan_impl(
                    rel,
                    sift_pg_base::guard::opt_slice(keys.cast(), nkeys.max(0) as usize),
                    Some(agg),
                    star.cast::<sift_abi::handles::SiftAggStarRun>().as_ref(),
                )?
            } else {
                sift_pg_base::zero::FromZeros::new_zeroed()
            };
            let scan = F1ParScanC {
                spec: spec.cast(),
                heap,
                index,
                keys: keys.cast_mut().cast(),
                nkeys,
                quals,
                snap,
                stats,
                star,
                emit,
                emit_arg,
                cx,
                view: ptr::null(),
                fold: ptr::null_mut(),
                src: ptr::null_mut(),
                key_scan,
                cube: ptr::null_mut(),
            };
            *out = ptr::from_mut(McxtRef::from_raw(scan.cx).alloc(scan)?).cast();
            Ok(())
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_par_plan(
    scan: *mut sift_abi::handles::SiftAggScan,
    _router: *const c_void,
    out: *mut SiftParPlanC,
) {
    // SAFETY: caller passes valid scan and plan out pointer.
    unsafe { pg_global::result(|| sift_rs_f1_par_plan_cb(&*scan.cast(), &mut *out.cast())) };
}
pub(crate) unsafe extern "C" fn sift_b3_par_zones(
    scan: *mut sift_abi::handles::SiftAggScan,
    plan: *const SiftParPlanC,
    attno: i16,
    out: *mut SiftUnitZoneC,
) -> bool {
    // SAFETY: caller passes valid scan, plan, and out pointers.
    unsafe {
        pg_global::result_out(false, |ok| {
            let plan = &*plan;
            let ngran = if plan.nrefs > 0 {
                (*plan.refs.cast::<sift_pg_agg_exec::abi::par::CSiftParPartHdr>()).ngranules
            } else {
                0
            };
            *ok = sift_rs_f1_par_zones(
                &*scan.cast(),
                plan,
                attno,
                sift_pg_base::guard::opt_slice_mut(out.cast(), ngran as usize),
            )?;
            Ok(())
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_zone_compile(
    heap: *mut HostRel,
    indexqual: *mut c_void,
    _jsonqual: *mut c_void,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    // SAFETY: caller passes valid heap, qual, and memory context pointers.
    unsafe {
        pg_result_out(heap, ptr::null_mut(), |out| {
            *out = pg::run(|err| pg::raw::parallel_open(cx.cast(), heap, indexqual.cast(), err))?.cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_b3_f1_granules(base: *mut SiftAggSource, out: *mut SiftAggGranCountsC) {
    // SAFETY: caller passes valid source and counts pointers.
    unsafe { pg_global::result(|| sift_rs_f1_granules(&*base.cast(), &mut *out)) };
}
pub unsafe extern "C" fn sift_b3_f1_close(base: *mut SiftAggSource) {
    // SAFETY: caller passes valid source pointer.
    unsafe {
        pg_global::result(|| {
            sift_rs_f1_close(
                sift_pg_base::pg::PgBox::from_raw(base.cast())
                    .ok_or_else(|| sift_host::SiftError::invariant("a closing Format 1 scan has a source"))?,
            )
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_b3_f1_owns_rel(relid: u32, is_table: bool) -> bool {
    // SAFETY: checks whether F1 owns `relid`.
    unsafe {
        pg_global::result_out(false, |out| {
            *out = crate::abi::ws::f1_owns_rel_try(relid, is_table)?;
            Ok(())
        })
    }
}
/// C-ABI mirror of `SiftF1ReaderOps` (41 function pointers).
#[repr(C)]
#[derive(Debug)]
pub struct SiftF1ReaderOpsC {
    pub layout: unsafe extern "C" fn(*mut HostRel) -> *mut SiftSrcLayoutC,
    pub stats: unsafe extern "C" fn(*mut HostRel, *mut SiftSrcStatsC),
    pub preagg: unsafe extern "C" fn(*mut HostRel, *mut c_void),
    pub key_leaf: Option<unsafe extern "C" fn(*mut HostRel) -> c_int>,
    pub open: unsafe extern "C" fn(
        *mut HostRel,
        *mut HostRel,
        *mut sift_abi::HostSnap,
        *mut HostMemCtx,
        *const c_void,
    ) -> *mut c_void,
    pub view_size: unsafe extern "C" fn(*mut c_void) -> usize,
    pub view_export: unsafe extern "C" fn(*mut c_void, *mut c_void),
    pub close: unsafe extern "C" fn(*mut c_void),
    pub pruned: unsafe extern "C" fn(*mut c_void, *mut SiftAggGranCountsC),
    pub source_layout: unsafe extern "C" fn(*const c_void) -> *const SiftSrcLayoutC,
    pub nsb: unsafe extern "C" fn(*mut c_void) -> u32,
    pub select: unsafe extern "C" fn(*mut c_void, *const c_void),
    pub begin: unsafe extern "C" fn(*mut c_void, u32, u32, *const SiftSrcPruneC, c_int),
    pub elems: Option<unsafe extern "C" fn(*mut c_void, *const SiftColPruneC)>,
    pub next: unsafe extern "C" fn(*mut c_void, *mut SiftSrcUnitC) -> bool,
    pub zone: Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut SiftSrcZoneC)>,
    pub live: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, *mut u64),
    pub vet_needed: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC) -> bool,
    pub vet: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, *mut u64),
    pub filter_types: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, u32, *mut u64, *mut bool) -> bool,
    pub read: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut SiftSrcVecC),
    pub dict_match:
        unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, c_int, *const SiftColValueC, *mut u64) -> bool,
    pub filter_text: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        c_int,
        c_int,
        *const SiftColValueC,
        bool,
        *mut u64,
        *mut bool,
    ) -> bool,
    pub tids: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, *const u32, c_int, *mut CItemPointerData),
    pub unit_head: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, bool, u32, *mut SiftCHeadEntC) -> bool,
    pub unit_rows: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC) -> c_int,
    pub unit_agg: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut SiftSrcUnitAggC) -> bool,
    pub unit_hist: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        c_int,
        *const SiftSrcRollupNeedC,
        *mut SiftSrcHistC,
    ) -> bool,
    pub unit_rollup: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        c_int,
        *const SiftSrcRollupNeedC,
        *mut SiftSrcRollupC,
    ) -> bool,
    pub unit_presence: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut SiftSrcPresenceC) -> bool,
    pub unit_seg:
        unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC) -> *const sift_pg_col::host::types::SiftColSegmentC,
    pub super_fn: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub split: Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC)>,
    pub unit_except: Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int) -> bool>,
    pub unit_keeps_except: Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int) -> bool>,
    pub unit_hll: Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut *const u8) -> bool>,
    pub unit_bridge: Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, *const c_void) -> bool>,
    pub seg_count: Option<
        unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, c_int, *const SiftColValueC, *mut u64) -> bool,
    >,
    pub seg_elem_count:
        Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, *const SiftColPredC, *mut u64) -> bool>,
    pub seg_range_count: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const SiftSrcUnitC,
            c_int,
            *const SiftColRangeC,
            *mut HostMemCtx,
            *mut u64,
            *mut *mut c_void,
        ) -> bool,
    >,
    pub seg_hist: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut SiftSrcHistC) -> bool,
}
#[unsafe(no_mangle)]
pub static sift_f1_idx_reader: SiftF1ReaderOpsC = SiftF1ReaderOpsC {
    layout: sift_f1_idx_layout,
    stats: sift_f1_idx_stats,
    preagg: sift_f1_idx_preagg,
    key_leaf: Some(sift_f1_idx_key_leaf),
    open: sift_b3_idx_open,
    view_size: sift_rs_f1_idx_view_size,
    view_export: sift_b3_idx_view_export,
    close: sift_b3_idx_close,
    pruned: sift_rs_f1_idx_pruned,
    source_layout: sift_rs_f1_idx_source_layout,
    nsb: sift_rs_f1_idx_nsb,
    select: sift_rs_f1_idx_select,
    begin: sift_b3_idx_begin,
    elems: Some(sift_rs_f1_idx_elems),
    next: sift_b3_idx_next,
    zone: Some(sift_b3_idx_zone),
    live: sift_b3_idx_live,
    vet_needed: sift_b3_idx_vet_needed,
    vet: sift_b3_idx_vet,
    filter_types: sift_b3_idx_filter_types,
    read: sift_b3_idx_read,
    dict_match: sift_b3_idx_dict_match,
    filter_text: sift_b3_idx_filter_text,
    tids: sift_b3_idx_tids,
    unit_head: sift_b3_idx_unit_head,
    unit_rows: sift_b3_idx_unit_rows,
    unit_agg: sift_b3_idx_unit_agg,
    unit_hist: sift_b3_idx_unit_hist,
    unit_rollup: sift_b3_idx_unit_rollup,
    unit_presence: sift_b3_idx_unit_presence,
    unit_seg: sift_rs_f1_idx_unit_seg,
    super_fn: Some(sift_rs_f1_idx_super),
    split: Some(sift_b3_idx_split),
    unit_except: Some(sift_b3_idx_unit_except),
    unit_keeps_except: Some(sift_b3_idx_unit_keeps_except),
    unit_hll: Some(sift_b3_idx_unit_hll),
    unit_bridge: Some(sift_b3_idx_unit_bridge),
    seg_count: Some(sift_b3_idx_seg_count),
    seg_elem_count: Some(sift_b3_idx_seg_elem_count),
    seg_range_count: Some(sift_b3_idx_seg_range_count),
    seg_hist: sift_b3_idx_seg_hist,
};
