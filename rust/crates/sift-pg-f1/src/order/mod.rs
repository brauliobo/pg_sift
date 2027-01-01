pub mod merge;
pub mod sort;
pub mod streams;
use crate::abi::bm::SIFT_COLD_SCOPE;
use crate::core::batch::{sift_cbatch_create, sift_cbatch_reset};
use crate::core::batch_unit::sift_cbatch_reserve;
use crate::core::{SIFT_SB_PAGES, SiftColBatchC};
use crate::seg_write::ColSegWriter as SiftColSegWriterC;
use crate::table::col::api::{SIFT_COLS_F4, SIFT_COLS_F8, SiftColDef, SiftColSchema};
use core::cmp::Ordering;
use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtRef, PgMemCtx};
fn order_context<'a>(parent: McxtRef<'a>, name: &'static core::ffi::CStr) -> Result<PgMemCtx<'a>, SiftError> {
    // SAFETY: the fresh child belongs to this owner and borrows its live parent.
    unsafe { PgMemCtx::from_owned(crate::common::allocset_create(parent.as_ptr().as_ref(), name)?) }
        .ok_or_else(|| SiftError::invariant("null order context"))
}
pub const SIFT_COLK_SECOND_ROWS: u64 = 4096;
pub const SIFT_COLK_SCOPE_FLOOR: u64 = 2048;
pub use crate::consts::SIFT_SLICE_SLACK_PCT;
pub use crate::core::order_bound::{BoundKeyC, OrderCtxC};
/// C-ABI mirror of `SiftColWindow` (104 bytes; `lo` @ 2, `hi` @ 42, `bounded` @ 88).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColWindowC {
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: sift_abi::range::SiftBound,
    pub hi: sift_abi::range::SiftBound,
    pub _pad: [u8; 6],
    pub bounded: *const bool,
    pub _tail: u64,
}
pub use sift_pg_col::host::types::RowRefC;
const _: () = assert!(size_of::<OrderCtxC>() == 24);
const _: () = assert!(size_of::<BoundKeyC>() == 48);
const _: () = assert!(offset_of!(BoundKeyC, has_tid) == 27);
const _: () = assert!(offset_of!(BoundKeyC, tid) == 32);
const _: () = assert!(offset_of!(BoundKeyC, rows) == 40);
const _: () = assert!(size_of::<SiftColWindowC>() == 104);
const _: () = assert!(offset_of!(SiftColWindowC, lo) == 2);
const _: () = assert!(offset_of!(SiftColWindowC, hi) == 42);
const _: () = assert!(offset_of!(SiftColWindowC, bounded) == 88);
const _: () = assert!(size_of::<RowRefC>() == 16);
pub(crate) use crate::build::pg::choices_par::sift_colb_peak_note;
pub(crate) use crate::leaf::segment_callbacks::{sift_r3_ord_add_scoped_rows, sift_r3_ord_colw_add};
#[inline]
pub(crate) fn crun_key(def: &SiftColDef, key: i64) -> i64 {
    if (def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8) && key == -1 { 0 } else { key }
}
#[inline]
pub(crate) fn ref_null(x: &RowRefC, leaf: c_int) -> bool {
    unsafe {
        let li = leaf as usize;
        let v = &opt_slice((*x.b).col, li + 1)[li];
        crate::common::bit_test(v.nulls, x.r)
    }
}
#[inline]
unsafe fn ref_key_at(x: &RowRefC, leaf: usize) -> i64 {
    unsafe {
        let v = &opt_slice((*x.b).col, leaf + 1)[leaf];
        opt_slice(v.key, x.r as usize + 1)[x.r as usize]
    }
}
#[inline]
unsafe fn ref_tid(x: &RowRefC) -> u64 {
    unsafe { opt_slice((*x.b).keys, x.r as usize + 1)[x.r as usize] }
}
pub(crate) fn key_cmp_from(x: &RowRefC, y: &RowRefC, c: &OrderCtxC, from: usize, upto: usize) -> Ordering {
    unsafe {
        let n = (c.nleaf as usize).min(upto);
        let leaves = opt_slice(c.leaf, n);
        let scols = (*c.schema).cols();
        for &leaf in &leaves[from..n] {
            let nx = ref_null(x, leaf);
            let ny = ref_null(y, leaf);
            if nx || ny {
                if nx != ny {
                    return if nx { Ordering::Greater } else { Ordering::Less };
                }
                continue;
            }
            let li = leaf as usize;
            let def = &scols[li];
            let kx = crun_key(def, ref_key_at(x, li));
            let ky = crun_key(def, ref_key_at(y, li));
            if kx != ky {
                return kx.cmp(&ky);
            }
        }
        Ordering::Equal
    }
}
#[inline]
pub unsafe fn ref_cmp(x: &RowRefC, y: &RowRefC, c: &OrderCtxC) -> Ordering {
    unsafe {
        let ord = key_cmp_from(x, y, c, 0, c.nleaf as usize);
        if ord != Ordering::Equal {
            return ord;
        }
        ref_tid(x).cmp(&ref_tid(y))
    }
}
#[derive(Copy, Clone)]
struct SortEnt {
    k: i64,
    k2: i64,
    tid: u64,
    rref: RowRefC,
    null1: bool,
    null2: bool,
}
pub(crate) fn sort_refs(refs: &mut [RowRefC], ctx: &OrderCtxC) {
    unsafe {
        if refs.len() <= 1 {
            return;
        }
        let nleaf = ctx.nleaf as usize;
        let leaves = opt_slice(ctx.leaf, nleaf);
        let scols = (*ctx.schema).cols();
        let l0 = leaves.first().copied().unwrap_or(0);
        let l1 = leaves.get(1).copied().unwrap_or(0);
        let d0 = (nleaf > 0).then(|| &scols[l0 as usize]);
        let d1 = (nleaf > 1).then(|| &scols[l1 as usize]);
        let mut ents: Vec<SortEnt> = Vec::with_capacity(refs.len());
        for &x in refs.iter() {
            let tid = ref_tid(&x);
            let null1 = nleaf > 0 && ref_null(&x, l0);
            let k = if let Some(def) = d0
                && !null1
            {
                crun_key(def, ref_key_at(&x, l0 as usize))
            } else {
                0
            };
            let null2 = nleaf > 1 && ref_null(&x, l1);
            let k2 = if let Some(def) = d1
                && !null2
            {
                crun_key(def, ref_key_at(&x, l1 as usize))
            } else {
                0
            };
            ents.push(SortEnt { k, k2, tid, rref: x, null1, null2 });
        }
        let cmp_key = |na: bool, ka: i64, nb: bool, kb: i64| -> Ordering {
            na.cmp(&nb).then_with(|| if na { Ordering::Equal } else { ka.cmp(&kb) })
        };
        sift_host::sort::sort_unstable_by(&mut ents[..], &mut |x, y| {
            let ord1 = cmp_key(x.null1, x.k, y.null1, y.k);
            if ord1 != Ordering::Equal {
                return ord1;
            }
            if nleaf > 1 {
                let ord2 = cmp_key(x.null2, x.k2, y.null2, y.k2);
                if ord2 != Ordering::Equal {
                    return ord2;
                }
                if nleaf > 2 {
                    let ord = key_cmp_from(&x.rref, &y.rref, ctx, 2, nleaf);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
            }
            x.tid.cmp(&y.tid)
        });
        for (dst, e) in refs.iter_mut().zip(ents.iter()) {
            *dst = e.rref;
        }
    }
}
fn sort_by_tid(refs: &mut [RowRefC], tp: &mut Vec<(u64, u32)>, tmp: &mut Vec<RowRefC>) {
    tp.clear();
    for (i, r) in refs.iter().enumerate() {
        tp.push((unsafe { ref_tid(r) }, i as u32));
    }
    sift_host::sort::sort_unstable_by_key(&mut tp[..], |&(tid, _)| tid);
    tmp.clear();
    for &(_, pos) in tp.iter() {
        tmp.push(refs[pos as usize]);
    }
    refs.copy_from_slice(tmp);
}
fn key_run(ctx: &OrderCtxC, refs: &[RowRefC]) -> usize {
    1 + refs[1..].partition_point(|r| key_cmp_from(&refs[0], r, ctx, 0, 1) == Ordering::Equal)
}
fn key_start(ctx: &OrderCtxC, refs: &[RowRefC], end: usize) -> usize {
    refs[..end].partition_point(|r| key_cmp_from(r, &refs[end], ctx, 0, 1) != Ordering::Equal)
}
#[inline]
fn scope_order(c: &OrderCtxC) -> bool {
    c.nleaf > 0
        && unsafe {
            let l0 = *c.leaf as usize;
            (opt_slice((*c.schema).cols_ptr(), l0 + 1)[l0].flags & SIFT_COLD_SCOPE) != 0
        }
}
fn scope_seen(seen: &mut [u64], tid: u64) -> bool {
    let x = tid.wrapping_add(1);
    let mask = seen.len() - 1;
    let mut h = ((x.wrapping_mul(0x9E37_79B9_7F4A_7C15u64)) >> 32) as usize & mask;
    while seen[h] != 0 {
        if seen[h] == x {
            return true;
        }
        h = (h + 1) & mask;
    }
    seen[h] = x;
    false
}
fn scope_cut(ctx: &OrderCtxC, refs: &[RowRefC], end: usize, want: usize) -> usize {
    unsafe {
        let avail = refs.len();
        let limit = end.min(SIFT_COLK_SCOPE_FLOOR as usize);
        let mut n = key_run(ctx, &refs[..end]);
        if n >= limit {
            return n;
        }
        let hsize = (2 * limit).next_power_of_two().max(16);
        let mut seen = vec![0u64; hsize];
        for r in &refs[..n] {
            scope_seen(&mut seen, ref_tid(r));
        }
        loop {
            if n >= limit {
                break;
            }
            let run = key_run(ctx, &refs[n..avail]);
            let mut clash = n + run > limit || (n + run == avail && avail >= want);
            for r in &refs[n..n + run] {
                if clash {
                    break;
                }
                clash = scope_seen(&mut seen, ref_tid(r));
            }
            if clash {
                break;
            }
            n += run;
        }
        n
    }
}
fn cut_at(ctx: &OrderCtxC, refs: &[RowRefC], unit_rows: usize, slack: usize, split: &mut bool) -> usize {
    let avail = refs.len();
    let mut end = avail.min(unit_rows);
    let second = ctx.nleaf > 1 && unit_rows >= 2 * (SIFT_COLK_SECOND_ROWS as usize);
    if second {
        let lim = avail.min(2 * (SIFT_COLK_SECOND_ROWS as usize));
        let run = key_run(ctx, &refs[..lim]);
        let more = run == 2 * (SIFT_COLK_SECOND_ROWS as usize);
        if more || *split {
            *split = more;
            return if more { SIFT_COLK_SECOND_ROWS as usize } else { run };
        }
    }
    *split = false;
    if scope_order(ctx) {
        return scope_cut(ctx, refs, end, unit_rows + slack + 1);
    }
    if end < avail && ctx.nleaf > 0 {
        let mut best = 0usize;
        for d in 0..=slack {
            if best != 0 {
                break;
            }
            if end > d && key_cmp_from(&refs[end - d - 1], &refs[end - d], ctx, 0, 1) != Ordering::Equal {
                best = end - d;
            }
            if best == 0
                && d > 0
                && end + d < avail
                && key_cmp_from(&refs[end + d - 1], &refs[end + d], ctx, 0, 1) != Ordering::Equal
            {
                best = end + d;
            }
        }
        if best > 0 {
            end = best;
        }
    }
    if second && end < avail && key_cmp_from(&refs[end - 1], &refs[end], ctx, 0, 1) == Ordering::Equal {
        let start = key_start(ctx, refs, end);
        let lim = (avail - start).min(2 * (SIFT_COLK_SECOND_ROWS as usize));
        if start > 0 && key_run(ctx, &refs[start..start + lim]) == 2 * (SIFT_COLK_SECOND_ROWS as usize) {
            end = start;
        }
    }
    end
}
/// Segments that cut units go to.
pub(crate) trait UnitWriters {
    /// The writer for the next unit, which `open` says continues the key run of the last one. A writer that holds its
    /// share is finished first, and a new one begun.
    fn next_writer(&mut self, open: bool) -> Result<&mut SiftColSegWriterC, SiftError>;
}
pub(crate) enum UnitSink<'a> {
    One(&'a mut SiftColSegWriterC),
    Cut(&'a mut dyn UnitWriters),
}
enum CutInput<'a, 'c> {
    Rows(&'a mut [RowRefC]),
    Merge(&'a mut merge::MergeSrc<'c>),
}
unsafe fn cut_rows(
    mut sink: UnitSink<'_>,
    mut input: CutInput<'_, '_>,
    schema: *const SiftColSchema,
    ctx: &OrderCtxC,
    unit_rows: u32,
    cx: McxtRef<'_>,
    seq0: u32,
) -> Result<c_int, SiftError> {
    unsafe {
        let ur = unit_rows as usize;
        let slack = ur / 4;
        let want = ur + slack + 1;
        let out = sift_cbatch_create(cx.as_ptr(), schema);
        let mut win: Vec<RowRefC> = match input {
            CutInput::Rows(_) => Vec::new(),
            CutInput::Merge(_) => Vec::with_capacity(2 * want + 2),
        };
        let mut tp: Vec<(u64, u32)> = Vec::with_capacity(want);
        let mut tmp: Vec<RowRefC> = Vec::with_capacity(want);
        let (mut pos, mut whead) = (0usize, 0usize);
        let mut seq = seq0;
        let (mut num, mut eof, mut split, mut open) = (0u32, false, false, false);
        loop {
            let (rows, open_after) = match &mut input {
                CutInput::Rows(rs) => {
                    let avail = want.min(rs.len() - pos);
                    if avail == 0 {
                        break;
                    }
                    let u = &mut rs[pos..pos + avail];
                    let end = cut_at(ctx, u, ur, slack, &mut split);
                    sort_by_tid(&mut u[..end], &mut tp, &mut tmp);
                    let open_after = ctx.nleaf > 0
                        && avail > end
                        && key_cmp_from(&u[end - 1], &u[end], ctx, 0, 1) == Ordering::Equal;
                    (&u[..end], open_after)
                }
                CutInput::Merge(source) => {
                    if whead > want {
                        win.drain(..whead);
                        whead = 0;
                    }
                    while !eof && (win.len() - whead) < want {
                        if let Some(r) = source.next_row()? {
                            win.push(r);
                        } else {
                            eof = true;
                        }
                    }
                    let avail = win.len() - whead;
                    if avail == 0 {
                        break;
                    }
                    let end = cut_at(ctx, &win[whead..], ur, slack, &mut split);
                    sort_by_tid(&mut win[whead..whead + end], &mut tp, &mut tmp);
                    if matches!(sink, UnitSink::Cut(_)) && (win.len() - whead) == end && !eof {
                        if let Some(r) = source.next_row()? {
                            win.push(r);
                        } else {
                            eof = true;
                        }
                    }
                    let open_after = ctx.nleaf > 0
                        && (win.len() - whead) > end
                        && key_cmp_from(&win[whead + end - 1], &win[whead + end], ctx, 0, 1) == Ordering::Equal;
                    (&win[whead..whead + end], open_after)
                }
            };
            let end = rows.len();
            if ctx.nleaf == 0 {
                let first_blk = (ref_tid(&rows[0]) >> 16) as u32;
                num = (num + u32::from(seq > 0)).max(first_blk / (SIFT_SB_PAGES as u32));
            } else {
                num = seq;
            }
            sift_colb_peak_note();
            sift_cbatch_reset(out, num);
            sift_cbatch_reserve(out.as_mut(), end as u32);
            (*out).keyed = true;
            seq += 1;
            sift_pg_base::host_result!(sift_r3_ord_add_scoped_rows(&mut *out, &rows[..end]))?;
            let w = match &mut sink {
                UnitSink::One(w) => &mut **w,
                UnitSink::Cut(writers) => writers.next_writer(open)?,
            };
            sift_r3_ord_colw_add(w, &*out)?;
            open = open_after;
            if let CutInput::Merge(source) = &mut input {
                source.done_rows(&win[whead..whead + end]);
                whead += end;
            } else {
                pos += end;
            }
            crate::pg::error::check_interrupts()?;
        }
        Ok((seq - seq0) as i32)
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_colk_write(
    w: *mut SiftColSegWriterC,
    in_batches: *const *mut SiftColBatchC,
    nin: c_int,
    schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    unit_rows: u32,
    cx: McxtRef<'_>,
    unit_base: u32,
    out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let ctx = OrderCtxC { schema, leaf, nleaf };
        let batches = opt_slice(in_batches, nin.max(0) as usize);
        let total: usize = batches.iter().map(|&b| (*b).nrows as usize).sum();
        if total == 0 {
            *out = 0;
            return Ok(());
        }
        let mut refs = Vec::with_capacity(total);
        for &b in batches {
            let nr = (*b).nrows;
            for r in 0..nr {
                refs.push(RowRefC { b, r, chunk: 0 });
            }
        }
        sort_refs(&mut refs, &ctx);
        let units =
            cut_rows(UnitSink::One(&mut *w), CutInput::Rows(&mut refs), schema, &ctx, unit_rows, cx, unit_base)?;
        *out = units;
        Ok(())
    }
}
pub unsafe fn sift_colk_row_cmp(
    schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    a: *const SiftColBatchC,
    ra: u32,
    b: *const SiftColBatchC,
    rb: u32,
) -> c_int {
    let ctx = OrderCtxC { schema, leaf, nleaf };
    let x = RowRefC { b: a, r: ra, chunk: 0 };
    let y = RowRefC { b, r: rb, chunk: 0 };
    match unsafe { ref_cmp(&x, &y, &ctx) } {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
