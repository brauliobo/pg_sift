//! Keyed BM25 ranked search (`ORDER BY keys, score DESC`) driving
//! `sift_bm25::mig_heavy::keyed::round` directly in Rust.

use crate::index_access::scan_exec::cscan_keyed_op_rs;
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::mig_heavy::keyed::{KeyedHost, keyed_round, precedes};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::index_access::check_interrupts;
use crate::index_access::custom_scan::{CScanState, next_row};
use crate::index_access::host_build::{
    bm25a_cscan_fill_slot_try, bm25a_cscan_keyed_row_bytes, bm25a_cscan_rank_next_k,
};
use crate::index_access::host_system::{bm25a_budget_check_try, bm25a_work_mem_kb};

const OP_INIT_ROUND: c_int = 0;
const OP_EVAL_CAND_KEYS: c_int = 1;
const OP_COMPARE: c_int = 2;
const OP_KEEP: c_int = 3;
const OP_RELEASE: c_int = 4;
const OP_TIE_PUT: c_int = 5;
const OP_TIE_DROP: c_int = 6;
const OP_TIE_FINISH: c_int = 7;
const OP_TIE_NEXT: c_int = 8;
const OP_FILTER_PAGE: c_int = 9;
const OP_RANK_BEGIN: c_int = 10;
const OP_RANK_NEXT: c_int = 11;
const OP_SCORED_TIE_PUT: c_int = 12;
const OP_RANK_END: c_int = 13;
const OP_END_COLLECT: c_int = 14;
const OP_VISIBLE_CHECK: c_int = 15;
const OP_KTIE_NEXT: c_int = 16;
const OP_KTIE_END: c_int = 17;

#[derive(Copy, Clone)]
pub(crate) struct KeyedEntry {
    pub row_ptr: *mut c_void,
    pub tid: u64,
    pub score: f32,
}

#[derive(Default)]
pub(crate) struct KeyedState {
    pub krows: Vec<KeyedEntry>,
    pub kpos: usize,
    pub knties: u64,
    pub kheld: i64,
    pub kpasses: i64,
    pub kcomplete: bool,
    pub ktie_ready: bool,
    pub ktie_key: u64,
    pub ktie_score: f32,
    pub has_kties: bool,
}

fn keyed_op(
    op: c_int,
    pg_handles: *mut c_void,
    pa: *mut c_void,
    pb: *mut c_void,
    tid: &mut u64,
    score: &mut f32,
) -> Result<(c_int, bool), SiftError> {
    let (_op_ptr, oi, ob) = sift_pg_base::guard::host_out(
        (ptr::null_mut(), 0, false),
        |(op_ptr, oi, ob), eb| unsafe {
            cscan_keyed_op_rs(
                op,
                pg_handles,
                ptr::null_mut(),
                pa,
                pb,
                tid,
                score,
                ptr::null(),
                0,
                op_ptr,
                oi,
                ob,
                eb,
            )
        },
    )?;
    Ok((oi, ob))
}

pub(crate) fn keyed_close(ss: &mut CScanState) -> Result<(), SiftError> {
    if ss.keyed.has_kties {
        let (mut tid, mut sc) = (0u64, 0.0f32);
        let _ = keyed_op(
            OP_KTIE_END,
            ss.pg_handles,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut tid,
            &mut sc,
        )?;
    }
    ss.keyed.krows.clear();
    ss.keyed.kpos = 0;
    ss.keyed.knties = 0;
    ss.keyed.ktie_ready = false;
    ss.keyed.has_kties = false;
    Ok(())
}

struct PgKeyedHost<'a> {
    ss: &'a mut CScanState,
    round_cx: *mut sift_abi::HostMemCtx,
    had_ties: bool,
}

impl PgKeyedHost<'_> {
    fn op(
        &mut self,
        op: c_int,
        a: *mut c_void,
        b: *mut c_void,
        tid: &mut u64,
        score: &mut f32,
        mask: *const u64,
        held: usize,
    ) -> Result<(*mut c_void, c_int, bool), SiftError> {
        let (out_ptr, out_int, out_bool) = sift_pg_base::guard::host_out(
            (ptr::null_mut(), 0, false),
            |(out_ptr, out_int, out_bool), eb| unsafe {
                cscan_keyed_op_rs(
                    op,
                    self.ss.pg_handles,
                    self.round_cx,
                    a,
                    b,
                    tid,
                    score,
                    mask,
                    held,
                    out_ptr,
                    out_int,
                    out_bool,
                    eb,
                )
            },
        )?;
        Ok((out_ptr, out_int, out_bool))
    }
    fn op_void(&mut self, op: c_int) -> Result<(), SiftError> {
        let (mut t, mut sc) = (0u64, 0.0f32);
        self.op(
            op,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(())
    }
}

