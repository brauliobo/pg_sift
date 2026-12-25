//! Stage 2 row selection of a `sift_table` scan (`src/col/f2/store/scan_filter.c`):
//! the candidates of the point index, the predicates no zone or index decided,
//! and the deletes of pending transactions.

use sift_host::SiftError;

/// The indices of the mask words that hold rows below `n`.
fn words(n: usize) -> core::ops::Range<usize> {
    0..n.div_ceil(64)
}

pub trait PointRows {
    /// The rows the point index names in the granule: `None` when it cannot
    /// bound them.
    fn point_rows(&mut self) -> Result<Option<usize>, SiftError>;
    /// Keeps the named rows that hold the value; their number.
    fn verify(&mut self) -> Result<usize, SiftError>;
    fn row(&mut self, i: usize) -> Result<u16, SiftError>;
}

/// `sift_store_init_point_cands` for a part with candidates: false when the
/// granule holds none.
pub fn point_candidates(
    host: &mut impl PointRows,
    n: usize,
    candidates: &mut [u64],
) -> Result<bool, SiftError> {
    candidates.fill(0);
    match host.point_rows()? {
        Some(0) => Ok(false),
        Some(_) => {
            let kept = host.verify()?;
            for i in 0..kept {
                let row = usize::from(host.row(i)?);
                candidates[row >> 6] |= 1u64 << (row & 63);
            }
            Ok(kept > 0)
        }
        None => {
            all_rows(n, candidates);
            Ok(true)
        }
    }
}

/// Sets the first `n` bits of `mask`.
pub fn all_rows(n: usize, mask: &mut [u64]) {
    for w in words(n) {
        mask[w] = u64::MAX >> (64 - (n - w * 64).min(64));
    }
}

/// What the rows left of a predicate say: the rows it rejects and those it
/// cannot decide.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RowAnswer {
    pub no: u64,
    pub maybe: u64,
}

pub trait RowEval {
    fn candidates(&mut self, word: usize) -> Result<u64, SiftError>;
    /// Loads the columns of the undecided predicates for the candidate rows.
    fn load_undecided(&mut self) -> Result<(), SiftError>;
    /// Narrows the candidates by predicate `pred`; true when what is left passes it.
    fn refine(&mut self, pred: usize) -> Result<bool, SiftError>;
    fn eval(&mut self, pred: usize, word: usize, rows: u64) -> Result<RowAnswer, SiftError>;
}

/// One predicate as the row selection sees it.
#[derive(Copy, Clone, Debug, Default)]
pub struct RowPred {
    pub decided: bool,
    /// An undecided row passes and is rechecked by the caller.
    pub relaxed: bool,
}

#[derive(Copy, Clone, Debug)]
pub struct RowShape {
    pub nrows: usize,
    /// The snapshot is MVCC and the transaction not serializable: a predicate
    /// may narrow the candidates before their visibility is known.
    pub may_refine: bool,
    pub emit_maybe: bool,
}

/// True when every row left passes every undecided predicate.
fn refine_all(
    host: &mut impl RowEval,
    preds: &[RowPred],
    may_refine: bool,
) -> Result<bool, SiftError> {
    let undecided = preds.iter().enumerate().filter(|(_, p)| !p.decided);
    if !may_refine {
        return Ok(undecided.count() == 0);
    }
    let mut exact = true;
    for (k, _) in undecided {
        exact &= host.refine(k)?;
    }
    Ok(exact)
}

/// The rows of `rows` that pass every undecided predicate, and those of them
/// some predicate could not decide.
fn verdict_word(
    host: &mut impl RowEval,
    preds: &[RowPred],
    word: usize,
    rows: u64,
) -> Result<RowAnswer, SiftError> {
    let mut alive = rows;
    let mut unsure = 0u64;
    for (k, p) in preds.iter().enumerate().filter(|(_, p)| !p.decided) {
        if alive == 0 {
            break;
        }
        let a = host.eval(k, word, alive)?;
        alive &= !a.no;
        if !p.relaxed {
            unsure |= a.maybe;
        }
    }
    Ok(RowAnswer {
        no: rows & !alive,
        maybe: alive & unsure,
    })
}

/// `sift_store_eval_undecided`: false when a row cannot be decided and the scan
/// takes no undecided rows.
pub fn eval_undecided(
    host: &mut impl RowEval,
    shape: RowShape,
    preds: &[RowPred],
    live: &mut [u64],
    maybe: &mut [u64],
) -> Result<bool, SiftError> {
    let mut any = 0u64;
    for w in words(shape.nrows) {
        any |= host.candidates(w)?;
        live[w] = 0;
    }
    if any == 0 {
        return Ok(true);
    }
    host.load_undecided()?;
    let exact = refine_all(host, preds, shape.may_refine)?;
    for w in words(shape.nrows) {
        let rows = host.candidates(w)?;
        let a = if exact {
            RowAnswer::default()
        } else {
            verdict_word(host, preds, w, rows)?
        };
        if a.maybe != 0 && !shape.emit_maybe {
            return Ok(false);
        }
        live[w] |= rows & !a.no & !a.maybe;
        maybe[w] |= a.maybe;
    }
    Ok(true)
}

pub trait PendingDeletes {
    /// Whether a pending delete may name a row of the granule.
    fn may_hit(&mut self) -> Result<bool, SiftError>;
    fn load_tids(&mut self) -> Result<(), SiftError>;
    fn deleted(&mut self, word: usize, rows: u64) -> Result<u64, SiftError>;
}

/// `sift_store_filter_deferred_pdel`.
pub fn drop_pending_deletes(
    host: &mut impl PendingDeletes,
    n: usize,
    live: &mut [u64],
    maybe: &mut [u64],
) -> Result<(), SiftError> {
    if !host.may_hit()? {
        return Ok(());
    }
    host.load_tids()?;
    for w in words(n) {
        let rows = live[w] | maybe[w];
        if rows == 0 {
            continue;
        }
        let gone = host.deleted(w, rows)?;
        live[w] &= !gone;
        maybe[w] &= !gone;
    }
    Ok(())
}
