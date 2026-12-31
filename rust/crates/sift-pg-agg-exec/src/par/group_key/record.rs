use crate::group::compact_table::CompactLayout;
use crate::par::group_key::*;
use crate::par::radix_out::{RadixOut, radix_part};
use crate::par::tseries::CSiftParGroupBatch;
use core::cmp::Ordering;
use sift_agg_exec::par::kept_rows::{Row, RowOrder};
use sift_ht::hash::hash1;
use sift_pg_base::guard::opt_slice;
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
fn put_words(o: &mut RadixOut, part: u32, sp: &CSiftParGroupSpec, partial: bool, r: &CSiftParGroupRow) -> bool {
    o.put(part, pgk_word_rec_size(sp, partial) as usize / 8, |rec| {
        rec.words(&r.key[..sp.nk.into()]);
        if partial {
            rec.word(r.count);
        }
        rec.words(&r.sum[..sp.nsum.into()]);
    })
}
unsafe fn put_mixed(
    o: &mut RadixOut,
    part: u32,
    sp: &CSiftParGroupSpec,
    partial: bool,
    r: &CSiftParGroupRow,
    h32: &[u32; 32],
) -> bool {
    let nk = usize::from(sp.nk);
    let texts: usize = (0..nk).filter(|&j| is_str(sp, j)).map(|j| pad8(r.str_vals[j].len) as usize / 8).sum();
    o.put(part, nk + usize::from(sp.nsum) + usize::from(partial) + texts, |rec| {
        for (j, &hash) in h32.iter().enumerate().take(nk) {
            if !is_str(sp, j) {
                rec.word(r.key[j]);
                continue;
            }
            let text = r.str_vals[j];
            rec.word((u64::from(text.len) << 32) | u64::from(hash));
            if text.len != SIFT_STR_NULL {
                rec.text(unsafe { opt_slice(text.p, text.len as usize) });
            }
        }
        if partial {
            rec.word(r.count);
        }
        rec.words(&r.sum[..sp.nsum.into()]);
    })
}
pub unsafe fn pgk_put(
    layout: &CompactLayout,
    spec: &CSiftParGroupSpec,
    o: &mut RadixOut,
    partial: bool,
    row: &CSiftParGroupRow,
) -> bool {
    unsafe {
        let mut h32 = [0u32; 32];
        let h = if spec.strs == 0 {
            layout.key_hash(&row.key[..spec.nk.into()])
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
        let part = radix_part(h);
        if spec.strs != 0 {
            put_mixed(o, part, spec, partial, row, &h32)
        } else {
            put_words(o, part, spec, partial, row)
        }
    }
}
pub unsafe fn pgk_put_to(
    sp: &CSiftParGroupSpec,
    o: &mut RadixOut,
    part: u32,
    partial: bool,
    row: &CSiftParGroupRow,
) -> bool {
    if sp.strs != 0 {
        unsafe { put_mixed(o, part, sp, partial, row, &[0; 32]) }
    } else {
        put_words(o, part, sp, partial, row)
    }
}
/// Reads the record at the start of `rec` and returns its words. The texts of `row` point into `rec`.
pub fn pgk_parse(
    sp: &CSiftParGroupSpec,
    partial: bool,
    rec: &[u64],
    row: &mut CSiftParGroupRow,
    h32: &mut [u32; SIFT_PAR_GROUP_MAX_KEYS],
) -> usize {
    let mut at = 0;
    for j in 0..usize::from(sp.nk) {
        let word = rec[at];
        at += 1;
        if !is_str(sp, j) {
            row.key[j] = word;
            continue;
        }
        let len = (word >> 32) as u32;
        let text = &rec[at..][..pad8(len) as usize / 8];
        row.str_vals[j] = CSiftStrRef { p: text.as_ptr().cast(), len };
        h32[j] = word as u32;
        at += text.len();
    }
    row.count = if partial { rec[at] } else { 1 };
    at += usize::from(partial);
    let nsum = usize::from(sp.nsum);
    row.sum[..nsum].copy_from_slice(&rec[at..][..nsum]);
    if sp.strs != 0 { at + nsum } else { pgk_word_rec_size(sp, partial) as usize / 8 }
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
