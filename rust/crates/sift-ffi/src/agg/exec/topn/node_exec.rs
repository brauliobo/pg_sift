//! Top-N CustomScan executor (`sift_rs_pwt_topn_*`, `sift_agg_topn_explain_fetches`)
//! (replaces Part 1 of `src/host_pg/agg_exec_topn_node.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::guard::run_ffi;
use crate::r3_core_ffi::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::r3_core_ffi::explain_json::{sift_explain_begin, sift_explain_end, sift_explain_int};

use crate::agg::exec::abi::{
    par::SIFT_TOURN_MAX_KEYS,
    win_topn::{CSiftAggGpu, CSiftAggSkipStats, CSiftAggTopNSource},
};
use crate::agg::exec::topn::batch::sift_topn_win_batch_next;
use crate::agg::exec::topn::plan::{
    sift_agg_topn_bound, sift_agg_topn_explain, sift_agg_topn_spec_unpack,
};
use crate::{
    agg::exec::{
        abi::pg_leaves::{
            ExecInitExpr, ExplainPropertyText, c_try, fast, list_len, list_nth_ptr, node_fields,
            p_u64, pg_op, pwt_pg_entry, u64_p,
        },
        gpu::query_api::sift_agg_gpu_explain,
        topn::tourn::sift_tourn_stats,
    },
    agg_core::plan::bsort_cursor::sift_bsort_rescan,
    agg_plan_pl_rest_ffi::path_build::{sift_agg_explain_count, sift_agg_explain_index},
    sys::crt::host::{misc_host::sift_explain_resource, prog_sql_emit::sift_progress_explain},
};

