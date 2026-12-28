use crate::index_access::check_interrupts;
use crate::index_access::custom_scan::{CScanState, next_row};
use crate::index_access::host::build::{
    bm25a_cscan_fill_slot_try, bm25a_cscan_keyed_row_bytes, bm25a_cscan_rank_next_k,
};
use crate::index_access::host::system::{bm25a_budget_check_try, bm25a_work_mem_kb};
use crate::index_access::scan_exec::{CscanKeyedOpRsArgs, cscan_keyed_op_rs};
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::mig_heavy::keyed::{KeyedHost, keyed_round, precedes};
use sift_host::SiftError;
use sift_pg_base::host_result;
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(i32)]
enum KeyedScanOp {
    InitRound = 0,
    EvalCandKeys = 1,
    Compare = 2,
    Keep = 3,
    Release = 4,
    TiePut = 5,
    TieDrop = 6,
    TieFinish = 7,
    TieNext = 8,
    FilterPage = 9,
    RankBegin = 10,
    RankNext = 11,
    ScoredTiePut = 12,
    RankEnd = 13,
    EndCollect = 14,
    VisibleCheck = 15,
    KtieNext = 16,
    KtieEnd = 17,
}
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
    pg_handles: *mut crate::index_access::scan_exec::CScanHead,
    pa: *mut c_void,
    pb: *mut c_void,
    tid: &mut u64,
    score: &mut f32,
) -> Result<(c_int, bool), SiftError> {
    let (_op_ptr, oi, ob) = sift_pg_base::guard::host_out(
        (ptr::null_mut(), 0, false),
        |(op_ptr, oi, ob), eb| unsafe {
            cscan_keyed_op_rs(CscanKeyedOpRsArgs {
                op,
                pg_handles,
                round_cx: ptr::null_mut(),
                pa,
                pb,
                tid_io: tid,
                score_io: score,
                mask: ptr::null(),
                held: 0,
                out_ptr: op_ptr,
                out_int: oi,
                out_bool: ob,
                err: eb,
            })
        },
    )?;
    Ok((oi, ob))
}
pub(crate) fn keyed_close(ss: &mut CScanState) -> Result<(), SiftError> {
    if ss.keyed.has_kties {
        let (mut tid, mut sc) = (0u64, 0.0f32);
        let _ = keyed_op(
            KeyedScanOp::KtieEnd as i32,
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
                cscan_keyed_op_rs(CscanKeyedOpRsArgs {
                    op,
                    pg_handles: self.ss.pg_handles,
                    round_cx: self.round_cx,
                    pa: a,
                    pb: b,
                    tid_io: tid,
                    score_io: score,
                    mask,
                    held,
                    out_ptr,
                    out_int,
                    out_bool,
                    err: eb,
                })
            },
        )?;
        Ok((out_ptr, out_int, out_bool))
    }
    fn op_put_tid(&mut self, op: KeyedScanOp, tid: u64, score: f32) -> Result<(), SiftError> {
        let mut t = tid;
        let mut sc = score;
        self.op(
            op as i32,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(())
    }
    fn op_next(&mut self, op: KeyedScanOp) -> Result<Option<(u64, f32)>, SiftError> {
        check_interrupts()?;
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (_, _, has) = self.op(
            op as i32,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(has.then_some((t, sc)))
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
        self.op_put_tid(KeyedScanOp::EvalCandKeys, tid, 0.0)?;
        Ok(Some(tid))
    }
    fn compare_candidate(&mut self, row: Self::Row) -> Result<Ordering, SiftError> {
        check_interrupts()?;
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (_, c, _) = self.op(
            KeyedScanOp::Compare as i32,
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
        let (_, c, _) = self.op(
            KeyedScanOp::Compare as i32,
            a,
            b,
            &mut t,
            &mut sc,
            ptr::null(),
            0,
        )?;
        Ok(c.cmp(&0))
    }
    fn keep_candidate(&mut self, held: usize) -> Result<Self::Row, SiftError> {
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (p, _, _) = self.op(
            KeyedScanOp::Keep as i32,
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
            KeyedScanOp::Release as i32,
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
        self.op_put_tid(KeyedScanOp::TiePut, tid, 0.0)
    }
    fn drop_ties(&mut self) -> Result<(), SiftError> {
        self.had_ties = false;
        self.op_void(KeyedScanOp::TieDrop as i32)
    }
    fn end_collect(&mut self) -> Result<(), SiftError> {
        self.ss.reset_iter()?;
        self.op_void(KeyedScanOp::EndCollect as i32)
    }
    fn finish_ties(&mut self) -> Result<(), SiftError> {
        self.op_void(KeyedScanOp::TieFinish as i32)
    }
    fn next_tie(&mut self) -> Result<Option<u64>, SiftError> {
        Ok(self.op_next(KeyedScanOp::TieNext)?.map(|(t, _)| t))
    }
    fn filter_page(&mut self, blk: u32, mask: &[u64; SIFT_OFFMASK_WORDS]) -> Result<(), SiftError> {
        check_interrupts()?;
        let mut t = u64::from(blk);
        let mut sc = 0.0f32;
        self.op(
            KeyedScanOp::FilterPage as i32,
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
        self.op_void(KeyedScanOp::RankBegin as i32)
    }
    fn rank_next(&mut self) -> Result<Option<(u64, f32)>, SiftError> {
        self.op_next(KeyedScanOp::RankNext)
    }
    fn keep_scored_tie(&mut self, tid: u64, score: f32) -> Result<(), SiftError> {
        let mut t = tid;
        let mut sc = score;
        self.op(
            KeyedScanOp::ScoredTiePut as i32,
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
        self.op_void(KeyedScanOp::RankEnd as i32)
    }
}
pub(crate) fn keyed_search(ss: &mut CScanState) -> Result<(), SiftError> {
    keyed_close(ss)?;
    let row_bytes = bm25a_cscan_keyed_row_bytes(ss.info.nkeys);
    let need = (ss.keyed.kheld.max(0) as usize).saturating_mul(row_bytes);
    let wm = bm25a_work_mem_kb();
    unsafe {
        host_result!(bm25a_budget_check_try(
            need,
            wm,
            c"a search ordered by keys and score".as_ptr(),
            c"work_mem".as_ptr(),
            c"add a LIMIT, or order by fewer matches".as_ptr()
        ))
    }?;
    let (_tid, _sc, round_cx, _oi, _ob) = sift_pg_base::guard::host_out(
        (0u64, 0.0f32, ptr::null_mut(), 0, false),
        |(tid, sc, round_cx, oi, ob), eb| unsafe {
            cscan_keyed_op_rs(CscanKeyedOpRsArgs {
                op: KeyedScanOp::InitRound as i32,
                pg_handles: ss.pg_handles,
                round_cx: ptr::null_mut(),
                pa: ptr::null_mut(),
                pb: ptr::null_mut(),
                tid_io: tid,
                score_io: sc,
                mask: ptr::null(),
                held: ss.keyed.kheld.max(0) as usize,
                out_ptr: round_cx,
                out_int: oi,
                out_bool: ob,
                err: eb,
            })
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
            KeyedScanOp::KtieNext as i32,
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
                    KeyedScanOp::Compare as i32,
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
                KeyedScanOp::VisibleCheck as i32,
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
