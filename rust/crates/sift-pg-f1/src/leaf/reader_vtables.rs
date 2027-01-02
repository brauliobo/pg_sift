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
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::{McxtOps, McxtRef};
pub extern "C" fn sift_f1_idx_layout(index: &HostRel) -> *mut SiftSrcLayoutC {
    crate::common::rel_result_out(Some(index), ptr::null_mut(), |out| {
        *out = f1_idx_layout_impl(index)?.as_ptr();
        Ok(())
    })
}
pub extern "C" fn sift_f1_idx_stats(index: &HostRel, st: &mut SiftSrcStatsC) {
    unsafe {
        crate::common::rel_result(Some(index), || {
            sift_rs_f1_idx_stats(index, &mut *ptr::from_mut(st).cast()).map(|_| ())
        })
    };
}
pub(crate) extern "C" fn sift_b3_idx_open(
    heap: &HostRel,
    index: Option<&HostRel>,
    snapshot: Option<&sift_abi::HostSnap>,
    mcxt: &HostMemCtx,
    view: Option<PgRef<'_, c_void>>,
) -> *mut c_void {
    let Some(index) = index else { return ptr::null_mut() };
    unsafe {
        crate::common::rel_result_out(Some(index), ptr::null_mut(), |out| {
            *out = ptr::from_mut(f1_idx_open_keys_impl(
                heap,
                index,
                snapshot,
                McxtRef::from_raw(mcxt.as_ptr()),
                view.and_then(|v| PgRef::from_raw(v.as_ptr().cast())),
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
            pub(crate) extern "C" fn $name($($arg: $ty),*) {
                // SAFETY: caller passes valid F1 reader handle and arguments.
                unsafe { crate::common::global_result(|| $body) };
            }
        )*
    };
    (ret $($name:ident($($arg:ident: $ty:ty),* $(,)?) -> ($ret:ty, $def:expr) => |$out:ident| $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub(crate) extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller passes valid F1 reader handle and arguments.
                unsafe { crate::common::global_result_out($def, |$out| $body) }
            }
        )*
    };
    (val $($name:ident($($arg:ident: $ty:ty),* $(,)?) -> ($ret:ty, $def:expr) => $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub(crate) extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller passes valid F1 reader handle and arguments.
                unsafe {
                    crate::common::global_result_out($def, |out| {
                        *out = $body?;
                        Ok(())
                    })
                }
            }
        )*
    };
}

b3_idx_tramp! {
    sift_b3_idx_view_export(impl_p: PgRef<'_, c_void>, buf: PgRef<'_, c_void>) => {
        let r = &*impl_p.as_ptr().cast::<SiftF1IdxC<'_>>();
        let bytes=crate::scan::view_mem::sift_col_view_size(r.cs());
        crate::scan::view_mem::sift_col_view_export(r.cs(),opt_slice_mut(buf.as_ptr().cast(),bytes));
        Ok(())
    };
    sift_b3_idx_close(impl_p: PgRef<'_, c_void>) => sift_rs_f1_idx_close(sift_pg_base::pg::PgBox::from_raw(impl_p.as_ptr().cast()).ok_or_else(|| sift_host::SiftError::invariant("missing index reader"))?);
    sift_b3_idx_begin(impl_p: PgRef<'_, c_void>, sb_lo: u32, sb_hi: u32, prune: Option<PgRef<'_, SiftSrcPruneC>>, nprune: c_int) => sift_rs_f1_idx_begin(&mut *impl_p.as_ptr().cast(), sb_lo, sb_hi, crate::guard::opt_slice(prune.map_or(ptr::null(), |p| p.as_ptr().cast_const()),nprune.max(0) as usize));
    sift_b3_idx_zone(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int, z: &mut SiftSrcZoneC) => sift_rs_f1_idx_zone(&*impl_p.as_ptr().cast(), leaf, &mut *ptr::from_mut(z).cast());
    sift_b3_idx_live(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, bits: Option<PgRef<'_, u64>>) => {
        let r = &*impl_p.as_ptr().cast::<SiftF1IdxC<'_>>();
        srcsel_live_impl(&r.sel, &r.unit, opt_slice_mut(bits.map_or(ptr::null_mut(), PgRef::as_ptr).cast(), selection_len(&r.sel, &r.unit)))
    };
    sift_b3_idx_vet(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, bits: Option<PgRef<'_, u64>>) => {
        let r = &*impl_p.as_ptr().cast::<SiftF1IdxC<'_>>();
        srcsel_vet_impl(&r.sel, &r.unit, opt_slice_mut(bits.map_or(ptr::null_mut(), PgRef::as_ptr).cast(), selection_len(&r.sel, &r.unit)))
    };
    sift_b3_idx_read(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int, vec: &mut SiftSrcVecC) => sift_rs_f1_idx_read(&mut *impl_p.as_ptr().cast(), leaf, &mut *ptr::from_mut(vec).cast());
    sift_b3_idx_tids(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, rows: Option<PgRef<'_, u32>>, n: c_int, tids: Option<PgRef<'_, CItemPointerData>>) => sift_rs_f1_idx_tids(&*impl_p.as_ptr().cast(),crate::guard::opt_slice(rows.map_or(ptr::null(), |p| p.as_ptr().cast_const()),n.max(0) as usize),crate::guard::opt_slice_mut(tids.map_or(ptr::null_mut(), PgRef::as_ptr).cast(),n.max(0) as usize));
    sift_b3_idx_split(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC) => sift_rs_f1_idx_split(&mut *impl_p.as_ptr().cast());
}

b3_idx_tramp! { ret
    sift_b3_idx_next(impl_p: PgRef<'_, c_void>, unit: &mut SiftSrcUnitC) -> (bool, false) => |out| sift_rs_f1_idx_next(&mut *impl_p.as_ptr().cast(), &mut *ptr::from_mut(unit).cast(), out);
    sift_b3_idx_vet_needed(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC) -> (bool, false) => |out| sift_rs_f1_idx_vet_needed(&*impl_p.as_ptr().cast(), out);
}

b3_idx_tramp! { val
    sift_b3_idx_filter_types(impl_p: PgRef<'_, c_void>, unit: &SiftSrcUnitC, leaf: c_int, types: u32, bits: Option<PgRef<'_, u64>>, known: &mut bool) -> (bool, false) => {
        let r = &*impl_p.as_ptr().cast::<SiftF1IdxC<'_>>();
        sift_rs_f1_idx_filter_types(r, unit, leaf, types, opt_slice_mut(bits.map_or(ptr::null_mut(), PgRef::as_ptr), selection_len(&r.sel, &r.unit)), &mut *ptr::from_mut(known).cast())
    };
    sift_b3_idx_dict_match(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int, op: c_int, c: &SiftColValueC, lut: Option<PgRef<'_, u64>>) -> (bool, false) => sift_rs_col_unit_dict_match(&(*impl_p.as_ptr().cast::<SiftF1IdxC<'_>>()).unit, leaf, op, c, |n| opt_slice_mut(lut.map_or(ptr::null_mut(), PgRef::as_ptr),n));
    sift_b3_idx_filter_text(impl_p: PgRef<'_, c_void>, unit: &SiftSrcUnitC, leaf: c_int, op: c_int, c: &SiftColValueC, negate: bool, bits: Option<PgRef<'_, u64>>, left: &mut bool) -> (bool, false) => {
        let r = &*impl_p.as_ptr().cast::<SiftF1IdxC<'_>>();
        if r.sel.compact { Ok(false) } else { sift_rs_f1_idx_filter_text(r, unit, leaf, op, c, negate, opt_slice_mut(bits.map_or(ptr::null_mut(), PgRef::as_ptr), selection_len(&r.sel, &r.unit)), &mut *ptr::from_mut(left).cast()) }
    };
    sift_b3_idx_unit_head(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int, desc: bool, want: u32, ent: Option<PgRef<'_, SiftCHeadEntC>>) -> (bool, false) => sift_rs_f1_idx_unit_head(&*impl_p.as_ptr().cast(), leaf, desc, opt_slice_mut(ent.map_or(ptr::null_mut(), PgRef::as_ptr).cast(), want as usize));
    sift_b3_idx_unit_rows(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC) -> (c_int, -1) => sift_rs_f1_idx_unit_rows(&mut *impl_p.as_ptr().cast());
    sift_b3_idx_unit_agg(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int, agg: &mut SiftSrcUnitAggC) -> (bool, false) => sift_rs_f1_idx_unit_agg(&mut *impl_p.as_ptr().cast(), leaf, &mut *ptr::from_mut(agg).cast());
    sift_b3_idx_unit_hist(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, dim: c_int, need: &SiftSrcRollupNeedC, h: &mut SiftSrcHistC) -> (bool, false) => sift_rs_f1_idx_unit_hist(&mut *impl_p.as_ptr().cast(), dim, need, &mut *ptr::from_mut(h).cast());
    sift_b3_idx_unit_rollup(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, list: c_int, need: Option<&SiftSrcRollupNeedC>, rollup: &mut SiftSrcRollupC) -> (bool, false) => sift_rs_f1_idx_unit_rollup(&mut *impl_p.as_ptr().cast(), list, need, &mut *ptr::from_mut(rollup).cast());
    sift_b3_idx_unit_presence(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int, p: &mut SiftSrcPresenceC) -> (bool, false) => sift_rs_f1_idx_unit_presence(&mut *impl_p.as_ptr().cast(), leaf, &mut *ptr::from_mut(p).cast());
    sift_b3_idx_unit_except(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int) -> (bool, false) => sift_rs_f1_idx_unit_except(&mut *impl_p.as_ptr().cast(), leaf);
    sift_b3_idx_unit_keeps_except(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int) -> (bool, false) => sift_rs_f1_idx_unit_keeps_except(&*impl_p.as_ptr().cast(), leaf);
    sift_b3_idx_unit_hll(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int, blob: &mut *const u8) -> (bool, false) => sift_rs_col_unit_hll(&(*impl_p.as_ptr().cast::<SiftF1IdxC<'_>>()).unit, leaf).map(|found| { *blob = found.as_ref().map_or(core::ptr::null(), |bytes| bytes.as_ptr()); found.is_some() });
    sift_b3_idx_unit_bridge(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, bridge: Option<&sift_abi::handles::SiftTidBridge>) -> (bool, false) => Ok::<bool, sift_host::SiftError>(crate::scan::filter::sift_col_unit_bridge_may(&(*impl_p.as_ptr().cast::<SiftF1IdxC<'_>>()).unit, bridge));
    sift_b3_idx_seg_count(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int, op: c_int, c: &SiftColValueC, rows: &mut u64) -> (bool, false) => sift_rs_f1_idx_seg_count(&*impl_p.as_ptr().cast(), leaf, op, c, &mut *ptr::from_mut(rows).cast());
    sift_b3_idx_seg_elem_count(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, p: &SiftColPredC, rows: &mut u64) -> (bool, false) => sift_rs_f1_idx_seg_elem_count(&*impl_p.as_ptr().cast(), p, &mut *ptr::from_mut(rows).cast());
    sift_b3_idx_seg_range_count(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, leaf: c_int, range: &SiftColRangeC, cx: &HostMemCtx, rows: &mut u64, read: &mut *mut c_void) -> (bool, false) => {
        let r = &*impl_p.as_ptr().cast::<SiftF1IdxC<'_>>();
        if r.sel.compact { Ok(false) } else {
            *read = ptr::null_mut();
            sift_rs_col_unit_seg_range(&r.unit, leaf, range, |sb| {
                *read = crate::leaf::pg::bitmap_insert(&*cx.as_ptr(), (*read).cast::<sift_abi::PgBitmapset>().as_mut(), i64::from(sb))?.cast();
                Ok(())
            }).map(|count| if let Some(n) = count { *rows = n; true } else { false })
        }
    };
    sift_b3_idx_seg_hist(impl_p: PgRef<'_, c_void>, _unit: &SiftSrcUnitC, dim: c_int, h: &mut SiftSrcHistC) -> (bool, false) => sift_rs_f1_idx_seg_hist(&mut *impl_p.as_ptr().cast(), dim, &mut *ptr::from_mut(h).cast());
}
macro_rules! b3_misc_tramp {
    (rel $($name:ident($($arg:ident: $ty:ty),* $(,)?) [rel = $rel:expr] => $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub(crate) extern "C" fn $name($($arg: $ty),*) {
                // SAFETY: caller passes valid relation and F1 zone scan pointers.
                unsafe { pg_result($rel, || $body) };
            }
        )*
    };
    (pub_out $($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) -> ($ret:ty, $def:expr) => |$ok:ident| $body:expr;)*) => {
        $(
            $(#[$attr])*
            pub extern "C" fn $name($($arg: $ty),*) -> $ret {
                crate::common::global_result_out($def, |$ok| $body)
            }
        )*
    };
}

b3_idx_tramp! {
    sift_b3_par_morsel_begin(scan: PgRef<'_, sift_abi::handles::SiftAggScan>, view: Option<PgRef<'_, u64>>, nview: u32) => pg::fold_begin(&mut *scan.as_ptr().cast(), u64::from(nview), view.map_or(ptr::null_mut(), PgRef::as_ptr).cast());
    sift_b3_par_morsel(scan: PgRef<'_, sift_abi::handles::SiftAggScan>, into: PgRef<'_, c_void>, _ref_p: Option<PgRef<'_, c_void>>, first: u32, n: u32) => pg::fold_range(&mut *scan.as_ptr().cast(), u64::from(first), u64::from(n), &mut *into.as_ptr().cast());
    sift_b3_par_unmatched(scan: PgRef<'_, sift_abi::handles::SiftAggScan>) => pg::fold_unmatched(&mut *scan.as_ptr().cast());
    sift_b3_par_end(scan: PgRef<'_, sift_abi::handles::SiftAggScan>) => pg::fold_close(&mut *scan.as_ptr().cast());
}

#[inline]
fn raw_opt<T>(p: Option<PgRef<'_, T>>) -> *mut c_void {
    p.map_or(ptr::null_mut(), |r| r.as_ptr().cast())
}
b3_misc_tramp! { rel
    sift_b3_zone_scan_table(spec: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>, g: Option<PgRef<'_, c_void>>, rel: Option<&HostRel>, quals: Option<PgRef<'_, sift_abi::PgList>>, snap: Option<PgRef<'_, sift_abi::HostSnap>>, _skip: Option<PgRef<'_, u64>>, nskip: c_int, stats: Option<PgRef<'_, c_void>>, star: Option<PgRef<'_, c_void>>, next_chunk: Option<PgRef<'_, c_void>>, chunk_arg: Option<PgRef<'_, c_void>>) [rel = rel.map_or(ptr::null_mut(), HostRel::as_ptr)] => {
        let (Some(rel), Some(quals)) = (rel, quals) else { return Ok(()) };
        check_zone_scan(rel, true, nskip, false)?;
        let (_, clauses, estate) = pg::estate(&*quals.as_ptr().cast());
        let mut args = [raw_opt(spec), raw_opt(g), rel.as_ptr().cast(), clauses.cast(), estate.cast(),
            raw_opt(stats), raw_opt(star), raw_opt(snap), ptr::null_mut(), raw_opt(next_chunk), raw_opt(chunk_arg)];
        pg::parallel_context(args.as_mut_ptr().cast(), true)
    };
    sift_b3_zone_scan_run(spec: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>, g: Option<PgRef<'_, c_void>>, _heap: Option<&HostRel>, index: Option<&HostRel>, keys: Option<PgRef<'_, c_void>>, nkeys: c_int, snap: Option<PgRef<'_, sift_abi::HostSnap>>, _skip: Option<PgRef<'_, u64>>, nskip: c_int, router: Option<PgRef<'_, c_void>>, stats: Option<PgRef<'_, c_void>>, star: Option<PgRef<'_, c_void>>, next_chunk: Option<PgRef<'_, c_void>>, chunk_arg: Option<PgRef<'_, c_void>>) [rel = index.map_or(ptr::null_mut(), HostRel::as_ptr)] => {
        let Some(index) = index else { return Ok(()) };
        check_zone_scan(index, false, nskip, router.is_some())?;
        let (keys_p, star_p, spec_p) = (raw_opt(keys), raw_opt(star), raw_opt(spec));
        let scan = f1_key_scan_impl(index, sift_pg_base::guard::opt_slice(keys_p.cast(), nkeys.max(0) as usize),
            spec_p.cast::<sift_pg_base::abi::agg_types::CSiftAggSpec>().as_ref(), star_p.cast::<sift_abi::handles::SiftAggStarRun>().as_ref())?;
        let quals = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_col::fold_driver::sift_srcfold_scankey_quals(index.as_ptr(), keys_p.cast(), nkeys)
        })?;
        let mut args = [spec_p, raw_opt(g), index.as_ptr().cast(), quals.cast(), ptr::null_mut(),
            raw_opt(stats), star_p, raw_opt(snap), ptr::from_ref(&scan).cast_mut().cast(), raw_opt(next_chunk), raw_opt(chunk_arg)];
        pg::parallel_context(args.as_mut_ptr().cast(), false)
    };
    sift_b3_zone_scan_arms(cohort: Option<PgRef<'_, c_void>>, arms: Option<PgRef<'_, c_void>>, heap: Option<&HostRel>, index: Option<&HostRel>, keys: Option<PgRef<'_, c_void>>, nkeys: c_int, snap: Option<PgRef<'_, sift_abi::HostSnap>>) [rel = index.map_or(ptr::null_mut(), HostRel::as_ptr)] => {
        let keys_p = raw_opt(keys);
        let scan = if let Some(rel) = index {
            f1_key_scan_impl(rel, sift_pg_base::guard::opt_slice(keys_p.cast(), nkeys.max(0) as usize), None, None)?
        } else {
            sift_pg_base::zero::FromZeros::new_zeroed()
        };
        pg::parallel_scan(raw_opt(snap).cast(), ptr::from_ref(&scan).cast(), raw_opt(cohort).cast(), raw_opt(arms).cast(), index.map_or(ptr::null_mut(), HostRel::as_ptr).cast(), heap.map_or(ptr::null_mut(), HostRel::as_ptr), keys_p.cast(), i64::from(nkeys))
    };
}

b3_misc_tramp! { pub_out
    #[unsafe(no_mangle)]
    sift_b3_f1_schema(relid: u32, is_table: bool, out: Option<&mut core::mem::MaybeUninit<SiftStoreSchemaC>>) -> (bool, false) => |ok| {
        if let Some(out) = out {
            out.write(sift_rs_f1_schema(relid, is_table)?);
            *ok = true;
        }
        Ok(())
    };
    #[unsafe(no_mangle)]
    sift_b3_f1_stats(relid: u32, is_table: bool, out: Option<&mut core::mem::MaybeUninit<SiftStoreStatsC>>) -> (bool, false) => |ok| {
        if let Some(out) = out {
            out.write(sift_rs_f1_stats(relid, is_table)?);
            *ok = true;
        }
        Ok(())
    };
    #[unsafe(no_mangle)]
    sift_b3_f1_leaf_holds(relid: u32, is_table: bool, att: c_int, cls: c_int) -> (bool, false) => |ok| { *ok = sift_rs_f1_leaf_holds(relid, is_table, att, cls)?; Ok(()) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) extern "C" fn sift_b3_par_begin(
    spec: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>,
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    keys: Option<PgRef<'_, c_void>>,
    nkeys: c_int,
    quals: Option<PgRef<'_, sift_abi::PgList>>,
    snap: Option<&sift_abi::HostSnap>,
    stats: Option<PgRef<'_, c_void>>,
    star: Option<PgRef<'_, c_void>>,
    _rows: Option<PgRef<'_, c_void>>,
    emit: Option<PgRef<'_, c_void>>,
    emit_arg: Option<PgRef<'_, c_void>>,
) -> *mut c_void {
    let index_raw = index.map_or(ptr::null_mut(), HostRel::as_ptr);
    let (keys_p, star_p) = (raw_opt(keys), raw_opt(star));
    // SAFETY: caller passes valid parallel agg scan arguments.
    unsafe {
        pg_result_out(index_raw, ptr::null_mut(), |out| {
            let Some(spec) = spec else {
                return Err(crate::common::invariant_err("a parallel scan of Format 1 needs a spec"));
            };
            if index.is_none() == quals.is_none() {
                return Err(crate::common::invariant_err(
                    "a parallel scan of Format 1 reads a sift_col index by its scan keys or a sift_table by its quals",
                ));
            }
            let agg = &*spec.as_ptr().cast::<sift_pg_base::abi::agg_types::CSiftAggSpec>();
            agg.check_counts()?;
            let cx = crate::common::allocset_create(None, c"sift f1 parallel scan")?.into_raw();
            let key_scan = if let Some(rel) = index {
                f1_key_scan_impl(
                    rel,
                    sift_pg_base::guard::opt_slice(keys_p.cast(), nkeys.max(0) as usize),
                    Some(agg),
                    star_p.cast::<sift_abi::handles::SiftAggStarRun>().as_ref(),
                )?
            } else {
                sift_pg_base::zero::FromZeros::new_zeroed()
            };
            let cx = McxtRef::from_raw(cx);
            let scan = F1ParScanC {
                spec: agg,
                heap,
                index,
                keys: sift_pg_base::pg::borrow::PgRef::from_raw(keys_p.cast()),
                nkeys,
                quals: quals.and_then(|q| PgRef::from_raw(q.as_ptr().cast())),
                snap,
                stats: stats.and_then(|s| PgRef::from_raw(s.as_ptr().cast())),
                star: sift_pg_base::pg::borrow::PgRef::from_raw(star_p.cast()),
                emit: emit.and_then(|p| ptr::NonNull::new(p.as_ptr())),
                emit_arg: emit_arg.and_then(|p| ptr::NonNull::new(p.as_ptr())),
                cx,
                view: None,
                fold: None,
                src: None,
                key_scan,
                cube: None,
            };
            *out = ptr::from_mut(cx.alloc(scan)?).cast();
            Ok(())
        })
    }
}
pub(crate) extern "C" fn sift_b3_par_plan(
    scan: PgRef<'_, sift_abi::handles::SiftAggScan>,
    _router: Option<PgRef<'_, c_void>>,
    out: &mut SiftParPlanC,
) {
    unsafe {
        crate::common::global_result(|| sift_rs_f1_par_plan_cb(&*scan.as_ptr().cast(), &mut *ptr::from_mut(out).cast()))
    };
}
pub(crate) extern "C" fn sift_b3_par_zones(
    scan: PgRef<'_, sift_abi::handles::SiftAggScan>,
    plan: &SiftParPlanC,
    attno: i16,
    out: Option<PgRef<'_, SiftUnitZoneC>>,
) -> bool {
    unsafe {
        crate::common::global_result_out(false, |ok| {
            let ngran = if plan.nrefs > 0 {
                (*plan.refs.cast::<sift_pg_agg_exec::abi::par::CSiftParPartHdr>()).ngranules
            } else {
                0
            };
            *ok = sift_rs_f1_par_zones(
                &*scan.as_ptr().cast(),
                plan,
                attno,
                sift_pg_base::guard::opt_slice_mut(out.map_or(ptr::null_mut(), PgRef::as_ptr).cast(), ngran as usize),
            )?;
            Ok(())
        })
    }
}
pub(crate) extern "C" fn sift_b3_zone_compile(
    heap: &HostRel,
    indexqual: Option<PgRef<'_, c_void>>,
    _jsonqual: Option<PgRef<'_, c_void>>,
    cx: &HostMemCtx,
) -> *mut c_void {
    crate::common::rel_result_out(Some(heap), ptr::null_mut(), |out| {
        *out = pg::parallel_open(cx, heap, indexqual.map(|q| unsafe { &*q.as_ptr().cast() }))?.cast();
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_b3_f1_granules(base: PgRef<'_, SiftAggSource>, out: &mut SiftAggGranCountsC) {
    unsafe { crate::common::global_result(|| sift_rs_f1_granules(&*base.as_ptr().cast(), out)) };
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_b3_f1_close(base: Option<PgRef<'_, SiftAggSource>>) {
    unsafe {
        crate::common::global_result(|| {
            sift_rs_f1_close(
                sift_pg_base::pg::PgBox::from_raw(base.map_or(ptr::null_mut(), PgRef::as_ptr).cast())
                    .ok_or_else(|| sift_host::SiftError::invariant("a closing Format 1 scan has a source"))?,
            )
        })
    };
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_b3_f1_owns_rel(relid: u32, is_table: bool) -> bool {
    crate::common::global_result_out(false, |out| {
        *out = crate::abi::ws::f1_owns_rel_try(relid, is_table)?;
        Ok(())
    })
}
/// C-ABI mirror of `SiftF1ReaderOps` (41 function pointers).
#[repr(C)]
#[derive(Debug)]
pub struct SiftF1ReaderOpsC {
    pub layout: extern "C" fn(&HostRel) -> *mut SiftSrcLayoutC,
    pub stats: extern "C" fn(&HostRel, &mut SiftSrcStatsC),
    pub preagg: extern "C" fn(&HostRel, PgRef<'_, c_void>),
    pub key_leaf: Option<extern "C" fn(&HostRel) -> c_int>,
    pub open: extern "C" fn(
        &HostRel,
        Option<&HostRel>,
        Option<&sift_abi::HostSnap>,
        &HostMemCtx,
        Option<PgRef<'_, c_void>>,
    ) -> *mut c_void,
    pub view_size: extern "C" fn(PgRef<'_, c_void>) -> usize,
    pub view_export: extern "C" fn(PgRef<'_, c_void>, PgRef<'_, c_void>),
    pub close: extern "C" fn(PgRef<'_, c_void>),
    pub pruned: extern "C" fn(PgRef<'_, c_void>, &mut SiftAggGranCountsC),
    pub source_layout: extern "C" fn(PgRef<'_, c_void>) -> *const SiftSrcLayoutC,
    pub nsb: extern "C" fn(PgRef<'_, c_void>) -> u32,
    pub select: extern "C" fn(PgRef<'_, c_void>, Option<PgRef<'_, c_void>>),
    pub begin: extern "C" fn(PgRef<'_, c_void>, u32, u32, Option<PgRef<'_, SiftSrcPruneC>>, c_int),
    pub elems: Option<extern "C" fn(PgRef<'_, c_void>, Option<&SiftColPruneC>)>,
    pub next: extern "C" fn(PgRef<'_, c_void>, &mut SiftSrcUnitC) -> bool,
    pub zone: Option<extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, &mut SiftSrcZoneC)>,
    pub live: extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, Option<PgRef<'_, u64>>),
    pub vet_needed: extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC) -> bool,
    pub vet: extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, Option<PgRef<'_, u64>>),
    pub filter_types:
        extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, u32, Option<PgRef<'_, u64>>, &mut bool) -> bool,
    pub read: extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, &mut SiftSrcVecC),
    pub dict_match:
        extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, c_int, &SiftColValueC, Option<PgRef<'_, u64>>) -> bool,
    pub filter_text: extern "C" fn(
        PgRef<'_, c_void>,
        &SiftSrcUnitC,
        c_int,
        c_int,
        &SiftColValueC,
        bool,
        Option<PgRef<'_, u64>>,
        &mut bool,
    ) -> bool,
    pub tids: extern "C" fn(
        PgRef<'_, c_void>,
        &SiftSrcUnitC,
        Option<PgRef<'_, u32>>,
        c_int,
        Option<PgRef<'_, CItemPointerData>>,
    ),
    pub unit_head:
        extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, bool, u32, Option<PgRef<'_, SiftCHeadEntC>>) -> bool,
    pub unit_rows: extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC) -> c_int,
    pub unit_agg: extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, &mut SiftSrcUnitAggC) -> bool,
    pub unit_hist:
        extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, &SiftSrcRollupNeedC, &mut SiftSrcHistC) -> bool,
    pub unit_rollup: extern "C" fn(
        PgRef<'_, c_void>,
        &SiftSrcUnitC,
        c_int,
        Option<&SiftSrcRollupNeedC>,
        &mut SiftSrcRollupC,
    ) -> bool,
    pub unit_presence: extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, &mut SiftSrcPresenceC) -> bool,
    pub unit_seg: extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC) -> *const sift_pg_col::host::types::SiftColSegmentC,
    pub super_fn: Option<extern "C" fn(PgRef<'_, c_void>, bool)>,
    pub split: Option<extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC)>,
    pub unit_except: Option<extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int) -> bool>,
    pub unit_keeps_except: Option<extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int) -> bool>,
    pub unit_hll: Option<extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, &mut *const u8) -> bool>,
    pub unit_bridge:
        Option<extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, Option<&sift_abi::handles::SiftTidBridge>) -> bool>,
    pub seg_count:
        Option<extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, c_int, &SiftColValueC, &mut u64) -> bool>,
    pub seg_elem_count: Option<extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, &SiftColPredC, &mut u64) -> bool>,
    pub seg_range_count: Option<
        extern "C" fn(
            PgRef<'_, c_void>,
            &SiftSrcUnitC,
            c_int,
            &SiftColRangeC,
            &HostMemCtx,
            &mut u64,
            &mut *mut c_void,
        ) -> bool,
    >,
    pub seg_hist: extern "C" fn(PgRef<'_, c_void>, &SiftSrcUnitC, c_int, &mut SiftSrcHistC) -> bool,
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
