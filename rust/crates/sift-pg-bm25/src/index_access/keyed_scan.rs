use crate::index_access::check_interrupts;
use crate::index_access::custom_scan::{CScanState, next_row};
use crate::index_access::host::build::{bm25a_cscan_keyed_row_bytes, bm25a_cscan_rank_next_k};
use crate::index_access::host::system::{bm25a_work_mem_kb, check_budget};
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::index_access_keyed_scan_records::KeyedScanOp;
use sift_bm25::mig_heavy::keyed::{KeyedHost, keyed_round, precedes};
use sift_host::SiftError;
pub(crate) type KeyedState = sift_bm25::index_access_keyed_scan_records::KeyedState<KeyedEntry>;
/// Opaque handle to a kept sort-key row allocated in the current keyed round's memory context.
#[derive(Copy, Clone)]
pub(crate) struct KeyedRow(*mut c_void);
impl KeyedRow {
    pub(crate) const fn as_ptr(self) -> *mut c_void {
        self.0
    }
}
/// Opaque handle to the current keyed round's memory context.
#[derive(Copy, Clone)]
pub(crate) struct KeyedRoundCtx(*mut HostMemCtx);
impl KeyedRoundCtx {
    pub(crate) const fn as_ptr(self) -> *mut HostMemCtx {
        self.0
    }
}
#[derive(Copy, Clone)]
pub(crate) struct KeyedEntry {
    pub row: KeyedRow,
    pub tid: u64,
    pub score: f32,
}
fn keyed_op(
    ss: &CScanState,
    op: KeyedScanOp,
    pa: Option<KeyedRow>,
    pb: Option<KeyedRow>,
    tid: &mut u64,
    score: &mut f32,
) -> Result<(c_int, bool), SiftError> {
    let (_, oi, ob) = ss.keyed_op(op, None, pa, pb, tid, score, None, 0)?;
    Ok((oi, ob))
}
pub(crate) fn keyed_close(ss: &mut CScanState) -> Result<(), SiftError> {
    if ss.keyed.has_kties {
        let (mut tid, mut sc) = (0u64, 0.0f32);
        let _ = keyed_op(ss, KeyedScanOp::KtieEnd, None, None, &mut tid, &mut sc)?;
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
    round_cx: KeyedRoundCtx,
    had_ties: bool,
}
impl PgKeyedHost<'_> {
    fn op(
        &mut self,
        op: KeyedScanOp,
        a: Option<KeyedRow>,
        b: Option<KeyedRow>,
        tid: &mut u64,
        score: &mut f32,
        mask: Option<&[u64; SIFT_OFFMASK_WORDS]>,
        held: usize,
    ) -> Result<(*mut c_void, c_int, bool), SiftError> {
        self.ss.keyed_op(op, Some(self.round_cx), a, b, tid, score, mask, held)
    }
    fn op_put_tid(&mut self, op: KeyedScanOp, tid: u64, score: f32) -> Result<(), SiftError> {
        let (mut t, mut sc) = (tid, score);
        self.op(op, None, None, &mut t, &mut sc, None, 0)?;
        Ok(())
    }
    fn op_next(&mut self, op: KeyedScanOp) -> Result<Option<(u64, f32)>, SiftError> {
        check_interrupts()?;
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (_, _, has) = self.op(op, None, None, &mut t, &mut sc, None, 0)?;
        Ok(has.then_some((t, sc)))
    }
    fn op_void(&mut self, op: KeyedScanOp) -> Result<(), SiftError> {
        let (mut t, mut sc) = (0u64, 0.0f32);
        self.op(op, None, None, &mut t, &mut sc, None, 0)?;
        Ok(())
    }
}
impl KeyedHost for PgKeyedHost<'_> {
    type Row = KeyedRow;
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
        let (_, c, _) = self.op(KeyedScanOp::Compare, None, Some(row), &mut t, &mut sc, None, 0)?;
        Ok(c.cmp(&0))
    }
    fn compare(&mut self, a: Self::Row, b: Self::Row) -> Result<Ordering, SiftError> {
        check_interrupts()?;
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (_, c, _) = self.op(KeyedScanOp::Compare, Some(a), Some(b), &mut t, &mut sc, None, 0)?;
        Ok(c.cmp(&0))
    }
    fn keep_candidate(&mut self, held: usize) -> Result<Self::Row, SiftError> {
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (p, _, _) = self.op(KeyedScanOp::Keep, None, None, &mut t, &mut sc, None, held)?;
        Ok(KeyedRow(p))
    }
    fn release(&mut self, row: Self::Row) -> Result<(), SiftError> {
        let (mut t, mut sc) = (0u64, 0.0f32);
        self.op(KeyedScanOp::Release, Some(row), None, &mut t, &mut sc, None, 0)?;
        Ok(())
    }
    fn add_tie(&mut self, tid: u64) -> Result<(), SiftError> {
        self.had_ties = true;
        self.op_put_tid(KeyedScanOp::TiePut, tid, 0.0)
    }
    fn drop_ties(&mut self) -> Result<(), SiftError> {
        self.had_ties = false;
        self.op_void(KeyedScanOp::TieDrop)
    }
    fn end_collect(&mut self) -> Result<(), SiftError> {
        self.ss.reset_iter()?;
        self.op_void(KeyedScanOp::EndCollect)
    }
    fn finish_ties(&mut self) -> Result<(), SiftError> {
        self.op_void(KeyedScanOp::TieFinish)
    }
    fn next_tie(&mut self) -> Result<Option<u64>, SiftError> {
        Ok(self.op_next(KeyedScanOp::TieNext)?.map(|(t, _)| t))
    }
    fn filter_page(&mut self, blk: u32, mask: &[u64; SIFT_OFFMASK_WORDS]) -> Result<(), SiftError> {
        check_interrupts()?;
        let (mut t, mut sc) = (u64::from(blk), 0.0f32);
        self.op(KeyedScanOp::FilterPage, None, None, &mut t, &mut sc, Some(mask), 0)?;
        Ok(())
    }
    fn rank_begin(&mut self) -> Result<(), SiftError> {
        self.op_void(KeyedScanOp::RankBegin)
    }
    fn rank_next(&mut self) -> Result<Option<(u64, f32)>, SiftError> {
        self.op_next(KeyedScanOp::RankNext)
    }
    fn keep_scored_tie(&mut self, tid: u64, score: f32) -> Result<(), SiftError> {
        let (mut t, mut sc) = (tid, score);
        self.op(KeyedScanOp::ScoredTiePut, None, None, &mut t, &mut sc, None, 0)?;
        Ok(())
    }
    fn rank_end(&mut self) -> Result<(), SiftError> {
        self.op_void(KeyedScanOp::RankEnd)
    }
}
pub(crate) fn keyed_search(ss: &mut CScanState) -> Result<(), SiftError> {
    keyed_close(ss)?;
    let row_bytes = bm25a_cscan_keyed_row_bytes(ss.info.nkeys);
    let kheld = ss.keyed.kheld.max(0) as usize;
    let need = kheld.saturating_mul(row_bytes);
    let hint = "add a LIMIT, or order by fewer matches";
    check_budget(need, bm25a_work_mem_kb(), "a search ordered by keys and score", "work_mem", hint)?;
    let (mut tid, mut sc) = (0u64, 0.0f32);
    let (round_cx, _, _) = ss.keyed_op(KeyedScanOp::InitRound, None, None, None, &mut tid, &mut sc, None, kheld)?;
    let (res, had_ties) = {
        let mut host = PgKeyedHost { ss, round_cx: KeyedRoundCtx(round_cx.cast()), had_ties: false };
        let r = keyed_round(&mut host, kheld)?;
        (r, host.had_ties)
    };
    ss.keyed.krows = res.rows.into_iter().map(|kr| KeyedEntry { row: kr.row, tid: kr.tid, score: kr.score }).collect();
    ss.keyed.knties = res.ties;
    ss.keyed.kcomplete = res.complete;
    ss.keyed.has_kties = had_ties;
    ss.keyed.kpasses += 1;
    Ok(())
}
fn keyed_hit(ss: &mut CScanState) -> Result<Option<(u64, f32)>, SiftError> {
    if ss.keyed.has_kties && !ss.keyed.ktie_ready {
        let (mut t, mut sc) = (0u64, 0.0f32);
        let (_, ok) = keyed_op(ss, KeyedScanOp::KtieNext, None, None, &mut t, &mut sc)?;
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
                let (cmp, _) = keyed_op(ss, KeyedScanOp::Compare, Some(last.row), Some(r.row), &mut t, &mut sc)?;
                precedes(cmp.cmp(&0), ss.keyed.ktie_score, ss.keyed.ktie_key, r.score, r.tid)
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
            let (_, vis) = keyed_op(ss, KeyedScanOp::VisibleCheck, None, None, &mut t, &mut sc)?;
            if vis {
                return ss.fill_slot(score);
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
