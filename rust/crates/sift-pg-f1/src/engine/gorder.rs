//! Format 1 global-order cursor, Top-N tie-group walk & order execution
//! (replaces `gorder_cursor.c` + `gorder_walk.c` state machines from `src/col/f1_engine/`).

use crate::common::host_out;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::amscan::ord_merge::{
    sift_ordm_group, sift_ordm_short, sift_ordm_src, sift_ordm_str, sift_rs_ordm_next,
    sift_rs_ordm_open_from, sift_rs_ordm_state, sift_rs_ordm_values,
};
use crate::amscan::ord_merge_cut_group::{
    sift_ordm_pending, sift_ordm_pending_done, sift_rs_ordm_pend_str, sift_rs_ordm_skip,
};
use crate::amscan::{SiftOrdBoundC, SiftOrdMergeC};
use crate::engine::sift_rs_eng_walk_budget_calc;
use crate::scan::SiftColZoneTestC;
use crate::scan::prune::sift_rs_col_zone_rows;
use crate::table::host_helpers::host_alloc;

use crate::consts::SIFT_GORD_EXACT;
const GORD_SKIP_MIN: u64 = 2048;
const GORD_VALUES_MIN: usize = 64;
use sift_pg_agg_exec::consts::SIFT_AGG_MAX_KEYS;

/// Input specification for `sift_rs_f1_gwalk_run`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct GWalkRunSpec {
    pub cx: *mut HostMemCtx,
    pub colsource: *mut crate::abi::src::SiftColSourceC,
    pub leaf: c_int,
    pub rows: u32,
    pub skip: u64,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub is_text: bool,
    pub collid: u32,
    pub nkeys: c_int,
    pub budget: u64,
    pub bound: *const SiftOrdBoundC,
    pub has_clauses: bool,
    pub ukeys: bool,
    pub nucol: c_int,
    pub ucol_leaf: *const c_int,
    pub zone: *const SiftColZoneTestC,
    pub nzone: c_int,
    pub relpages: f64,
    pub vis: f64,
    pub corr: f64,
}

/// Output winners written into PG `cx` memory by `sift_rs_f1_gwalk_run`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct GWalkWinnersOut {
    pub n: u32,
    pub room: u32,
    pub skipped: u64,
    pub val: *mut usize,
    pub nul: *mut bool,
    pub tid: *mut u64,
    pub examined: u64,
    pub fetched: u64,
}

