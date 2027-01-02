use crate::abi::vec::SVEC_F64;
use crate::c::sift_host_free;
use crate::common::{pg_alloc_bytes, pg_realloc_bytes};

use crate::abi::svec_typed::SvecSlice;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::views::VecView;
use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::{MaybeUninit, align_of, size_of};
use core::ptr;
use sift_abi::float::f8_takes;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
const SIFT_STREAM_NO_LIMIT: u64 = u64::MAX;
pub use sift_abi::ffi::CSiftI128;
/// C-ABI mirror of `SiftStreamBatch` (size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStreamBatch {
    pub n: u16,
    pub keys: *const *const CSiftVec,
    pub nvals: i32,
    pub val: *const *const CSiftVec,
    pub filter: *const *const u64,
    pub mask: *const u64,
}
/// C-ABI mirror of `SiftStreamVal` (size 80, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStreamVal {
    pub n: u64,
    pub n_nan: u64,
    pub sum: CSiftI128,
    pub min: i64,
    pub max: i64,
    pub fsum: f64,
    pub fsum_overflow: bool,
    pub fmin: f64,
    pub fmax: f64,
}
/// C-ABI mirror of `SiftStreamGroup` (size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStreamGroup {
    pub key: *mut i64,
    pub key_nulls: *mut bool,
    pub rows: u64,
    pub v: *mut CSiftStreamVal,
}
/// C-ABI mirror of `SiftStreamRow` (size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStreamRow {
    key: *mut i64,
    key_nulls: *mut bool,
    val: i64,
    val_null: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct StreamSource {
    pub(crate) next: Option<unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool>,
    pub(crate) src: *mut c_void,
}
/// C-ABI mirror of `SiftPartCursor` (size 72).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartCursor {
    source: StreamSource,
    batch: CSiftStreamBatch,
    pos: u16,
    live: bool,
}
/// C-ABI mirror of `SiftStreamExec` (size 216).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftStreamExec {
    cursors: *mut CSiftPartCursor,
    n_parts: u32,
    nkeys: i32,
    nvals: i32,
    scratch: [CSiftStreamRow; 3],
    descending: bool,
    rows_mode: bool,
    done: bool,
    cur_group: CSiftStreamGroup,
    has_cur_group: bool,
    offset_count: u64,
    limit_count: u64,
    emitted: u64,
    output: StreamEmitCallbacks,
}
#[repr(C)]
#[derive(Debug)]
pub(crate) struct StreamEmitCallbacks {
    pub(crate) emit_group: Option<unsafe extern "C" fn(*mut c_void, *const CSiftStreamGroup)>,
    pub(crate) emit_row: Option<unsafe extern "C" fn(*mut c_void, *const CSiftStreamRow)>,
    pub(crate) arg: *mut c_void,
}
sift_pg_base::from_zeros!(CSiftStreamExec, CSiftStreamBatch, CSiftStreamVal);
#[inline]
fn fold_f64(v: &mut CSiftStreamVal, x: f64) {
    if v.n == 0 {
        v.fsum = x;
        v.fmin = x;
        v.fmax = x;
    } else {
        let sum = v.fsum + x;
        v.fsum_overflow |= sum.is_infinite() && !v.fsum.is_infinite() && !x.is_infinite();
        v.fsum = sum;
        if f8_takes(x, v.fmin, true) {
            v.fmin = x;
        }
        if f8_takes(x, v.fmax, false) {
            v.fmax = x;
        }
    }
    v.n += 1;
}
#[inline]
fn fold_i64(v: &mut CSiftStreamVal, x: i64) {
    if v.n == v.n_nan {
        v.min = x;
        v.max = x;
    } else {
        if x < v.min {
            v.min = x;
        }
        if x > v.max {
            v.max = x;
        }
    }
    v.n += 1;
    let cur = ((v.sum.hi as i128) << 64) | i128::from(v.sum.lo);
    let next = cur.wrapping_add(i128::from(x));
    v.sum.lo = next as u64;
    v.sum.hi = (next >> 64) as i64;
}
/// A vector of a batch with its type resolved once for all rows.
type Col<'a> = (VecView<'a>, Option<SvecSlice<'a>>);
struct BatchCols<'a> {
    keys: Vec<Col<'a>>,
    vals: Vec<Option<Col<'a>>>,
}
fn scalar_at(col: &Col<'_>, r: usize) -> Result<i64, sift_host::SiftError> {
    col.1
        .as_ref()
        .and_then(|s| s.scalar(r))
        .ok_or_else(|| sift_host::SiftError::invariant("invalid scalar vector lane"))
}
impl CSiftPartCursor {
    /// # Safety
    /// The batch holds `nkeys` key vectors and `nvals` value vectors, which stay until the next batch.
    fn cols<'a>(&self, nkeys: usize) -> BatchCols<'a> {
        let b = &self.batch;
        let n = usize::from(b.n);
        // SAFETY: as the caller promises.
        unsafe {
            let open = |v: &'a CSiftVec| {
                let view = VecView::with_len(v, n);
                (view, view.typed())
            };
            let keys = opt_slice(b.keys, nkeys).iter().map(|&v| open(&*v)).collect();
            let vals = opt_slice(b.val, b.nvals.max(0) as usize).iter().map(|&v| v.as_ref().map(open)).collect();
            BatchCols { keys, vals }
        }
    }
    #[inline]
    fn row_active(&self, r: usize) -> bool {
        // SAFETY: `self.batch` was populated by the cursor's registered `next` callback.
        let mask = unsafe { opt_slice(self.batch.mask, sift_vec::VEC_WORDS) };
        mask.get(r >> 6).is_none_or(|&w| ((w >> (r & 63)) & 1) != 0)
    }
    fn batch_row(cols: &BatchCols<'_>, r: usize, out: &mut CSiftStreamRow) -> Result<(), sift_host::SiftError> {
        let nkeys = cols.keys.len();
        // SAFETY: `out` has `nkeys` slots.
        let (ok, on) = unsafe { (opt_slice_mut(out.key, nkeys), opt_slice_mut(out.key_nulls, nkeys)) };
        for (i, key) in cols.keys.iter().enumerate() {
            let isnull = !key.0.is_valid(r);
            on[i] = isnull;
            ok[i] = if isnull { 0 } else { scalar_at(key, r)? };
        }
        match cols.vals.first().and_then(Option::as_ref) {
            Some(v0) if v0.0.ty() != SVEC_F64 && v0.0.is_valid(r) => {
                (out.val_null, out.val) = (false, scalar_at(v0, r)?)
            }
            _ => (out.val_null, out.val) = (true, 0),
        }
        Ok(())
    }
    fn head(&mut self, nkeys: usize, out: &mut CSiftStreamRow) -> Result<bool, sift_host::SiftError> {
        while self.live {
            while self.pos < self.batch.n && !self.row_active(usize::from(self.pos)) {
                self.pos += 1;
            }
            if self.pos < self.batch.n {
                // SAFETY: the batch that the source filled.
                let cols = self.cols(nkeys);
                Self::batch_row(&cols, usize::from(self.pos), out)?;
                return Ok(true);
            }
            self.pos = 0;
            self.batch.n = 0;
            self.live = if let Some(next_fn) = self.source.next {
                // SAFETY: `next_fn` and `self.source.src` were registered via `sift_rs_stream_add_source`.
                unsafe { crate::leaf::direct::try_pg(|| next_fn(self.source.src.cast(), &mut self.batch))? }
            } else {
                false
            };
        }
        Ok(false)
    }
}
impl CSiftStreamExec {
    #[inline]
    fn cursors(&self) -> &[CSiftPartCursor] {
        // SAFETY: `self.cursors` holds `self.n_parts` initialized cursors.
        unsafe { opt_slice(self.cursors, self.n_parts as usize) }
    }
    #[inline]
    fn cursors_mut(&mut self) -> &mut [CSiftPartCursor] {
        // SAFETY: `self.cursors` holds `self.n_parts` initialized cursors.
        unsafe { opt_slice_mut(self.cursors, self.n_parts as usize) }
    }
    fn row_cmp(&self, a: &CSiftStreamRow, b: &CSiftStreamRow) -> Ordering {
        let nkeys = self.nkeys as usize;
        // SAFETY: `scratch` rows are allocated with `nkeys` elements in `sift_rs_stream_init`.
        let (ak, an, bk, bn) = unsafe {
            (
                opt_slice(a.key, nkeys),
                opt_slice(a.key_nulls, nkeys),
                opt_slice(b.key, nkeys),
                opt_slice(b.key_nulls, nkeys),
            )
        };
        let mut ord = Ordering::Equal;
        for i in 0..nkeys {
            if an[i] != bn[i] {
                ord = if an[i] { Ordering::Greater } else { Ordering::Less };
                break;
            }
            if !an[i] && ak[i] != bk[i] {
                ord = ak[i].cmp(&bk[i]);
                break;
            }
        }
        if self.descending { ord.reverse() } else { ord }
    }
    #[inline]
    fn finish_one(&mut self) {
        self.emitted = self.emitted.wrapping_add(1);
        if self.limit_count != SIFT_STREAM_NO_LIMIT
            && self.emitted >= self.offset_count.saturating_add(self.limit_count)
        {
            self.done = true;
        }
    }
    fn group_close(&mut self) -> Result<(), sift_host::SiftError> {
        if !self.has_cur_group {
            return Ok(());
        }
        self.has_cur_group = false;
        if self.emitted >= self.offset_count
            && let Some(emit_fn) = self.output.emit_group
        {
            // SAFETY: `emit_group`/`arg` and `cur_group` are live per `sift_rs_stream_init`.
            unsafe { crate::leaf::direct::try_pg(|| emit_fn(self.output.arg.cast(), &self.cur_group))? };
        }
        self.finish_one();
        Ok(())
    }
    fn group_is(&self, r: &CSiftStreamRow) -> bool {
        let nkeys = self.nkeys as usize;
        // SAFETY: `cur_group` and `scratch` rows are allocated with `nkeys` elements in `sift_rs_stream_init`.
        let (gk, gn, rk, rn) = unsafe {
            (
                opt_slice(self.cur_group.key, nkeys),
                opt_slice(self.cur_group.key_nulls, nkeys),
                opt_slice(r.key, nkeys),
                opt_slice(r.key_nulls, nkeys),
            )
        };
        gk == rk && gn == rn
    }
    fn group_open(&mut self, r: &CSiftStreamRow) {
        let (nkeys, nvals) = (self.nkeys as usize, self.nvals as usize);
        self.cur_group.rows = 0;
        // SAFETY: `cur_group` and `r` buffers are allocated with `nkeys`/`nvals` elements in `sift_rs_stream_init`.
        unsafe {
            sift_pg_base::zero::zero_slice(self.cur_group.v, nvals);
            opt_slice_mut(self.cur_group.key, nkeys).copy_from_slice(opt_slice(r.key, nkeys));
            opt_slice_mut(self.cur_group.key_nulls, nkeys).copy_from_slice(opt_slice(r.key_nulls, nkeys));
        }
        self.has_cur_group = true;
    }
    fn fold_slots(&mut self, c_idx: usize, cols: &BatchCols<'_>, r: usize) -> Result<(), sift_host::SiftError> {
        let b = self.cursors()[c_idx].batch;
        let nvals = cols.vals.len();
        // SAFETY: `b.filter`/`cur_group.v` hold one entry for each value vector; non-null filter masks hold `VEC_WORDS` words.
        unsafe {
            let filters = (!b.filter.is_null()).then(|| opt_slice(b.filter, nvals));
            let accs = opt_slice_mut(self.cur_group.v, nvals);
            for (s, value) in cols.vals.iter().enumerate() {
                let fmask = filters.map_or(ptr::null(), |fs| fs[s]);
                if opt_slice(fmask, sift_vec::VEC_WORDS).get(r >> 6).is_some_and(|&w| ((w >> (r & 63)) & 1) == 0) {
                    continue;
                }
                let sv = &mut accs[s];
                match value {
                    None => sv.n += 1,
                    Some(v) if v.0.is_nan(r) => (sv.n, sv.n_nan) = (sv.n + 1, sv.n_nan + 1),
                    Some(v) if !v.0.is_valid(r) => continue,
                    Some(v) if v.0.ty() == SVEC_F64 => fold_f64(sv, f64::from_bits(scalar_at(v, r)? as u64)),
                    Some(v) => fold_i64(sv, scalar_at(v, r)?),
                }
            }
        }
        Ok(())
    }
    fn feed(
        &mut self,
        c_idx: usize,
        cols: &BatchCols<'_>,
        br: usize,
        r: &CSiftStreamRow,
    ) -> Result<(), sift_host::SiftError> {
        if self.rows_mode {
            if self.emitted >= self.offset_count
                && let Some(emit_fn) = self.output.emit_row
            {
                // SAFETY: `emit_row`/`arg` are live per `sift_rs_stream_init`.
                unsafe { crate::leaf::direct::try_pg(|| emit_fn(self.output.arg.cast(), r))? };
            }
            self.finish_one();
            return Ok(());
        }
        if self.has_cur_group && !self.group_is(r) {
            self.group_close()?;
        }
        if self.done {
            return Ok(());
        }
        if !self.has_cur_group {
            self.group_open(r);
        }
        self.cur_group.rows += 1;
        self.fold_slots(c_idx, cols, br)
    }
    fn cursor_consume(
        &mut self,
        c_idx: usize,
        bound: Option<&CSiftStreamRow>,
        row: &mut CSiftStreamRow,
    ) -> Result<(), sift_host::SiftError> {
        let nkeys = self.nkeys as usize;
        let cols = {
            let c = &self.cursors()[c_idx];
            if self.done || c.pos >= c.batch.n {
                return Ok(());
            }
            c.cols(nkeys)
        };
        loop {
            if self.done {
                return Ok(());
            }
            let pos = {
                let c = &mut self.cursors_mut()[c_idx];
                if c.pos >= c.batch.n {
                    return Ok(());
                }
                if !c.row_active(usize::from(c.pos)) {
                    c.pos += 1;
                    continue;
                }
                CSiftPartCursor::batch_row(&cols, usize::from(c.pos), row)?;
                c.pos
            };
            if let Some(b) = bound
                && self.row_cmp(row, b) == Ordering::Greater
            {
                return Ok(());
            }
            self.feed(c_idx, &cols, usize::from(pos), row)?;
            self.cursors_mut()[c_idx].pos += 1;
        }
    }
}
pub(crate) fn sift_rs_stream_init(
    se: &mut MaybeUninit<CSiftStreamExec>,
    nkeys: i32,
    nvals: i32,
    descending: bool,
    rows_mode: bool,
    offset: u64,
    limit: u64,
    output: StreamEmitCallbacks,
) -> Result<(), SiftError> {
    let cx = unsafe { McxtRef::from_raw(ptr::null_mut()) };
    let s = se.write(CSiftStreamExec::new_zeroed());
    let nk = nkeys.max(1) as usize;
    s.nkeys = nkeys;
    s.nvals = nvals;
    s.cur_group.key = cx.alloc_zeroed_slice(nk)?.as_mut_ptr();
    s.cur_group.key_nulls = cx.alloc_zeroed_slice(nk)?.as_mut_ptr();
    s.cur_group.v = cx.alloc_zeroed_slice(nvals.max(1) as usize)?.as_mut_ptr();
    for sc in &mut s.scratch {
        sc.key = cx.alloc_zeroed_slice(nk)?.as_mut_ptr();
        sc.key_nulls = cx.alloc_zeroed_slice(nk)?.as_mut_ptr();
    }
    s.descending = descending;
    s.rows_mode = rows_mode;
    s.offset_count = offset;
    s.limit_count = limit;
    s.done = limit == 0;
    s.output = output;
    Ok(())
}
pub(crate) fn sift_rs_stream_add_source(s: &mut CSiftStreamExec, source: StreamSource) -> Result<(), SiftError> {
    let bytes = (s.n_parts as usize + 1) * size_of::<CSiftPartCursor>();
    // SAFETY: the first n_parts slots are initialized and the new slot is exclusively writable.
    unsafe {
        s.cursors = if s.cursors.is_null() {
            pg_alloc_bytes(ptr::null_mut(), bytes, align_of::<CSiftPartCursor>(), false)?
        } else {
            pg_realloc_bytes(s.cursors.cast(), bytes)?
        }
        .cast();
        opt_slice_mut(s.cursors.cast::<MaybeUninit<CSiftPartCursor>>(), s.n_parts as usize + 1)[s.n_parts as usize]
            .write(CSiftPartCursor { source, batch: CSiftStreamBatch::new_zeroed(), pos: 0, live: true });
    }
    s.n_parts += 1;
    Ok(())
}
pub extern "C" fn sift_stream_free(se: Option<&mut CSiftStreamExec>) {
    let Some(s) = se else { return };
    unsafe {
        if !s.cursors.is_null() {
            sift_host_free(s.cursors);
        }
        sift_host_free(s.cur_group.key);
        sift_host_free(s.cur_group.key_nulls);
        sift_host_free(s.cur_group.v);
        for sc in &s.scratch {
            sift_host_free(sc.key);
            sift_host_free(sc.key_nulls);
        }
        s.cursors = ptr::null_mut();
        s.n_parts = 0;
    }
}
pub fn sift_rs_stream_step(s: &mut CSiftStreamExec) -> Result<bool, sift_host::SiftError> {
    if s.done {
        return Ok(false);
    }
    let (mut head, mut best, mut second) = (s.scratch[0], s.scratch[1], s.scratch[2]);
    let mut first_idx: Option<usize> = None;
    let (mut have_second, nkeys, nparts) = (false, s.nkeys as usize, s.n_parts as usize);
    for i in 0..nparts {
        let has_head = s.cursors_mut()[i].head(nkeys, &mut head)?;
        if !has_head {
            continue;
        }
        if first_idx.is_none() || s.row_cmp(&head, &best) == Ordering::Less {
            let spare = second;
            have_second = first_idx.is_some();
            first_idx = Some(i);
            second = best;
            best = head;
            head = spare;
        } else if !have_second || s.row_cmp(&head, &second) == Ordering::Less {
            core::mem::swap(&mut second, &mut head);
            have_second = true;
        }
    }
    let Some(fidx) = first_idx else {
        s.group_close()?;
        s.done = true;
        return Ok(false);
    };
    s.cursor_consume(fidx, have_second.then_some(&second), &mut head)?;
    Ok(true)
}