impl KeyedHost for PgKeyedHost<'_> {
    type Row = *mut c_void;

    fn next_candidate(&mut self) -> Result<Option<u64>, SiftError> {
        check_interrupts()?;
        let Some((tid, _slot)) = next_row(self.ss)? else {
            return Ok(None);
        };
        let mut t = tid;
        let mut sc = 0.0f32;
        self.op(
            OP_EVAL_CAND_KEYS,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(Some(tid))
    }

    fn compare_candidate(&mut self, row: Self::Row) -> Result<Ordering, SiftError> {
        check_interrupts()?;
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (_, c, _) = self.op(
            OP_COMPARE,
            ptr::null_mut(),
            row,
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(c.cmp(&0))
    }

    fn compare(&mut self, a: Self::Row, b: Self::Row) -> Result<Ordering, SiftError> {
        check_interrupts()?;
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (_, c, _) = self.op(OP_COMPARE, a, b, &mut t, &mut sc, ptr::null(), 0)?;
        Ok(c.cmp(&0))
    }

    fn keep_candidate(&mut self, held: usize) -> Result<Self::Row, SiftError> {
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (p, _, _) = self.op(
            OP_KEEP,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
            ptr::null(),
            held,
        )?;
        Ok(p)
    }

    fn release(&mut self, row: Self::Row) -> Result<(), SiftError> {
        let (mut t, mut sc) = (0u64, 0.0f32);
        self.op(
            OP_RELEASE,
            row,
            ptr::null_mut(),
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(())
    }

    fn add_tie(&mut self, tid: u64) -> Result<(), SiftError> {
        self.had_ties = true;
        let mut t = tid;
        let mut sc = 0.0f32;
        self.op(
            OP_TIE_PUT,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(())
    }

    fn drop_ties(&mut self) -> Result<(), SiftError> {
        self.had_ties = false;
        self.op_void(OP_TIE_DROP)
    }

    fn end_collect(&mut self) -> Result<(), SiftError> {
        self.ss.reset_iter()?;
        self.op_void(OP_END_COLLECT)
    }

    fn finish_ties(&mut self) -> Result<(), SiftError> {
        self.op_void(OP_TIE_FINISH)
    }

    fn next_tie(&mut self) -> Result<Option<u64>, SiftError> {
        check_interrupts()?;
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (_, _, has) = self.op(
            OP_TIE_NEXT,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(has.then_some(t))
    }

    fn filter_page(&mut self, blk: u32, mask: &[u64; SIFT_OFFMASK_WORDS]) -> Result<(), SiftError> {
        check_interrupts()?;
        let mut t = u64::from(blk);
        let mut sc = 0.0f32;
        self.op(
            OP_FILTER_PAGE,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
            mask.as_ptr(),
            0,
        )?;
        Ok(())
    }

    fn rank_begin(&mut self) -> Result<(), SiftError> {
        self.op_void(OP_RANK_BEGIN)
    }

    fn rank_next(&mut self) -> Result<Option<(u64, f32)>, SiftError> {
        check_interrupts()?;
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (_, _, has) = self.op(
            OP_RANK_NEXT,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(has.then_some((t, sc)))
    }

    fn keep_scored_tie(&mut self, tid: u64, score: f32) -> Result<(), SiftError> {
        let mut t = tid;
        let mut sc = score;
        self.op(
            OP_SCORED_TIE_PUT,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(())
    }

    fn rank_end(&mut self) -> Result<(), SiftError> {
        self.op_void(OP_RANK_END)
    }
}

pub(crate) fn keyed_search(ss: &mut CScanState) -> Result<(), SiftError> {
    keyed_close(ss)?;
    let row_bytes = bm25a_cscan_keyed_row_bytes(ss.info.nkeys);
    let need = (ss.keyed.kheld.max(0) as usize).saturating_mul(row_bytes);
    let wm = unsafe { bm25a_work_mem_kb() };
    host_try(|eb| unsafe {
        bm25a_budget_check_try(
            need,
            wm,
            c"a search ordered by keys and score".as_ptr(),
            c"work_mem".as_ptr(),
            c"add a LIMIT, or order by fewer matches".as_ptr(),
            eb,
        )
    })?;

    let (_tid, _sc, round_cx, _oi, _ob) = sift_pg_base::guard::host_out(
        (0u64, 0.0f32, ptr::null_mut(), 0, false),
        |(tid, sc, round_cx, oi, ob), eb| unsafe {
            cscan_keyed_op_rs(
                OP_INIT_ROUND,
                ss.pg_handles,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                tid,
                sc,
                ptr::null(),
                ss.keyed.kheld.max(0) as usize,
                round_cx,
                oi,
                ob,
                eb,
            )
        },
    )?;
    let kheld = ss.keyed.kheld.max(0) as usize;
    let (res, had_ties) = {
        let mut host = PgKeyedHost {
            ss,
            round_cx: round_cx.cast(),
            had_ties: false,
        };
        let r = keyed_round(&mut host, kheld)?;
        (r, host.had_ties)
    };
    ss.keyed.krows = res
        .rows
        .into_iter()
        .map(|kr| KeyedEntry {
            row_ptr: kr.row,
            tid: kr.tid,
            score: kr.score,
        })
        .collect();
    ss.keyed.knties = res.ties;
    ss.keyed.kcomplete = res.complete;
    ss.keyed.has_kties = had_ties;
    ss.keyed.kpasses += 1;
    Ok(())
}

fn keyed_hit(ss: &mut CScanState) -> Result<Option<(u64, f32)>, SiftError> {
    if ss.keyed.has_kties && !ss.keyed.ktie_ready {
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (_, ok) = keyed_op(
            OP_KTIE_NEXT,
            ss.pg_handles,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
        )?;
        if ok {
            ss.keyed.ktie_ready = true;
            ss.keyed.ktie_key = t;
            ss.keyed.ktie_score = sc;
        } else {
            ss.keyed.has_kties = false;
        }
    }
    let cur = ss.keyed.krows.get(ss.keyed.kpos).copied();
    if ss.keyed.ktie_ready {
        let take_tie = match cur {
            None => true,
            Some(r) => {
                let last = ss.keyed.krows[ss.keyed.krows.len() - 1];
                let (mut t, mut sc) = (0u64, 0.0f32);
                let (cmp, _) = keyed_op(
                    OP_COMPARE,
                    ss.pg_handles,
                    last.row_ptr,
                    r.row_ptr,
                    &mut t,
                    &mut sc,
                )?;
                precedes(
                    cmp.cmp(&0),
                    ss.keyed.ktie_score,
                    ss.keyed.ktie_key,
                    r.score,
                    r.tid,
                )
            }
        };
        if take_tie {
            ss.keyed.ktie_ready = false;
            return Ok(Some((ss.keyed.ktie_key, ss.keyed.ktie_score)));
        }
    }
    let Some(r) = cur else {
        return Ok(None);
    };
    ss.keyed.kpos += 1;
    Ok(Some((r.tid, r.score)))
}

pub(crate) fn keyed_next(ss: &mut CScanState) -> Result<*mut c_void, SiftError> {
    loop {
        while let Some((tid, score)) = keyed_hit(ss)? {
            let (mut t, mut sc) = (tid, score);
            let (_, vis) = keyed_op(
                OP_VISIBLE_CHECK,
                ss.pg_handles,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut t,
                &mut sc,
            )?;
            if vis {
                let slot =
                    unsafe { bm25a_cscan_fill_slot_try(ss.pg_handles, score, ss.max_score) }?;
                return Ok(slot);
            }
        }
        if ss.keyed.kcomplete {
            return Ok(ptr::null_mut());
        }
        let emitted = (ss.keyed.krows.len() as i64) + (ss.keyed.knties as i64);
        let next_k = bm25a_cscan_rank_next_k(ss.keyed.kheld);
        ss.keyed.kheld = next_k.max(emitted + 1).min(i64::from(i32::MAX));
        let mut skip = emitted;
        ss.keyed.kpos = 0;
        keyed_search(ss)?;
        while skip > 0 && keyed_hit(ss)?.is_some() {
            skip -= 1;
            check_interrupts()?;
        }
    }
}
