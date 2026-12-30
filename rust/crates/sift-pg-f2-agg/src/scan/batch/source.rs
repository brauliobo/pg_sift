use super::bridge::{
    CF2MorselCursor, CSiftSourceParState, CSiftVexprMaskIn, F2ScanQuals, SIFT_AGG_MAX_COLS,
    SIFT_AGG_MAX_MASKS,
};
use super::source_run::{batch_fill, par_batch_fill};
use crate::common::{call_eb, err_status, host_alloc_in, result_to_status};
use crate::proj::host_store::sift_r3_rs_f2_store_par_plan;
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, ScanRelation, get_typlenbyval_pg, pg_estate_info, sift_f2agg_mcxt_create,
    sift_host_pg_mcxt_delete, sift_pg_scan_rel_meta, src_fetch_tid_attrs, src_index_par_plan,
};
use crate::scan::fill::scan::setup::f2_type_bare_bytes;
use crate::scan::fill::{F2ScanBatch, SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use crate::scan::zones::CSiftColPrune;
use crate::source::store_schema::sift_f2_store_attr_leaves;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::agg::{SVEC_I32, SVEC_STRVIEW};
use sift_abi::pg::{NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::source_merge::cover_zone_update_minmax;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::vet::CSiftAggVet;
use sift_pg_agg_exec::compat::execution_kernels::win_partsort::{CSiftAggBatch, CSiftAggSource};
use sift_pg_agg_exec::vexpr_eval::sift_rs_vexpr_ctx_new;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::manifest::core_ext_vis::{CSiftVisF2Guard, sift_rs_vis_f2_manifest_now};
use sift_pg_f2_storage::storage::abi::structs::CSiftF2Store;
use sift_pg_f2_storage::storage::leaf;
pub(super) use sift_pg_f2_storage::storage::store::types_scan::CSiftStoreScanOpts;
use sift_vec::{VEC_LEN, VEC_WORDS};
const _: () = {
    assert!(size_of::<CSiftStoreScanOpts>() == 280);
    assert!(offset_of!(CSiftStoreScanOpts, leaves) == 48);
    assert!(offset_of!(CSiftStoreScanOpts, nleaves) == 64);
    assert!(offset_of!(CSiftStoreScanOpts, zones) == 208);
    assert!(offset_of!(CSiftStoreScanOpts, nzones) == 216);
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
    pub cx: *mut HostMemCtx,
}
#[repr(C)]
pub(super) struct JoinSrc {
    pub base: CSiftAggSource,
    pub cx: *mut HostMemCtx,
    pub run_cx: *mut HostMemCtx,
    pub rel: *mut HostRel,
    pub heap: *mut HostRel,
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
    sift_pg_base::ffi_catch_or!(false, {
        let mut got = false;
        unsafe {
            let s = &mut *base.cast::<JoinSrc>();
            pg_global::call(|eb| {
                let res = (|| -> Result<(), SiftError> {
                    loop {
                        let n = if !s.par.is_null() {
                            par_batch_fill(s)?
                        } else {
                            batch_fill(s)?
                        };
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
                                (crate::host().zone_cover)(s.quals.zone.cast(), lo, hi);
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
    })
}
unsafe extern "C" fn src_fetch_cb(
    base: *mut CSiftAggSource,
    tag: u64,
    attnos: *const i16,
    n: i32,
    values: *mut u64,
    isnull: *mut bool,
) -> bool {
    let mut ok = false;
    unsafe {
        let s = base.cast::<JoinSrc>();
        pg_global::call(|eb| {
            ok = src_fetch_tid_attrs(
                (*s).heap,
                (*s).snap,
                (*s).fslot,
                tag,
                attnos,
                values.cast(),
                isnull,
                n.max(0) as usize,
                eb,
            );
            err_status(eb)
        });
    }
    ok
}
unsafe extern "C" fn src_close_cb(base: *mut CSiftAggSource) {
    unsafe {
        let s = base.cast::<JoinSrc>();
        pg_global::call(|eb| {
            let _ = leaf::preaggregate::f2_store_scan_close((*s).scan, eb);
            let _ =
                leaf::custom_scan::ExecDropSingleTupleTableSlot::new((*s).fslot.cast()).call(eb);
            if !(*s).vet.is_null() {
                leaf::preaggregate::agg_vet_end(ptr::addr_of_mut!((*(*s).vet).vet).cast(), eb);
            }
            if (*s).heap != (*s).rel {
                ScanRelation::Table.close((*s).heap, false, eb);
            }
            ScanRelation::Relation.close((*s).rel, false, eb);
            let _ = sift_host_pg_mcxt_delete((*s).cx, eb);
            err_status(eb)
        });
    }
}
#[inline]
fn leaf_of(st: &CSiftF2Store, attno: i16) -> c_int {
    unsafe {
        let _n = if attno >= 1 && c_int::from(attno) <= st.natts {
            sift_f2_store_attr_leaves(ptr::from_ref(st).cast(), c_int::from(attno))
        } else {
            0
        };
        *st.att_first.add(attno as usize)
    }
}
pub unsafe extern "C" fn sift_f2_agg_source_open(
    estate: *mut sift_abi::PgExecutorState,
    in_p: *const CSiftAggInput,
    quals: *const F2ScanQuals,
    sorted: bool,
) -> *mut CSiftAggSource {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            let res = (|| -> Result<(), SiftError> {
                let (qcx, snap) = call_eb(|e| pg_estate_info(estate, &mut *e))?;
                let cx = call_eb(|e| sift_f2agg_mcxt_create(qcx, c"sift agg source".as_ptr(), e))?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let s = &mut *host_alloc_in(cx, size_of::<JoinSrc>(), 8, true).cast::<JoinSrc>();
                let inp = &*in_p;
                s.cx = cx;
                s.run_cx =
                    call_eb(|e| sift_f2agg_mcxt_create(cx, c"sift agg source run".as_ptr(), e))?;
                s.out.cx = call_eb(|e| {
                    sift_f2agg_mcxt_create(cx, c"sift agg source strings".as_ptr(), e)
                })?;
                s.in_r = *inp;
                s.sorted = sorted;
                s.snap = snap;
                s.rel = call_eb(|e| {
                    (if inp.is_table {
                        ScanRelation::Table
                    } else {
                        ScanRelation::Index
                    })
                    .open(inp.indexoid, e)
                })?
                .cast();
                let mut meta = CF2ScanRelMeta::default();
                call_eb(|e| sift_pg_scan_rel_meta(s.rel, true, &mut meta, e))?;
                if !inp.is_table {
                    let mut imeta = CF2ScanRelMeta::default();
                    call_eb(|e| sift_pg_scan_rel_meta(s.rel, false, &mut imeta, e))?;
                    meta.indrelid = imeta.indrelid;
                }
                s.heap = if inp.is_table {
                    s.rel
                } else {
                    call_eb(|e| ScanRelation::Table.open(meta.indrelid, e))?.cast()
                };
                s.store = meta.store;
                let st = &*s.store;
                let nc = inp.ncols.max(0) as usize;
                let nm = inp.nmasks.max(0) as usize;
                s.leaf = host_alloc_in(cx, nc.max(1) * size_of::<c_int>(), 4, false).cast();
                s.mask_leaf = host_alloc_in(cx, nm.max(1) * size_of::<c_int>(), 4, false).cast();
                s.opts = sift_pg_base::zero::FromZeros::new_zeroed();
                s.opts.rel = s.rel;
                s.opts.store = s.store;
                s.opts.snap = s.snap;
                let nk = if sorted { st.nkey.max(0) as usize } else { 0 };
                let leaves =
                    host_alloc_in(cx, (nc + nm + nk).max(1) * size_of::<c_int>(), 4, false)
                        .cast::<c_int>();
                let mut nl = 0usize;
                let mut push_leaf = |dst: *mut c_int, idx: usize, attno: i16| {
                    let lf = leaf_of(st, attno);
                    *dst.add(idx) = lf;
                    *leaves.add(nl) = lf;
                    nl += 1;
                };
                for i in 0..nc {
                    push_leaf(s.leaf, i, inp.col[i].attno);
                }
                for m in 0..nm {
                    push_leaf(s.mask_leaf, m, inp.mask[m].attno);
                }
                for k in 0..nk {
                    *leaves.add(nl) = c_int::from(st.key_cols[k]);
                    nl += 1;
                }
                s.opts.leaves = leaves;
                s.opts.nleaves = nl as c_int;
                for i in 0..nc {
                    let typid = inp.col[i].typid;
                    call_eb(|e| {
                        get_typlenbyval_pg(typid, &mut s.typlen[i], &mut s.typbyval[i], &mut *e)
                    })?;
                    s.bare[i] = st.headerless && f2_type_bare_bytes(typid);
                }
                let nan_leaves =
                    host_alloc_in(cx, st.ncols.max(1) as usize, 1, true).cast::<bool>();
                for i in 0..nc {
                    *nan_leaves.add(*s.leaf.add(i) as usize) = inp.col[i].typid == NUMERICOID;
                }
                s.opts.nan_leaves = nan_leaves;
                if !inp.sip.is_null() && inp.sip_slot >= 0 && (inp.sip_slot as usize) < nc {
                    s.sip_zone = sift_pg_base::zero::FromZeros::new_zeroed();
                    s.sip_zone.sip = inp.sip;
                    s.sip_zone.key_col = *s.leaf.add(inp.sip_slot as usize);
                    s.sip_zone.sip_stats = inp.sip_stats;
                    s.opts.zones = ptr::addr_of!(s.sip_zone).cast();
                    s.opts.nzones = 1;
                }
                if !inp.is_table {
                    let v = host_alloc_in(cx, size_of::<HeapVet>(), 8, true).cast::<HeapVet>();
                    call_eb(|e| {
                        leaf::custom_scan::agg_vet_begin(
                            ptr::addr_of_mut!((*v).vet).cast(),
                            s.heap.cast(),
                            s.snap.cast(),
                            ptr::null_mut(),
                            e,
                        );
                    })?;
                    sift_rs_vis_f2_manifest_now(s.rel, ptr::addr_of_mut!((*v).manifest_ver))?;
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
                sift_pg_base::pg::error::pg_try(|e| sift_rs_vexpr_ctx_new(cx, &mut vctx, e))?;
                s.vctx = vctx.cast();
                let bm_bytes = VEC_WORDS * size_of::<u64>();
                for i in 0..nc {
                    let w = src_col_width(inp.col[i].r#type);
                    s.out.data[i] =
                        host_alloc_in(cx, (VEC_LEN + SIFT_VEC_PAD) * w, SIFT_VEC_ALIGN, true)
                            .cast();
                    s.out.valid[i] = host_alloc_in(cx, bm_bytes, SIFT_VEC_ALIGN, true).cast();
                    s.out.nan[i] = host_alloc_in(cx, bm_bytes, SIFT_VEC_ALIGN, true).cast();
                }
                for m in 0..nm {
                    s.out.mbits[m] = host_alloc_in(cx, bm_bytes, 8, true).cast();
                    s.out.mvalid[m] = host_alloc_in(cx, bm_bytes, 8, true).cast();
                    s.masks[m] = CSiftVexprMaskIn {
                        bits: s.out.mbits[m],
                        valid: s.out.mvalid[m],
                    };
                }
                let mut sc: *mut c_void = ptr::addr_of_mut!(s.opts).cast();
                sift_pg_base::pg::error::pg_try(|e| {
                    leaf::preaggregate::f2_store_scan_open(&mut sc, e)
                })?;
                s.scan = sc;
                if !inp.par.is_null() {
                    let par = inp.par.cast::<CSiftSourceParState>();
                    s.par = par;
                    s.gran.cx = call_eb(|e| {
                        sift_f2agg_mcxt_create(cx, c"sift agg source par gran".as_ptr(), e)
                    })?;
                    sift_pg_base::pg::error::pg_try(|e| {
                        leaf::preaggregate::f2_store_scan_morsel_begin(
                            s.scan,
                            (*par).staged_dead.cast_mut().cast(),
                            e,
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
pub unsafe extern "C" fn sift_rs_agg_source_par_plan(
    estate: *mut sift_abi::PgExecutorState,
    in_p: *const CSiftAggInput,
    out: *mut sift_abi::handles::SiftParPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || -> Result<(), SiftError> {
            if (*in_p).is_table {
                let rel = call_eb(|e| ScanRelation::Table.open((*in_p).indexoid, e))?;
                let res = (|| -> Result<(), SiftError> {
                    let mut meta = CF2ScanRelMeta::default();
                    call_eb(|e| sift_pg_scan_rel_meta(rel.cast(), true, &mut meta, e))?;
                    let (_qcx, snap) = call_eb(|e| pg_estate_info(estate, &mut *e))?;
                    let mut opts = CSiftStoreScanOpts {
                        rel: rel.cast(),
                        store: meta.store,
                        snap,
                        ..Default::default()
                    };
                    let mut scan: *mut c_void = ptr::addr_of_mut!(opts).cast();
                    sift_pg_base::pg::error::pg_try(|e| {
                        leaf::preaggregate::f2_store_scan_open(&mut scan, e)
                    })?;
                    let r1 = sift_pg_base::pg::error::pg_try(|e| {
                        sift_r3_rs_f2_store_par_plan(scan, out.cast(), e)
                    });
                    let r2 = sift_pg_base::pg::error::pg_try(|e| {
                        leaf::preaggregate::f2_store_scan_close(scan, e)
                    });
                    r1.and(r2)
                })();
                let cl = call_eb(|e| ScanRelation::Table.close(rel.cast(), false, e));
                res.and(cl)
            } else {
                let irel = call_eb(|e| ScanRelation::Index.open((*in_p).indexoid, e))?;
                let res = (|| -> Result<(), SiftError> {
                    let mut meta = CF2ScanRelMeta::default();
                    call_eb(|e| sift_pg_scan_rel_meta(irel.cast(), false, &mut meta, e))?;
                    let heap = call_eb(|e| ScanRelation::Table.open(meta.indrelid, e))?;
                    let r = call_eb(|e| {
                        src_index_par_plan(irel.cast(), heap.cast(), out.cast(), estate, &mut *e);
                    });
                    let cl = call_eb(|e| ScanRelation::Table.close(heap.cast(), false, e));
                    r.and(cl)
                })();
                let cl = call_eb(|e| ScanRelation::Index.close(irel.cast(), false, e));
                res.and(cl)
            }
        })
    }
}
