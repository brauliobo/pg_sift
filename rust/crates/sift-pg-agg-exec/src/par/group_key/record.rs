use crate::group::cmp::CSiftCompact;
use crate::par::group_key::*;
use crate::par::tseries::CSiftParGroupBatch;
use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::size_of;
use sift_agg_exec::par::kept_rows::{Row, RowOrder};
use sift_ht::hash::hash1;
use sift_pg_base::guard::opt_slice;
use sift_pg_core::sys::runtime::shm_par::{CRadixOut, sift_radix_reserve_flush};
pub fn pgk_word_rec_size(s: &CSiftParGroupSpec, partial: bool) -> u32 {
    let n = i32::from(s.nk) + i32::from(s.nsum);
    let words = if partial {
        (n + 1) as u32
    } else if n <= 1 {
        1
    } else {
        cmp_slot_words(n)
    };
    8 * words
}
pub unsafe fn pgk_batch_bytes(sp: &CSiftParGroupSpec, b: *const CSiftParGroupBatch, strbytes: &mut usize) -> u64 {
    unsafe {
        let (s, batch) = (sp, &*b);
        let base_rec = if s.strs != 0 {
            8 * (u64::from(s.nk) + u64::from(s.nsum))
        } else {
            u64::from(pgk_word_rec_size(sp, false))
        };
        let (mut bytes, mut sb) = (u64::from(batch.n) * base_rec, 0usize);
        for j in 0..s.nk as usize {
            if !is_str(s, j) {
                continue;
            }
            let col = crate::guard::opt_slice(batch.str_vals[j], batch.n as usize);
            for sr in col {
                bytes += u64::from(pad8(sr.len));
                if sr.len != SIFT_STR_NULL {
                    sb += sr.len as usize;
                }
            }
        }
        *strbytes = sb;
        bytes
    }
}
#[inline]
unsafe fn radix_reserve_local(o: *mut CRadixOut, part: u32, len: u32) -> *mut u8 {
    let pi = part as usize;
    unsafe {
        let ro = &mut *o;
        let fill = u32::from(ro.fill[pi]);
        if len > SIFT_RADIX_LINE as u32 - fill {
            return sift_radix_reserve_flush(ro, part, len).cast::<u8>();
        }
        ro.fill[pi] = (fill + len) as u8;
        ro.st[pi].nrec += 1;
        ro.line[pi].0.as_mut_ptr().add(fill as usize)
    }
}
unsafe fn put_words(o: *mut CRadixOut, part: u32, sp: &CSiftParGroupSpec, partial: bool, r: &CSiftParGroupRow) -> bool {
    unsafe {
        let words = (pgk_word_rec_size(sp, partial) / 8) as usize;
        let dst = radix_reserve_local(o, part, (8 * words) as u32).cast::<u64>();
        if dst.is_null() {
            return false;
        }
        let (nk, nsum) = (sp.nk as usize, sp.nsum as usize);
        crate::guard::copy_opt(r.key.as_ptr(), dst, nk);
        if partial {
            dst.add(nk).write(r.count);
        }
        let start = nk + usize::from(partial);
        crate::guard::copy_opt(r.sum.as_ptr(), dst.add(start), nsum);
        let used = start + nsum;
        sift_pg_base::zero::zero_slice(dst.add(used), words - used);
        true
    }
}
unsafe fn put_mixed(
    o: *mut CRadixOut,
    part: u32,
    sp: &CSiftParGroupSpec,
    partial: bool,
    r: &CSiftParGroupRow,
    h32: &[u32; 32],
) -> bool {
    unsafe {
        let mut size = 8u64 * (u64::from(sp.nk) + u64::from(sp.nsum) + u64::from(partial));
        for j in 0..sp.nk as usize {
            if is_str(sp, j) {
                size += u64::from(pad8(r.str_vals[j].len));
            }
        }
        if size > u64::from(u32::MAX) {
            return false;
        }
        let mut q = radix_reserve_local(o, part, size as u32);
        if q.is_null() {
            return false;
        }
        for (j, &hv) in h32.iter().enumerate().take(sp.nk as usize) {
            let text = is_str(sp, j);
            let t = r.str_vals[j];
            let body = if text { pad8(t.len) as usize } else { 0 };
            let hdr = if text { (u64::from(t.len) << 32) | u64::from(hv) } else { r.key[j] };
            sift_pg_base::guard::copy_opt(hdr.to_ne_bytes().as_ptr(), q, 8);
            q = q.add(8);
            if body > 0 {
                let len = t.len as usize;
                sift_pg_base::guard::copy_opt(t.p, q, len);
                sift_pg_base::guard::opt_slice_mut(q.add(len), body - len).fill(0);
                q = q.add(body);
            }
        }
        if partial {
            sift_pg_base::guard::copy_opt(r.count.to_ne_bytes().as_ptr(), q, 8);
            q = q.add(8);
        }
        let sum_bytes = (sp.nsum as usize) * size_of::<u64>();
        if sum_bytes > 0 {
            sift_pg_base::guard::copy_opt(r.sum.as_ptr().cast::<u8>(), q, sum_bytes);
        }
        true
    }
}
pub unsafe fn pgk_put(
    c: &CSiftCompact,
    sp: *const CSiftParGroupSpec,
    o: *mut c_void,
    partial: bool,
    r: *const CSiftParGroupRow,
) -> bool {
    unsafe {
        let (t, spec, row) = (c, &*sp, &*r);
        let mut h32 = [0u32; 32];
        let h = if spec.strs == 0 {
            cmp_key_hash_local(t, row.key.as_ptr())
        } else {
            let mut acc = 0u64;
            for (j, hslot) in h32.iter_mut().enumerate().take(spec.nk as usize) {
                let text = is_str(spec, j);
                let x = if !text {
                    row.key[j]
                } else if row.str_vals[j].len == SIFT_STR_NULL {
                    0
                } else {
                    cmp_str_hash(opt_slice(row.str_vals[j].p, row.str_vals[j].len as usize))
                };
                if text {
                    *hslot = cmp_h32(x);
                }
                acc = if spec.nk == 1 { x } else { hash1(x ^ acc) };
            }
            acc
        };
        let part = (h >> (64 - SIFT_RADIX_BITS)) as u32;
        if spec.strs != 0 {
            put_mixed(o.cast(), part, spec, partial, row, &h32)
        } else {
            put_words(o.cast(), part, spec, partial, row)
        }
    }
}
pub unsafe fn pgk_put_to(
    sp: *const CSiftParGroupSpec,
    o: *mut c_void,
    part: u32,
    partial: bool,
    r: *const CSiftParGroupRow,
) -> bool {
    unsafe {
        let (spec, row) = (&*sp, &*r);
        let h32 = [0u32; 32];
        if spec.strs != 0 {
            put_mixed(o.cast(), part, spec, partial, row, &h32)
        } else {
            put_words(o.cast(), part, spec, partial, row)
        }
    }
}
pub unsafe fn pgk_parse(
    sp: *const CSiftParGroupSpec,
    partial: bool,
    b: *const u8,
    r: *mut CSiftParGroupRow,
    h32: *mut u32,
) -> u32 {
    unsafe {
        let (spec, row) = (&*sp, &mut *r);
        let mut q = b;
        for j in 0..spec.nk as usize {
            let mut x_b = [0u8; 8];
            sift_pg_base::guard::copy_opt(q, x_b.as_mut_ptr(), 8);
            q = q.add(8);
            let x = u64::from_ne_bytes(x_b);
            if !is_str(spec, j) {
                row.key[j] = x;
            } else {
                let len = (x >> 32) as u32;
                row.str_vals[j] = CSiftStrRef { p: q, len };
                *h32.add(j) = x as u32;
                q = q.add(pad8(len) as usize);
            }
        }
        row.count = 1;
        if partial {
            let mut cnt_b = [0u8; 8];
            sift_pg_base::guard::copy_opt(q, cnt_b.as_mut_ptr(), 8);
            row.count = u64::from_ne_bytes(cnt_b);
        }
        let sum_bytes = (spec.nsum as usize) * size_of::<u64>();
        if sum_bytes > 0 {
            sift_pg_base::guard::copy_opt(
                q.add(if partial { 8 } else { 0 }),
                row.sum.as_mut_ptr().cast::<u8>(),
                sum_bytes,
            );
        }
        if spec.strs != 0 {
            let diff = (q.offset_from(b)) as u32;
            diff + 8 * (u32::from(partial) + spec.nsum as u32)
        } else {
            pgk_word_rec_size(&*sp, partial)
        }
    }
}
fn nulls_apart(a: bool, b: bool, nulls_last: bool) -> Ordering {
    if nulls_last { a.cmp(&b) } else { b.cmp(&a) }
}
fn key_order(s: &CSiftParGroupSpec, a: &impl Row, b: &impl Row) -> Ordering {
    let nkeys = usize::from(s.nk) - usize::from(s.has_knulls);
    let (anulls, bnulls) = if s.has_knulls { (a.word(nkeys), b.word(nkeys)) } else { (0, 0) };
    (0..nkeys)
        .map(|j| {
            if is_str(s, j) {
                return match (a.text(j), b.text(j)) {
                    (Some(x), Some(y)) => x.cmp(y),
                    (x, y) => nulls_apart(x.is_none(), y.is_none(), s.str_nulls_last),
                };
            }
            let (na, nb) = ((anulls >> j) & 1 != 0, (bnulls >> j) & 1 != 0);
            if na || nb { nulls_apart(na, nb, s.str_nulls_last) } else { a.word(j).cmp(&b.word(j)) }
        })
        .find(|&ord| ord != Ordering::Equal)
        .unwrap_or(Ordering::Equal)
}
/// The number that orders a group: its count, one of its sums, or none when the keys alone order the groups.
fn metric(s: &CSiftParGroupSpec, r: &impl Row) -> i64 {
    match s.order {
        SIFT_PAR_GROUP_BY_KEY => 0,
        0 => r.id() as i64,
        sum => r.word(usize::from(s.nk) + usize::from(sum) - 1) as i64,
    }
}
impl RowOrder for CSiftParGroupSpec {
    fn better<A: Row, B: Row>(&self, a: &A, b: &B) -> bool {
        let (ma, mb) = (metric(self, a), metric(self, b));
        if ma != mb {
            return if self.desc { ma > mb } else { ma < mb };
        }
        key_order(self, a, b).is_lt()
    }
}
/// A group of a table that is offered to the best: its count, its keys and then its sums.
#[derive(Debug)]
pub struct GroupRow<'r> {
    sp: &'r CSiftParGroupSpec,
    row: &'r CSiftParGroupRow,
}
impl<'r> GroupRow<'r> {
    /// # Safety
    /// The text keys of `row` point to their bytes.
    pub const unsafe fn new(sp: &'r CSiftParGroupSpec, row: &'r CSiftParGroupRow) -> Self {
        Self { sp, row }
    }
}
impl Row for GroupRow<'_> {
    fn id(&self) -> u64 {
        self.row.count
    }
    fn word(&self, i: usize) -> u64 {
        let nk = usize::from(self.sp.nk);
        if i < nk { self.row.key[i] } else { self.row.sum[i - nk] }
    }
    fn text(&self, i: usize) -> Option<&[u8]> {
        let text = is_str(self.sp, i).then(|| self.row.str_vals[i]).filter(|text| text.len != SIFT_STR_NULL)?;
        // SAFETY: `new` was promised valid texts.
        Some(unsafe { opt_slice(text.p, text.len as usize) })
    }
}
