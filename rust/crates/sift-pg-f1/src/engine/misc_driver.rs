use crate::abi::src::SiftVecC;
use crate::consts::SIFT_AGG_SCORE_ATTNO;
use crate::engine::misc_orch::{first_rows, fold_mask, nulls_from_valid, text_bytes, valid_from_nulls};
use crate::engine::pg::hyb_scope::{
    HybridBatch, HybridSource, RowFold, open_row_fold, scaled_numeric, scope_key_code, scope_key_datum, scope_key_pairs,
};
use crate::engine::preagg_orch::SiftStrViewC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr::NonNull;
use sift_abi::HostRel;
use sift_abi::agg::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_DATUM, SVEC_F64, SVEC_STRVIEW,
};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard, PgMemCtx};
/// C-ABI mirror of `ColView` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ColViewC {
    pub kind: c_int,
    pub _pad0: c_int,
    pub i: Option<NonNull<i64>>,
    pub f: Option<NonNull<f64>>,
    pub s: Option<NonNull<Option<NonNull<c_char>>>>,
    pub slen: Option<NonNull<u32>>,
    pub isnull: Option<NonNull<bool>>,
    pub tag: Option<NonNull<u8>>,
    pub keyp: Option<NonNull<bool>>,
    pub xpay: Option<NonNull<Option<NonNull<c_char>>>>,
    pub xplen: Option<NonNull<u32>>,
    pub dcode: Option<NonNull<u32>>,
    pub dict: Option<NonNull<c_void>>,
}
pub use crate::scope::SiftScopePairC;
pub use sift_pg_agg_exec::abi::spec::{CSiftAggFoldCol as SiftAggFoldColC, CSiftHybridBatch as SiftHybridBatchC};
/// C-ABI mirror of `SiftScopeMembers` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeMembersC {
    pub n: u32,
    pub _pad: u32,
    pub member: Option<NonNull<usize>>,
    pub nkeys: Option<NonNull<u32>>,
}
/* ---- Hybrid Scan ---- */
/// The parts of a column that a view cannot point to in the batch itself.
#[derive(Default)]
struct ViewBuf {
    isnull: Vec<bool>,
    texts: Vec<Option<NonNull<c_char>>>,
    lengths: Vec<u32>,
    tag: Vec<u8>,
}
impl ViewBuf {
    /// The view of a column of `n` rows, all null when the source does not have it.
    fn view(&mut self, column: Option<&SiftVecC>, n: usize) -> ColViewC {
        let Some(v) = column else {
            self.isnull = vec![true; n];
            self.tag = vec![1; n];
            let (isnull, tag) = (NonNull::new(self.isnull.as_mut_ptr()), NonNull::new(self.tag.as_mut_ptr()));
            return ColViewC { kind: SIFT_CELL_INT as c_int, isnull, tag, ..ColViewC::default() };
        };
        let mut view = ColViewC::default();
        if !v.all_valid {
            self.isnull.clear();
            self.isnull.resize(n, false);
            if !v.valid.is_null() {
                nulls_from_valid(unsafe { opt_slice(v.valid, n.div_ceil(64)) }, &mut self.isnull);
            }
            view.isnull = NonNull::new(self.isnull.as_mut_ptr());
        }
        match v.r#type as u32 {
            SVEC_STRVIEW => {
                let data: *const SiftStrViewC = v.data.cast();
                let texts = unsafe { opt_slice(data, n) };
                (self.texts, self.lengths) = texts
                    .iter()
                    .map(|v| {
                        let bytes = unsafe { text_bytes(v) };
                        (NonNull::new(bytes.as_ptr().cast_mut().cast()), v.len)
                    })
                    .unzip();
                view.kind = SIFT_CELL_STR as c_int;
                (view.s, view.slen) = (NonNull::new(self.texts.as_mut_ptr()), NonNull::new(self.lengths.as_mut_ptr()));
            }
            SVEC_F64 => (view.kind, view.f) = (SIFT_CELL_F8 as c_int, NonNull::new(v.data.cast())),
            _ => (view.kind, view.i) = (SIFT_CELL_INT as c_int, NonNull::new(v.data.cast())),
        }
        view
    }
}
struct HybridViews {
    views: Vec<ColViewC>,
    buffers: Vec<ViewBuf>,
    kept: [u64; SIFT_VEC_WORDS],
    score: [f32; SIFT_VEC_LEN],
}
impl HybridViews {
    fn new(source: &HybridSource<'_>) -> Self {
        let last = source.columns.iter().map(|column| column.leaf).max().unwrap_or(0);
        Self {
            views: vec![ColViewC::default(); last as usize + 1],
            buffers: source.columns.iter().map(|_| ViewBuf::default()).collect(),
            kept: [0; SIFT_VEC_WORDS],
            score: [0.0; SIFT_VEC_LEN],
        }
    }
    /// Gives the live rows of a batch that the bridge keeps to the sink.
    fn offer(
        &mut self,
        source: &HybridSource<'_>,
        batch: &HybridBatch<'_>,
        sink: &mut impl FnMut(&SiftHybridBatchC) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let mut live = first_rows(batch.n);
        for (word, &given) in live.iter_mut().zip(batch.mask.unwrap_or_default()) {
            *word &= given;
        }
        let mut hb = SiftHybridBatchC {
            tid: batch.rows.as_ptr(),
            live: live.as_ptr(),
            n: batch.n as c_int,
            exact_vis: true,
            ..Default::default()
        };
        if let Some(kept) = source.bridge_probe(batch, &live, &mut self.kept, &mut self.score) {
            if kept == 0 {
                return Ok(());
            }
            (hb.score, hb.live) = (self.score.as_ptr(), self.kept.as_ptr());
        }
        if source.heap_decides {
            hb.maybe = hb.live;
        }
        self.views.fill(ColViewC::default());
        for (column, buffer) in source.columns.iter().zip(&mut self.buffers) {
            let vector = column.slot.map(|slot| &batch.columns[slot]);
            self.views[column.leaf as usize] = buffer.view(vector, batch.n);
        }
        hb.cols = self.views.as_ptr().cast();
        sink(&hb)
    }
}
/// # Safety
/// `s` is a live hybrid scan, and `sink` takes its batches.
pub(crate) unsafe fn sift_rs_f1_hybrid_scan(
    s: &sift_pg_agg_exec::abi::spec::CSiftHybridScan,
    mut sink: impl FnMut(&SiftHybridBatchC) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let cx = PgMemCtx::growing(McxtRef::from_raw(crate::pg::mcxt_current()), c"sift f1 hybrid scan")?;
        let mut batch_cx = PgMemCtx::growing(cx.mcxt(), c"sift f1 hybrid batch")?;
        let _in_cx = PgMcxtGuard::switch(cx.mcxt().as_ptr());
        let source = HybridSource::open(s, cx.mcxt())?;
        let (mut views, mut roots) = (HybridViews::new(&source), Box::new([0; SIFT_VEC_LEN]));
        let read = (|| {
            while let Some(batch) = source.next(&mut roots)? {
                let in_batch = PgMcxtGuard::switch(batch_cx.mcxt().as_ptr());
                views.offer(&source, &batch, &mut sink)?;
                drop(in_batch);
                batch_cx.reset()?;
            }
            Ok(())
        })();
        let closed = source.close();
        read.and(closed)
    }
}
/* ---- Hybrid TombstoneFold ---- */
/// The values of a fold column, in the form that its type has in a batch.
enum FoldValues {
    Floats(Vec<f64>),
    Texts(Vec<SiftStrViewC>),
    Ints(Vec<i64>),
}
struct FoldColumn {
    attno: c_int,
    leaf: c_int,
    scale: c_int,
    values: FoldValues,
    valid: [u64; SIFT_VEC_WORDS],
    vector: SiftVecC,
}
impl FoldColumn {
    fn new(vector: SiftVecC, attno: c_int, leaf: c_int, scale: c_int) -> Self {
        let values = match vector.r#type as u32 {
            SVEC_F64 => FoldValues::Floats(vec![0.0; SIFT_VEC_LEN]),
            SVEC_STRVIEW => FoldValues::Texts(vec![SiftStrViewC::default(); SIFT_VEC_LEN + 1]),
            _ => FoldValues::Ints(vec![0; SIFT_VEC_LEN]),
        };
        Self { attno, leaf, scale, values, valid: [0; SIFT_VEC_WORDS], vector }
    }
    fn vector(&mut self, n: usize, all_valid: bool) -> SiftVecC {
        let data = match &mut self.values {
            FoldValues::Floats(values) => values.as_mut_ptr().cast(),
            FoldValues::Texts(values) => values.as_mut_ptr().cast(),
            FoldValues::Ints(values) => values.as_mut_ptr().cast(),
        };
        SiftVecC { data, valid: self.valid.as_mut_ptr(), len: n as u16, all_valid, dense: true, ..self.vector }
    }
    fn fill_scores(&mut self, score: &[f32], n: usize) -> SiftVecC {
        if let FoldValues::Floats(values) = &mut self.values {
            values[..n].fill(0.0);
            for (value, &score) in values.iter_mut().zip(score) {
                *value = f64::from(score);
            }
        }
        self.vector(n, true)
    }
    /// The rows `off..off + n` of a view.
    ///
    /// # Safety
    /// The pointers of `view` that its kind uses have at least `off + n` rows.
    unsafe fn fill(&mut self, view: &ColViewC, off: usize, n: usize) -> Result<SiftVecC, SiftError> {
        unsafe {
            let (ints, isnull) = (
                view.i.map_or(&[][..], |p| opt_slice(p.as_ptr().add(off), n)),
                view.isnull.map_or(&[][..], |p| opt_slice(p.as_ptr().add(off), n)),
            );
            match &mut self.values {
                FoldValues::Floats(values) => {
                    values[..n].copy_from_slice(view.f.map_or(&[][..], |p| opt_slice(p.as_ptr().add(off), n)))
                }
                FoldValues::Texts(values) => {
                    let texts = view
                        .s
                        .map_or(&[][..], |p| opt_slice(p.as_ptr().add(off), n))
                        .iter()
                        .zip(view.slen.map_or(&[][..], |p| opt_slice(p.as_ptr().add(off), n)));
                    for (value, (&text, &len)) in values.iter_mut().zip(texts) {
                        *value = SiftStrViewC::make(
                            text.map_or(&[][..], |p| crate::guard::opt_slice(p.as_ptr().cast(), len as usize)),
                        );
                    }
                }
                FoldValues::Ints(values) if self.vector.r#type as u32 == SVEC_DATUM => {
                    for (row, (value, &int)) in values.iter_mut().zip(ints).enumerate() {
                        let null = isnull.get(row).copied().unwrap_or(false);
                        *value = if null { 0 } else { scaled_numeric(int, self.scale)? as i64 };
                    }
                }
                FoldValues::Ints(values) => values[..n].copy_from_slice(ints),
            }
            if view.isnull.is_none() {
                return Ok(self.vector(n, true));
            }
            valid_from_nulls(isnull, &mut self.valid);
            Ok(self.vector(n, false))
        }
    }
}
/// The rows of a hybrid scan on their way into an aggregate.
pub(crate) struct HybFoldState<'a> {
    fold: RowFold,
    recheck: Option<Box<dyn FnMut(u64) -> bool>>,
    columns: Vec<FoldColumn>,
    /// The columns that the scan has to bring.
    wanted: Vec<SiftAggFoldColC>,
    _cx: PgMemCtx<'a>,
}
/// # Safety
/// The pointers are those of a live aggregate over `heap` or `index`, and outlive the state.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_hyb_fold_begin<'a>(
    parent: McxtRef<'a>,
    spec: &sift_pg_agg_exec::abi::spec::CSiftAggSpec,
    g: &mut sift_pg_agg_exec::group::abi::CSiftAggGroup,
    heap: &HostRel,
    index: Option<&HostRel>,
    stats: &mut sift_pg_agg_exec::abi::spec::CSiftAggScanStats,
    recheck: Option<Box<dyn FnMut(u64) -> bool>>,
) -> Result<Box<HybFoldState<'a>>, SiftError> {
    unsafe {
        let cx = PgMemCtx::growing(parent, c"sift f1 hybrid fold")?;
        let in_cx = PgMcxtGuard::switch(cx.mcxt().as_ptr());
        let opened = open_row_fold(spec, g, heap, index, stats, cx.mcxt());
        drop(in_cx);
        let (fold, inputs) = opened?;
        let wanted = inputs.iter().filter_map(|input| input.wanted).collect();
        let columns = inputs.into_iter().map(|input| {
            let vector = SiftVecC {
                r#type: input.kind,
                typid: input.typid,
                scale: input.stored_scale as i16,
                ..SiftVecC::default()
            };
            FoldColumn::new(vector, input.attno, input.leaf, input.stored_scale)
        });
        let state = HybFoldState { _cx: cx, fold, recheck, columns: columns.collect(), wanted };
        Ok(Box::new(state))
    }
}
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_cols(
    state: *const sift_abi::handles::SiftAggScan,
    n_out: *mut c_int,
) -> *const SiftAggFoldColC {
    unsafe {
        let st = &*state.cast::<HybFoldState<'_>>();
        *n_out = st.wanted.len() as c_int;
        st.wanted.as_ptr()
    }
}
impl HybFoldState<'_> {
    pub(crate) fn leaves(&self) -> usize {
        self.columns.iter().map(|column| column.leaf + 1).max().unwrap_or(0).max(0) as usize
    }
    pub(crate) unsafe fn batch(
        &mut self,
        tags: &[u64],
        live: &[u64],
        maybe: Option<&[u64]>,
        views: &[ColViewC],
        score: &[f32],
    ) -> Result<(), SiftError> {
        let total = tags.len();
        let st = self;
        let mut vectors = Vec::with_capacity(st.columns.len());
        unsafe {
            for off in (0..total).step_by(SIFT_VEC_LEN) {
                let n = SIFT_VEC_LEN.min(total - off);

                let doubtful = maybe
                    .zip(st.recheck.as_mut())
                    .map(|(maybe, recheck)| (maybe, tags, recheck.as_mut() as &mut dyn FnMut(u64) -> bool));
                let mask = fold_mask(off, n, live, doubtful);
                vectors.clear();
                for column in &mut st.columns {
                    vectors.push(if column.attno == SIFT_AGG_SCORE_ATTNO {
                        column.fill_scores(if score.is_empty() { &[] } else { &score[off..off + n] }, n)
                    } else {
                        column.fill(&views[column.leaf as usize], off, n)?
                    });
                }
                st.fold.add(&mut vectors, &mask, &tags[off..], n)?;
            }
            Ok(())
        }
    }
}
/* ---- Scope key_members ---- */
/// The members of `keys` in a scope: for each key its own when `by_key`, else those of all of them.
///
/// # Safety
/// The relations are open, `snap` is a live snapshot, `keys` has `nkeys` values, and `out` and `router` have a slot for each group.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f1_scope_key_members(
    heap: &HostRel,
    rel: &HostRel,
    ord: c_int,
    snap: Option<&sift_abi::HostSnap>,
    key_type: u32,
    keys: &[usize],
    member_type: u32,
    by_key: bool,
    out: &mut [SiftScopeMembersC],
) -> Result<(), SiftError> {
    unsafe {
        let codes: Vec<i64> = keys.iter().map(|&key| scope_key_code(key_type, key)).collect();
        let groups: Vec<&[i64]> = if by_key { codes.chunks(1).collect() } else { vec![&codes] };
        for (group, slot) in groups.into_iter().zip(out) {
            let pairs = scope_key_pairs(&*heap.as_ptr(), &*rel.as_ptr(), ord, snap, group)?;
            let runs = || pairs.chunk_by(|a, b| a.member == b.member);
            let members: Vec<usize> = runs().map(|run| scope_key_datum(member_type, run[0].member)).collect();
            let counts: Vec<u32> = runs().map(|run| run.len() as u32).collect();
            slot.n = members.len() as u32;
            let cx = McxtRef::from_raw(crate::pg::mcxt_current());
            slot.member = NonNull::new(cx.alloc_slice(&members)?.as_mut_ptr());
            slot.nkeys = NonNull::new(cx.alloc_slice(&counts)?.as_mut_ptr());
        }
        Ok(())
    }
}
