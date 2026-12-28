use super::native;
use crate::abi::consts::{SAGG_SRC_ATTR, SIFT_AGG_BQ_RELID, SIFT_AGG_SCALE_DATUM};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, copy_object, list_append, list_copy, pg_alloc_in, tree_mutate, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::bridge::ast_helpers::plain_var_impl;
use crate::plan::consts::SIFT_AGG_PGX_INTS_INT as SIFT_AGG_PGX_INTS;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::{list_int, list_length, list_ptr, read};
use crate::plan::host::fields::FD_STRING_SVAL;
use core::ffi::{c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::PgList;
use sift_abi::agg::SAGG_STRING_AGG;
use sift_abi::pg::TEXTOID;
use sift_col_am::spec_pack::{
    PackSpecCoreIntsArgs, SpecBin, SpecCall, SpecCol, SpecFunc, SpecXDim, SpecXElem, SpecXSeries,
    SpecXTest, UnpackExtIntsArgs, UnpackSpecCoreIntsArgs, pack_ext_ints, pack_spec_core_ints,
    spec_unpack_counts, unpack_ext_ints, unpack_spec_core_ints,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{
    CSiftAggCall, CSiftAggExt, CSiftAggRowOut, CSiftAggSpec, CSiftAggXDim, SIFT_AGG_MAX_FCOLS,
    SIFT_AGG_MAX_KEYS, SIFT_AGG_MAX_TOPK_ITEMS, SIFT_AGG_RESID_COLS, SIFT_AGG_XSTREAMS,
    SIFT_AGG_XTESTS, SIFT_STAR_MAX_DIMS,
};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
/* ---- 2. SiftAggSpec & SiftAggExt pack / unpack / source remap ---- */
pub unsafe extern "C" fn sift_agg_ext_new() -> *mut CSiftAggExt {
    ile_pg_entry!(ptr::null_mut(), { ext_new_impl() })
}
pub(crate) fn ext_new_impl() -> Result<*mut CSiftAggExt, SiftError> {
    Ok(pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggExt>(), true)?.cast())
}
fn ints_to_list(buf: &[i32]) -> Result<*mut sift_abi::PgNode, SiftError> {
    native::int_list_ptr(
        buf.as_ptr().cast_mut().cast::<c_void>().cast(),
        buf.len() as u64,
    )
}
fn list_nth(list: *const sift_abi::PgNode, index: i32) -> *mut sift_abi::PgNode {
    list_ptr(list.cast(), i64::from(index))
        .cast::<c_void>()
        .cast()
}
fn int_at(list: *const PgList, index: i32) -> i32 {
    list_int(list, i64::from(index)) as i32
}
fn list_to_ints(l: *const PgList) -> Vec<i32> {
    if l.is_null() {
        return Vec::new();
    }
    let layout = sift_pg_sys::pg_layout();
    // SAFETY: `l` is a live PostgreSQL integer `List` and `layout` provides its field offsets.
    unsafe {
        let len = *(l.cast::<u8>()).add(layout.list_length).cast::<i32>();
        if len <= 0 {
            return Vec::new();
        }
        let n = len as usize;
        let elems = *(l.cast::<u8>())
            .add(layout.list_elements)
            .cast::<*const u8>();
        let stride = layout.size_listcell;
        let int_off = layout.cell_int;
        let mut out: Vec<i32> = Vec::with_capacity(n);
        let dst = out.as_mut_ptr();
        for i in 0..n {
            *dst.add(i) = *elems.add(i * stride + int_off).cast::<i32>();
        }
        out.set_len(n);
        out
    }
}
fn list_make_ptrs(items: &[*mut sift_abi::PgNode]) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut l: *mut PgList = ptr::null_mut();
    for &p in items {
        l = list_append(l, p)?;
    }
    Ok(l.cast())
}
fn ext_pack(x: *const CSiftAggExt) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        if x.is_null() {
            return Ok(ptr::null_mut());
        }
        let ex = &*x;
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
            opt_slice(ex.dim.as_ptr().cast::<SpecXDim>(), nd),
            opt_slice(ex.rcol.as_ptr().cast::<SpecCol>(), ex.nrcol.max(0) as usize),
            &tail,
            &*(&raw const ex.series).cast::<SpecXSeries>(),
            &*(&raw const ex.elem).cast::<SpecXElem>(),
            opt_slice(
                ex.streams.as_ptr().cast::<SpecXElem>(),
                ex.nstreams.max(0) as usize,
            ),
            opt_slice(
                ex.test.as_ptr().cast::<SpecXTest>(),
                ex.ntests.max(0) as usize,
            ),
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
fn ext_unpack(l: *const PgList) -> Result<*mut CSiftAggExt, SiftError> {
    unsafe {
        if l.is_null() {
            return Ok(ptr::null_mut());
        }
        let xp = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggExt>(), true)?
            .cast::<CSiftAggExt>();
        let buf = list_to_ints(list_nth(l.cast(), 0).cast());
        let mut tail = [0i32; 17];
        let x = &mut *xp;
        unpack_ext_ints(UnpackExtIntsArgs {
            inp: &buf,
            dims: opt_slice_mut(x.dim.as_mut_ptr().cast::<SpecXDim>(), SIFT_STAR_MAX_DIMS),
            ndims_out: &mut x.ndims,
            rcols: opt_slice_mut(x.rcol.as_mut_ptr().cast::<SpecCol>(), SIFT_AGG_RESID_COLS),
            nrcol_out: &mut x.nrcol,
            tail_out: &mut tail,
            series_out: &mut *(&raw mut x.series).cast::<SpecXSeries>(),
            elem_out: &mut *(&raw mut x.elem).cast::<SpecXElem>(),
            streams_out: opt_slice_mut(
                x.streams.as_mut_ptr().cast::<SpecXElem>(),
                SIFT_AGG_XSTREAMS - 1,
            ),
            tests_out: opt_slice_mut(x.test.as_mut_ptr().cast::<SpecXTest>(), SIFT_AGG_XTESTS),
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
        x.r#where = list_nth(l.cast(), 1).cast();
        x.elem_where = list_nth(l.cast(), 2).cast();
        x.elem_names = list_nth(l.cast(), 3).cast();
        x.heap_where = list_nth(l.cast(), 4).cast();
        x.resid = list_nth(l.cast(), 5).cast();
        x.elem_array = list_nth(l.cast(), 6).cast();
        x.kexpr = list_nth(l.cast(), 7).cast();
        x.test_quals = list_nth(l.cast(), 8).cast();
        let on_l = list_nth(l.cast(), 9);
        x.late_probe = list_nth(l.cast(), 10).cast();
        x.stream_names = list_nth(l.cast(), 11).cast();
        x.stream_arrays = list_nth(l.cast(), 12).cast();
        x.jexpr = list_nth(l.cast(), 13).cast();
        x.late_where = list_nth(l.cast(), 14).cast();
        x.first_quals = list_nth(l.cast(), 15).cast();
        let nd = x.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
        for d in 0..nd {
            x.on[d] = (list_nth(on_l, d as i32)).cast();
        }
        let ll = list_length(l) as i32;
        x.test_inits = if ll > 16 {
            list_nth(l.cast(), 16).cast()
        } else {
            ptr::null_mut()
        };
        if ll > 17 {
            let sk = list_nth(l.cast(), 17);
            for d in 0..nd {
                x.dim[d].scope_keys = (list_nth(sk, d as i32)).cast();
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
            sp.part_ncols,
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
        let aggs_s = opt_slice(sp.agg, sp.naggs.max(0) as usize);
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
            keys: opt_slice(sp.key.cast::<SpecCol>(), sp.nkeys.max(0) as usize),
            aggs: opt_slice(sp.agg.cast::<SpecCall>(), sp.naggs.max(0) as usize),
            set_masks: opt_slice(sp.set_mask, sp.nsets.max(0) as usize),
            funcs: opt_slice(sp.func.cast::<SpecFunc>(), sp.nfuncs.max(0) as usize),
            fcols: opt_slice(
                sp.fcol.as_ptr().cast::<SpecCol>(),
                sp.nfcols.max(0) as usize,
            ),
            bins: opt_slice(sp.bin.as_ptr().cast::<SpecBin>(), sp.nbins.max(0) as usize),
            part_index: opt_slice(sp.part_index, sp.nparts.max(0) as usize),
            part_is_table: opt_slice(sp.part_is_table, sp.nparts.max(0) as usize),
            tail: &tail,
            tid_lo: sp.tid_lo,
            tid_hi: sp.tid_hi,
            dtail: &dtail,
        });
        let ints_raw = ints_to_list(&buf)?;
        let ints = native::unpack_ptr(0, ints_raw, s.cast_mut().cast(), 0)?;
        let ext_l = ext_pack(sp.ext)?;
        let sb_l = if !sp.serial_because.is_null() {
            let str_node = native::string_ptr(sp.serial_because as *mut _)?;
            list_append(ptr::null_mut(), str_node)?
        } else {
            ptr::null_mut()
        };
        let prune_l = native::unpack_ptr(2, s.cast_mut().cast(), ptr::null_mut(), 0)?;
        let marker_l = native::unpack_ptr(4, sp.marker.cast(), ptr::null_mut(), 0)?;
        let route_l = native::unpack_ptr(6, sp.route.cast(), ptr::null_mut(), 0)?;
        let ab =
            (sp.nparts.max(0) as usize) * (sp.part_ncols.max(0) as usize) * mem::size_of::<i16>();
        let map_const = if ab > 0 {
            native::map_ptr(sp.part_attno as *mut _, ab as u64)?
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
    params: *mut sift_abi::handles::ParamListInfoData,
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
        let sp = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggSpec>(), true)?
            .cast::<CSiftAggSpec>();
        let buf = list_to_ints(ints.cast());
        let counts = spec_unpack_counts(&buf);
        let s = &mut *sp;
        s.relid = buf.first().copied().unwrap_or(0) as u32;
        s.nkeys = counts.0;
        s.naggs = counts.1;
        s.is_table = buf.get(3).copied().unwrap_or(0) != 0;
        s.nsets = counts.2;
        s.nfuncs = counts.3;
        s.nparts = counts.4;
        s.key = pg_alloc_in(
            ptr::null_mut(),
            (s.nkeys.max(1) as usize) * mem::size_of::<CSiftAggCol>(),
            false,
        )?
        .cast();
        s.agg = pg_alloc_in(
            ptr::null_mut(),
            (s.naggs.max(1) as usize) * mem::size_of::<CSiftAggCall>(),
            true,
        )?
        .cast();
        s.set_mask = pg_alloc_in(
            ptr::null_mut(),
            (s.nsets.max(1) as usize) * mem::size_of::<u32>(),
            false,
        )?
        .cast();
        s.func = (pg_alloc_in(
            ptr::null_mut(),
            (s.nfuncs.max(1) as usize) * mem::size_of::<SpecFunc>(),
            true,
        )?)
        .cast();
        s.part_index = pg_alloc_in(
            ptr::null_mut(),
            (s.nparts.max(1) as usize) * mem::size_of::<u32>(),
            false,
        )?
        .cast();
        s.part_is_table = pg_alloc_in(
            ptr::null_mut(),
            (s.nparts.max(1) as usize) * mem::size_of::<bool>(),
            false,
        )?
        .cast();
        let mut tail = [0i32; 11];
        let mut dtail = [0i32; 7];
        let at = unpack_spec_core_ints(UnpackSpecCoreIntsArgs {
            inp: &buf,
            keys: opt_slice_mut(s.key.cast::<SpecCol>(), s.nkeys.max(0) as usize),
            aggs: opt_slice_mut(s.agg.cast::<SpecCall>(), s.naggs.max(0) as usize),
            set_masks: opt_slice_mut(s.set_mask, s.nsets.max(0) as usize),
            funcs: opt_slice_mut(s.func.cast::<SpecFunc>(), s.nfuncs.max(0) as usize),
            fcols: opt_slice_mut(s.fcol.as_mut_ptr().cast::<SpecCol>(), SIFT_AGG_MAX_FCOLS),
            nfcols_out: &mut s.nfcols,
            bins: opt_slice_mut(s.bin.as_mut_ptr().cast::<SpecBin>(), SIFT_AGG_MAX_KEYS),
            nbins_out: &mut s.nbins,
            part_index: opt_slice_mut(s.part_index, s.nparts.max(0) as usize),
            part_is_table: opt_slice_mut(s.part_is_table, s.nparts.max(0) as usize),
            tail_out: &mut tail,
            tid_lo_out: &mut s.tid_lo,
            tid_hi_out: &mut s.tid_hi,
            dtail_out: &mut dtail,
        });
        let mut sep_at = 0i32;
        for a in opt_slice_mut(s.agg, s.naggs.max(0) as usize) {
            if a.kind == SAGG_STRING_AGG {
                let sep_c = list_nth(delims, sep_at);
                sep_at += 1;
                a.sep = (native::const_string_ptr(sep_c as *mut _)?.cast_const()).cast();
            }
        }
        s.part_ncols = tail[0];
        let ab =
            (s.nparts.max(0) as usize) * (s.part_ncols.max(0) as usize) * mem::size_of::<i16>();
        let map_c = list_nth(l.cast(), 20);
        if !map_c.is_null() {
            let mw = native::bytes_raw(map_c)?;
            if mw[1] as usize != ab {
                return Err(SiftError::invariant(
                    "invalid Sift partition attribute map length",
                ));
            }
            let pa = pg_alloc_in(ptr::null_mut(), ab, false)?;
            if ab > 0 {
                ptr::copy_nonoverlapping(u64_ptr::<u8>(mw[0]), pa.cast::<u8>(), ab);
            }
            s.part_attno = pa.cast();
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
        let nk = s.nkeys.max(0) as usize;
        let na = s.naggs.max(0) as usize;
        let nf = s.nfcols.max(0) as usize;
        let fast_tail = at < n
            && buf[at] == 0
            && at + 17 + nk + na + nf <= n
            && buf[at + 1 + nk + na + nf + 11] == 0
            && buf[at + 1 + nk + na + nf + 12] == 0;
        if fast_tail {
            let mut p = at + 1;
            s.nderive = 0;
            for k in opt_slice_mut(s.key, nk) {
                k.derive = buf[p];
                p += 1;
            }
            for a in opt_slice_mut(s.agg, na) {
                a.arg.derive = buf[p];
                p += 1;
            }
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
            s.out = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggRowOut>(), false)?.cast();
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
        s.serial_because = if !sb_l.is_null() {
            fd_ptr(list_nth(sb_l, 0), FD_STRING_SVAL).cast()
        } else {
            ptr::null()
        };
        s.topk_count = list_nth(l.cast(), 13).cast();
        let pr_l = list_nth(l.cast(), 14);
        if !pr_l.is_null() {
            leaf::unpack_prune(pr_l, sp.cast())?;
        }
        let unpack_sub = |idx: i32, sub_op: u64| -> Result<*mut sift_abi::PgNode, SiftError> {
            let sub = list_nth(l.cast(), idx);
            if sub.is_null() {
                Ok(ptr::null_mut())
            } else {
                native::unpack_ptr(sub_op, sub, ptr::null_mut(), 0)
            }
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
            s.ext = ext_unpack(ex_l.cast())?;
        }
        if !params.is_null() && leaf::parameter_count(params)? > 0 {
            leaf::bind_params(sp.cast(), params)?;
        }
        Ok(sp)
    }
}
#[inline]
fn spec_source_attno(spec: &CSiftAggSpec, source: i32, attno: i16) -> i16 {
    if spec.nparts > 0 && attno > 0 && i32::from(attno) <= spec.part_ncols {
        let idx = (source as usize) * (spec.part_ncols as usize) + (attno as usize) - 1;
        unsafe { *spec.part_attno.add(idx) }
    } else {
        attno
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
        let new_att = spec_source_attno(spec, source, old_att);
        let cp = copy_object(n)?;
        leaf::set_attribute(cp, i64::from(new_att) as u64)?;
        Ok(MutAction::Replace(cp))
    })
}
fn visit_spec_cols_mut(s: &mut CSiftAggSpec, mut f: impl FnMut(&mut CSiftAggCol) -> bool) -> bool {
    unsafe {
        let mut all = true;
        for c in opt_slice_mut(s.key, s.nkeys.max(0) as usize) {
            all &= f(c);
        }
        for a in opt_slice_mut(s.agg, s.naggs.max(0) as usize) {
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
}
unsafe fn pg_dup_array<T: Copy>(src: *const T, count: i32) -> Result<*mut T, SiftError> {
    let n = count.max(0) as usize;
    let buf = pg_alloc_in(ptr::null_mut(), n.max(1) * mem::size_of::<T>(), false)?.cast::<T>();
    if n > 0 {
        unsafe { ptr::copy_nonoverlapping(src, buf, n) };
    }
    Ok(buf)
}
pub unsafe extern "C" fn sift_agg_spec_of_source(
    spec: *const CSiftAggSpec,
    source: c_int,
) -> *const CSiftAggSpec {
    unsafe {
        ile_pg_entry!(spec, {
            let sp = &*spec;
            let table = sp.nparts > 0
                && !sp.part_is_table.is_null()
                && *sp.part_is_table.add(source as usize);
            if sp.nparts == 0 || (sp.vqual.is_null() && sp.fact_quals.is_null() && !table) {
                return Ok(spec);
            }
            let index_var = native::constants_raw()?[1] as u32;
            let own_p = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggSpec>(), false)?
                .cast::<CSiftAggSpec>();
            *own_p = *sp;
            let own = &mut *own_p;
            own.vqual = mutate_src_vars(sp.vqual.cast(), sp, source, table, index_var)?.cast();
            own.fact_quals =
                mutate_src_vars(sp.fact_quals.cast(), sp, source, table, index_var)?.cast();
            if table {
                own.key = pg_dup_array(own.key, own.nkeys)?;
                own.agg = pg_dup_array(own.agg, own.naggs)?;
                visit_spec_cols_mut(own, |c| {
                    if c.src == SAGG_SRC_ATTR {
                        c.attno = i32::from(spec_source_attno(sp, source, c.attno as i16));
                    }
                    true
                });
                own.indexqual =
                    mutate_src_vars(own.indexqual.cast(), sp, source, table, index_var)?.cast();
                own.filter =
                    mutate_src_vars(own.filter.cast(), sp, source, table, index_var)?.cast();
                let mut pgx: *mut PgList = ptr::null_mut();
                for i in 0..(list_length(own.pgexpr.cast()) as i32) {
                    let item = list_nth(own.pgexpr.cast_const().cast(), i);
                    let ii = list_copy(list_nth(item, 1).cast())?;
                    let mut at = 1i32;
                    let ilen = list_length(ii) as i32;
                    while at < ilen {
                        if int_at(ii, at + 3) as u32 == SAGG_SRC_ATTR {
                            let mapped = spec_source_attno(sp, source, int_at(ii, at) as i16);
                            leaf::replace_int(ii, at as u64, i64::from(mapped) as u64)?;
                        }
                        at += SIFT_AGG_PGX_INTS;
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
pub unsafe extern "C" fn sift_agg_spec_renames(spec: *const CSiftAggSpec) -> bool {
    ile_pg_entry!(false, {
        let mut s = unsafe { *spec };
        Ok(s.ext.is_null()
            && s.jsonqual.is_null()
            && s.jmembers.is_null()
            && s.text_indexoid == 0
            && visit_spec_cols_mut(&mut s, |c| c.jleaf == 0 && c.jmember == 0))
    })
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
    for i in 0..list_length(tlist) {
        let te = list_ptr(tlist, i as i64).cast::<c_void>();
        let v = plain_var_impl((read::tle_expr(te)).cast());
        if !v.is_null()
            && read::var_attno(v) as i16 == attno
            && (varno == 0 || read::var_no(v) as u32 == varno)
        {
            return Ok(read::tle_resno(te) as i16);
        }
    }
    Err(SiftError::invariant(
        "a column of a dimension of the star join is in the output of its plan",
    ))
}
pub unsafe extern "C" fn sift_agg_ext_resolve(x: *mut CSiftAggExt, custom_plans: *const PgList) {
    ile_pg_entry!((), {
        let ex = unsafe { &mut *x };
        let nd = ex.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
        for d in 0..nd {
            let xd = &mut ex.dim[d];
            let p = list_nth(custom_plans.cast(), d as i32);
            for k in 0..(xd.nkeys.clamp(0, xd.kcol.len() as i32) as usize) {
                xd.kcol[k] = if xd.kres[k] > 0 {
                    xd.kres[k] as i16
                } else {
                    col_pos(p, xd.kvarno[k], xd.kcol[k])?
                };
            }
            for c in 0..(xd.npay.clamp(0, xd.pcol.len() as i32) as usize) {
                xd.pcol[c] = if xd.pres[c] > 0 {
                    xd.pres[c] as i16
                } else {
                    col_pos(p, xd.pvarno[c], xd.pcol[c])?
                };
            }
        }
        Ok(())
    })
}
