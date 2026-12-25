//! Format 1 global-order cursor, Top-N tie-group walk & order execution
//! (replaces `gorder_cursor.c` + `gorder_walk.c` state machines from `src/col/f1_engine/`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::host_helpers::host_alloc;
use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_f1_bm_ffi::f1_engine::sift_rs_eng_walk_budget_calc;
use crate::r3_f1_ws_ffi::amscan::SiftOrdBoundC;
use crate::r3_f1_ws_ffi::amscan::SiftOrdMergeC;
use crate::r3_f1_ws_ffi::amscan::ord_merge::{
    sift_ordm_group, sift_ordm_short, sift_ordm_src, sift_ordm_str, sift_rs_ordm_next,
    sift_rs_ordm_open_from, sift_rs_ordm_state, sift_rs_ordm_values,
};
use crate::r3_f1_ws_ffi::amscan::ord_merge_cut_group::{
    sift_ordm_pending, sift_ordm_pending_done, sift_rs_ordm_pend_str, sift_rs_ordm_skip,
};
use crate::r3_f1_ws_ffi::scan::SiftColZoneTestC;
use crate::r3_f1_ws_ffi::scan::prune::sift_rs_col_zone_rows;

const SIFT_GORD_EXACT: c_int = 1;
const GORD_SKIP_MIN: u64 = 2048;
const GORD_VALUES_MIN: usize = 64;
const SIFT_AGG_MAX_KEYS: usize = 32;

