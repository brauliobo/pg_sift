//! The order of the rows that no segment orders, kept in a memory context.
use crate::scan::{GOrdPairC, SIFT_CGORD_ROWS};
use crate::seg::SiftCGOrdBufC;
use core::cmp::Ordering;
use core::ffi::c_int;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtRef, PgBox, PgSlice, PgVec};
/// A string of a dictionary that lives as long as the order.
#[derive(Debug, Copy, Clone)]
pub(crate) struct Str(*const [u8]);
impl Str {
    pub(super) unsafe fn from_dictionary(bytes: &[u8]) -> Self {
        Self(bytes)
    }
    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: the buffered dictionaries outlive their orders.
        unsafe { &*self.0 }
    }
    pub(super) unsafe fn for_scan<'a>(self) -> &'a [u8] {
        unsafe { &*self.0 }
    }
}
#[derive(Debug, Copy, Clone)]
pub(crate) struct GOrdTextC {
    pub s: Str,
    pub tid: u64,
}
/// The strings of a text order, whose keys are the ranks of the strings.
#[derive(Debug)]
pub(crate) struct MemText {
    pub ent: PgSlice<'static, GOrdTextC>,
    /// The string at each position that is sorted.
    pub strs: PgSlice<'static, Str>,
    /// Whether the collation compares bytes, so that `pre` is shared and the keys of buckets follow it.
    pub bytes: bool,
    pub plen: usize,
    pub pre: Str,
}
/// The order of two texts under a collation.
pub(crate) fn text_order(a: &[u8], b: &[u8], collid: u32) -> Result<Ordering, SiftError> {
    // SAFETY: both slices are live for the call.
    let order = unsafe {
        sift_pg_base::pg::pg_try_call(|| sift_pg_table::col::gorder::meta::sift_cgord_str_order(a, b, collid))
    }?;
    Ok((order as i64).cmp(&0))
}
pub(crate) fn gord_prefix(s: &[u8]) -> i64 {
    let mut p = [0; 8];
    let n = s.len().min(8);
    p[..n].copy_from_slice(&s[..n]);
    (u64::from_be_bytes(p) ^ 0x8000_0000_0000_0000) as i64
}
/// `len` copies of `value` in `cx`.
pub(crate) fn ctx_slice<T: Copy>(cx: McxtRef<'static>, len: usize, value: T) -> Result<PgSlice<'static, T>, SiftError> {
    let mut values = PgVec::with_capacity_in(cx, len)?;
    values.resize(len, value)?;
    values.into_slice()
}
/// The rows of one group, the values first, sorted bucket by bucket as a scan reaches them.
#[derive(Debug)]
pub struct ColGOrdMemC {
    pub leaf: c_int,
    pub gleaf: c_int,
    pub gval: i64,
    pub n: u32,
    pub nvals: u32,
    pub(crate) key: PgSlice<'static, i64>,
    pub(crate) tid: PgSlice<'static, u64>,
    pub(crate) raw: PgSlice<'static, GOrdPairC>,
    pub(crate) bstart: PgSlice<'static, u32>,
    pub(crate) bdone: PgSlice<'static, bool>,
    pub(crate) nb: u32,
    pub(crate) shift: u32,
    pub(crate) kmin: i64,
    pub(crate) collid: u32,
    pub(crate) text: Option<MemText>,
    /// The context to delete with the order, or null.
    pub own: *mut HostMemCtx,
}
/// What an order of buffered rows is of.
#[derive(Copy, Clone)]
pub(crate) struct MemKey {
    pub leaf: c_int,
    pub gleaf: c_int,
    pub gval: i64,
}
impl ColGOrdMemC {
    /// Buckets the values by the high bits of their keys; the NULL rows of `nulls` follow them.
    pub(crate) fn build(
        cx: McxtRef<'static>,
        of: MemKey,
        values: &[GOrdPairC],
        nulls: impl ExactSizeIterator<Item = u64>,
        text: Option<(MemText, u32)>,
    ) -> Result<PgBox<'static, core::cell::RefCell<Self>>, SiftError> {
        let nvals = values.len() as u32;
        let n = nvals + nulls.len() as u32;
        let kmin = values.iter().map(|p| p.key).min().unwrap_or(0);
        let range = (values.iter().map(|p| p.key).max().unwrap_or(0) as u64).wrapping_sub(kmin as u64);
        let bits = 64 - range.leading_zeros();
        let lg = (32 - (nvals >> 6).leading_zeros()).min(12);
        let shift = bits.saturating_sub(lg).min(63);
        let nb = if nvals == 0 { 0 } else { (range >> shift) as u32 + 1 };
        let mut key = ctx_slice(cx, n as usize + 1, 0i64)?;
        let mut tid = ctx_slice(cx, n as usize + 1, 0u64)?;
        let mut bstart = ctx_slice(cx, nb as usize + 2, 0u32)?;
        let mut raw = ctx_slice(cx, nvals as usize + 1, GOrdPairC { key: 0, tid: 0 })?;
        let bucket = |key: i64| ((key as u64).wrapping_sub(kmin as u64) >> shift) as usize;
        for p in values {
            bstart[bucket(p.key) + 1] += 1;
        }
        for b in 0..nb as usize {
            bstart[b + 1] += bstart[b];
        }
        for &p in values {
            let b = bucket(p.key);
            raw[bstart[b] as usize] = p;
            bstart[b] += 1;
        }
        bstart[..nb as usize + 1].rotate_right(1);
        bstart[0] = 0;
        for (at, null) in (nvals as usize..).zip(nulls) {
            tid[at] = null;
            key[at] = 0;
        }
        let (text, collid) = text.map_or((None, 0), |(text, collid)| (Some(text), collid));
        let bdone = ctx_slice(cx, nb as usize + 1, false)?;
        let MemKey { leaf, gleaf, gval } = of;
        let own = core::ptr::null_mut();
        let mut order =
            Self { leaf, gleaf, gval, n, nvals, key, tid, raw, bstart, bdone, nb, shift, kmin, collid, text, own };
        for b in 0..nb as usize {
            if order.bstart[b + 1] - order.bstart[b] <= 1 {
                order.sort(b)?;
            }
        }
        sift_pg_base::pg::McxtOps::boxed(cx, core::cell::RefCell::new(order))
    }
    /// The bucket of `key`, or `None` past the last one.
    pub(crate) fn bucket(&self, key: i64) -> Option<usize> {
        let d = (key as u64).wrapping_sub(self.kmin as u64) >> self.shift;
        (d < u64::from(self.nb)).then_some(d as usize)
    }
    pub(crate) fn sort(&mut self, b: usize) -> Result<(), SiftError> {
        if self.bdone[b] {
            return Ok(());
        }
        let (from, to) = (self.bstart[b] as usize, self.bstart[b + 1] as usize);
        let Self { key, tid, raw, text, collid, .. } = self;
        match text {
            None => {
                sift_host::sort::sort_unstable(&mut raw[from..to]);
                for i in from..to {
                    (key[i], tid[i]) = (raw[i].key, raw[i].tid);
                }
            }
            Some(MemText { ent, strs, .. }) => {
                let mut failed = None;
                sift_host::sort::sort_by(&mut raw[from..to], &mut |x, y| {
                    if failed.is_some() {
                        return Ordering::Equal;
                    }
                    if x.key != y.key {
                        return x.key.cmp(&y.key);
                    }
                    let (a, b) = (ent[x.tid as usize], ent[y.tid as usize]);
                    match text_order(a.s.bytes(), b.s.bytes(), *collid) {
                        Ok(order) => order.then_with(|| a.tid.cmp(&b.tid)),
                        Err(error) => {
                            failed = Some(error);
                            Ordering::Equal
                        }
                    }
                });
                if let Some(e) = failed {
                    return Err(e);
                }
                let mut run = from;
                for i in from..to {
                    let e = ent[raw[i].tid as usize];
                    if i > from && e.s.bytes() != strs[i - 1].bytes() {
                        run = i;
                    }
                    (key[i], tid[i], strs[i]) = (run as i64, e.tid, e.s);
                }
            }
        }
        self.bdone[b] = true;
        Ok(())
    }
    pub(crate) fn sort_range(&mut self, from: u32, to: u32) -> Result<(), SiftError> {
        if from >= to || self.nb == 0 {
            return Ok(());
        }
        let first = self.bstart[1..=self.nb as usize].partition_point(|&v| v <= from);
        for b in first..self.nb as usize {
            if self.bstart[b] >= to {
                break;
            }
            self.sort(b)?;
        }
        Ok(())
    }
    /// The values before `key`, or up to it when `after`.
    pub(crate) fn rank(&mut self, key: i64, after: bool) -> Result<u32, SiftError> {
        if key < self.kmin {
            return Ok(0);
        }
        let Some(b) = self.bucket(key) else { return Ok(self.nvals) };
        self.sort(b)?;
        let (lo, hi) = (self.bstart[b] as usize, self.bstart[b + 1] as usize);
        let before = |&k: &i64| if after { k <= key } else { k < key };
        Ok((lo + self.key[lo..hi].partition_point(before)) as u32)
    }
    /// The values before the string `s`, or up to it when `after`.
    pub(crate) fn str_rank(&mut self, s: &[u8], after: bool) -> Result<u32, SiftError> {
        let Some(text) = &self.text else { return Err(SiftError::invariant("a string rank of an order of numbers")) };
        if text.plen > 0 {
            let n = s.len().min(text.plen);
            match s[..n].cmp(&text.pre.bytes()[..n]) {
                Ordering::Less => return Ok(0),
                Ordering::Greater => return Ok(self.nvals),
                Ordering::Equal => {}
            }
        }
        if s.len() < text.plen {
            return Ok(0);
        }
        let prefix = if text.bytes { gord_prefix(&s[text.plen..]) } else { 0 };
        if prefix < self.kmin {
            return Ok(0);
        }
        let Some(b) = self.bucket(prefix) else { return Ok(self.nvals) };
        self.sort(b)?;
        let (lo, hi) = (self.bstart[b] as usize, self.bstart[b + 1] as usize);
        let Some(text) = &self.text else { return Err(SiftError::invariant("a string rank of an order of numbers")) };
        Ok(sift_host::sort::try_partition_point_usize_err::<SiftError>(lo, hi, |mid| {
            let order = text_order(text.strs[mid].bytes(), s, self.collid)?;
            Ok(if after { order.is_le() } else { order.is_lt() })
        })? as u32)
    }
    /// Copies the entries of the block of `p` that the scan asks for into its buffer.
    pub(crate) fn head(&mut self, p: u32, w: u32, buf: &mut SiftCGOrdBufC) -> Result<(), SiftError> {
        let at = (p / SIFT_CGORD_ROWS) * SIFT_CGORD_ROWS;
        let rows = (self.n - at).min(SIFT_CGORD_ROWS);
        let cm = rows.min(w.max(p - at + 1));
        self.sort_range(at, (at + cm).min(self.nvals))?;
        (buf.at, buf.rows, buf.cm, buf.compact) = (at, rows, cm, false);
        (buf.kfrom, buf.kn, buf.afrom, buf.an) = (0, cm, 0, cm);
        let (from, to) = (at as usize, (at + cm) as usize);
        buf.key[..cm as usize].copy_from_slice(&self.key[from..to]);
        buf.addr[..cm as usize].copy_from_slice(&self.tid[from..to]);
        Ok(())
    }
}
