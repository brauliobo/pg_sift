use super::native;
use crate::abi::consts::{SAGG_SRC_ATTR, SIFT_AGG_BQ_RELID, SIFT_AGG_SCALE_DATUM};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::ile::leaf;
use crate::ile::pg::{MutAction, copy_object, list_append, list_copy, pg_alloc_in, tree_mutate};
use crate::ile_pg_entry;
use crate::plan::bridge::ast_helpers::plain_var_impl;
use crate::plan::consts::SIFT_AGG_PGX_INTS_INT as SIFT_AGG_PGX_INTS;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::{list_int, list_length, list_ptr, read};
use crate::plan::host::fields::FD_STRING_SVAL;
use core::ffi::{c_int, c_void};
use core::{mem, ptr};
use sift_abi::PgList;
use sift_abi::agg::SAGG_STRING_AGG;
use sift_abi::pg::TEXTOID;
use sift_col_am::spec_pack::{
    PackSpecCoreIntsArgs, SpecBin, SpecCall, SpecCol, SpecFunc, SpecPart, SpecXDim, SpecXElem, SpecXSeries, SpecXTest,
    UnpackExtIntsArgs, UnpackSpecCoreIntsArgs, pack_ext_ints, pack_spec_core_ints, spec_unpack_counts, unpack_ext_ints,
    unpack_spec_core_ints,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{
    CSiftAggCall, CSiftAggExt, CSiftAggRowOut, CSiftAggSpec, CSiftAggXDim, SIFT_AGG_MAX_FCOLS, SIFT_AGG_MAX_KEYS,
    SIFT_AGG_MAX_TOPK_ITEMS, SIFT_AGG_RESID_COLS, SIFT_AGG_XSTREAMS, SIFT_AGG_XTESTS, SIFT_STAR_MAX_DIMS,
};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
use sift_pg_base::abi::agg_types::{CSiftAggFunc, CSiftAggPart};
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::McxtOps;
/* ---- 2. SiftAggSpec & SiftAggExt pack / unpack / source remap ---- */
#[inline]
unsafe fn cast_slice<'a, A, B>(ptr: *const A, len: usize) -> &'a [B] {
    const {
        assert!(mem::size_of::<A>() == mem::size_of::<B>());
        assert!(mem::align_of::<A>() >= mem::align_of::<B>());
    }
    let typed: *const B = ptr.cast();
    unsafe { opt_slice(typed, len) }
}
#[inline]
unsafe fn cast_slice_mut<'a, A, B>(ptr: *mut A, len: usize) -> &'a mut [B] {
    const {
        assert!(mem::size_of::<A>() == mem::size_of::<B>());
        assert!(mem::align_of::<A>() >= mem::align_of::<B>());
    }
    let typed: *mut B = ptr.cast();
    unsafe { opt_slice_mut(typed, len) }
}
fn list_to_ints(l: sift_pg_base::pg::borrow::PgIntList<'_>) -> Vec<i32> {
    l.iter().collect()
}
fn list_make_ptrs(items: &[*mut sift_abi::PgNode]) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut l: *mut PgList = ptr::null_mut();
    for &p in items {
        l = list_append(l, p)?;
    }
    Ok(l.cast())
}
fn ext_pack(x: Option<&CSiftAggExt>) -> Result<*mut sift_abi::PgNode, SiftError> {
    let Some(ex) = x else {
        return Ok(ptr::null_mut());
    };
    unsafe {
        let tail = [
            i32::from(ex.unnest),
            i32::from(ex.row_tests),
            ex.nstreams,
            ex.ntests,
            i32::from(ex.late_joined),
            i32::from(ex.quals_first),
            ex.empty_reads as i32,
            ex.nmain,
            ex.probe_empty as i32,
            i32::from(ex.jexpr_row),
            i32::from(ex.key_raises),
            i32::from(ex.cut_equi_only),
            ex.td_after,
            ex.td_empty_none as i32,
            ex.td_empty_any_row as i32,
            ex.dim_empty_none as i32,
            ex.dim_null_skips_fact as i32,
        ];
        let mut on: *mut PgList = ptr::null_mut();
        let mut skeys: *mut PgList = ptr::null_mut();
        let nd = ex.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
        for d in 0..nd {
            on = list_append(on, ex.on[d].cast())?;
            skeys = list_append(skeys, ex.dim[d].scope_keys.cast())?;
        }
        let buf = pack_ext_ints(
            cast_slice::<_, SpecXDim>(ex.dim.as_ptr(), nd),
            cast_slice::<_, SpecCol>(ex.rcol.as_ptr(), ex.nrcol.max(0) as usize),
            &tail,
            &*(&raw const ex.series).cast::<SpecXSeries>(),
            &*(&raw const ex.elem).cast::<SpecXElem>(),
            cast_slice::<_, SpecXElem>(ex.streams.as_ptr(), ex.nstreams.max(0) as usize),
            cast_slice::<_, SpecXTest>(ex.test.as_ptr(), ex.ntests.max(0) as usize),
        );
        let ints = ints_to_list(&buf)?;
        list_make_ptrs(&[
            ints,
            ex.r#where.cast(),
            ex.elem_where.cast(),
            ex.elem_names.cast(),
            ex.heap_where.cast(),
            ex.resid.cast(),
            ex.elem_array.cast(),
            ex.kexpr.cast(),
            ex.test_quals.cast(),
            on.cast(),
            ex.late_probe.cast(),
            ex.stream_names.cast(),
            ex.stream_arrays.cast(),
            ex.jexpr.cast(),
            ex.late_where.cast(),
            ex.first_quals.cast(),
            ex.test_inits.cast(),
            skeys.cast(),
        ])
    }
}
fn ext_unpack(l: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::Node>) -> Result<*mut CSiftAggExt, SiftError> {
    if l.is_empty() {
        return Ok(ptr::null_mut());
    }
    let l_raw: *const PgList = l.as_ptr().cast();
    unsafe {
        let xp = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggExt>(), true)?.cast::<CSiftAggExt>();
        let buf = list_to_ints(sift_pg_base::pg::borrow::PgIntList::from_raw(list_nth(l_raw.cast(), 0).cast()));
        let mut tail = [0i32; 17];
        let x = &mut *xp;
        unpack_ext_ints(UnpackExtIntsArgs {
            inp: &buf,
            dims: cast_slice_mut::<_, SpecXDim>(x.dim.as_mut_ptr(), SIFT_STAR_MAX_DIMS),
            ndims_out: &mut x.ndims,
            rcols: cast_slice_mut::<_, SpecCol>(x.rcol.as_mut_ptr(), SIFT_AGG_RESID_COLS),
            nrcol_out: &mut x.nrcol,
            tail_out: &mut tail,
            series_out: &mut *(&raw mut x.series).cast::<SpecXSeries>(),
            elem_out: &mut *(&raw mut x.elem).cast::<SpecXElem>(),
            streams_out: cast_slice_mut::<_, SpecXElem>(x.streams.as_mut_ptr(), SIFT_AGG_XSTREAMS - 1),
            tests_out: cast_slice_mut::<_, SpecXTest>(x.test.as_mut_ptr(), SIFT_AGG_XTESTS),
        });
        x.unnest = tail[0] != 0;
        x.row_tests = tail[1] != 0;
        x.nstreams = tail[2];
        x.ntests = tail[3];
        x.late_joined = tail[4] != 0;
        x.quals_first = tail[5] != 0;
        x.empty_reads = tail[6] as u32;
        x.nmain = tail[7];
        x.probe_empty = tail[8] as u32;
        x.jexpr_row = tail[9] != 0;
        x.key_raises = tail[10] != 0;
        x.cut_equi_only = tail[11] != 0;
        x.td_after = tail[12];
        x.td_empty_none = tail[13] as u32;
        x.td_empty_any_row = tail[14] as u32;
        x.dim_empty_none = tail[15] as u32;
        x.dim_null_skips_fact = tail[16] as u32;
        x.r#where = list_nth(l_raw.cast(), 1).cast();
        x.elem_where = list_nth(l_raw.cast(), 2).cast();
        x.elem_names = list_nth(l_raw.cast(), 3).cast();
        x.heap_where = list_nth(l_raw.cast(), 4).cast();
        x.resid = list_nth(l_raw.cast(), 5).cast();
        x.elem_array = list_nth(l_raw.cast(), 6).cast();
        x.kexpr = list_nth(l_raw.cast(), 7).cast();
        x.test_quals = list_nth(l_raw.cast(), 8).cast();
        let on_l = list_nth(l_raw.cast(), 9);
        x.late_probe = list_nth(l_raw.cast(), 10).cast();
        x.stream_names = list_nth(l_raw.cast(), 11).cast();
        x.stream_arrays = list_nth(l_raw.cast(), 12).cast();
        x.jexpr = list_nth(l_raw.cast(), 13).cast();
        x.late_where = list_nth(l_raw.cast(), 14).cast();
        x.first_quals = list_nth(l_raw.cast(), 15).cast();
        let nd = x.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
        for (d, item) in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(on_l.cast()).take(nd).enumerate() {
            x.on[d] = item.cast();
        }
        let ll = l.len() as i32;
        x.test_inits = if ll > 16 { list_nth(l_raw.cast(), 16).cast() } else { ptr::null_mut() };
        if ll > 17 {
            let sk = list_nth(l_raw.cast(), 17);
            for (d, item) in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(sk.cast()).take(nd).enumerate() {
                x.dim[d].scope_keys = item.cast();
            }
        }
        Ok(xp)
    }
}
pub unsafe extern "C" fn sift_agg_spec_pack(s: *const CSiftAggSpec) -> *mut sift_abi::PgList {
    ile_pg_entry!(ptr::null_mut(), { spec_pack_impl(s).map(|p| p.cast()) })
}
pub(crate) fn spec_pack_impl(s: *const CSiftAggSpec) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let sp = &*s;
        let tail = [
            sp.part_natts() as i32,
            sp.par_strategy,
            sp.par_workers,
            sp.text_indexoid as i32,
            i32::from(sp.constant_groups),
            i32::from(sp.part_finish),
            i32::from(sp.tid_range),
            i32::from(sp.may_raise),
            i32::from(sp.date_range_raises),
            i32::from(sp.fuse_paths_flags),
            i32::from(sp.vqual_ordered),
        ];
        let dtail = [
            sp.derived_preagg as i32,
            sp.derived_preagg_cube1,
            i32::from(sp.derived_quals_implied),
            sp.derived_list_preagg as i32,
            i32::from(sp.derived_dead_left_dim1),
            sp.vqual_prune_n,
            sp.prune_share_ppm,
        ];
        let mut delims: *mut PgList = ptr::null_mut();
        let aggs_s = &*sp.calls;
        for a in aggs_s {
            if a.kind == SAGG_STRING_AGG {
                let c = native::constant_ptr(
                    u64::from(TEXTOID),
                    (-1i32) as i64 as u64,
                    0,
                    (-1i32) as i64 as u64,
                    a.sep.cast_mut(),
                    u64::from(a.sep.is_null()),
                    0,
                )?;
                delims = list_append(delims, c)?;
            }
        }
        let buf = pack_spec_core_ints(PackSpecCoreIntsArgs {
            relid: sp.relid,
            is_table: sp.is_table,
            keys: cast_slice::<_, SpecCol>(sp.keys.as_ptr(), sp.keys.len()),
            aggs: cast_slice::<_, SpecCall>(sp.calls.as_ptr(), sp.calls.len()),
            set_masks: &sp.sets,
            funcs: cast_slice::<_, SpecFunc>(sp.funcs.as_ptr(), sp.funcs.len()),
            fcols: cast_slice::<_, SpecCol>(sp.fcol.as_ptr(), sp.nfcols.max(0) as usize),
            bins: cast_slice::<_, SpecBin>(sp.bin.as_ptr(), sp.nbins.max(0) as usize),
            parts: cast_slice::<_, SpecPart>(sp.parts.as_ptr(), sp.parts.len()),
            tail: &tail,
            tid_lo: sp.tid_lo,
            tid_hi: sp.tid_hi,
            dtail: &dtail,
        });
        let ints_raw = ints_to_list(&buf)?;
        let ints = native::unpack_ptr(0, ints_raw, s as *mut sift_abi::PgNode, 0)?;
        let ext_l = ext_pack(sp.ext.as_ref())?;
        let sb_l = if !sp.serial_because.is_null() {
            let str_node = native::string_ptr(sp.serial_because as *mut _)?;
            list_append(ptr::null_mut(), str_node)?
        } else {
            ptr::null_mut()
        };
        let prune_l = native::unpack_ptr(2, s as *mut sift_abi::PgNode, ptr::null_mut(), 0)?;
        let marker_l = native::unpack_ptr(4, sp.marker.cast(), ptr::null_mut(), 0)?;
        let route_l = native::unpack_ptr(6, sp.route.cast(), ptr::null_mut(), 0)?;
        let ab = mem::size_of_val::<[i16]>(&sp.part_atts);
        let map_const = if ab > 0 {
            use sift_pg_sys::pg as sys;
            let len = i32::try_from(ab).map_err(|_| SiftError::invariant("partition attribute map is too large"))?;
            sift_pg_base::pg::guard(|| {
                let map = sys::cstring_to_text_with_len(sp.part_atts.as_ptr().cast(), len);
                sys::makeConst(sift_abi::pg::BYTEAOID, -1, 0, -1, map as usize, false, false).cast()
            })?
        } else {
            ptr::null_mut()
        };
        list_make_ptrs(&[
            ints,
            sp.indexqual.cast(),
            sp.filter.cast(),
            sp.jsonqual.cast(),
            ext_l,
            sp.text_queries.cast(),
            sp.vqual.cast(),
            sp.pgexpr.cast(),
            sp.genref.cast(),
            sp.topn_desc.cast(),
            sp.agg_desc.cast(),
            sp.jmembers.cast(),
            sb_l.cast(),
            sp.topk_count.cast(),
            prune_l,
            sp.skip.cast(),
            marker_l,
            sp.ord_expr.cast(),
            delims.cast(),
            route_l,
            map_const,
            sp.exact_numeric_paths.cast(),
            sp.fact_quals.cast(),
            sp.derived_list_veto.cast(),
        ])
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_unpack(
    l: *const sift_abi::PgList,
    params: *mut sift_pg_sys::pg::ParamListInfoData,
) -> *mut CSiftAggSpec {
    let params: *mut sift_abi::PgNode = params.cast();
    ile_pg_entry!(ptr::null_mut(), { spec_unpack_impl(l, params) })
}
pub(crate) fn spec_unpack_impl(
    l: *const PgList,
    params: *mut sift_abi::PgNode,
) -> Result<*mut CSiftAggSpec, SiftError> {
    unsafe {
        let ints = list_nth(l.cast(), 0);
        let delims = list_nth(l.cast(), 18);
        let sp = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggSpec>(), true)?.cast::<CSiftAggSpec>();
        let buf = list_to_ints(sift_pg_base::pg::borrow::PgIntList::from_raw(ints.cast()));
        let [nkeys, naggs, nsets, nfuncs, nparts] = spec_unpack_counts(&buf)?;
        let s = &mut *sp;
        s.relid = buf.first().copied().unwrap_or(0) as u32;
        s.is_table = buf.get(3).copied().unwrap_or(0) != 0;
        let keys = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()).alloc_zeroed_slice::<CSiftAggCol>(nkeys)?;
        let calls = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()).alloc_zeroed_slice::<CSiftAggCall>(naggs)?;
        let sets = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()).alloc_zeroed_slice::<u32>(nsets)?;
        let funcs = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()).alloc_zeroed_slice::<CSiftAggFunc>(nfuncs)?;
        let parts = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()).alloc_zeroed_slice::<CSiftAggPart>(nparts)?;
        let mut tail = [0i32; 11];
        let mut dtail = [0i32; 7];
        let at = unpack_spec_core_ints(UnpackSpecCoreIntsArgs {
            inp: &buf,
            keys: cast_slice_mut::<_, SpecCol>(keys.as_mut_ptr(), keys.len()),
            aggs: cast_slice_mut::<_, SpecCall>(calls.as_mut_ptr(), calls.len()),
            set_masks: &mut *sets,
            funcs: cast_slice_mut::<_, SpecFunc>(funcs.as_mut_ptr(), funcs.len()),
            fcols: cast_slice_mut::<_, SpecCol>(s.fcol.as_mut_ptr(), SIFT_AGG_MAX_FCOLS),
            nfcols_out: &mut s.nfcols,
            bins: cast_slice_mut::<_, SpecBin>(s.bin.as_mut_ptr(), SIFT_AGG_MAX_KEYS),
            nbins_out: &mut s.nbins,
            parts: cast_slice_mut::<_, SpecPart>(parts.as_mut_ptr(), parts.len()),
            tail_out: &mut tail,
            tid_lo_out: &mut s.tid_lo,
            tid_hi_out: &mut s.tid_hi,
            dtail_out: &mut dtail,
        });
        let mut sep_at = 0i32;
        for a in &mut *calls {
            if a.kind == SAGG_STRING_AGG {
                let sep_c = list_nth(delims, sep_at);
                sep_at += 1;
                a.sep = (native::const_string_ptr(sep_c as *mut _)?.cast_const()).cast();
            }
        }
        let natts = parts.len() * tail[0].max(0) as usize;
        let map_c = list_nth(l.cast(), 20);
        if !map_c.is_null() {
            let map = sift_pg_base::pg::planner::live::<sift_pg_sys::pg::Const, _>(map_c)?;
            let datum = map.value().ok_or_else(|| SiftError::invariant("partition attribute map is non-null"))?;
            let ab = natts * mem::size_of::<i16>();
            let atts = crate::ile::pg::with_packed_bytes(datum, |bytes| -> Result<_, SiftError> {
                if bytes.len() != ab {
                    return Err(SiftError::invariant("invalid Sift partition attribute map length"));
                }
                let pa = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()).alloc_zeroed_slice::<i16>(natts)?;
                sift_pg_base::guard::copy_opt(bytes.as_ptr(), pa.as_mut_ptr().cast::<u8>(), ab);
                Ok(pa)
            })??;
            s.part_atts = CountedArray::from_raw(atts.as_ptr(), atts.len())?;
        }
        s.par_strategy = tail[1];
        s.par_workers = tail[2];
        s.text_indexoid = tail[3] as u32;
        s.constant_groups = tail[4] != 0;
        s.part_finish = tail[5] != 0;
        s.tid_range = tail[6] != 0;
        s.may_raise = tail[7] != 0;
        s.date_range_raises = tail[8] != 0;
        s.fuse_paths_flags = tail[9] as u8;
        s.vqual_ordered = tail[10] != 0;
        s.derived_preagg = dtail[0] as u32;
        s.derived_preagg_cube1 = dtail[1];
        s.derived_quals_implied = dtail[2] != 0;
        s.derived_list_preagg = dtail[3] as u32;
        s.derived_dead_left_dim1 = dtail[4] as i8;
        s.vqual_prune_n = dtail[5];
        s.prune_share_ppm = dtail[6];
        let n = buf.len();
        let nk = keys.len();
        let na = calls.len();
        let nf = s.nfcols.max(0) as usize;
        let fast_tail = at < n
            && buf[at] == 0
            && at + 17 + nk + na + nf <= n
            && buf[at + 1 + nk + na + nf + 11] == 0
            && buf[at + 1 + nk + na + nf + 12] == 0;
        if fast_tail {
            for (key, derive) in keys.iter_mut().zip(&buf[at + 1..]) {
                key.derive = *derive;
            }
        }
        if fast_tail {
            for (call, derive) in calls.iter_mut().zip(&buf[at + 1 + nk..]) {
                call.arg.derive = *derive;
            }
        }
        s.keys = CountedArray::from_raw(keys.as_ptr(), keys.len())?;
        s.calls = CountedArray::from_raw(calls.as_ptr(), calls.len())?;
        s.sets = CountedArray::from_raw(sets.as_ptr(), sets.len())?;
        s.funcs = CountedArray::from_raw(funcs.as_ptr(), funcs.len())?;
        s.parts = CountedArray::from_raw(parts.as_ptr(), parts.len())?;
        if fast_tail {
            let mut p = at + 1 + nk + na;
            s.nderive = 0;
            for f in &mut s.fcol[..nf] {
                f.derive = buf[p];
                p += 1;
            }
            s.affine = buf[p] != 0;
            p += 1;
            s.aff_type = buf[p] as u32;
            p += 1;
            s.aff_lo = (u64::from(buf[p] as u32) | (u64::from(buf[p + 1] as u32) << 32)) as i64;
            p += 2;
            s.aff_hi = (u64::from(buf[p] as u32) | (u64::from(buf[p + 1] as u32) << 32)) as i64;
            p += 2;
            s.rows = buf[p] != 0;
            p += 1;
            s.groups_est = buf[p] as u32;
            p += 1;
            s.topk = buf[p] as u32;
            p += 1;
            s.topk_ties = buf[p] != 0;
            p += 1;
            s.rows_unbounded = buf[p] != 0;
            p += 1;
            s.ntopk = buf[p];
            p += 1;
            s.nout = buf[p];
            p += 1;
            s.out = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggRowOut>(), true)?.cast();
            s.lock_k = buf[p] as u32;
            p += 1;
            s.having = buf[p] != 0;
            p += 1;
            let nord = buf[p];
            p += 1;
            s.nord = nord.min(SIFT_AGG_MAX_TOPK_ITEMS as i32);
            for i in 0..(s.nord.max(0) as usize) {
                if p + 4 > n {
                    break;
                }
                s.ord[i] = CSiftAggTopKItem {
                    pos: buf[p],
                    sortop: buf[p + 1] as u32,
                    collid: buf[p + 2] as u32,
                    nulls_first: buf[p + 3] != 0,
                };
                p += 4;
            }
        } else {
            leaf::unpack_derive(sp.cast(), ints, at as u64)?;
        }
        s.text_queries = list_nth(l.cast(), 5).cast();
        s.indexqual = list_nth(l.cast(), 1).cast();
        s.filter = list_nth(l.cast(), 2).cast();
        s.nfilters = list_length(s.filter.cast()) as i32;
        s.jsonqual = list_nth(l.cast(), 3).cast();
        s.vqual = list_nth(l.cast(), 6).cast();
        s.pgexpr = list_nth(l.cast(), 7).cast();
        s.genref = list_nth(l.cast(), 8).cast();
        s.topn_desc = list_nth(l.cast(), 9).cast();
        s.agg_desc = list_nth(l.cast(), 10).cast();
        s.jmembers = list_nth(l.cast(), 11).cast();
        let sb_l = list_nth(l.cast(), 12);
        s.serial_because = if !sb_l.is_null() { fd_ptr(list_nth(sb_l, 0), FD_STRING_SVAL).cast() } else { ptr::null() };
        s.topk_count = list_nth(l.cast(), 13).cast();
        let pr_l = list_nth(l.cast(), 14);
        if !pr_l.is_null() {
            leaf::unpack_prune(pr_l, sp.cast())?;
        }
        let unpack_sub = |idx: i32, sub_op: u64| -> Result<*mut sift_abi::PgNode, SiftError> {
            let sub = list_nth(l.cast(), idx);
            if sub.is_null() { Ok(ptr::null_mut()) } else { native::unpack_ptr(sub_op, sub, ptr::null_mut(), 0) }
        };
        s.skip = list_nth(l.cast(), 15).cast();
        s.marker = unpack_sub(16, 5)?.cast();
        s.ord_expr = list_nth(l.cast(), 17).cast();
        s.route = unpack_sub(19, 7)?.cast();
        s.exact_numeric_paths = list_nth(l.cast(), 21).cast();
        s.fact_quals = list_nth(l.cast(), 22).cast();
        s.derived_list_veto = list_nth(l.cast(), 23).cast();
        let ex_l = list_nth(l.cast(), 4);
        if !ex_l.is_null() {
            s.ext = ext_unpack(sift_pg_base::pg::borrow::PgListRef::from_raw(ex_l.cast()))?;
        }
        if !params.is_null() && leaf::parameter_count(params)? > 0 {
            leaf::bind_params(sp.cast(), params)?;
        }
        Ok(sp)
    }
}
fn mutate_src_vars(
    node: *mut sift_abi::PgNode,
    spec: &CSiftAggSpec,
    source: i32,
    table: bool,
    index_var: u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    tree_mutate(node, false, 0, |n| {
        if read::node_tag(n) as i32 != sift_pg_sys::pg_layout().t_var {
            return Ok(MutAction::Recurse);
        }
        let vno = read::var_no(n) as u32;
        if vno != SIFT_AGG_BQ_RELID && (!table || vno != index_var) {
            return Ok(MutAction::Recurse);
        }
        let old_att = read::var_attno(n) as i16;
        let new_att = spec.source_attno(source as usize, old_att);
        let cp = copy_object(n)?;
        leaf::set_attribute(cp, i64::from(new_att) as u64)?;
        Ok(MutAction::Replace(cp))
    })
}
fn visit_spec_cols_mut(
    keys: &mut [CSiftAggCol],
    calls: &mut [CSiftAggCall],
    s: &mut CSiftAggSpec,
    mut f: impl FnMut(&mut CSiftAggCol) -> bool,
) -> bool {
    let mut all = true;
    for c in keys {
        all &= f(c);
    }
    for a in calls {
        all &= f(&mut a.arg);
        all &= f(&mut a.arg2);
        for c in 0..(a.nxcols.clamp(0, 7) as usize) {
            all &= f(&mut a.xcol[c]);
        }
    }
    for i in 0..(s.nfcols.clamp(0, SIFT_AGG_MAX_FCOLS as i32) as usize) {
        all &= f(&mut s.fcol[i]);
    }
    for i in 0..(s.nderive.clamp(0, s.derive.len() as i32) as usize) {
        all &= f(&mut s.derive[i].src);
        let nc = s.derive[i].ncond.clamp(0, s.derive[i].cond.len() as i32) as usize;
        for c in 0..nc {
            all &= f(&mut s.derive[i].cond[c]);
        }
    }
    all
}
pub unsafe extern "C" fn sift_agg_spec_of_source(spec: *const CSiftAggSpec, source: c_int) -> *const CSiftAggSpec {
    unsafe {
        ile_pg_entry!(spec, {
            let sp = &*spec;
            let table = sp.parts.get(source as usize).is_some_and(|part| part.is_table);
            if sp.parts.is_empty() || (sp.vqual.is_null() && sp.fact_quals.is_null() && !table) {
                return Ok(spec);
            }
            let index_var = native::constants_raw()?[1] as u32;
            let own_p = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggSpec>(), false)?.cast::<CSiftAggSpec>();
            *own_p = *sp;
            let own = &mut *own_p;
            own.vqual = mutate_src_vars(sp.vqual.cast(), sp, source, table, index_var)?.cast();
            own.fact_quals = mutate_src_vars(sp.fact_quals.cast(), sp, source, table, index_var)?.cast();
            if table {
                let keys = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()).alloc_slice(&own.keys)?;
                let calls = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()).alloc_slice(&own.calls)?;
                visit_spec_cols_mut(keys, calls, own, |c| {
                    if c.src == SAGG_SRC_ATTR {
                        c.attno = i32::from(sp.source_attno(source as usize, c.attno as i16));
                    }
                    true
                });
                own.keys = CountedArray::from_raw(keys.as_ptr(), keys.len())?;
                own.calls = CountedArray::from_raw(calls.as_ptr(), calls.len())?;
                own.indexqual = mutate_src_vars(own.indexqual.cast(), sp, source, table, index_var)?.cast();
                own.filter = mutate_src_vars(own.filter.cast(), sp, source, table, index_var)?.cast();
                let mut pgx: *mut PgList = ptr::null_mut();
                for item in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(own.pgexpr.cast()) {
                    let ii = list_copy(list_nth(item, 1).cast())?;
                    let ilen = list_length(ii) as i32;
                    for at in (1..ilen).step_by(SIFT_AGG_PGX_INTS as usize) {
                        if int_at(ii, at + 3) as u32 == SAGG_SRC_ATTR {
                            let mapped = sp.source_attno(source as usize, int_at(ii, at) as i16);
                            leaf::replace_int(ii, at as u64, i64::from(mapped) as u64)?;
                        }
                    }
                    let pair = list_make_ptrs(&[list_nth(item, 0), ii.cast()])?;
                    pgx = list_append(pgx, pair)?;
                }
                own.pgexpr = pgx.cast();
            }
            Ok(own_p.cast_const())
        })
    }
}
pub unsafe fn sift_agg_spec_renames(spec: *const CSiftAggSpec) -> Result<bool, sift_host::SiftError> {
    let mut s = unsafe { *spec };
    Ok(s.ext.is_null()
        && s.jsonqual.is_null()
        && s.jmembers.is_null()
        && s.text_indexoid == 0
        && visit_spec_cols_mut(&mut s.keys.to_vec(), &mut s.calls.to_vec(), &mut s, |c| c.jleaf == 0 && c.jmember == 0))
}
#[inline]
pub fn xdim_key_col_impl(xd: &CSiftAggXDim, k: usize) -> Result<CSiftAggCol, SiftError> {
    let typid = xd.ftype[k];
    let native = native::guc_bool(3, u64::from(typid))?;
    Ok(CSiftAggCol {
        attno: xd.fatt[k],
        typid,
        scale: if native { 0 } else { SIFT_AGG_SCALE_DATUM },
        collid: 0,
        jleaf: 0,
        jtype: false,
        jmember: 0,
        derive: 0,
        src: xd.fsrc[k],
        dim: xd.fdim[k],
        slot: xd.fslot[k],
        jsonb_cast: false,
        jint: false,
    })
}
pub unsafe extern "C" fn sift_agg_xdim_key_col(xd: *const CSiftAggXDim, k: c_int) -> CSiftAggCol {
    let z = CSiftAggCol {
        attno: 0,
        typid: 0,
        scale: 0,
        collid: 0,
        jleaf: 0,
        jtype: false,
        jmember: 0,
        derive: 0,
        src: 0,
        dim: 0,
        slot: 0,
        jsonb_cast: false,
        jint: false,
    };
    ile_pg_entry!(z, { xdim_key_col_impl(unsafe { &*xd }, k as usize) })
}
fn col_pos(plan: *const sift_abi::PgNode, varno: u32, attno: i16) -> Result<i16, SiftError> {
    let tlist = read::plan_targetlist(plan.cast_mut());
    for te in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>((tlist).cast()) } {
        let v = plain_var_impl((read::tle_expr(te)).cast());
        if !v.is_null() && read::var_attno(v) as i16 == attno && (varno == 0 || read::var_no(v) as u32 == varno) {
            return Ok(read::tle_resno(te) as i16);
        }
    }
    Err(SiftError::invariant("a column of a dimension of the star join is in the output of its plan"))
}
pub unsafe fn sift_agg_ext_resolve(
    x: *mut CSiftAggExt,
    custom_plans: *const PgList,
) -> Result<(), sift_host::SiftError> {
    let ex = unsafe { &mut *x };
    let nd = ex.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
    for (d, p) in
        unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(custom_plans.cast()) }.take(nd).enumerate()
    {
        let xd = &mut ex.dim[d];
        for k in 0..(xd.nkeys.clamp(0, xd.kcol.len() as i32) as usize) {
            xd.kcol[k] = if xd.kres[k] > 0 { xd.kres[k] as i16 } else { col_pos(p, xd.kvarno[k], xd.kcol[k])? };
        }
        for c in 0..(xd.npay.clamp(0, xd.pcol.len() as i32) as usize) {
            xd.pcol[c] = if xd.pres[c] > 0 { xd.pres[c] as i16 } else { col_pos(p, xd.pvarno[c], xd.pcol[c])? };
        }
    }
    Ok(())
}
pub(crate) fn ext_new_impl() -> Result<*mut CSiftAggExt, SiftError> {
    Ok(pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggExt>(), true)?.cast())
}
fn ints_to_list(buf: &[i32]) -> Result<*mut sift_abi::PgNode, SiftError> {
    native::int_list_ptr(buf.as_ptr() as *mut sift_abi::PgNode, buf.len() as u64)
}
fn list_nth(list: *const sift_abi::PgNode, index: i32) -> *mut sift_abi::PgNode {
    list_ptr(list.cast(), i64::from(index)).cast::<c_void>().cast()
}
fn int_at(list: *const PgList, index: i32) -> i32 {
    list_int(list, i64::from(index)) as i32
}