/// Input specification for `sift_rs_f1_gwalk_run`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct GWalkRunSpec {
    pub cx: *mut HostMemCtx,
    pub colsource: *mut c_void,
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
#[derive(Copy, Clone, Debug)]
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
        slot_out: *mut *mut c_void,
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
        slot_out: *mut *mut c_void,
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
        let mut more = false;
        host_try(|eb| unsafe {
            sift_rs_ordm_next(self.m, &mut key, &mut isnull, &mut tid, &mut more, eb)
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
        let mut st: c_int = 0;
        host_try(|eb| unsafe { sift_rs_ordm_state(self.m, &tid, &mut st, eb) })?;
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
        let mut exact = 0u32;
        let lim = n.min(u64::from(u32::MAX)) as u32;
        host_try(|eb| unsafe { sift_rs_ordm_skip(self.m, lim, &mut exact, eb) })?;
        let mut np = 0u32;
        let pend = unsafe { sift_ordm_pending(self.m, &mut np) };
        let mut rows = 0u64;
        for i in 0..(np as usize) {
            let p = unsafe { &*pend.add(i) };
            let tid = key_to_tid(p.tid);
            let mut slen = 0u32;
            let mut str_p = ptr::null();
            if self.is_text {
                host_try(|eb| unsafe {
                    sift_rs_ordm_pend_str(self.m, p, &mut slen, &mut str_p, eb)
                })?;
            }
            let mut got_fetch = false;
            let mut ok = false;
            host_try(|eb| unsafe {
                (cb.fetch_confirm)(
                    host,
                    &tid,
                    false,
                    p.key,
                    p.check,
                    str_p,
                    slen,
                    &mut got_fetch,
                    &mut ok,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_gwalk_run(
    spec: *const GWalkRunSpec,
    host: *mut c_void,
    cbs: *const GWalkHostCbs,
    out_w: *mut GWalkWinnersOut,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let sp = unsafe { &*spec };
        let cb = unsafe { &*cbs };
        let mut m: *mut SiftOrdMergeC = ptr::null_mut();
        host_try(|eb| unsafe {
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
                &mut m,
                eb,
            )
        })?;
        if m.is_null() {
            unsafe { *out_ok = false };
            return Ok(());
        }
        let grouped = unsafe { sift_ordm_group(m) };
        let mut has_quals = false;
        let mut uquals = false;
        let mut nucol: c_int = sp.nucol;
        host_try(|eb| unsafe {
            (cb.prepare_quals)(host, grouped, &mut has_quals, &mut uquals, &mut nucol, eb)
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
            host_try(|eb| unsafe {
                sift_rs_col_zone_rows(
                    sp.colsource,
                    sp.zone,
                    sp.nzone,
                    sp.leaf,
                    sp.desc,
                    u64::from(sp.rows),
                    &mut zrows,
                    eb,
                )
            })?;
            let mut fb = 0u64;
            let ok_b = unsafe {
                sift_rs_eng_walk_budget_calc(
                    zrows as f64,
                    sp.relpages,
                    sp.vis,
                    sp.corr,
                    u64::from(sp.rows),
                    sp.skip,
                    uquals,
                    &mut fb,
                )
            };
            if !ok_b {
                unsafe {
                    (*out_w).examined = cur.examined;
                    (*out_w).fetched = cur.fetched;
                    *out_ok = false;
                }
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

        let mut close_group = |cur: &mut CursorState,
                               gr: &mut TieGroup|
         -> Result<bool, SiftError> {
            let gn = gr.ent.len();
            let thrown = skipped + (win_tid.len() as u64) + (gn as u64) <= sp.skip;
            let need_row = has_quals || (!thrown && nk > 1);
            let use_units = need_row && gn >= GORD_VALUES_MIN && uquals && (thrown || sp.ukeys);
            let mut lead_val: usize = 0;
            if !gr.isnull {
                host_try(|eb| unsafe {
                    (cb.lead_datum)(
                        host,
                        false,
                        gr.key,
                        gr.str_bytes.as_ptr(),
                        gr.str_bytes.len() as u32,
                        &mut lead_val,
                        eb,
                    )
                })?;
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
                for c in 0..nc {
                    let leaf_c = unsafe { *sp.ucol_leaf.add(c) };
                    host_try(|eb| unsafe {
                        sift_rs_ordm_values(
                            cur.m,
                            leaf_c,
                            src_v.as_ptr(),
                            tid_v.as_ptr(),
                            exact_cnt as u32,
                            uv.as_mut_ptr().add(c * exact_cnt),
                            ust.as_mut_ptr().add(c * exact_cnt),
                            eb,
                        )
                    })?;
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
                let mut slot: *mut c_void = ptr::null_mut();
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
                        unsafe {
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
                }
                if need_row && slot.is_null() {
                    let mut got_fetch = false;
                    host_try(|eb| unsafe {
                        (cb.fetch_exact_slot)(host, &e.tid, &mut got_fetch, &mut slot, eb)
                    })?;
                    if got_fetch {
                        cur.fetched += 1;
                    }
                }
                if need_row && has_quals {
                    let mut pass = false;
                    host_try(|eb| unsafe { (cb.eval_cur_slot_qual)(host, slot, &mut pass, eb) })?;
                    if !pass {
                        continue;
                    }
                }
                if thrown {
                    skipped += 1;
                    continue;
                }
                if !slot.is_null() {
                    host_try(|eb| unsafe {
                        (cb.extract_keys)(
                            host,
                            slot,
                            tmp_val.as_mut_ptr(),
                            tmp_nul.as_mut_ptr(),
                            eb,
                        )
                    })?;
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
                        gr.str_bytes.extend_from_slice(unsafe {
                            core::slice::from_raw_parts(row.str_p.cast::<u8>(), row.slen as usize)
                        });
                    }
                }
                if !row.exact {
                    let mut got_fetch = false;
                    let mut ok = false;
                    host_try(|eb| unsafe {
                        (cb.fetch_confirm)(
                            host,
                            &row.tid,
                            row.isnull,
                            row.key,
                            true,
                            row.str_p,
                            row.slen,
                            &mut got_fetch,
                            &mut ok,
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
                        let mut pass = false;
                        host_try(|eb| unsafe {
                            (cb.eval_cur_slot_qual)(host, ptr::null_mut(), &mut pass, eb)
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
                    host_try(|eb| unsafe {
                        (cb.extract_keys)(
                            host,
                            ptr::null_mut(),
                            tv.as_mut_ptr(),
                            tn.as_mut_ptr(),
                            eb,
                        )
                    })?;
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
        let answered = !cur.over && (closed || !unsafe { sift_ordm_short(cur.m) });
        let nwin = win_tid.len();
        let (val_p, nul_p, tid_p) = if nwin > 0 {
            let vp = unsafe { host_alloc(sp.cx, nwin * nk * size_of::<usize>(), 8, false) }
                .cast::<usize>();
            let np = unsafe { host_alloc(sp.cx, nwin * nk * size_of::<bool>(), 1, false) }
                .cast::<bool>();
            let tp = unsafe { host_alloc(sp.cx, nwin * size_of::<u64>(), 8, false) }.cast::<u64>();
            unsafe {
                ptr::copy_nonoverlapping(win_val.as_ptr(), vp, nwin * nk);
                ptr::copy_nonoverlapping(win_nul.as_ptr(), np, nwin * nk);
                ptr::copy_nonoverlapping(win_tid.as_ptr(), tp, nwin);
            }
            (vp, np, tp)
        } else {
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };
        unsafe {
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
        }
        Ok(())
    })
}

#[allow(dead_code)]
fn _keep_maybe_uninit() {
    let _ = MaybeUninit::<u8>::zeroed();
}