/// Thin PG host callbacks for tuple fetch, `ExecQual`, `datumCopy`, and virtual-slot filling.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct GWalkHostCbs {
    pub prepare_quals: unsafe extern "C" fn(
        host: *mut c_void,
        grouped: c_int,
        has_quals_out: *mut bool,
        uquals_out: *mut bool,
        nucol_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub fetch_confirm: unsafe extern "C" fn(
        host: *mut c_void,
        tid: *const CItemPointerData,
        isnull: bool,
        key: i64,
        check: bool,
        str_p: *const c_char,
        slen: u32,
        fetched_out: *mut bool,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub fetch_exact_slot: unsafe extern "C" fn(
        host: *mut c_void,
        tid: *const CItemPointerData,
        fetched_out: *mut bool,
        slot_out: *mut *mut sift_abi::HostSlot,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub eval_cur_slot_qual: unsafe extern "C" fn(
        host: *mut c_void,
        slot: *mut c_void,
        pass_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub fill_unit_slot: unsafe extern "C" fn(
        host: *mut c_void,
        lead_isnull: bool,
        lead_key: i64,
        lead_str: *const u8,
        lead_slen: u32,
        uv: *const i64,
        ust: *const u8,
        m: u32,
        kk: u32,
        slot_out: *mut *mut sift_abi::HostSlot,
    ),
    pub extract_keys: unsafe extern "C" fn(
        host: *mut c_void,
        slot: *mut c_void,
        val_out: *mut usize,
        nul_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub lead_datum: unsafe extern "C" fn(
        host: *mut c_void,
        isnull: bool,
        key: i64,
        str_p: *const u8,
        slen: u32,
        val_out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
}

#[derive(Clone, Copy)]
struct GRow {
    tid: CItemPointerData,
    key: i64,
    isnull: bool,
    exact: bool,
    src: c_int,
    str_p: *const c_char,
    slen: u32,
}

#[derive(Clone, Copy)]
struct GEnt {
    tid: CItemPointerData,
    src: c_int,
    exact: bool,
    at: usize,
}

struct TieGroup {
    ent: Vec<GEnt>,
    val: Vec<usize>,
    nul: Vec<bool>,
    nheld: usize,
    isnull: bool,
    key: i64,
    str_bytes: Vec<u8>,
}

impl TieGroup {
    fn new() -> Self {
        Self {
            ent: Vec::new(),
            val: Vec::new(),
            nul: Vec::new(),
            nheld: 0,
            isnull: false,
            key: 0,
            str_bytes: Vec::new(),
        }
    }

    fn same_key(&self, ties: bool, is_text: bool, row: &GRow) -> bool {
        if !ties {
            return false;
        }
        if row.isnull != self.isnull || row.isnull {
            return row.isnull == self.isnull;
        }
        if is_text {
            let s = if row.str_p.is_null() {
                &[]
            } else {
                unsafe { core::slice::from_raw_parts(row.str_p.cast::<u8>(), row.slen as usize) }
            };
            s == self.str_bytes.as_slice()
        } else {
            row.key == self.key
        }
    }
}

#[inline]
fn tid_to_key(tid: CItemPointerData) -> u64 {
    let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
    (u64::from(blk) << 16) | u64::from(tid.ip_posid)
}

#[inline]
fn key_to_tid(k: u64) -> CItemPointerData {
    let blk = (k >> 16) as u32;
    CItemPointerData {
        bi_hi: (blk >> 16) as u16,
        bi_lo: blk as u16,
        ip_posid: (k & 0xffff) as u16,
    }
}

struct CursorState {
    m: *mut SiftOrdMergeC,
    budget: u64,
    fetches: u64,
    is_text: bool,
    examined: u64,
    fetched: u64,
    over: bool,
}

impl CursorState {
    fn next(&mut self) -> Result<Option<GRow>, SiftError> {
        let mut key = 0i64;
        let mut isnull = false;
        let mut tid = CItemPointerData {
            bi_hi: 0,
            bi_lo: 0,
            ip_posid: 0,
        };
        let more = host_out(false, |output, err| unsafe {
            sift_rs_ordm_next(self.m, &mut key, &mut isnull, &mut tid, output, err)
        })?;
        if !more {
            return Ok(None);
        }
        self.examined += 1;
        if self.examined > self.budget || self.fetched > self.fetches {
            self.over = true;
            return Ok(None);
        }
        let src = unsafe { sift_ordm_src(self.m) };
        let mut slen = 0u32;
        let str_p = if self.is_text && !isnull {
            unsafe { sift_ordm_str(self.m, &mut slen) }
        } else {
            ptr::null()
        };
        let st: c_int = host_out(0, |output, err| unsafe {
            sift_rs_ordm_state(self.m, &tid, output, err)
        })?;
        Ok(Some(GRow {
            tid,
            key,
            isnull,
            exact: st == SIFT_GORD_EXACT,
            src,
            str_p,
            slen,
        }))
    }

    fn skip(&mut self, host: *mut c_void, cb: &GWalkHostCbs, n: u64) -> Result<u64, SiftError> {
        let lim = n.min(u64::from(u32::MAX)) as u32;
        let exact = host_out(0u32, |exact, eb| unsafe {
            sift_rs_ordm_skip(self.m, lim, exact, eb)
        })?;
        let mut np = 0u32;
        let pend = unsafe { sift_ordm_pending(self.m, &mut np) };
        let mut rows = 0u64;
        for p in unsafe { sift_pg_base::guard::opt_slice(pend, np as usize) } {
            let tid = key_to_tid(p.tid);
            let mut slen = 0u32;
            let mut str_p = ptr::null();
            if self.is_text {
                unsafe { host_result!(sift_rs_ordm_pend_str(self.m, p, &mut slen, &mut str_p)) }?;
            }
            let mut got_fetch = false;
            let ok = host_out(false, |output, eb| unsafe {
                (cb.fetch_confirm)(
                    host,
                    &tid,
                    false,
                    p.key,
                    p.check,
                    str_p,
                    slen,
                    &mut got_fetch,
                    output,
                    eb,
                )
            })?;
            if got_fetch {
                self.fetched += 1;
            }
            if ok {
                rows += 1;
            }
        }
        unsafe { sift_ordm_pending_done(self.m) };
        Ok(u64::from(exact) + rows)
    }
}

/// Rust implementation of `gorder_cursor` + `gorder_walk` core execution loop.
///
/// # Safety
/// All pointers must be valid per C-ABI contract.
pub(crate) unsafe fn sift_rs_f1_gwalk_run(
    spec: *const GWalkRunSpec,
    host: *mut c_void,
    cbs: *const GWalkHostCbs,
    out_w: *mut GWalkWinnersOut,
    out_ok: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (sp, cb) = (&*spec, &*cbs);
        let m: *mut SiftOrdMergeC = host_out(ptr::null_mut(), |output, err| {
            sift_rs_ordm_open_from(
                ptr::null_mut(),
                sp.colsource,
                sp.leaf,
                sp.rows as c_int,
                sp.desc,
                sp.nulls_first,
                sp.collid,
                sp.bound,
                sp.cx,
                output,
                err,
            )
        })?;
        if m.is_null() {
            *out_ok = false;
            return Ok(());
        }
        let grouped = sift_ordm_group(m);
        let mut has_quals = false;
        let mut uquals = false;
        let nucol: c_int = host_out(sp.nucol, |output, eb| {
            (cb.prepare_quals)(host, grouped, &mut has_quals, &mut uquals, output, eb)
        })?;

        let mut cur = CursorState {
            m,
            budget: sp.budget,
            fetches: u64::MAX,
            is_text: sp.is_text,
            examined: 0,
            fetched: 0,
            over: false,
        };

        if sp.has_clauses {
            let mut zrows = 0u64;

            sift_rs_col_zone_rows(
                sp.colsource,
                sp.zone,
                sp.nzone,
                sp.leaf,
                sp.desc,
                u64::from(sp.rows),
                &mut zrows,
            )?;
            let mut fb = 0u64;
            let ok_b = sift_rs_eng_walk_budget_calc(
                zrows as f64,
                sp.relpages,
                sp.vis,
                sp.corr,
                u64::from(sp.rows),
                sp.skip,
                uquals,
                &mut fb,
            );
            if !ok_b {
                (*out_w).examined = cur.examined;
                (*out_w).fetched = cur.fetched;
                *out_ok = false;

                return Ok(());
            }
            cur.fetches = fb;
        }

        let nk = sp.nkeys as usize;
        let mut skipped: u64 = 0;
        let mut win_val: Vec<usize> = Vec::new();
        let mut win_nul: Vec<bool> = Vec::new();
        let mut win_tid: Vec<u64> = Vec::new();
        let mut gr = TieGroup::new();

        if !has_quals && sp.skip >= GORD_SKIP_MIN {
            skipped = cur.skip(host, cb, sp.skip)?;
        }

        let mut close_group =
            |cur: &mut CursorState, gr: &mut TieGroup| -> Result<bool, SiftError> {
                let gn = gr.ent.len();
                let thrown = skipped + (win_tid.len() as u64) + (gn as u64) <= sp.skip;
                let need_row = has_quals || (!thrown && nk > 1);
                let use_units = need_row && gn >= GORD_VALUES_MIN && uquals && (thrown || sp.ukeys);
                let mut lead_val: usize = 0;
                if !gr.isnull {
                    sift_pg_base::host_result!((cb.lead_datum)(
                        host,
                        false,
                        gr.key,
                        gr.str_bytes.as_ptr(),
                        gr.str_bytes.len() as u32,
                        &mut lead_val
                    ))?;
                }
                let mut uv: Vec<i64> = Vec::new();
                let mut ust: Vec<u8> = Vec::new();
                let mut exact_cnt = 0usize;
                if use_units {
                    let mut src_v = Vec::with_capacity(gn);
                    let mut tid_v = Vec::with_capacity(gn);
                    for e in &gr.ent {
                        if e.exact {
                            src_v.push(e.src);
                            tid_v.push(tid_to_key(e.tid));
                        }
                    }
                    exact_cnt = src_v.len();
                    let nc = nucol.max(0) as usize;
                    uv.resize(nc * exact_cnt + 16, 0);
                    ust.resize(nc * exact_cnt + 1, 0);
                    for (c, &leaf_c) in sift_pg_base::guard::opt_slice(sp.ucol_leaf, nc)
                        .iter()
                        .enumerate()
                    {
                        host_result!(sift_rs_ordm_values(
                            cur.m,
                            leaf_c,
                            src_v.as_ptr(),
                            tid_v.as_ptr(),
                            exact_cnt as u32,
                            uv.as_mut_ptr().add(c * exact_cnt),
                            ust.as_mut_ptr().add(c * exact_cnt)
                        ))?;
                    }
                }
                let mut kk = 0usize;
                let mut tmp_val = [0usize; SIFT_AGG_MAX_KEYS];
                let mut tmp_nul = [false; SIFT_AGG_MAX_KEYS];
                let nc = nucol.max(0) as usize;
                for i in 0..gn {
                    let e = gr.ent[i];
                    if !e.exact {
                        if thrown {
                            skipped += 1;
                        } else {
                            let base = e.at * nk;
                            win_val.extend_from_slice(&gr.val[base..base + nk]);
                            win_nul.extend_from_slice(&gr.nul[base..base + nk]);
                            win_tid.push(tid_to_key(e.tid));
                        }
                        continue;
                    }
                    let mut slot = ptr::null_mut();
                    if use_units {
                        let idx_k = kk;
                        kk += 1;
                        let mut all_ok = true;
                        for c in 0..nc {
                            if ust[c * exact_cnt + idx_k] == 0 {
                                all_ok = false;
                                break;
                            }
                        }
                        if all_ok {
                            (cb.fill_unit_slot)(
                                host,
                                gr.isnull,
                                gr.key,
                                gr.str_bytes.as_ptr(),
                                gr.str_bytes.len() as u32,
                                uv.as_ptr(),
                                ust.as_ptr(),
                                exact_cnt as u32,
                                idx_k as u32,
                                &mut slot,
                            );
                        }
                    }
                    if need_row && slot.is_null() {
                        let got_fetch = host_out(false, |output, eb| {
                            (cb.fetch_exact_slot)(host, &e.tid, output, &mut slot, eb)
                        })?;
                        if got_fetch {
                            cur.fetched += 1;
                        }
                    }
                    if need_row && has_quals {
                        let pass = host_out(false, |output, eb| {
                            (cb.eval_cur_slot_qual)(host, slot.cast(), output, eb)
                        })?;
                        if !pass {
                            continue;
                        }
                    }
                    if thrown {
                        skipped += 1;
                        continue;
                    }
                    if !slot.is_null() {
                        sift_pg_base::host_result!((cb.extract_keys)(
                            host,
                            slot.cast(),
                            tmp_val.as_mut_ptr(),
                            tmp_nul.as_mut_ptr()
                        ))?;
                        win_val.extend_from_slice(&tmp_val[..nk]);
                        win_nul.extend_from_slice(&tmp_nul[..nk]);
                    } else {
                        win_val.push(lead_val);
                        win_nul.push(gr.isnull);
                    }
                    win_tid.push(tid_to_key(e.tid));
                }
                gr.ent.clear();
                gr.val.clear();
                gr.nul.clear();
                gr.nheld = 0;
                Ok(skipped + (win_tid.len() as u64) >= u64::from(sp.rows))
            };

        let mut closed = false;
        while !closed {
            let Some(row) = cur.next()? else {
                break;
            };
            if !gr.ent.is_empty() && !gr.same_key(sp.ties, sp.is_text, &row) {
                closed = close_group(&mut cur, &mut gr)?;
            }
            if !closed {
                if gr.ent.is_empty() {
                    gr.isnull = row.isnull;
                    gr.key = row.key;
                    gr.str_bytes.clear();
                    if !row.str_p.is_null() && row.slen > 0 {
                        gr.str_bytes.extend_from_slice(core::slice::from_raw_parts(
                            row.str_p.cast::<u8>(),
                            row.slen as usize,
                        ));
                    }
                }
                if !row.exact {
                    let mut got_fetch = false;
                    let ok = host_out(false, |output, eb| {
                        (cb.fetch_confirm)(
                            host,
                            &row.tid,
                            row.isnull,
                            row.key,
                            true,
                            row.str_p,
                            row.slen,
                            &mut got_fetch,
                            output,
                            eb,
                        )
                    })?;
                    if got_fetch {
                        cur.fetched += 1;
                    }
                    if !ok {
                        continue;
                    }
                    if has_quals {
                        let pass = host_out(false, |output, eb| {
                            (cb.eval_cur_slot_qual)(host, ptr::null_mut(), output, eb)
                        })?;
                        if !pass {
                            continue;
                        }
                    }
                }
                let at = if row.exact {
                    0
                } else {
                    let idx = gr.nheld;
                    gr.nheld += 1;
                    let mut tv = [0usize; SIFT_AGG_MAX_KEYS];
                    let mut tn = [false; SIFT_AGG_MAX_KEYS];

                    sift_pg_base::host_result!((cb.extract_keys)(
                        host,
                        ptr::null_mut(),
                        tv.as_mut_ptr(),
                        tn.as_mut_ptr()
                    ))?;
                    gr.val.extend_from_slice(&tv[..nk]);
                    gr.nul.extend_from_slice(&tn[..nk]);
                    idx
                };
                gr.ent.push(GEnt {
                    tid: row.tid,
                    src: row.src,
                    exact: row.exact,
                    at,
                });
            }
        }
        if !closed && !gr.ent.is_empty() && !cur.over {
            let _ = close_group(&mut cur, &mut gr)?;
        }
        let answered = !cur.over && (closed || !sift_ordm_short(cur.m));
        let nwin = win_tid.len();
        let (val_p, nul_p, tid_p) = if nwin > 0 {
            let vp = host_alloc(sp.cx, nwin * nk * size_of::<usize>(), 8, false).cast::<usize>();
            let np = host_alloc(sp.cx, nwin * nk * size_of::<bool>(), 1, false).cast::<bool>();
            let tp = host_alloc(sp.cx, nwin * size_of::<u64>(), 8, false).cast::<u64>();
            {
                ptr::copy_nonoverlapping(win_val.as_ptr(), vp, nwin * nk);
                ptr::copy_nonoverlapping(win_nul.as_ptr(), np, nwin * nk);
                ptr::copy_nonoverlapping(win_tid.as_ptr(), tp, nwin);
            }
            (vp, np, tp)
        } else {
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };

        *out_w = GWalkWinnersOut {
            n: nwin as u32,
            room: nwin as u32,
            skipped,
            val: val_p,
            nul: nul_p,
            tid: tid_p,
            examined: cur.examined,
            fetched: cur.fetched,
        };
        *out_ok = answered;

        Ok(())
    }
}
