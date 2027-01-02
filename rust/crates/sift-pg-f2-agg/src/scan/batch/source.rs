use super::bridge::{
    CF2MorselCursor, CSiftSourceParState, CSiftVexprMaskIn, F2ScanQuals, SIFT_AGG_MAX_COLS, SIFT_AGG_MAX_MASKS,
};
use super::source_run::{batch_fill, par_batch_fill};
use crate::common::{call_eb, result_to_status};
use crate::scan::fill::pg_scan::{
    ScanRelation, get_typlenbyval_pg, pg_estate_info, sift_f2agg_mcxt_create, sift_pg_scan_rel_meta,
    src_fetch_tid_attrs, src_index_par_plan,
};
use crate::scan::fill::scan::setup::f2_type_bare_bytes;
use crate::scan::fill::{F2ScanBatch, SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use crate::scan::zones::CSiftColPrune;
use crate::source::store_plan::sift_r3_pg_store_par_plan;
use crate::source::store_schema::sift_f2_store_attr_leaves;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::agg::{SVEC_I32, SVEC_STRVIEW};
use sift_abi::pg::{NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_agg::scan::source_merge::cover_zone_update_minmax;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::vet::CSiftAggVet;
use sift_pg_agg_exec::compat::execution_kernels::win_partsort::{CSiftAggBatch, CSiftAggSource};
use sift_pg_agg_exec::vexpr_eval::sift_rs_vexpr_ctx_new;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::OpenRel;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mem::{alloc_typed_in, palloc_aligned_in_checked};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::manifest::core_ext_vis::{CSiftVisF2Guard, sift_rs_vis_f2_manifest_now};
use sift_pg_f2_storage::storage::abi::structs::CSiftF2Store;
use sift_pg_f2_storage::storage::leaf;
pub(super) use sift_pg_f2_storage::storage::store::types_scan::CSiftStoreScanOpts;
use sift_vec::{VEC_LEN, VEC_WORDS};
const _: () = {
    assert!(size_of::<CSiftStoreScanOpts>() == 264);
    assert!(offset_of!(CSiftStoreScanOpts, leaves) == 48);
    assert!(offset_of!(CSiftStoreScanOpts, nleaves) == 64);
    assert!(offset_of!(CSiftStoreScanOpts, zones) == 200);
    assert!(offset_of!(CSiftStoreScanOpts, nzones) == 208);
};
#[repr(C)]
pub(super) struct HeapVet {
    pub vet: CSiftAggVet,
    pub manifest_ver: u64,
}
#[repr(C)]
pub(super) struct Cursor {
    pub part: *mut c_void,
    pub b: F2ScanBatch,
    pub row: c_int,
    pub guard: CSiftVisF2Guard,
    pub vm_blk: u32,
    pub vm_visible: bool,
}
#[repr(C)]
pub(super) struct SrcCols {
    pub data: [*mut c_void; SIFT_AGG_MAX_COLS],
    pub valid: [*mut u64; SIFT_AGG_MAX_COLS],
    pub nan: [*mut u64; SIFT_AGG_MAX_COLS],
    pub has_nan: [bool; SIFT_AGG_MAX_COLS],
    pub mbits: [*mut u64; SIFT_AGG_MAX_MASKS],
    pub mvalid: [*mut u64; SIFT_AGG_MAX_MASKS],
    /// The words of each bitmap above: one vector in `out`, the whole batch of the store in `gran`.
    pub words: usize,
    pub cx: *mut HostMemCtx,
}
#[repr(C)]
pub(super) struct JoinSrc {
    pub base: CSiftAggSource,
    pub cx: *mut HostMemCtx,
    pub run_cx: *mut HostMemCtx,
    pub rel: *mut HostRel,
    pub heap: *mut HostRel,
    /// The heap, when it is not `rel`, and `rel`, in the order they close.
    pub open: [Option<OpenRel>; 2],
    pub store: *mut CSiftF2Store,
    pub snap: *mut sift_abi::HostSnap,
    pub in_r: CSiftAggInput,
    pub leaf: *mut c_int,
    pub mask_leaf: *mut c_int,
    pub sorted: bool,
    pub opts: CSiftStoreScanOpts,
    pub sip_zone: CSiftColPrune,
    pub scan: *mut c_void,
    pub run: *mut sift_abi::PgList,
    pub next_part: c_int,
    pub heap_of: *mut *mut Cursor,
    pub nheap: c_int,
    pub vet: *mut HeapVet,
    pub fslot: *mut sift_abi::HostSlot,
    pub quals: F2ScanQuals,
    pub has_quals: bool,
    pub vctx: *mut c_void,
    pub vec: [CSiftVec; SIFT_AGG_MAX_COLS],
    pub out: SrcCols,
    pub typlen: [i16; SIFT_AGG_MAX_COLS],
    pub typbyval: [bool; SIFT_AGG_MAX_COLS],
    pub bare: [bool; SIFT_AGG_MAX_COLS],
    pub masks: [CSiftVexprMaskIn; SIFT_AGG_MAX_MASKS],
    pub mask: [u64; VEC_WORDS],
    pub tag: [u64; VEC_LEN],
    pub par: *const CSiftSourceParState,
    pub par_cur: CF2MorselCursor,
    pub gran: SrcCols,
    pub par_tag: *mut u64,
    pub par_nrows: c_int,
    pub par_pos: c_int,
}
#[inline]
pub(super) const fn src_col_width(t: u32) -> usize {
    match t {
        SVEC_I32 => size_of::<i32>(),
        SVEC_STRVIEW => size_of::<CSiftStrView>(),
        _ => size_of::<i64>(),
    }
}
unsafe extern "C" fn src_next_cb(base: *mut CSiftAggSource, out: *mut CSiftAggBatch) -> bool {
    let mut got = false;
    unsafe {
        let s = &mut *base.cast::<JoinSrc>();
        pg_global::call(|eb| {
            let res = (|| -> Result<(), SiftError> {
                loop {
                    let n = if !s.par.is_null() { par_batch_fill(s)? } else { batch_fill(s)? };
                    if n <= 0 {
                        break;
                    }
                    *out = CSiftAggBatch {
                        n: n as u16,
                        col: s.vec.as_ptr(),
                        masks: s.masks.as_ptr().cast(),
                        mask: ptr::null(),
                        tag: s.tag.as_ptr(),
                        raises: ptr::null(),
                    };
                    if !s.has_quals {
                        got = true;
                        break;
                    }
                    if !s.quals.zone.is_null() {
                        let mut lo = i64::MAX;
                        let mut hi = i64::MIN;
                        let nu = n as usize;
                        for i in 0..(s.in_r.ncols.max(0) as usize) {
                            let ty = s.in_r.col[i].typid;
                            if ty == TIMESTAMPTZOID || ty == TIMESTAMPOID {
                                let vals: *const i64 = s.out.data[i].cast();
                                cover_zone_update_minmax(
                                    opt_slice(s.out.valid[i], nu.div_ceil(64)),
                                    opt_slice(vals, nu),
                                    nu,
                                    &mut lo,
                                    &mut hi,
                                );
                            }
                        }
                        if lo <= hi {
                            (crate::host().zone_cover)(
                                s.quals.zone.cast::<sift_pg_agg_exec::shared::sys::root_zoneoff::ZoneOff>().as_mut(),
                                lo,
                                hi,
                            );
                        }
                    }
                    let mut vf = leaf::preaggregate::AggVexprFilter::new(
                        s.vctx.cast(),
                        ptr::addr_of_mut!(s.quals).cast(),
                        out.cast(),
                        s.mask.as_mut_ptr().cast(),
                    );
                    sift_pg_base::pg::error::pg_try(|e| vf.call(e))?;
                    if vf.value0 > 0 {
                        (*out).mask = s.mask.as_ptr();
                        got = true;
                        break;
                    }
                }
                Ok(())
            })();
            result_to_status(eb, res)
        });
    }
    got
}
unsafe extern "C" fn src_fetch_cb(
    base: *mut CSiftAggSource,
    tag: u64,
    attnos: *const i16,
    n: i32,
    values: *mut u64,
    isnull: *mut bool,
) -> bool {
    unsafe {
        let s = &*base.cast::<JoinSrc>();
        pg_global::result_out(false, |out| {
            *out = src_fetch_tid_attrs(
                &*s.heap,
                s.snap.as_ref(),
                &*s.fslot,
                tag,
                sift_pg_base::guard::opt_slice(attnos, n.max(0) as usize),
                sift_pg_base::guard::opt_slice_mut(values.cast(), n.max(0) as usize),
                sift_pg_base::guard::opt_slice_mut(isnull, n.max(0) as usize),
            )?;
            Ok(())
        })
    }
}
unsafe extern "C" fn src_close_cb(base: *mut CSiftAggSource) {
    unsafe {
        let s = base.cast::<JoinSrc>();
        pg_global::result(|| {
            use sift_pg_base::pg::error::pg_try;
            let mut result = pg_try(|eb| leaf::preaggregate::f2_store_scan_close((*s).scan, eb));
            result = result
                .and(pg_try(|eb| leaf::custom_scan::ExecDropSingleTupleTableSlot::new((*s).fslot.cast()).call(eb)));
            if !(*s).vet.is_null() {
                result = result.and(pg_try(|eb| {
                    crate::leaf::pg_req::scan::sift_pg_f2scan_agg_vet_end(ptr::addr_of_mut!((*(*s).vet).vet).cast(), eb)
                }));
            }
            (*s).open = [None, None];
            result.and(call_eb(|eb| crate::leaf::pg_context::sift_f2as_pg_mcxt_delete((*s).cx, eb)))
        });
    }
}
crate::scan::pg_safe_fns! {
    leaf_of(st: &CSiftF2Store, attno: i16) -> c_int => {
        if attno >= 1 && c_int::from(attno) <= st.natts {
            let _ = sift_f2_store_attr_leaves(ptr::from_ref(st).cast(), c_int::from(attno));
        }
        sift_pg_base::guard::opt_slice(st.att_first, st.natts.max(0) as usize + 1)[attno as usize]
    };
}
pub extern "C" fn sift_f2_agg_source_open(
    estate: Option<&mut sift_abi::PgExecutorState>,
    in_p: Option<&CSiftAggInput>,
    quals: Option<&F2ScanQuals>,
    sorted: bool,
) -> *mut CSiftAggSource {
    let (Some(estate), Some(in_p)) = (estate, in_p) else { return ptr::null_mut() };
    let (estate, in_p, quals) = (ptr::from_mut(estate), ptr::from_ref(in_p), quals.map_or(ptr::null(), ptr::from_ref));
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            let res = (|| -> Result<(), SiftError> {
                let (qcx, snap) = pg_estate_info(&*estate)?;
                let cx = call_eb(|e| sift_f2agg_mcxt_create(qcx.as_ptr(), c"sift agg source".as_ptr(), e))?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let s = &mut *alloc_typed_in::<JoinSrc>(cx, 1, true)?;
                let inp = &*in_p;
                s.cx = cx;
                s.run_cx = call_eb(|e| sift_f2agg_mcxt_create(cx, c"sift agg source run".as_ptr(), e))?;
                s.out.cx = call_eb(|e| sift_f2agg_mcxt_create(cx, c"sift agg source strings".as_ptr(), e))?;
                s.in_r = *inp;
                s.sorted = sorted;
                s.snap = snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr);
                let kind = if inp.is_table { ScanRelation::Table } else { ScanRelation::Index };
                s.rel = s.open[1].insert(kind.open(inp.indexoid)?.locked_to_commit()).as_ptr();
                let mut meta = sift_pg_scan_rel_meta(s.rel, true)?;
                if !inp.is_table {
                    let imeta = sift_pg_scan_rel_meta(s.rel, false)?;
                    meta.indrelid = imeta.indrelid;
                }
                s.heap = if inp.is_table {
                    s.rel
                } else {
                    s.open[0].insert(ScanRelation::Table.open(meta.indrelid)?.locked_to_commit()).as_ptr()
                };
                s.store = meta.store;
                let st = &*s.store;
                let nc = inp.ncols.max(0) as usize;
                let nm = inp.nmasks.max(0) as usize;
                s.leaf = alloc_typed_in::<c_int>(cx, nc.max(1), false)?.cast();
                s.mask_leaf = alloc_typed_in::<c_int>(cx, nm.max(1), false)?.cast();
                s.opts = sift_pg_base::zero::FromZeros::new_zeroed();
                s.opts.rel = s.rel;
                s.opts.store = s.store;
                s.opts.snap = s.snap;
                let nk = if sorted { st.nkey.max(0) as usize } else { 0 };
                let leaves = alloc_typed_in::<c_int>(cx, (nc + nm + nk).max(1), false)?;
                let (s_leaves, s_mleaves, out_leaves) = (
                    sift_pg_base::guard::opt_slice_mut(s.leaf, nc),
                    sift_pg_base::guard::opt_slice_mut(s.mask_leaf, nm),
                    sift_pg_base::guard::opt_slice_mut(leaves, nc + nm + nk),
                );
                let mut nl = 0usize;
                for (dst, col) in s_leaves.iter_mut().zip(&inp.col[..nc]) {
                    let lf = leaf_of(st, col.attno);
                    (*dst, out_leaves[nl]) = (lf, lf);
                    nl += 1;
                }
                for (dst, mask) in s_mleaves.iter_mut().zip(&inp.mask[..nm]) {
                    let lf = leaf_of(st, mask.attno);
                    (*dst, out_leaves[nl]) = (lf, lf);
                    nl += 1;
                }
                for &kc in &st.key_cols[..nk] {
                    out_leaves[nl] = c_int::from(kc);
                    nl += 1;
                }
                s.opts.leaves = leaves;
                s.opts.nleaves = nl as c_int;
                for i in 0..nc {
                    let typid = inp.col[i].typid;
                    (s.typlen[i], s.typbyval[i]) = get_typlenbyval_pg(typid)?;
                    s.bare[i] = st.headerless && f2_type_bare_bytes(typid);
                }
                let nan_leaves = palloc_aligned_in_checked(cx, st.ncols.max(1) as usize, 1, true)?.cast::<bool>();
                let nan_sl = sift_pg_base::guard::opt_slice_mut(nan_leaves, st.ncols.max(0) as usize);
                for (&lf, col) in s_leaves.iter().zip(&inp.col[..nc]) {
                    nan_sl[lf as usize] = col.typid == NUMERICOID;
                }
                s.opts.nan_leaves = nan_leaves;
                if !inp.sip.is_null() && inp.sip_slot >= 0 && (inp.sip_slot as usize) < nc {
                    s.sip_zone = sift_pg_base::zero::FromZeros::new_zeroed();
                    s.sip_zone.sip = inp.sip;
                    s.sip_zone.key_col = s_leaves[inp.sip_slot as usize];
                    s.sip_zone.sip_stats = inp.sip_stats;
                    s.opts.zones = ptr::addr_of!(s.sip_zone).cast();
                    s.opts.nzones = 1;
                }
                if !inp.is_table {
                    let v = alloc_typed_in::<HeapVet>(cx, 1, true)?;
                    call_eb(|e| {
                        leaf::custom_scan::agg_vet_begin(
                            ptr::addr_of_mut!((*v).vet).cast(),
                            s.heap.cast(),
                            s.snap.cast(),
                            ptr::null_mut(),
                            e,
                        );
                    })?;
                    sift_rs_vis_f2_manifest_now(&*s.rel, &mut (*v).manifest_ver)?;
                    s.vet = v;
                }
                let mut ts = leaf::custom_scan::TableSlotCreate::new(s.heap);
                sift_pg_base::pg::error::pg_try(|e| ts.call(e))?;
                s.fslot = ts.arg0.cast();
                s.has_quals = !quals.is_null();
                if !quals.is_null() {
                    sift_pg_base::guard::copy_opt(quals, ptr::addr_of_mut!(s.quals), 1);
                }
                let mut vctx = ptr::null_mut();
                sift_pg_base::pg::error::pg_try(|e| sift_rs_vexpr_ctx_new(McxtRef::from_raw(cx), &mut vctx, e))?;
                s.vctx = vctx.cast();
                s.out.words = VEC_WORDS;
                let bm_bytes = VEC_WORDS * size_of::<u64>();
                for i in 0..nc {
                    let w = src_col_width(inp.col[i].r#type);
                    s.out.data[i] =
                        palloc_aligned_in_checked(cx, (VEC_LEN + SIFT_VEC_PAD) * w, SIFT_VEC_ALIGN, true)?.cast();
                    s.out.valid[i] = palloc_aligned_in_checked(cx, bm_bytes, SIFT_VEC_ALIGN, true)?.cast();
                    s.out.nan[i] = palloc_aligned_in_checked(cx, bm_bytes, SIFT_VEC_ALIGN, true)?.cast();
                }
                for m in 0..nm {
                    s.out.mbits[m] = palloc_aligned_in_checked(cx, bm_bytes, 8, true)?.cast();
                    s.out.mvalid[m] = palloc_aligned_in_checked(cx, bm_bytes, 8, true)?.cast();
                    s.masks[m] = CSiftVexprMaskIn { bits: s.out.mbits[m], valid: s.out.mvalid[m] };
                }
                s.scan = sift_pg_base::pg::pg_try_call(|| {
                    sift_pg_f2_storage::storage::store::scan::sift_f2_store_scan_open(&s.opts).as_ptr()
                })?
                .cast();
                if !inp.par.is_null() {
                    let par = inp.par.cast::<CSiftSourceParState>();
                    s.par = par;
                    s.gran.cx = call_eb(|e| sift_f2agg_mcxt_create(cx, c"sift agg source par gran".as_ptr(), e))?;
                    sift_pg_base::pg::pg_try_call(|| {
                        sift_pg_f2_storage::storage::store::scan::sift_f2_store_scan_morsel_begin(
                            &mut *s.scan.cast(),
                            sift_pg_base::guard::opt_slice((*par).staged_dead, (*par).nstaged as usize),
                        )
                    })?;
                }
                s.base = CSiftAggSource {
                    next: Some(src_next_cb),
                    skip: None,
                    fetch: Some(src_fetch_cb),
                    close: Some(src_close_cb),
                    _pad: [0; 2],
                };
                out = ptr::addr_of_mut!(s.base);
                Ok(())
            })();
            result_to_status(eb, res)
        });
    }
    out
}
crate::scan::pg_safe_fns! {
    pub(crate) source_plan(estate: &sift_abi::PgExecutorState, input: &CSiftAggInput, plan: &mut sift_pg_base::abi::agg_types::CSiftParPlan,) -> Result<(), SiftError> => {
    {
        let estate = ptr::from_ref(estate).cast_mut();
        let out = ptr::from_mut(plan);
        if input.is_table {
            let rel = ScanRelation::Table.open(input.indexoid)?.locked_to_commit();
            let meta = sift_pg_scan_rel_meta(rel.as_ptr().cast(), true)?;
            let (_qcx, snap) = pg_estate_info(&*estate)?;
            let opts = CSiftStoreScanOpts {
                rel: rel.as_ptr().cast(),
                store: meta.store,
                snap: snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr),
                ..Default::default()
            };
            let scan = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_f2_storage::storage::store::scan::sift_f2_store_scan_open(&opts).as_ptr()
            })?;
            let r1 = sift_r3_pg_store_par_plan(&mut *scan.cast(), out.cast());
            let r2 = sift_pg_base::pg::error::pg_try(|e| leaf::preaggregate::f2_store_scan_close(scan.cast(), e));
            r1.and(r2)
        } else {
            let irel = ScanRelation::Index.open(input.indexoid)?.locked_to_commit();
            let meta = sift_pg_scan_rel_meta(irel.as_ptr().cast(), false)?;
            let heap = ScanRelation::Table.open(meta.indrelid)?.locked_to_commit();
            src_index_par_plan(&*irel.as_ptr().cast(), &*heap.as_ptr().cast(), &mut *out, &*estate)
        }
    }
    };
}