use crate::agg::exec::topn::node::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_topn_begin(
    node: *mut c_void,
    _estate: *mut c_void,
    _eflags: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            #[cfg(feature = "testing")]
            c_try(|| crate::agg::exec::abi::pg_leaves::sift_agg_test_wait())?;
            let mut csf = [0u64; 9];
            fast(18, p_u64(node), p_u64(csf.as_mut_ptr()), 0);
            let priv_: *mut c_void = u64_p(csf[0]);
            let tlist = list_nth_ptr(priv_, 1);
            let spec = c_try(|| sift_agg_topn_spec_unpack(list_nth_ptr(priv_, 0)))?;
            let quals = list_nth_ptr(priv_, 2);
            let ps: *mut c_void = u64_p(fast(15, 4, p_u64(node), 0));
            let offset = if (*spec).skips_offset {
                c_try(|| ExecInitExpr((*spec).offset, ps))?
            } else {
                ptr::null_mut()
            };
            let nattrs = list_len(tlist) as usize;
            let mut attnos = Vec::with_capacity(nattrs);
            for i in 0..nattrs {
                let te = list_nth_ptr(tlist, i as i32);
                let expr: *mut c_void = u64_p(node_fields(8, te)?[0]);
                attnos.push(node_fields(0, expr)?[1] as i64 as i16);
            }
            let st = Box::new(TopNState {
                node,
                spec,
                attnos,
                quals,
                cx: ptr::null_mut(),
                src: core::mem::zeroed(),
                tourn: ptr::null_mut(),
                win_batch: core::mem::zeroed(),
                resources: ptr::null_mut(),
                sort_src: ptr::null_mut(),
                sort_in: ptr::null_mut(),
                payload: Vec::new(),
                npayload: 0,
                payload_pos: Vec::new(),
                payload_values: Vec::new(),
                payload_nulls: Vec::new(),
                skip: 0,
                offset,
                gpu: CSiftAggGpu {
                    run: ptr::null_mut(),
                    skip: ptr::null_mut(),
                    nskip: 0,
                    cpu_rows: ptr::null(),
                },
                ran: false,
                sort: ptr::null_mut(),
                sorted: ptr::null_mut(),
                ties_at: -1,
                given: 0,
                last: ptr::null_mut(),
                row: ptr::null_mut(),
                row_att: Vec::new(),
                key_from: [0; SIFT_TOURN_MAX_KEYS],
                key_state: [ptr::null_mut(); SIFT_TOURN_MAX_KEYS],
                keycx: ptr::null_mut(),
                keycol: Vec::new(),
                eq: [[0; FMGR_INFO_SIZE]; SIFT_TOURN_MAX_KEYS],
            });
            fast(16, p_u64(node), 1, p_u64(Box::into_raw(st)));
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_topn_next(
    ss: *mut c_void,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let st = &mut *u64_p::<TopNState>(fast(16, p_u64(ss), 0, 0));
            let mut csf = [0u64; 9];
            fast(18, p_u64(ss), p_u64(csf.as_mut_ptr()), 0);
            let slot: *mut c_void = u64_p(csf[1]);
            let estate: *mut c_void = u64_p(csf[2]);
            if !st.ran {
                let mut ectx = [0u64; 25];
                sift_errctx_push(ectx.as_mut_ptr().cast(), (*st.spec).indexoid);
                let run_res = topn_run(st, estate);
                sift_errctx_pop(ectx.as_mut_ptr().cast());
                run_res?;
            }
            fast(6, p_u64(slot), 0, 0);
            if !st.sort.is_null() {
                *slot_out = topn_sorted_next(st, slot)?;
                return Ok(());
            }
            let got = c_try(|| {
                sift_topn_win_batch_next(
                    &raw mut st.win_batch,
                    st.tourn,
                    &raw const st.src,
                    st.attnos.as_ptr(),
                    st.attnos.len() as i32,
                    (*st.spec).indexoid,
                    slot,
                )
            })?;
            *slot_out = if got { slot } else { ptr::null_mut() };
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_topn_end(
    node: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let p: *mut TopNState = u64_p(fast(16, p_u64(node), 0, 0));
            if p.is_null() {
                return Ok(());
            }
            fast(16, p_u64(node), 1, 0);
            let mut st = Box::from_raw(p);
            topn_release(&mut st)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_topn_rescan(
    node: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let st = &mut *u64_p::<TopNState>(fast(16, p_u64(node), 0, 0));
            let mut csf = [0u64; 9];
            fast(18, p_u64(node), p_u64(csf.as_mut_ptr()), 0);
            if csf[4] != 0 {
                topn_release(st)?;
            }
            if !st.sort.is_null() {
                let srt = st.sort;
                c_try(|| sift_bsort_rescan(srt.cast()))?;
            }
            if st.ran {
                topn_rewind(st)?;
            }
            let _ = pg_op(11, &[p_u64(node)])?;
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topn_explain_fetches(es: *mut c_void, n: u64) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mut ln = [0u64; 16];
            sift_explain_begin(ln.as_mut_ptr().cast(), es, c"Ordered Read".as_ptr());
            sift_explain_int(
                ln.as_mut_ptr().cast(),
                c"Heap Fetches".as_ptr(),
                ptr::null(),
                c"heap fetches".as_ptr(),
                n as i64,
                SIFT_XI_KEEP as i32,
            );
            sift_explain_end(ln.as_mut_ptr().cast());
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_topn_explain(
    node: *mut c_void,
    _anc: *mut c_void,
    es: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let st = &*u64_p::<TopNState>(fast(16, p_u64(node), 0, 0));
            let spec = &*st.spec;
            let flags = fast(19, p_u64(es), 0, 0);
            let verbose = (flags & 1) != 0;
            let analyze = (flags & 2) != 0;
            let bnd = sift_agg_topn_bound(spec.limit, spec.offset);
            c_try(|| {
                sift_agg_explain_index(es, spec.indexoid, spec.is_table);
                sift_agg_topn_explain(es, spec.desc, bnd, false, spec.with_ties);
                if verbose && !spec.serial_because.is_null() {
                    ExplainPropertyText(c"Parallel Restriction".as_ptr(), spec.serial_because, es);
                }
                sift_agg_gpu_explain(&raw const st.gpu, es);
            })?;
            let expand_phase = fast(5, 18, 0, 0) as i32;
            if !st.resources.is_null() || (!analyze && !spec.is_table) {
                c_try(|| sift_progress_explain(es, expand_phase, st.resources.cast()))?;
            }
            if !st.tourn.is_null() && st.src.global_order {
                c_try(|| {
                    ExplainPropertyText(c"Read Order".as_ptr(), c"Global index order".as_ptr(), es);
                })?;
            }
            if analyze && let Some(fetches_fn) = st.src.fetches {
                let nf = c_try(|| fetches_fn(st.src.src))?;
                sift_agg_topn_explain_fetches(es, nf);
            }
            if !st.tourn.is_null() {
                let ts = &*c_try(|| sift_tourn_stats(st.tourn.cast()))?;
                let none = CSiftAggSkipStats::default();
                let skips = if !st.src.skips.is_null() {
                    &*st.src.skips
                } else {
                    &none
                };
                if verbose && ts.frontier_capacity != 0 {
                    if ts.unsorted_granules != 0 {
                        let ft_res = fast(5, 17, 0, 0) as i32;
                        c_try(|| sift_explain_resource(es, ft_res))?;
                    }
                    let pairs: [(&core::ffi::CStr, i64); 11] = [
                        (c"Frontier Tokens", i64::from(ts.frontier_tokens)),
                        (c"Frontier Capacity", i64::from(ts.frontier_capacity)),
                        (c"Frontier Pushes", ts.frontier_pushes as i64),
                        (c"Frontier Pops", ts.frontier_pops as i64),
                        (c"Frontier Comparisons", ts.frontier_comparisons as i64),
                        (c"Frontier Bytes", ts.frontier_bytes as i64),
                        (c"Source Metadata Bytes", ts.source_bytes as i64),
                        (c"Source Live Bytes", ts.source_live as i64),
                        (c"Tie Buffer Bytes", ts.tie_bytes as i64),
                        (c"Unsorted Granules", ts.unsorted_granules as i64),
                        (c"Key Rows", ts.key_rows as i64),
                    ];
                    for (lbl, val) in pairs {
                        c_try(|| sift_agg_explain_count(es, lbl.as_ptr(), val))?;
                    }
                    if ts.simd_pruned_rows > 0 {
                        c_try(|| {
                            sift_agg_explain_count(
                                es,
                                c"Top-N SIMD Pruned Rows".as_ptr(),
                                ts.simd_pruned_rows as i64,
                            );
                        })?;
                    }
                    if ts.secondary_rows_decoded > 0 {
                        c_try(|| {
                            sift_agg_explain_count(
                                es,
                                c"Secondary Key Rows Decoded".as_ptr(),
                                ts.secondary_rows_decoded as i64,
                            );
                        })?;
                    }
                }
                c_try(|| {
                    sift_agg_explain_count(es, c"Top-N Candidate Rows".as_ptr(), spec.rows as i64);
                    sift_agg_explain_count(
                        es,
                        c"Partitions Skipped".as_ptr(),
                        (ts.partitions_pruned + skips.partitions) as i64,
                    );
                    sift_agg_explain_count(
                        es,
                        c"Storage Parts Skipped".as_ptr(),
                        (ts.parts_pruned + skips.parts) as i64,
                    );
                    sift_agg_explain_count(
                        es,
                        c"Granules Scanned".as_ptr(),
                        ts.granules_scanned as i64,
                    );
                    sift_agg_explain_count(
                        es,
                        c"Granules Pruned".as_ptr(),
                        (ts.granules_pruned + skips.granules) as i64,
                    );
                })?;
            }
            let _ = size_of::<CSiftAggTopNSource>();
            Ok(())
        })
    }
}
