use crate::amscan::SiftOrdMergeC;
use crate::amscan::ord_merge::{
    ordm_next_impl, ordm_open_from_impl, ordm_state_impl, sift_ordm_group, sift_ordm_short,
    sift_ordm_src, sift_rs_ordm_values,
};
use crate::amscan::ord_merge_cut_group::{
    sift_ordm_pending, sift_ordm_pending_done, sift_rs_ordm_pend_str, sift_rs_ordm_skip,
};
use crate::common::host_out;
use crate::consts::SIFT_GORD_EXACT;
use crate::engine::pg::gorder::{SiftF1GWinnersC, WalkHost};
use crate::engine::sift_rs_eng_walk_budget_calc;
use crate::scan::prune::sift_rs_col_zone_rows;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtRef;
const GORD_SKIP_MIN: u64 = 2048;
const GORD_VALUES_MIN: usize = 64;
use sift_pg_agg_exec::consts::SIFT_AGG_MAX_KEYS;
pub(crate) struct GWalkRunSpec {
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
    pub has_clauses: bool,
    pub relpages: f64,
    pub vis: f64,
    pub corr: f64,
}
#[derive(Clone, Copy)]
struct GRow {
    tid: CItemPointerData,
    key: i64,
    isnull: bool,
    exact: bool,
    src: c_int,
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
    fn same_key(&self, ties: bool, is_text: bool, row: &GRow, text: &[u8]) -> bool {
        if !ties {
            return false;
        }
        if row.isnull != self.isnull || row.isnull {
            return row.isnull == self.isnull;
        }
        if is_text {
            text == self.str_bytes.as_slice()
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
use crate::common::key_to_tid;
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
    unsafe fn next(&mut self) -> Result<Option<GRow>, SiftError> {
        let mut key = 0i64;
        let mut isnull = false;
        let mut tid = CItemPointerData {
            bi_hi: 0,
            bi_lo: 0,
            ip_posid: 0,
        };
        let more = unsafe { ordm_next_impl(self.m, &mut key, &mut isnull, &mut tid)? };
        if !more {
            return Ok(None);
        }
        self.examined += 1;
        if self.examined > self.budget || self.fetched > self.fetches {
            self.over = true;
            return Ok(None);
        }
        let src = unsafe { sift_ordm_src(&*self.m) };
        let st = unsafe { ordm_state_impl(self.m, &tid)? };
        Ok(Some(GRow {
            tid,
            key,
            isnull,
            exact: st == SIFT_GORD_EXACT,
            src,
        }))
    }
    unsafe fn skip(&mut self, host: &WalkHost, n: u64) -> Result<u64, SiftError> {
        let lim = n.min(u64::from(u32::MAX)) as u32;
        let exact = host_out(0u32, |exact, eb| unsafe {
            sift_rs_ordm_skip(self.m, lim, exact, eb)
        })?;
        let mut np = 0u32;
        let pend = unsafe { sift_ordm_pending(&*self.m, &mut np) };
        let mut rows = 0u64;
        for p in unsafe { sift_pg_base::guard::opt_slice(pend, np as usize) } {
            let tid = key_to_tid(p.tid);
            let mut slen = 0u32;
            let mut str_p = ptr::null();
            if self.is_text {
                unsafe { host_result!(sift_rs_ordm_pend_str(self.m, p, &mut slen, &mut str_p)) }?;
            }
            let text = unsafe { crate::guard::opt_slice(str_p.cast::<u8>(), slen as usize) };
            let (got_fetch, ok) = unsafe { host.fetch_confirm(&tid, false, p.key, p.check, text)? };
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
pub(crate) unsafe fn sift_rs_f1_gwalk_run(
    sp: &GWalkRunSpec,
    host: &mut WalkHost,
) -> Result<(bool, SiftF1GWinnersC), SiftError> {
    unsafe {
        let bound = &host.bound;
        let has_bound = bound.has_lo || bound.has_hi || bound.npin > 0;
        let m = ordm_open_from_impl(
            ptr::null_mut(),
            sp.colsource,
            sp.leaf,
            sp.rows as i32,
            sp.desc,
            sp.nulls_first,
            sp.collid,
            if has_bound { bound } else { ptr::null() },
            sp.cx,
        )?;
        if m.is_null() {
            return Ok((false, SiftF1GWinnersC::default()));
        }
        host.prepare_quals(sift_ordm_group(&*m))?;
        let has_quals = !host.quals.is_null();
        let uquals = host.uquals;
        let columns = host.ucol.as_slice();
        let nc = columns.len();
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
                host.zone.as_ptr(),
                host.nzone,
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
                return Ok((false, SiftF1GWinnersC::default()));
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
            skipped = cur.skip(host, sp.skip)?;
        }
        let mut close_group = |cur: &mut CursorState,
                               gr: &mut TieGroup|
         -> Result<bool, SiftError> {
            let gn = gr.ent.len();
            let thrown = skipped + (win_tid.len() as u64) + (gn as u64) <= sp.skip;
            let need_row = has_quals || (!thrown && nk > 1);
            let use_units = need_row && gn >= GORD_VALUES_MIN && uquals && (thrown || host.ukeys);
            let lead_val = if gr.isnull {
                0
            } else {
                host.lead_datum(gr.key, &gr.str_bytes)?
            };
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
                uv.resize(nc * exact_cnt + 16, 0);
                ust.resize(nc * exact_cnt + 1, 0);
                for (c, column) in columns.iter().enumerate() {
                    sift_pg_base::guard::call_host(|__err| {
                        sift_rs_ordm_values(
                            cur.m,
                            column.leaf,
                            src_v.as_ptr(),
                            tid_v.as_ptr(),
                            exact_cnt as u32,
                            uv[c * exact_cnt..].as_mut_ptr(),
                            ust[c * exact_cnt..].as_mut_ptr(),
                            __err,
                        )
                    })?;
                }
            }
            let mut kk = 0usize;
            let mut tmp_val = [0usize; SIFT_AGG_MAX_KEYS];
            let mut tmp_nul = [false; SIFT_AGG_MAX_KEYS];
            for e in &gr.ent {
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
                    if (0..nc).all(|c| ust[c * exact_cnt + idx_k] != 0) {
                        slot = host.fill_unit(gr.isnull, lead_val, &uv, &ust, exact_cnt, idx_k)?;
                    }
                }
                if need_row && slot.is_null() {
                    slot = host.fetch_exact(&e.tid)?;
                    cur.fetched += 1;
                }
                if has_quals && !host.eval_qual(slot)? {
                    continue;
                }
                if thrown {
                    skipped += 1;
                    continue;
                }
                if !slot.is_null() {
                    host.extract_keys(slot, &mut tmp_val, &mut tmp_nul)?;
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
            let text = if sp.is_text && !row.isnull {
                let merge = &*m;
                &merge.last_str[..merge.last_len as usize]
            } else {
                &[]
            };
            if !gr.ent.is_empty() && !gr.same_key(sp.ties, sp.is_text, &row, text) {
                closed = close_group(&mut cur, &mut gr)?;
            }
            if !closed {
                if gr.ent.is_empty() {
                    gr.isnull = row.isnull;
                    gr.key = row.key;
                    gr.str_bytes.clear();
                    gr.str_bytes.extend_from_slice(text);
                }
                if !row.exact {
                    let (got_fetch, ok) =
                        host.fetch_confirm(&row.tid, row.isnull, row.key, true, text)?;
                    if got_fetch {
                        cur.fetched += 1;
                    }
                    if !ok {
                        continue;
                    }
                    if has_quals && !host.eval_qual(ptr::null_mut())? {
                        continue;
                    }
                }
                let at = if row.exact {
                    0
                } else {
                    let idx = gr.nheld;
                    gr.nheld += 1;
                    let mut tv = [0usize; SIFT_AGG_MAX_KEYS];
                    let mut tn = [false; SIFT_AGG_MAX_KEYS];
                    host.extract_keys(ptr::null_mut(), &mut tv, &mut tn)?;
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
        let answered = !cur.over && (closed || !sift_ordm_short(&*cur.m));
        let nwin = win_tid.len();
        let (val_p, nul_p, tid_p) = if nwin > 0 {
            let cx = McxtRef::from_raw(sp.cx);
            (
                cx.copy_slice(&win_val)?.leak().as_mut_ptr(),
                cx.copy_slice(&win_nul)?.leak().as_mut_ptr(),
                cx.copy_slice(&win_tid)?.leak().as_mut_ptr(),
            )
        } else {
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };
        let winners = SiftF1GWinnersC {
            nkeys: sp.nkeys,
            n: nwin as u32,
            room: nwin as u32,
            skipped,
            val: val_p,
            nul: nul_p,
            tid: tid_p,
            examined: cur.examined,
            fetched: cur.fetched,
        };
        Ok((answered, winners))
    }
}
