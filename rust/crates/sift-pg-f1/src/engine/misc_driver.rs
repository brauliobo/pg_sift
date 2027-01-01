use crate::abi::src::SiftVecC;
use crate::common::host_out;
use crate::consts::SIFT_AGG_SCORE_ATTNO;
use crate::engine::cube_abi::zero_vec;
use crate::engine::misc_orch::{first_rows, fold_mask, nulls_from_valid, text_parts, valid_from_nulls};
use crate::engine::pg::hyb_scope::{
    HybridBatch, HybridSource, RowFold, open_row_fold, scaled_numeric, scope_key_code, scope_key_datum, scope_key_pairs,
};
use crate::engine::preagg_orch::SiftStrViewC;
use crate::engine::stored::Scratch;
use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_DATUM, SVEC_F64, SVEC_STRVIEW,
};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard};
/// C-ABI mirror of `ColView` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColViewC {
    pub kind: c_int,
    pub _pad0: c_int,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub keyp: *const bool,
    pub xpay: *const *const c_char,
    pub xplen: *const u32,
    pub dcode: *const u32,
    pub dict: *const c_void,
}
impl Default for ColViewC {
    fn default() -> Self {
        Self {
            kind: 0,
            _pad0: 0,
            i: ptr::null(),
            f: ptr::null(),
            s: ptr::null(),
            slen: ptr::null(),
            isnull: ptr::null(),
            tag: ptr::null(),
            keyp: ptr::null(),
            xpay: ptr::null(),
            xplen: ptr::null(),
            dcode: ptr::null(),
            dict: ptr::null(),
        }
    }
}
pub use crate::scope::SiftScopePairC;
pub use sift_pg_agg_exec::abi::spec::{CSiftAggFoldCol as SiftAggFoldColC, CSiftHybridBatch as SiftHybridBatchC};
/// C-ABI mirror of `SiftScopeMembers` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeMembersC {
    pub n: u32,
    pub _pad: u32,
    pub member: *mut usize,
    pub nkeys: *mut u32,
}
sift_pg_base::pg_status! {
    fn sift_cpg_src_vet_call(s: *mut c_void, bits: *mut u64);
    fn sift_cpg_src_bridge_probe(s: *mut c_void, tag: *const u64, live: *const u64, n: c_int, kept_out: *mut c_int);
}
/* ---- Hybrid Scan ---- */
/// The parts of a column that a view cannot point to in the batch itself.
#[derive(Default)]
struct ViewBuf {
    isnull: Vec<bool>,
    texts: Vec<*const c_char>,
    lengths: Vec<u32>,
    tag: Vec<u8>,
}
impl ViewBuf {
    /// The view of a column of `n` rows, all null when the source does not have it.
    fn view(&mut self, column: Option<&SiftVecC>, n: usize) -> ColViewC {
        let Some(v) = column else {
            self.isnull = vec![true; n];
            self.tag = vec![1; n];
            let (isnull, tag) = (self.isnull.as_ptr(), self.tag.as_ptr());
            return ColViewC { kind: SIFT_CELL_INT as c_int, isnull, tag, ..ColViewC::default() };
        };
        let mut view = ColViewC::default();
        if !v.all_valid {
            self.isnull.clear();
            self.isnull.resize(n, false);
            if !v.valid.is_null() {
                nulls_from_valid(unsafe { opt_slice(v.valid, n.div_ceil(64)) }, &mut self.isnull);
            }
            view.isnull = self.isnull.as_ptr();
        }
        match v.r#type as u32 {
            SVEC_STRVIEW => {
                let data: *const SiftStrViewC = v.data.cast();
                let texts = unsafe { opt_slice(data, n) };
                (self.texts, self.lengths) = texts.iter().map(text_parts).unzip();
                view.kind = SIFT_CELL_STR as c_int;
                (view.s, view.slen) = (self.texts.as_ptr(), self.lengths.as_ptr());
            }
            SVEC_F64 => (view.kind, view.f) = (SIFT_CELL_F8 as c_int, v.data.cast()),
            _ => (view.kind, view.i) = (SIFT_CELL_INT as c_int, v.data.cast()),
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
    fn new(source: &HybridSource) -> Self {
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
        source: &HybridSource,
        batch: &HybridBatch<'_>,
        sink: &mut impl FnMut(&SiftHybridBatchC) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let mut live = first_rows(batch.n);
        for (word, &given) in live.iter_mut().zip(batch.mask.unwrap_or_default()) {
            *word &= given;
        }
        let mut hb = SiftHybridBatchC {
            tid: batch.rows,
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
        let cx = create_context(ptr::null_mut(), c"sift f1 hybrid scan", false)?;
        let scanned = (|| {
            let mut batch_cx = Scratch::new(cx, c"sift f1 hybrid batch")?;
            let _in_cx = PgMcxtGuard::switch(cx);
            let source = HybridSource::open(s, McxtRef::from_raw(cx))?;
            let (mut views, mut roots) = (HybridViews::new(&source), Box::new([0; SIFT_VEC_LEN]));
            let read = (|| {
                while let Some(batch) = source.next(&mut roots)? {
                    let in_batch = PgMcxtGuard::switch(batch_cx.as_ptr());
                    views.offer(&source, &batch, &mut sink)?;
                    drop(in_batch);
                    batch_cx.reset()?;
                }
                Ok(())
            })();
            let closed = source.close();
            read.and(closed)
        })();
        let deleted = host_mcxt_delete(cx);
        scanned.and(deleted)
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
/// A nullable pointer of a view as the values of its rows, none when it is null.
unsafe fn rows_of<'a, T>(values: *const T, off: usize, n: usize) -> &'a [T] {
    unsafe { opt_slice(values, off + n) }.get(off..).unwrap_or_default()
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
            let (ints, isnull) = (rows_of(view.i, off, n), rows_of(view.isnull, off, n));
            match &mut self.values {
                FoldValues::Floats(values) => values[..n].copy_from_slice(rows_of(view.f, off, n)),
                FoldValues::Texts(values) => {
                    let texts = rows_of(view.s, off, n).iter().zip(rows_of(view.slen, off, n));
                    for (value, (&text, &len)) in values.iter_mut().zip(texts) {
                        *value = SiftStrViewC::make(text.cast(), len);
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
            if view.isnull.is_null() {
                return Ok(self.vector(n, true));
            }
            valid_from_nulls(isnull, &mut self.valid);
            Ok(self.vector(n, false))
        }
    }
}
/// The rows of a hybrid scan on their way into an aggregate.
struct HybFoldState {
    cx: *mut HostMemCtx,
    fold: RowFold,
    recheck: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    recheck_arg: *mut c_void,
    columns: Vec<FoldColumn>,
    /// The columns that the scan has to bring.
    wanted: Vec<SiftAggFoldColC>,
}
/// # Safety
/// The pointers are those of a live aggregate over `heap` or `index`, and outlive the state.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_hyb_fold_begin(
    spec: *const sift_pg_agg_exec::abi::spec::CSiftAggSpec,
    g: *mut sift_pg_agg_exec::group::abi::CSiftAggGroup,
    heap: &HostRel,
    index: Option<&HostRel>,
    stats: *mut sift_pg_agg_exec::abi::spec::CSiftAggScanStats,
    recheck: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    recheck_arg: *mut c_void,
) -> Result<*mut sift_abi::handles::SiftAggScan, SiftError> {
    unsafe {
        let cx = create_context(ptr::null_mut(), c"sift f1 hybrid fold", false)?;
        let in_cx = PgMcxtGuard::switch(cx);
        let opened = open_row_fold(&*spec, &mut *g, &*heap.as_ptr(), index, &mut *stats, McxtRef::from_raw(cx));
        drop(in_cx);
        let (fold, inputs) = opened?;
        let wanted = inputs.iter().filter_map(|input| input.wanted).collect();
        let columns = inputs.into_iter().map(|input| {
            let vector =
                SiftVecC { r#type: input.kind, typid: input.typid, scale: input.stored_scale as i16, ..zero_vec() };
            FoldColumn::new(vector, input.attno, input.leaf, input.stored_scale)
        });
        let state = HybFoldState { cx, fold, recheck, recheck_arg, columns: columns.collect(), wanted };
        Ok(Box::into_raw(Box::new(state)).cast())
    }
}
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_cols(
    state: *const sift_abi::handles::SiftAggScan,
    n_out: *mut c_int,
) -> *const SiftAggFoldColC {
    unsafe {
        let st = &*state.cast::<HybFoldState>();
        *n_out = st.wanted.len() as c_int;
        st.wanted.as_ptr()
    }
}
/// # Safety
/// `state` is a live fold of `sift_rs_f1_hyb_fold_begin`. The other pointers are null or have `total` rows, `views` one view for each leaf up to the last wanted one.
pub unsafe fn sift_rs_f1_hyb_fold_batch(
    state: *mut sift_abi::handles::SiftAggScan,
    tid: *const u64,
    live: *const u64,
    maybe: *const u64,
    views: *const ColViewC,
    score: *const f32,
    total: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let st = &mut *state.cast::<HybFoldState>();
        let total = total.max(0) as usize;
        let (tags, live) = (opt_slice(tid, total), opt_slice(live, total.div_ceil(64)));
        let maybe = (!maybe.is_null()).then(|| opt_slice(maybe, total.div_ceil(64)));
        let leaves = st.columns.iter().map(|column| column.leaf + 1).max().unwrap_or(0).max(0) as usize;
        let (views, arg) = (opt_slice(views, leaves), st.recheck_arg);
        for off in (0..total).step_by(SIFT_VEC_LEN) {
            let n = SIFT_VEC_LEN.min(total - off);
            let mut recheck = st.recheck.map(|recheck| move |tag| recheck(arg, tag));
            let doubtful = maybe
                .zip(recheck.as_mut())
                .map(|(maybe, recheck)| (maybe, tags, recheck as &mut dyn FnMut(u64) -> bool));
            let mask = fold_mask(off, n, live, doubtful);
            let mut vectors = Vec::with_capacity(st.columns.len());
            for column in &mut st.columns {
                vectors.push(if column.attno == SIFT_AGG_SCORE_ATTNO {
                    column.fill_scores(rows_of(score, off, if score.is_null() { 0 } else { n }), n)
                } else {
                    column.fill(&views[column.leaf as usize], off, n)?
                });
            }
            st.fold.add(&mut vectors, &mask, &tags[off..], n)?;
        }
        Ok(())
    }
}
/// # Safety
/// `state` is null or a fold of `sift_rs_f1_hyb_fold_begin` that nobody uses any more.
pub(crate) unsafe fn sift_rs_f1_hyb_fold_end(state: *mut sift_abi::handles::SiftAggScan) -> Result<(), SiftError> {
    unsafe {
        let Some(st) = sift_pg_base::guard::take_raw_box(state.cast::<HybFoldState>()) else {
            return Ok(());
        };
        host_mcxt_delete(st.cx)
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
    keys: *const usize,
    nkeys: c_int,
    member_type: u32,
    by_key: bool,
    out: *mut SiftScopeMembersC,
    router: *mut *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let keys = opt_slice(keys, nkeys.max(0) as usize);
        let codes: Vec<i64> = keys.iter().map(|&key| scope_key_code(key_type, key)).collect();
        let groups: Vec<&[i64]> = if by_key { codes.chunks(1).collect() } else { vec![&codes] };
        let slots = opt_slice_mut(out, groups.len()).iter_mut().zip(opt_slice_mut(router, groups.len()));
        for (group, (slot, router)) in groups.into_iter().zip(slots) {
            let pairs = scope_key_pairs(&*heap.as_ptr(), &*rel.as_ptr(), ord, snap, group)?;
            let runs = || pairs.chunk_by(|a, b| a.member == b.member);
            let members: Vec<usize> = runs().map(|run| scope_key_datum(member_type, run[0].member)).collect();
            let counts: Vec<u32> = runs().map(|run| run.len() as u32).collect();
            slot.n = members.len() as u32;
            let cx = McxtRef::from_raw(crate::root::pg_callbacks::cur_mcxt());
            slot.member = cx.alloc_slice(&members)?.as_mut_ptr();
            slot.nkeys = cx.alloc_slice(&counts)?.as_mut_ptr();
            *router = ptr::null();
        }
        Ok(())
    }
}
/* ---- SiftF1Src vet, bridge_narrow ---- */
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_src_vet(
    s: *mut c_void,
    n: c_int,
    unit_nrow: c_int,
    vet_from: c_int,
    ords: *const u32,
    b_mask: *const u64,
    s_mask: *mut u64,
    out_any: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let nu = n.max(0) as usize;
        let words = (nu + 63) / 64;
        if b_mask != s_mask.cast_const() {
            let b_sl = opt_slice(b_mask, words);
            let s_sl = opt_slice_mut(s_mask, words);
            for (w, slot) in s_sl.iter_mut().enumerate() {
                let mut m = u64::MAX;
                if w + 1 == words && (nu & 63) != 0 {
                    m = (1u64 << (nu & 63)) - 1;
                }
                if !b_sl.is_empty() {
                    m &= b_sl[w];
                }
                *slot = m;
            }
        }
        let s_sl = opt_slice_mut(s_mask, words);
        let uwords = crate::abi::ws::col_nwords(unit_nrow.max(0) as usize);
        let mut bits = vec![0u64; uwords.max(1)];
        let vf = vet_from.max(0) as usize;
        let ords_sl = opt_slice(ords, nu.saturating_sub(vf));
        for r in vf..nu {
            if ((s_sl[r >> 6] >> (r & 63)) & 1) != 0 {
                let o = ords_sl[r - vf] as usize;
                bits[o >> 6] |= 1u64 << (o & 63);
            }
        }
        host_result!(sift_cpg_src_vet_call(s, bits.as_mut_ptr()))?;
        for r in vf..nu {
            let o = ords_sl[r - vf] as usize;
            if ((bits[o >> 6] >> (o & 63)) & 1) == 0 {
                s_sl[r >> 6] &= !(1u64 << (r & 63));
            }
        }
        let left = s_sl.iter().fold(0u64, |acc, &w| acc | w);
        *out_any = left != 0;
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_src_bridge_narrow(
    s: *mut c_void,
    n: c_int,
    tag: *const u64,
    score_col: c_int,
    score_src: *const f32,
    score_dst: *mut f64,
    score_valid: *mut u64,
    out_kept: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let nu = n.max(0) as usize;
            let words = (nu + 63) / 64;
            let mut live = [u64::MAX; SIFT_VEC_WORDS];
            if (nu & 63) != 0 && words > 0 {
                live[words - 1] = (1u64 << (nu & 63)) - 1;
            }
            let kept = host_out(0i32, |output, err| sift_cpg_src_bridge_probe(s, tag, live.as_ptr(), n, output, err))?;
            if kept > 0 && score_col >= 0 {
                for (d, &src) in opt_slice_mut(score_dst, nu).iter_mut().zip(opt_slice(score_src, nu)) {
                    *d = f64::from(src);
                }
                opt_slice_mut(score_valid, words).copy_from_slice(&live[..words]);
            }
            *out_kept = kept;
            Ok(())
        };
        crate::guard::run_ffi(eb, _f)
    }
}
