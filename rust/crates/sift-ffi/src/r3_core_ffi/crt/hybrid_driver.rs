//! Rust Hybrid Scan driver replacing `src/host_pg/hybrid_driver.c`.

use super::{
    OP_HYB_BATCH_CHECK, OP_HYB_HEAP_CHECK, OP_HYB_HIT_NEXT, OP_HYB_PAGE_NEXT, OP_HYB_SCAN_BRIDGE,
    OP_HYB_SCAN_QUALS, OP_HYB_SINK_CALL, OP_MCXT_ALLOC_ZERO, OP_MCXT_CREATE_ALLOCSET, OP_PALLOC,
    Q_MCXT_DELETE, crt_q, crt_ret_bool, crt_ret_ptr, crt_void, set_invariant, sift_par_host_pfree,
};
use crate::flip6_planner::hybrid_sel_ffi::{
    SiftGranuleSelC as CSiftGranuleSel, sift_granule_sel_compose,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
const SIFT_GSEL_EMPTY: u32 = 0;
const SIFT_GSEL_ALL: u32 = 1;
const SIFT_GSEL_SPARSE_SELECTED: u32 = 2;
const SIFT_GSEL_SPARSE_EXCLUDED: u32 = 3;
const SIFT_GSEL_DENSE_MIXED: u32 = 4;
use crate::flip7_core_root::SIFT_OFFMASK_WORDS;
use crate::flip7_core_root::tidbridge::{
    SIFT_TBR_COMPACT, SIFT_TBR_EXACT_QUALS, SIFT_TBR_EXACT_VIS, SIFT_TBR_HAS_HOT_CHAINS,
    SIFT_TBR_HAS_LOSSY, SIFT_TBR_HAS_ROWLOC, SIFT_TBR_HAS_SCORES, SiftTidBridge, SiftTidProbe,
    SiftTidRowLoc, sift_tidbridge_add_page_mask, sift_tidbridge_add_rowloc,
    sift_tidbridge_add_score, sift_tidbridge_add_tid, sift_tidbridge_bytes, sift_tidbridge_create,
    sift_tidbridge_reset,
};
use crate::flip7_core_root::tidbridge_probe::{
    sift_tidbridge_finalize, sift_tidbridge_probe_tid, sift_tidbridge_probe_vec,
};
use crate::r3_core_ffi::{pg_rs_call, st_try};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

// =========================================================================
// Hybrid Scan Driver (replaces `src/host_pg/hybrid_driver.c` 100% in Rust)
// =========================================================================

const SIFT_HYB_COL_TO_BM25: c_int = 1;
const SIFT_HYB_BM25_TO_COL: c_int = 2;
const SIFT_HYB_HOST_TABLE: c_int = 1;
const SIFT_TIDB_POINT_MAX: u64 = 256;
const HYB_B_BYTES_PER_HIT: usize = 192;

#[inline]
fn hyb_b_first_hits(k: i64) -> u64 {
    (4u64.saturating_mul(k as u64)).max(256)
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CSiftHybridStats {
    pub dir: c_int,
    pub host: c_int,
    pub chunks: u64,
    pub bridge_tids: u64,
    pub pages_exact: u64,
    pub pages_lossy: u64,
    pub granules_seen: u64,
    pub granules_skipped: u64,
    pub granules_empty: u64,
    pub granules_all: u64,
    pub granules_sparse_sel: u64,
    pub granules_sparse_excl: u64,
    pub granules_dense: u64,
    pub rows_probed: u64,
    pub rows_emitted: u64,
    pub bridge_rejects: u64,
    pub lossy_rechecks: u64,
    pub zero_heap_rows: u64,
    pub heap_verifies: u64,
    pub peak_bytes: usize,
    pub point: bool,
    pub empty: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftHybridBatch {
    pub tid: *const u64,
    pub live: *const u64,
    pub score: *const f32,
    pub maybe: *const u64,
    pub n: c_int,
    pub part_slot: u16,
    pub local_g: u32,
    pub exact_vis: bool,
    pub vm_trusted: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub vm_arg: *mut c_void,
    pub cols: *const c_void,
    pub sel: *const CSiftGranuleSel,
}

pub type SiftHybridSink = unsafe extern "C" fn(*mut c_void, *const CSiftHybridBatch);
pub type SiftHybridHeapCheck = unsafe extern "C" fn(*mut c_void, u64, bool) -> bool;
pub type SiftHybridBatchCheck =
    unsafe extern "C" fn(*mut c_void, *const CSiftHybridBatch, *mut u64);
pub type SiftHybridHitFn = unsafe extern "C" fn(*mut c_void, *mut u64, *mut f32) -> bool;
pub type SiftHybridPageFn = unsafe extern "C" fn(*mut c_void, *mut u32, *mut u64) -> bool;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftHybridStore {
    pub host: c_int,
    pub hot_chains: bool,
    pub exact_quals: bool,
    pub arg: *mut c_void,
    pub scan_quals: Option<unsafe extern "C" fn(*mut c_void, SiftHybridSink, *mut c_void)>,
    pub scan_bridge: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const SiftTidBridge,
            SiftHybridSink,
            *mut c_void,
            *mut CSiftHybridStats,
        ),
    >,
}

#[repr(C)]
pub struct CSiftHybridRun {
    pub dir: c_int,
    pub store: *const CSiftHybridStore,
    pub mcxt: *mut c_void,
    pub budget: usize,
    pub br: *mut SiftTidBridge,
    pub stats: CSiftHybridStats,
    pub exact_vis: bool,
    pub exact_quals: bool,
    pub zero_heap: bool,
    pub scores: bool,
    pub chunk_hits: u64,
    pub limit: i64,
    pub heap_check: Option<SiftHybridHeapCheck>,
    pub batch_check: Option<SiftHybridBatchCheck>,
    pub check_arg: *mut c_void,
}

unsafe fn hybrid_account(r: &mut CSiftHybridRun) {
    // SAFETY: `r.br` is finalized non-null `SiftTidBridge`.
    let br = unsafe { &*r.br };
    r.stats.chunks += 1;
    r.stats.bridge_tids += br.ntids;
    let bytes = unsafe { sift_tidbridge_bytes(r.br) };
    if bytes > r.stats.peak_bytes {
        r.stats.peak_bytes = bytes;
    }
    if br.nsbs > 0 && !br.sbs.is_null() {
        let sbs = unsafe { core::slice::from_raw_parts(br.sbs, br.nsbs as usize) };
        for sb in sbs {
            for w in 0..sb.page_mask.len() {
                let lossy = u64::from(sb.lossy_mask[w].count_ones());
                let total = u64::from(sb.page_mask[w].count_ones());
                r.stats.pages_lossy += lossy;
                r.stats.pages_exact += total - lossy;
            }
        }
    }
}

struct BuildArg {
    run: *mut CSiftHybridRun,
    rowloc: bool,
}

unsafe extern "C" fn hybrid_build_sink(arg: *mut c_void, b_ptr: *const CSiftHybridBatch) {
    // SAFETY: `arg` points to stack `BuildArg`, `b_ptr` is valid batch.
    let ba = unsafe { &*arg.cast::<BuildArg>() };
    let r = unsafe { &mut *ba.run };
    let b = unsafe { &*b_ptr };
    let n = b.n.max(0) as usize;
    r.exact_vis &= b.exact_vis;
    if !b.maybe.is_null() {
        let nw = n.div_ceil(64);
        for w in 0..nw {
            // SAFETY: `b.maybe` has `nw` words.
            r.exact_quals &= unsafe { *b.maybe.add(w) } == 0;
        }
    }
    for i in 0..n {
        if !b.live.is_null() {
            // SAFETY: `b.live` has at least `n` bits.
            let word = unsafe { *b.live.add(i / 64) };
            if ((word >> (i % 64)) & 1) == 0 {
                continue;
            }
        }
        // SAFETY: `b.tid` has `n` entries.
        let tid = unsafe { *b.tid.add(i) };
        if ba.rowloc {
            unsafe {
                sift_tidbridge_add_rowloc(
                    r.br,
                    tid,
                    SiftTidRowLoc {
                        local_g: b.local_g,
                        part_slot: b.part_slot,
                        row_ord: i as u16,
                    },
                );
            }
        } else {
            unsafe { sift_tidbridge_add_tid(r.br, tid) };
        }
    }
}

struct EmitArg {
    run: *mut CSiftHybridRun,
    sink: SiftHybridSink,
    sink_arg: *mut c_void,
}

fn account_granule_sel(stats: &mut CSiftHybridStats, sel: &CSiftGranuleSel) {
    match sel.kind {
        SIFT_GSEL_EMPTY => stats.granules_empty += 1,
        SIFT_GSEL_ALL => stats.granules_all += 1,
        SIFT_GSEL_SPARSE_SELECTED => stats.granules_sparse_sel += 1,
        SIFT_GSEL_SPARSE_EXCLUDED => stats.granules_sparse_excl += 1,
        SIFT_GSEL_DENSE_MIXED => stats.granules_dense += 1,
        _ => {}
    }
}

unsafe extern "C" fn hybrid_emit_sink(arg: *mut c_void, b_ptr: *const CSiftHybridBatch) {
    // SAFETY: runs inside `pg_rs_call` so any PG error in `batch_check`/`heap_check`/`sink` unwinds cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let ea = &*arg.cast::<EmitArg>();
            let r = &mut *ea.run;
            let b = &*b_ptr;
            let n = b.n.max(0) as usize;
            let nw = n.div_ceil(64).max(1);
            let mut live_p: *mut c_void = ptr::null_mut();
            let mut score_p: *mut c_void = ptr::null_mut();
            st_try!(crt_ret_ptr(
                OP_PALLOC,
                &[],
                &[(nw * 8) as u64],
                &[],
                &mut live_p,
                eb
            ));
            let st_sc = crt_ret_ptr(
                OP_PALLOC,
                &[],
                &[(n.max(1) * 4) as u64],
                &[],
                &mut score_p,
                eb,
            );
            if st_sc != SiftStatus::Ok {
                sift_par_host_pfree(live_p);
                return st_sc;
            }
            let live = live_p.cast::<u64>();
            let score = score_p.cast::<f32>();

            let st = (|| -> SiftStatus {
                r.stats.rows_probed += n as u64;
                let kept = if !b.score.is_null() {
                    ptr::copy_nonoverlapping(b.live, live, nw);
                    ptr::copy_nonoverlapping(b.score, score, n.max(1));
                    1
                } else {
                    sift_tidbridge_probe_vec(r.br, b.tid, b.live, b.n, live, score)
                };
                if kept > 0 {
                    if !b.exact_vis {
                        if let Some(bc) = r.batch_check {
                            st_try!(crt_void(
                                OP_HYB_BATCH_CHECK,
                                &[
                                    bc as *mut c_void,
                                    r.check_arg,
                                    b_ptr.cast_mut().cast(),
                                    live_p
                                ],
                                &[],
                                &[],
                                eb,
                            ));
                        } else if let Some(hc) = r.heap_check {
                            for i in 0..n {
                                let w = *live.add(i / 64);
                                if ((w >> (i % 64)) & 1) != 0 {
                                    let mut vis = false;
                                    st_try!(crt_ret_bool(
                                        OP_HYB_HEAP_CHECK,
                                        &[hc as *mut c_void, r.check_arg],
                                        &[*b.tid.add(i), 0],
                                        &[],
                                        &mut vis,
                                        eb,
                                    ));
                                    if !vis {
                                        *live.add(i / 64) &= !(1u64 << (i % 64));
                                    }
                                }
                            }
                        }
                    }
                    let mut gsel = CSiftGranuleSel {
                        kind: SIFT_GSEL_EMPTY,
                        nrows: 0,
                        nselected: 0,
                        nexcluded: 0,
                        snapshot_exact: false,
                        scope_covered: false,
                        pred_covered: false,
                        text_covered: false,
                        derived_covered: false,
                        offsets: [0; 64],
                    };
                    sift_granule_sel_compose(
                        &mut gsel,
                        n as u32,
                        live,
                        b.maybe,
                        ptr::null(),
                        ptr::null(),
                        b.exact_vis,
                        false,
                        ptr::null_mut(),
                    );
                    account_granule_sel(&mut r.stats, &gsel);
                    if gsel.kind != SIFT_GSEL_EMPTY {
                        let mut out = *b;
                        out.live = live;
                        out.score = if r.scores { score } else { ptr::null() };
                        out.sel = &gsel;
                        r.stats.rows_emitted += u64::from(gsel.nselected);
                        st_try!(crt_void(
                            OP_HYB_SINK_CALL,
                            &[
                                ea.sink as *mut c_void,
                                ea.sink_arg,
                                (&raw const out).cast_mut().cast()
                            ],
                            &[],
                            &[],
                            eb,
                        ));
                    }
                } else {
                    r.stats.granules_empty += 1;
                }
                SiftStatus::Ok
            })();

            sift_par_host_pfree(live_p);
            sift_par_host_pfree(score_p);
            st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_begin(
    parent: *mut c_void,
    dir: c_int,
    store: *const CSiftHybridStore,
    budget_bytes: usize,
    heap_check: Option<SiftHybridHeapCheck>,
    check_arg: *mut c_void,
) -> *mut CSiftHybridRun {
    // SAFETY: creates hybrid MemoryContext, validates invariants, initializes `CSiftHybridRun`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            let mut cx: *mut c_void = ptr::null_mut();
            st_try!(crt_ret_ptr(
                OP_MCXT_CREATE_ALLOCSET,
                &[parent, c"sift hybrid".as_ptr().cast_mut().cast()],
                &[],
                &[],
                &mut cx,
                eb,
            ));
            let mut r_raw: *mut c_void = ptr::null_mut();
            st_try!(crt_ret_ptr(
                OP_MCXT_ALLOC_ZERO,
                &[cx],
                &[core::mem::size_of::<CSiftHybridRun>() as u64],
                &[],
                &mut r_raw,
                eb,
            ));
            if dir != SIFT_HYB_COL_TO_BM25 && dir != SIFT_HYB_BM25_TO_COL {
                return set_invariant(eb, "sift: a hybrid run has a direction");
            }
            let st_ref = &*store;
            if st_ref.host != SIFT_HYB_HOST_TABLE && heap_check.is_none() {
                return set_invariant(eb, "sift: a store on a heap needs the heap's check");
            }
            let r = &mut *r_raw.cast::<CSiftHybridRun>();
            r.dir = dir;
            r.store = store;
            r.mcxt = cx;
            r.budget = budget_bytes;
            r.heap_check = heap_check;
            r.check_arg = check_arg;
            r.stats = CSiftHybridStats {
                dir,
                host: st_ref.host,
                ..CSiftHybridStats::default()
            };
            *out = r_raw.cast();
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_end(run: *mut CSiftHybridRun) {
    // SAFETY: deletes hybrid run MemoryContext.
    unsafe { crt_q(Q_MCXT_DELETE, (*run).mcxt, ptr::null(), 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_set_limit(run: *mut CSiftHybridRun, limit: i64) {
    // SAFETY: `run` is valid.
    unsafe { (*run).limit = limit };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_set_batch_check(
    run: *mut CSiftHybridRun,
    check: Option<SiftHybridBatchCheck>,
) {
    // SAFETY: `run` is valid.
    unsafe { (*run).batch_check = check };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_a_bridge(
    run: *mut CSiftHybridRun,
    want_rowloc: bool,
    plan_recheck: bool,
) -> *const SiftTidBridge {
    // SAFETY: drives direction A bridge construction via `SIFT_HOST_TRY` store scan.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            let r = &mut *run;
            if r.dir != SIFT_HYB_COL_TO_BM25 || !r.br.is_null() {
                return set_invariant(eb, "sift: direction A builds its bridge once");
            }
            let st_ref = &*r.store;
            let flags = (if st_ref.hot_chains {
                SIFT_TBR_HAS_HOT_CHAINS
            } else {
                0
            }) | (if want_rowloc { SIFT_TBR_HAS_ROWLOC } else { 0 });
            r.br = sift_tidbridge_create(r.mcxt.cast(), r.budget, flags);
            r.exact_vis = true;
            r.exact_quals = st_ref.exact_quals;
            let mut ba = BuildArg {
                run,
                rowloc: want_rowloc,
            };
            if let Some(scan_fn) = st_ref.scan_quals {
                st_try!(crt_void(
                    OP_HYB_SCAN_QUALS,
                    &[
                        scan_fn as *mut c_void,
                        st_ref.arg,
                        hybrid_build_sink as *mut c_void,
                        (&raw mut ba).cast(),
                    ],
                    &[],
                    &[],
                    eb,
                ));
            }
            sift_tidbridge_finalize(r.br);
            let br = &mut *r.br;
            br.flags |= (if r.exact_quals {
                SIFT_TBR_EXACT_QUALS
            } else {
                0
            }) | (if r.exact_vis { SIFT_TBR_EXACT_VIS } else { 0 });
            let both_exact = SIFT_TBR_EXACT_QUALS | SIFT_TBR_EXACT_VIS;
            let bad_flags = SIFT_TBR_HAS_LOSSY | SIFT_TBR_HAS_HOT_CHAINS;
            r.zero_heap = !plan_recheck
                && (br.flags & both_exact) == both_exact
                && (br.flags & bad_flags) == 0;
            r.stats.point = (br.flags & SIFT_TBR_HAS_LOSSY) == 0 && br.ntids <= SIFT_TIDB_POINT_MAX;
            r.stats.empty = br.nsbs == 0;
            hybrid_account(r);
            *out = r.br;
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_a_accept(run: *mut CSiftHybridRun, key: u64) -> bool {
    // SAFETY: probes TID bridge and runs `heap_check` under `SIFT_HOST_TRY` if required.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let r = &mut *run;
            let p = sift_tidbridge_probe_tid(r.br, key, ptr::null_mut());
            if p == SiftTidProbe::No {
                r.stats.bridge_rejects += 1;
                *out = false;
                return SiftStatus::Ok;
            }
            if p == SiftTidProbe::Lossy {
                r.stats.lossy_rechecks += 1;
            } else if r.zero_heap {
                r.stats.zero_heap_rows += 1;
                *out = true;
                return SiftStatus::Ok;
            }
            r.stats.heap_verifies += 1;
            let need_quals =
                p == SiftTidProbe::Lossy || ((*r.br).flags & SIFT_TBR_EXACT_QUALS) == 0;
            if let Some(hc) = r.heap_check {
                return crt_ret_bool(
                    OP_HYB_HEAP_CHECK,
                    &[hc as *mut c_void, r.check_arg],
                    &[key, u64::from(need_quals)],
                    &[],
                    out,
                    eb,
                );
            }
            *out = false;
            SiftStatus::Ok
        })
    }
}

unsafe fn finish_tidbridge_chunk(
    r: &mut CSiftHybridRun,
    count: u64,
    chunk: &str,
    unit: &str,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if count == 0 {
        return Ok(false);
    }
    // SAFETY: finalizes bridge and checks no-lossy invariant.
    unsafe { sift_tidbridge_finalize(r.br) };
    if (unsafe { (*r.br).flags } & SIFT_TBR_HAS_LOSSY) != 0 {
        let msg = format!("sift: a {chunk} of {count} {unit} fits its byte budget");
        return Err(unsafe { set_invariant(eb, &msg) });
    }
    unsafe { hybrid_account(r) };
    Ok(true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_b_chunk(
    run: *mut CSiftHybridRun,
    next: SiftHybridHitFn,
    arg: *mut c_void,
    with_scores: bool,
) -> bool {
    // SAFETY: reads next chunk of BM25 hits into TID bridge.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let r = &mut *run;
            if r.dir != SIFT_HYB_BM25_TO_COL {
                return set_invariant(eb, "sift: direction B takes chunks of hits");
            }
            let by_bytes = !with_scores && r.limit <= 0;
            if r.br.is_null() {
                r.scores = with_scores;
                r.chunk_hits = (r.budget / HYB_B_BYTES_PER_HIT).max(1) as u64;
                if r.limit > 0 {
                    r.chunk_hits = r.chunk_hits.min(hyb_b_first_hits(r.limit));
                }
                r.br = sift_tidbridge_create(
                    r.mcxt.cast(),
                    if by_bytes { usize::MAX } else { r.budget },
                    if with_scores { SIFT_TBR_HAS_SCORES } else { 0 },
                );
            } else {
                sift_tidbridge_reset(r.br);
                if r.limit > 0 && r.stats.rows_emitted < r.limit as u64 {
                    let cap = (r.budget / HYB_B_BYTES_PER_HIT).max(1) as u64;
                    r.chunk_hits = r.chunk_hits.saturating_mul(4).min(cap);
                }
            }
            let mut n = 0u64;
            loop {
                let keep_going = if by_bytes {
                    n == 0
                        || sift_tidbridge_bytes(r.br).saturating_add(HYB_B_BYTES_PER_HIT)
                            <= r.budget
                } else {
                    n < r.chunk_hits
                };
                if !keep_going {
                    break;
                }
                let mut key = 0u64;
                let mut score = 0.0f32;
                let mut got = false;
                st_try!(crt_ret_bool(
                    OP_HYB_HIT_NEXT,
                    &[
                        next as *mut c_void,
                        arg,
                        (&raw mut key).cast(),
                        (&raw mut score).cast()
                    ],
                    &[],
                    &[],
                    &mut got,
                    eb,
                ));
                if !got {
                    break;
                }
                if r.scores {
                    sift_tidbridge_add_score(r.br, key, score);
                } else {
                    sift_tidbridge_add_tid(r.br, key);
                }
                n += 1;
            }
            match finish_tidbridge_chunk(r, n, "chunk", "hits", eb) {
                Ok(ok) => {
                    *out = ok;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_b_chunk_pages(
    run: *mut CSiftHybridRun,
    next: SiftHybridPageFn,
    arg: *mut c_void,
) -> bool {
    // SAFETY: reads next chunk of unscored page masks into compact TID bridge.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let r = &mut *run;
            if r.dir != SIFT_HYB_BM25_TO_COL {
                return set_invariant(eb, "sift: direction B takes chunks of hits");
            }
            if r.br.is_null() {
                r.scores = false;
                r.br = sift_tidbridge_create(r.mcxt.cast(), usize::MAX, SIFT_TBR_COMPACT);
            } else {
                sift_tidbridge_reset(r.br);
            }
            let mut pages = 0u64;
            let mut blk = 0u32;
            let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
            loop {
                if pages != 0 && sift_tidbridge_bytes(r.br) >= r.budget {
                    break;
                }
                let mut got = false;
                st_try!(crt_ret_bool(
                    OP_HYB_PAGE_NEXT,
                    &[
                        next as *mut c_void,
                        arg,
                        (&raw mut blk).cast(),
                        offmask.as_mut_ptr().cast()
                    ],
                    &[],
                    &[],
                    &mut got,
                    eb,
                ));
                if !got {
                    break;
                }
                sift_tidbridge_add_page_mask(r.br, blk, offmask.as_ptr());
                pages += 1;
            }
            match finish_tidbridge_chunk(r, pages, "compact chunk", "pages", eb) {
                Ok(ok) => {
                    *out = ok;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_b_emit(
    run: *mut CSiftHybridRun,
    sink: SiftHybridSink,
    sink_arg: *mut c_void,
) {
    // SAFETY: invokes `store->scan_bridge` passing `hybrid_emit_sink`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let r = &mut *run;
            let st_ref = &*r.store;
            let mut ea = EmitArg {
                run,
                sink,
                sink_arg,
            };
            if let Some(scan_fn) = st_ref.scan_bridge {
                return crt_void(
                    OP_HYB_SCAN_BRIDGE,
                    &[
                        scan_fn as *mut c_void,
                        st_ref.arg,
                        r.br.cast(),
                        hybrid_emit_sink as *mut c_void,
                        (&raw mut ea).cast(),
                        (&raw mut r.stats).cast(),
                    ],
                    &[],
                    &[],
                    eb,
                );
            }
            SiftStatus::Ok
        });
    }
}
